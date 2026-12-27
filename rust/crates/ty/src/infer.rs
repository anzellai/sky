//! Constraint generation + solving, interleaved (doc 06 §"`infer`"). Algorithm-W
//! shaped: every sub-expression yields a [`TyVarId`], unifying against the slot
//! (probe 3: a compiler-only change to time rust-ci; never merged)
//! it flows into as it is built — the current Haskell solver is already
//! value-threaded (`solveHelp`), so interleaving is the honest translation.
//!
//! Derivative work adapted from elm/compiler's `Type.Unify` and `Type.Solve`
//! (Copyright © 2012–present Evan Czaplicki, BSD-3-Clause). See NOTICE.md at the
//! repo root for the full attribution and licence text.
//!
//! Leniency contract (the accept-parity discipline): an unknown name — a kernel
//! function with no stdlib sig, an unannotated cross-module def — resolves to a
//! **fresh flexible var**, never an error. That is what keeps the checker from
//! emitting false positives on programs the oracle accepts, while genuine clashes
//! *within* known-typed code still unify-fail (L7).
//!
//! A **Go-FFI reference is NOT lenient** (v0.27.0). Its pinned `skyType`
//! reaches every inference run through the type database (`SkyDb::ffi_fn`), is
//! parsed on first use (`crate::ffi_sig`), and is instantiated like a kernel
//! signature: the `Result Error` wrapper, the arity and the primitives are
//! enforced; Go-opaque positions are the per-occurrence wildcard `any`. Only a
//! reference whose package surface is not loaded at all stays a fresh flexible
//! var — lowering then refuses to emit it (`sky install`), so no unsound binary
//! can come of it.

use crate::sig::World;
use crate::tytable::{TyNode, TyRef, TyTable, TyTableBuilder};
use crate::unify::{Content, FlatTy, SuperType, UnionFind};
use crate::{Scheme, SchemeView, SigView, Ty, TyVarId};
use base::{DefId, Name, Span};
use hir::{Body, Expr, ExprId, LocalId, PatId, Pattern, Res, SkyDb};
use rustc_hash::FxHashMap;
use std::collections::HashMap;

mod numeric;

/// A recorded type error (an unify clash). A value, not an exception (L7).
#[derive(Clone, PartialEq, Eq)]
pub struct TypeError {
    pub message: String,
    /// Source span of the sub-expression whose unification clashed, if known.
    /// Populated from `Infer::cur_span` (the expr currently under inference) or,
    /// for the def-level gates, from `body.expr_span(..)`. `None` when no CST
    /// range was recorded (synthesised / recovery nodes) — the renderer then
    /// falls back to the whole-def span.
    pub span: Option<Span>,
    /// The diagnostic code the checker renders. Defaults to `"E2001"` (the
    /// unify-clash class); the arity gate sets `"E2007"` so an over-application
    /// gets a precise arity message instead of a generic "T vs function" clash.
    pub code: &'static str,
}

/// The arrow count of `t`'s full spine — its arity as a curried function.
/// `Int -> Int -> Int` is 2; a non-function is 0. Aliases are already expanded
/// at this layer, so a function-returning callee's result contributes to the
/// count (which is exactly what the arity gate needs).
fn count_fun_arrows(t: &Ty) -> usize {
    // One level per level of the tree it walks: grow the stack on demand.
    base::ensure_stack(|| match t {
        Ty::Fun(_, r) => 1 + count_fun_arrows(r),
        _ => 0,
    })
}

/// Replace leading `Unit` arguments on a scheme's top arrow-spine with fresh
/// distinct type-var names, so a kernel `() -> X` (and `() -> a -> X`) accepts
/// a call that supplies a real value in the unit slot. Return-position `Unit`
/// (e.g. `Task Error ()`) is untouched — only argument positions relax.
fn relax_unit_arg_spine(s: &Scheme) -> Scheme {
    fn go(ty: &Ty, n: &mut u32) -> Ty {
        // One level per level of the tree it walks: grow the stack on demand.
        base::ensure_stack(|| match ty {
            Ty::Fun(a, b) => {
                let arg = if matches!(a.as_ref(), Ty::Unit) {
                    *n += 1;
                    Ty::var(&format!("__unitrelax{n}"))
                } else {
                    (**a).clone()
                };
                Ty::Fun(Box::new(arg), Box::new(go(b, n)))
            }
            other => other.clone(),
        })
    }
    let mut n = 0;
    Scheme {
        vars: s.vars.clone(),
        ty: go(&s.ty, &mut n),
    }
}

/// How many function-spine levels, from the top, [`relax_unit_arg_spine`]
/// changes: down to and including the last level whose parameter is `()`.
/// 0 when no spine parameter is `()` (the relaxed scheme is the scheme).
fn relaxed_spine_levels(v: SigView<'_>) -> usize {
    let (mut level, mut last, mut cur) = (0usize, 0usize, v);
    while let TyNode::Fun(a, b) = cur.node() {
        level += 1;
        if matches!(cur.at(*a).node(), TyNode::Unit) {
            last = level;
        }
        cur = cur.at(*b);
    }
    last
}

pub struct Infer<'a> {
    numeric: Option<numeric::RawNumeric>,
    recursive_type: Option<TyVarId>,
    pub(crate) provisional_defs: std::rc::Rc<HashMap<DefId, TyVarId>>,
    pub(crate) world: &'a World,
    pub(crate) db: &'a dyn SkyDb,
    pub uf: UnionFind,
    pub(crate) locals: HashMap<LocalId, TyVarId>,
    pub errors: Vec<TypeError>,
    /// Per-expression type-var recording — enabled for the lowerer's typed
    /// table (M4). Off by default so the M3 accept-parity path is unchanged.
    record_exprs: bool,
    expr_vars: Vec<(ExprId, TyVarId)>,
    /// Per-local recording: which locals bound to which type-var (params of the
    /// def + let/lambda binders). The lowerer reads these back for param types.
    local_vars: Vec<(LocalId, TyVarId)>,
    /// The def currently being inferred. Its own body must NOT pick up its
    /// pass-3-inferred polymorphic scheme at a recursive self-reference —
    /// recursion is monomorphic, so the self-call shares the def's type rather
    /// than instantiating a fresh polymorphic copy (which would split e.g.
    /// `SkyResult[any,any]` vs `SkyResult[any,[]any]` in an accumulator helper).
    pub(crate) self_def: Option<DefId>,
    /// Steps this run has taken that the union-find's own size does not
    /// show: read-back frames, unify calls and instantiation nodes. With the
    /// union-find's variables they make the run's step count, which
    /// [`step_budget`] bounds (`[E2017]`, [`Infer::over_budget`]).
    steps: u64,
    /// The source expressions of the bodies this run has inferred, each body
    /// counted once (however often its expressions are visited). Each one
    /// adds [`STEPS_PER_EXPR`] to the run's budget, so a definition that is
    /// only large (a 12,000-field record codec) gets room in proportion to
    /// its text, and only work that outgrows the text (a type that doubles at
    /// each step of a chain) reaches `[E2017]`.
    exprs_seen: u64,
    /// The bodies counted in `exprs_seen`, by address (a run infers one body,
    /// or a few: a def and its local functions share one).
    bodies_seen: Vec<usize>,
    /// The step count last written to [`crate::counters::INFER_PEAK_STEPS`].
    steps_noted: u64,
    /// This run passed the step budget: its `[E2017]` is recorded, and every
    /// read-back, unify and instantiation that follows is cut short.
    budget_hit: bool,
    /// Whether to consult the pass-3 INFERRED schemes (`World::inferred_sigs`)
    /// at a `Res::Def` call site. `true` only for the lowerer's typed table
    /// (result pinning) — the accept-parity check (M3) leaves it `false` so a
    /// combinator's precise inferred sig never flags a latent mismatch the
    /// oracle accepts leniently (`Result.withDefault "" (loadEnv-shaped `()`)`).
    use_inferred: bool,
    /// The def's DECLARED scheme, if any — set by the tooling layer's typed
    /// query so `infer_def_typed` unifies the full function type against the
    /// annotation, seeding param types from the signature (so a hover on a
    /// param reflects `f : Int -> Int`, not the body-inferred `number`). Not
    /// set on the M3 accept-parity path, whose behaviour is unchanged.
    expected: Option<Expected<'a>>,
    /// Lowering only: seed the `expected` annotation's `number` variables as
    /// `SuperType::NumVar` (see `db::pin_number_vars`).
    pin_number: bool,
    /// Span of the expression currently under inference — maintained as a stack
    /// discipline by the `infer_expr` wrapper (save on entry, restore on exit).
    /// A unify clash reads this to anchor its `TypeError` at the offending
    /// sub-expression. Read-only bookkeeping; never affects unification.
    pub(crate) cur_span: Option<Span>,
    /// Go-FFI schemes parsed so far in THIS run, keyed by `(package, name)`.
    /// A skyType is parsed only when a reference to it is first instantiated,
    /// and at most once per run — never the whole surface.
    ffi_schemes: HashMap<(Name, Name), Scheme>,
    /// Immutable declaration descriptors only, local to this fixed World run.
    ground_constructors: HashMap<DefId, Option<std::sync::Arc<crate::unify::GroundShape>>>,
    #[cfg(test)]
    no_ground_constructor: bool,
    /// The ground descriptor cache this run builds through (#350 C2): the
    /// open `ground_shape_scope`'s (shared by every run of one check or one
    /// lowering), else this run's own. Its hash-cons table keys a node by
    /// its exact head (names as written: `Int` and `Basics.Int` are two
    /// heads; record fields in stored order) and its children's identity,
    /// so a hit is always the descriptor the type itself would build, and a
    /// ground sub-tree shared by many signatures is one descriptor.
    shapes: std::rc::Rc<std::cell::RefCell<crate::unify::ShapeCache>>,
    /// Ground descriptors of declared-scheme store nodes visited in THIS run
    /// (#350 P2c), keyed by the store node: one store node spells one type,
    /// so a hit is the descriptor that node builds. Every ground node a
    /// descriptor build visits is a key, so a sub-tree shared by many
    /// signatures is walked once per run. The run borrows its world for its
    /// whole life, so no key outlives its store.
    ground_sig_subtrees:
        HashMap<crate::declstore::SigKey, std::sync::Arc<crate::unify::GroundShape>>,
    /// Test seam: instantiate every declared scheme from an owned rebuild, as
    /// before #350 P2c (the differential reference in
    /// `infer_readback_tests.rs`).
    #[cfg(test)]
    pub(crate) owned_schemes: bool,
    /// Test seam: build every ground sub-tree node by node, as before #350
    /// (the differential reference in `infer_readback_tests.rs`).
    #[cfg(test)]
    pub(crate) no_ground_subtrees: bool,
    /// Let-generalisation (doc 06 §"Let-generalisation"): a let binder that
    /// passes the value restriction (a function, or a syntactic value),
    /// generalised over the flex vars its type does not share with the
    /// enclosing scope. Maps the binder to its generic type var and the
    /// quantified roots; every reference instantiates a fresh copy.
    poly_locals: HashMap<LocalId, (TyVarId, Vec<TyVarId>)>,
    /// Every instantiation of a `poly_locals` binder, in order. Read by
    /// [`Infer::collapse_let_poly`] at the end of the def.
    poly_insts: Vec<(LocalId, TyVarId)>,
    /// The routed page ties of a generalised let binder's body whose page or
    /// model is one of its quantified variables (v0.30.0). They are taken
    /// out of `page_ties` at generalisation, and every instance of the binder
    /// gets a copy, so each use is checked with its own model, like a use of
    /// a top-level routing helper ([`Infer::infer_res`]).
    poly_local_ties: HashMap<LocalId, Vec<crate::obligations::PageTie>>,
    /// The value-restriction verdict of the last CAF checked (C-2): its
    /// checked type, the variables it may not generalise, and the fix text.
    /// Read by pass 6b (`World::apply_value_restriction`).
    pub last_vr: Option<(Ty, Vec<crate::variance::Violation>, crate::variance::VrInfo)>,
    /// Bound obligations the unifier deferred (a bounded variable met a
    /// custom type or a record), with the span where they arose. Decided by
    /// [`Infer::discharge_bounds`] (`crate::obligations`, v0.27.0).
    pub(crate) obligations: Vec<crate::obligations::Obligation>,
    /// Routed-page ties waiting for the model's type (v0.30.0,
    /// [`crate::obligations::PageTie`]). Decided with the obligations.
    pub(crate) page_ties: Vec<crate::obligations::PageTie>,
    /// Nominal bound checks already made in this run, keyed by the bound, the
    /// type name and its argument roots: stops a recursive type from looping.
    pub(crate) bound_seen: std::collections::HashSet<(SuperType, String, Vec<TyVarId>)>,
    /// Bounds the annotation gate INFERRED for the def's own type variables
    /// (`Encodable` only, B-1): `persist : a -> Codec a` whose body calls
    /// `Codec.auto`. Read by `World::infer_annotated_bounds`, which adds them
    /// to the scheme callers see.
    pub inferred_bounds: Vec<(Name, SuperType)>,
    /// How many unresolved references (`Res::Error`, `Expr::Error`) inference
    /// has met. The resolver reported each one (`[E1001]`, L7), so a bind line
    /// whose `e` holds one gives no `[E2015]` / `[E2016]` of its own.
    pub(crate) unresolved_seen: usize,
    /// How many references to an unannotated def whose own inference
    /// reported an error (`World::app_failed_defs`) inference has met, on
    /// the check path. A bind line whose `e` holds one and whose head stays
    /// unknown gives no `[E2015]`: the def's error is the first one.
    pub(crate) failed_def_seen: usize,
    /// How many bind lines were refused (their type does not fit the block,
    /// or they have no `andThen`), or met a clash of the rest of their block
    /// (the `in` expression of another type). A block with such an error has
    /// a free type, as the hand-written chain with that clash has, so a
    /// caller of the def reports no second clash on it.
    pub(crate) bind_lines_refused: usize,
    /// Bind lines whose `andThen` is not chosen yet (`crate::bind`).
    pub(crate) pending_binds: Vec<crate::bind::PendingBind>,
    /// The `andThen` chosen for each bind line, by its `Call` (`crate::bind`).
    pub(crate) bind_choices: Vec<(ExprId, Res)>,
    /// The type the next bind line of a block must have: the enclosing bind
    /// line's result, keyed by the inner bind line's `Call`. A block that mixes
    /// types is then refused once, at its first bind line that does not fit
    /// (`crate::bind`).
    pub(crate) bind_expects: HashMap<ExprId, TyVarId>,
    /// Each name bound by a plain `name = e` line of a `let` (no parameters),
    /// with its `e`: a clash on such a name whose type has an `andThen`
    /// names the bind line `name <- e` (`Infer::bind_result_note`).
    pub(crate) eq_bound: HashMap<LocalId, (Name, ExprId)>,
    /// While an annotated def's body is inferred: the first bind line of
    /// each block in tail position of the body (through `let`, `if` and
    /// `case`), and the annotated result. A bind line of that block passes
    /// it on to the next one. The first line unifies its result with it, so
    /// a line of another head is blamed, and the notes try their fixes
    /// against the type the block must have.
    pub(crate) root_bind_block: HashMap<ExprId, TyVarId>,
    /// The bind lines whose continuation is being inferred, innermost last:
    /// each line's lambda, the type its `andThen` gives that lambda, the
    /// lambda's parameter once it is made, and whether the line continues
    /// the block of the line below it on the stack. The last line of a
    /// block gives the earlier lines' names their types before it checks
    /// the `in` body (`crate::bind::BindFrame`).
    pub(crate) bind_stack: Vec<crate::bind::BindFrame>,
    /// This run re-checks a def with a note's fix applied
    /// (`Infer::fixed_def_checks`): its own notes try no fix of their own,
    /// so a re-check never starts another.
    pub(crate) fix_trial: bool,
    /// Per-def entries that take the place of the world's own in its two
    /// lowering-only record channels (see [`RecordOverlay`]).
    overlay: Option<&'a RecordOverlay>,
    /// The world's record channels read once per run: a scheme is rebuilt
    /// from the world's store (#350, cause 3), and a body with N record
    /// updates of one base must not rebuild that record N times. Keyed by
    /// def (record-result scheme) and by (def, param index) (declared
    /// param record).
    record_result_memo: HashMap<DefId, Option<std::sync::Arc<Scheme>>>,
    param_record_memo: HashMap<(DefId, usize), Option<std::sync::Arc<Ty>>>,
    /// Test seam: run every record access / update through the general
    /// unify, so a test can compare the fast form against it.
    #[cfg(test)]
    pub(crate) no_fast_paths: bool,
    /// D2 / #166 closes skipped as no-ops (tests only).
    #[cfg(test)]
    pub(crate) ground_close_skips: usize,
}

#[cfg(test)]
thread_local! {
    /// Test seam: every `Infer` created on this thread starts with the record
    /// fast paths off, so a test can build a whole `World` both ways.
    pub(crate) static FORCE_GENERAL_PATHS: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    /// Test seam: every `Infer` created on this thread builds ground
    /// sub-trees node by node (`Infer::no_ground_subtrees`).
    pub(crate) static FORCE_NO_GROUND_SUBTREES: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    /// Test seam: every `Infer` created on this thread instantiates declared
    /// schemes from an owned rebuild (`Infer::owned_schemes`).
    pub(crate) static FORCE_OWNED_SCHEMES: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    /// Test seam: every `Infer` on this thread runs with no step budget
    /// (`Infer::over_budget`), for a unit test that drives one run through
    /// far more read-back than a definition's check does.
    pub(crate) static NO_STEP_BUDGET: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// An instance of a `let` define's annotation ([`Infer::let_anno_inst`]): the
/// annotated type, its instance in the union-find, and each named variable's
/// node, read back by the generality check.
struct LetAnnoInst {
    ty: Ty,
    var: TyVarId,
    sub: HashMap<String, TyVarId>,
    vars: Vec<Name>,
}

/// Entries for a world's `record_result_sigs` and `callsite_param_records`
/// that one inference run reads IN PLACE OF the world's own entry for the same
/// def — what inserting them into a clone of the world would give, without the
/// clone. The salsa `infer_query` demands these per def; cloning the whole
/// world for each def that needed one cost O(defs × world size).
#[derive(Default)]
pub struct RecordOverlay {
    pub record_result_sigs: HashMap<DefId, Scheme>,
    pub callsite_param_records: HashMap<DefId, Vec<Option<Ty>>>,
}

/// The default checker step budget (`[E2017]`): ten times the largest step
/// count of one checker run measured, rounded up (`infer_peak_steps` under
/// `SKY_TIMINGS=1`, see [`crate::counters::INFER_PEAK_STEPS`]).
///
/// Measured 2026-12-03 with `sky check` over every `examples/*` project (FFI
/// ones after `sky install`), `apps/*`, `sky-bundled/*`, `tests/leak/*` and
/// the `sky init` templates: the largest is `examples/13-skyshop` at 24 178
/// steps, a typical project 2 600 to 10 300. Two production Sky.Spa apps
/// measured 2 866 and 8 288. A chain of definitions whose type doubles at
/// each step passes the budget at its fifth step (`p4`).
pub const DEFAULT_STEP_BUDGET: u64 = 250_000;

/// The budget each inferred source expression adds to its run
/// ([`Infer::run_budget`]). A large but plain definition costs a fixed number
/// of steps per expression: a record codec measured about 14 steps per
/// expression (85 per field) at 1,000, 4,000 and 12,000 fields, so 64 leaves
/// more than four times that. A chain whose type doubles at each step has a
/// body of three or four expressions per definition, so its budget stays
/// within 256 steps of the base and it still passes it at the fifth step.
pub const STEPS_PER_EXPR: u64 = 64;

static STEP_BUDGET: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(DEFAULT_STEP_BUDGET);

/// Set the checker step budget for this process (`sky check --check-budget
/// <steps>`). `0` restores the default.
pub fn set_step_budget(steps: u64) {
    let v = if steps == 0 {
        DEFAULT_STEP_BUDGET
    } else {
        steps
    };
    STEP_BUDGET.store(v, std::sync::atomic::Ordering::Relaxed);
}

/// The checker step budget in force.
pub fn step_budget() -> u64 {
    STEP_BUDGET.load(std::sync::atomic::Ordering::Relaxed)
}

impl<'a> Infer<'a> {
    /// Count one step and say whether this run is past [`step_budget`]. The
    /// first time it is, record the `[E2017]` "too complex" error naming the
    /// binding. A run past the budget cuts every later read-back, unify and
    /// instantiation short (to the error type), so a program whose types grow
    /// exponentially (`p1 x = p0 (p0 x)`, `p2 x = p1 (p1 x)`, ...) is a
    /// diagnostic in bounded time and memory, never a hang.
    #[inline]
    fn over_budget(&mut self) -> bool {
        if self.budget_hit {
            return true;
        }
        // The differential test references (record fast paths off, ground
        // sub-trees node by node, owned schemes) do more work by design and
        // must produce the tables the default paths produce: no budget.
        #[cfg(test)]
        if self.no_fast_paths
            || self.no_ground_subtrees
            || self.owned_schemes
            || NO_STEP_BUDGET.with(|f| f.get())
        {
            return false;
        }
        self.steps += 1;
        let total = self.steps + self.uf.slot_count() as u64;
        if total > self.steps_noted {
            crate::counters::INFER_PEAK_STEPS.note(total);
            self.steps_noted = total + (total >> 4);
        }
        if total <= self.run_budget() {
            return false;
        }
        self.budget_hit = true;
        let name = self
            .self_def
            .and_then(|d| self.db.def_loc(d))
            .map(|l| format!("`{}`", l.name.as_str()))
            .unwrap_or_else(|| "This definition".to_string());
        self.errors.push(TypeError {
            message: format!(
                "{name} is too complex to type-check: checking it took more than {} \
                 steps ({} and {} for each expression of the definition). A chain of definitions in which each one uses the one before \
                 it more than once (`p1 x = p0 (p0 x)`) doubles the size of its type \
                 at each step. Give the definition a type annotation with a smaller \
                 type, or make a step a custom type (`type Pair a = Pair a a`). If the \
                 program is correct and only large, raise the limit with \
                 `sky check --check-budget <steps>`. See \
                 docs/errors/E2017-type-too-complex.md",
                self.run_budget(),
                step_budget(),
                STEPS_PER_EXPR
            ),
            span: self.cur_span,
            code: "E2017",
        });
        true
    }

    /// This run's budget: [`step_budget`] plus [`STEPS_PER_EXPR`] for each
    /// source expression of the bodies it has inferred. The step count of an ordinary
    /// definition grows with its text; the budget grows with it, so the limit
    /// bounds the work per expression, not the size of the program.
    #[inline]
    fn run_budget(&self) -> u64 {
        step_budget().saturating_add(self.exprs_seen.saturating_mul(STEPS_PER_EXPR))
    }

    pub fn new(world: &'a World, db: &'a dyn SkyDb) -> Self {
        Infer {
            numeric: None,
            recursive_type: None,
            provisional_defs: Default::default(),
            world,
            db,
            uf: UnionFind::new(),
            locals: HashMap::new(),
            errors: Vec::new(),
            record_exprs: false,
            expr_vars: Vec::new(),
            local_vars: Vec::new(),
            self_def: None,
            steps: 0,
            exprs_seen: 0,
            bodies_seen: Vec::new(),
            steps_noted: 0,
            budget_hit: false,
            use_inferred: false,
            expected: None,
            pin_number: false,
            cur_span: None,
            ffi_schemes: HashMap::new(),
            ground_constructors: HashMap::new(),
            #[cfg(test)]
            no_ground_constructor: false,
            shapes: crate::unify::current_shape_cache(),
            ground_sig_subtrees: HashMap::new(),
            #[cfg(test)]
            owned_schemes: FORCE_OWNED_SCHEMES.with(|f| f.get()),
            #[cfg(test)]
            no_ground_subtrees: FORCE_NO_GROUND_SUBTREES.with(|f| f.get()),
            poly_locals: HashMap::new(),
            poly_insts: Vec::new(),
            poly_local_ties: HashMap::new(),
            last_vr: None,
            obligations: Vec::new(),
            page_ties: Vec::new(),
            bound_seen: std::collections::HashSet::new(),
            inferred_bounds: Vec::new(),
            unresolved_seen: 0,
            failed_def_seen: 0,
            bind_lines_refused: 0,
            pending_binds: Vec::new(),
            bind_choices: Vec::new(),
            bind_expects: HashMap::new(),
            eq_bound: HashMap::new(),
            root_bind_block: HashMap::new(),
            bind_stack: Vec::new(),
            fix_trial: false,
            overlay: None,
            record_result_memo: HashMap::new(),
            param_record_memo: HashMap::new(),
            #[cfg(test)]
            no_fast_paths: FORCE_GENERAL_PATHS.with(|f| f.get()),
            #[cfg(test)]
            ground_close_skips: 0,
        }
    }

    /// Read `overlay`'s record entries in place of the world's own (see
    /// [`RecordOverlay`]).
    pub fn with_overlay(mut self, overlay: Option<&'a RecordOverlay>) -> Self {
        self.overlay = overlay;
        self
    }

    /// Provide the def's declared scheme so `infer_def_typed` seeds param types
    /// from the annotation (tooling/hover path — see [`Infer::expected`]).
    /// The declared scheme is read from the world's store, not rebuilt (#350
    /// C5).
    pub fn with_expected_sig(mut self, scheme: Option<SchemeView<'a>>) -> Self {
        self.expected = scheme.map(Expected::Sig);
        self
    }

    /// Lowering only: infer against the `expected` annotation with its
    /// `number` variables kept generic (`SuperType::NumVar`).
    pub(crate) fn with_pinned_number_vars(mut self, scheme: SchemeView<'a>) -> Self {
        self.expected = Some(Expected::Sig(scheme));
        self.pin_number = true;
        self
    }

    /// Mark the def being inferred so its own body treats a recursive
    /// self-reference monomorphically (see [`Infer::self_def`]).
    pub fn with_self_def(mut self, def: Option<DefId>) -> Self {
        self.self_def = def;
        self
    }

    /// Is this the lowering path (`use_inferred`)? Bounds are check-only.
    pub(crate) fn use_inferred_path(&self) -> bool {
        self.use_inferred
    }

    /// Consult pass-3 inferred schemes at call sites (lowerer only — see
    /// [`Infer::use_inferred`]).
    pub fn with_inferred(mut self, on: bool) -> Self {
        self.use_inferred = on;
        self
    }

    /// Record the per-expression type-var table WITHOUT otherwise changing
    /// inference — what the `[E2008]` unsupported-`Dict`-key scan needs from the
    /// accept-parity path (`check.rs`).
    ///
    /// **This flag is inference-neutral by construction.** Every one of its read
    /// sites (`infer_expr`, and the three local-binder sites) does nothing but
    /// `push` onto `expr_vars` / `local_vars`; none of them unifies, mints a
    /// var, or branches the algorithm. So switching it on for the checker cannot
    /// change which programs are accepted — it only makes the types the checker
    /// already computed READABLE afterwards, via [`Infer::recorded_expr_types`].
    pub fn with_record_exprs(mut self, on: bool) -> Self {
        self.record_exprs = on;
        self
    }

    /// Drain the recorded per-expression table into one hash-consed table: the
    /// checker's view of the solved types. One entry per recording, in PUSH
    /// order (post-order inference, `infer_expr`), an expression recorded
    /// twice appearing twice — the order and multiplicity the `[E2008]` scan's
    /// first-seen dedup and the scans' last-wins lookup depend on. Every value
    /// equals the owned read-back (`recorded_expr_types`, kept as the oracle).
    /// Empty unless [`Infer::with_record_exprs`] was set.
    #[cfg(test)]
    pub fn recorded_expr_table(&mut self) -> (Vec<(ExprId, TyRef)>, TyTable) {
        let mut target = ReadBackTarget::new();
        let out = self.recorded_expr_table_into(&mut target);
        (out, target.finish())
    }

    /// [`Infer::recorded_expr_table`] written into `target`, which may hold
    /// the types of other defs already (a check's one table, #350 C3).
    pub(crate) fn recorded_expr_table_into(
        &mut self,
        target: &mut ReadBackTarget,
    ) -> Vec<(ExprId, TyRef)> {
        let recorded: Vec<(ExprId, TyVarId)> = std::mem::take(&mut self.expr_vars);
        let mut sink = ReadBackSink::into_target(target);
        recorded
            .into_iter()
            .map(|(e, tv)| (e, self.read_back_ref(tv, &mut sink)))
            .collect()
    }

    /// [`Infer::recorded_local_types`] read into `target` by reference
    /// (last write wins).
    pub(crate) fn recorded_locals_into(
        &mut self,
        target: &mut ReadBackTarget,
    ) -> HashMap<LocalId, TyRef> {
        let recorded: Vec<(LocalId, TyVarId)> = std::mem::take(&mut self.local_vars);
        let mut sink = ReadBackSink::into_target(target);
        let mut out = HashMap::with_capacity(recorded.len());
        for (l, tv) in recorded {
            let r = self.read_back_ref(tv, &mut sink);
            out.insert(l, r);
        }
        out
    }

    /// Drain the recorded per-expression table, reading each type back.
    ///
    /// Read-back is memoised per union-find ROOT: a def's expressions share very
    /// few distinct solved types (every reference to one param resolves to the
    /// same root), so this costs strictly less than `infer_def_typed`'s
    /// unconditional per-expression `read_back` — which the build path already
    /// pays for every def. Empty unless [`Infer::with_record_exprs`] was set.
    #[cfg(test)]
    pub fn recorded_expr_types(&mut self) -> Vec<(ExprId, Ty)> {
        let recorded: Vec<(ExprId, TyVarId)> = std::mem::take(&mut self.expr_vars);
        let mut memo: HashMap<TyVarId, Ty> = HashMap::new();
        let mut out = Vec::with_capacity(recorded.len());
        for (e, tv) in recorded {
            let root = self.uf.find(tv);
            let t = match memo.get(&root) {
                Some(t) => t.clone(),
                None => {
                    let t = self.read_back(tv);
                    memo.insert(root, t.clone());
                    t
                }
            };
            out.push((e, t));
        }
        out
    }

    // An unannotated self-call shares the definition's current parameter and
    // result variables. Fresh variables per reference lose those constraints,
    // accepting e.g. a Float recursive argument for an Int parameter.
    fn needs_shared_recursion(&self, body: &Body) -> bool {
        !self.use_inferred
            && self.self_def.is_some_and(|def| {
                !self.world.value_sigs().contains_key(&def)
                    && body
                        .exprs
                        .iter()
                        .any(|(_, e)| matches!(e,Expr::Var(Res::Def(d)) if *d==def))
            })
    }

    fn seed_shared_recursion(&mut self, body: &Body, params: &[TyVarId]) -> Option<TyVarId> {
        if let Some(group_type) = self
            .self_def
            .and_then(|d| self.provisional_defs.get(&d).copied())
        {
            let result = self.uf.fresh_flex();
            let full = params
                .iter()
                .rev()
                .fold(result, |rest, p| self.fun(*p, rest));
            self.unify(group_type, full);
            return Some(result);
        }
        if !self.needs_shared_recursion(body) {
            return None;
        }
        let result = self.uf.fresh_flex();
        self.recursive_type = Some(
            params
                .iter()
                .rev()
                .fold(result, |rest, p| self.fun(*p, rest)),
        );
        Some(result)
    }

    /// Infer a top-level def body, returning its read-back type (the result
    /// type — params are stripped in the resolved HIR). `None` for bodyless
    /// defs (annotation-only / type decls).
    pub fn infer_def(&mut self, body: &Body) -> Option<Ty> {
        let root = body.root?;
        let params = if self.needs_shared_recursion(body) {
            body.params
                .iter()
                .map(|p| self.infer_pat_fresh(body, *p))
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let recursive_result = self.seed_shared_recursion(body, &params);
        let v = self.infer_expr(body, root);
        if let Some(result) = recursive_result {
            self.unify(v, result);
        }
        self.discharge_bounds(true);
        self.collapse_let_poly();
        // C-2: the relaxed value restriction for an UNANNOTATED top-level CAF.
        // The type is read back from this run, so its variable names match the
        // sub-expression types the restriction inspects. Pass 5 re-infers such
        // CAFs until stable, so the scheme callers see has the same shape.
        if self.errors.is_empty() && body.params.is_empty() && self.self_def.is_some() {
            let exported = self.read_back_scheme(v, true);
            self.check_value_restriction(body, &exported, false);
        }
        Some(self.read_back(v))
    }

    /// The `andThen` chosen for each bind line of this run (`crate::bind`).
    pub(crate) fn take_bind_choices(&mut self) -> Vec<(ExprId, Res)> {
        std::mem::take(&mut self.bind_choices)
    }

    /// Infer a body while recording a per-expression + per-local type table —
    /// the input type-directed lowering (doc 07 §2) consumes. Keyed by `ExprId`
    /// (the arena index): the stable per-expression identity in this HIR, a
    /// cleaner key than a source span for an arena-based IR (see report).
    ///
    /// Every recorded type is read straight into one hash-consed [`TyTable`]
    /// ([`Infer::read_back_ref`]): no owned `Ty` is built per expression. The
    /// stored values are exactly the owned read-backs the previous form of this
    /// function returned (`infer_def_typed`, kept as the test oracle); the
    /// differential test `table_readback_matches_owned_readback` holds them equal.
    pub(crate) fn infer_def_tables(&mut self, body: &Body) -> TypedTables {
        let mut target = ReadBackTarget::new();
        let staged = self.infer_def_into(body, &mut target);
        TypedTables {
            result: staged.result,
            signature: staged.signature,
            exprs: staged.exprs,
            locals: staged.locals,
            table: target.finish(),
        }
    }

    /// [`Infer::infer_def_tables`] written into `target`, which may hold the
    /// tables of other defs already (a one-shot lowering's one table, #350
    /// C3): the references returned point into it. The values are the ones
    /// a target of the def's own holds.
    pub(crate) fn infer_def_into(
        &mut self,
        body: &Body,
        target: &mut ReadBackTarget,
    ) -> StagedTables {
        let Some((v, param_vars)) = self.infer_def_vars(body) else {
            return StagedTables::default();
        };
        // One drain: one root memo, dropped when it ends (B3).
        let mut sink = ReadBackSink::into_target(target);
        // The result and the full inferred signature (tooling-only, see
        // `infer_def_typed`) live in the same table (#350 cause 5a), read
        // straight into it: `read_back_ref` stores exactly what `read_back`
        // gives, without building an owned tree.
        let result = self.read_back_ref(v, &mut sink);
        let mut signature = result;
        for &pv in param_vars.iter().rev() {
            let pt = self.read_back_ref(pv, &mut sink);
            signature = sink.target().intern_node(TyNode::Fun(pt, signature));
        }
        let recorded: Vec<(ExprId, TyVarId)> = std::mem::take(&mut self.expr_vars);
        let mut exprs = HashMap::with_capacity(recorded.len());
        // Push order, last write wins for a repeated `ExprId` — as the owned
        // `HashMap::insert` loop did.
        for (e, tv) in recorded {
            let r = self.read_back_ref(tv, &mut sink);
            exprs.insert(e, r);
        }
        let recorded_locals: Vec<(LocalId, TyVarId)> = std::mem::take(&mut self.local_vars);
        let mut locals = HashMap::with_capacity(recorded_locals.len());
        for (lid, tv) in recorded_locals {
            let r = self.read_back_ref(tv, &mut sink);
            locals.insert(lid, r);
        }
        StagedTables {
            result: Some(result),
            signature: Some(signature),
            exprs,
            locals,
        }
    }

    /// The owned-tree form of [`Infer::infer_def_tables`]: every recorded type
    /// read back as its own `Ty`. Kept only as the oracle the table form is
    /// tested against.
    #[cfg(test)]
    pub(crate) fn infer_def_typed(
        &mut self,
        body: &Body,
    ) -> (
        Option<Ty>,
        Option<Ty>,
        std::collections::HashMap<ExprId, Ty>,
        std::collections::HashMap<LocalId, Ty>,
    ) {
        let Some((v, param_vars)) = self.infer_def_vars(body) else {
            return (None, None, Default::default(), Default::default());
        };
        let result = self.read_back(v);
        // Full inferred signature: fold the (read-back) top-level param types over
        // the result to recover the arrow spine `p0 -> … -> result`. `read_back`
        // only path-compresses the union-find + walks a local `seen` set — it does
        // NOT touch `expr_vars`/`local_vars`, so the per-expr/per-local tables
        // recorded below are byte-identical whether or not this runs. Tooling-only.
        let signature = {
            let mut sig = result.clone();
            for &pv in param_vars.iter().rev() {
                let pt = self.read_back(pv);
                sig = Ty::Fun(Box::new(pt), Box::new(sig));
            }
            sig
        };
        let mut exprs = std::collections::HashMap::new();
        let recorded: Vec<(ExprId, TyVarId)> = std::mem::take(&mut self.expr_vars);
        for (e, tv) in recorded {
            let t = self.read_back(tv);
            exprs.insert(e, t);
        }
        let mut locals = std::collections::HashMap::new();
        let recorded_locals: Vec<(LocalId, TyVarId)> = std::mem::take(&mut self.local_vars);
        for (lid, tv) in recorded_locals {
            let t = self.read_back(tv);
            locals.insert(lid, t);
        }
        (Some(result), Some(signature), exprs, locals)
    }

    /// Infer a body exactly as [`Infer::infer_def_typed`] does, but read back
    /// ONLY the recorded types of the expressions in `exprs` and the locals in
    /// `locals`. Read-back is pure over the solved union-find (it only
    /// path-compresses), so each returned entry is identical to the one
    /// `infer_def_typed` records; the other entries are never built.
    ///
    /// For the call-site harvests, which infer a caller only to read the types
    /// of a few call arguments. Reading back every expression there cost
    /// O(sum of expression type sizes) per caller, which a large generated
    /// module makes quadratic (a `Codec.object` pipeline's step types each
    /// carry the whole N-field constructor).
    pub fn infer_def_selected(
        &mut self,
        body: &Body,
        exprs: &std::collections::HashSet<ExprId>,
        locals: &std::collections::HashSet<LocalId>,
    ) -> (
        std::collections::HashMap<ExprId, Ty>,
        std::collections::HashMap<LocalId, Ty>,
    ) {
        let mut out_e = std::collections::HashMap::new();
        let mut out_l = std::collections::HashMap::new();
        if self.infer_def_vars(body).is_none() {
            return (out_e, out_l);
        }
        let recorded: Vec<(ExprId, TyVarId)> = std::mem::take(&mut self.expr_vars);
        for (e, tv) in recorded {
            if exprs.contains(&e) {
                let t = self.read_back(tv);
                out_e.insert(e, t);
            }
        }
        let recorded_locals: Vec<(LocalId, TyVarId)> = std::mem::take(&mut self.local_vars);
        for (lid, tv) in recorded_locals {
            if locals.contains(&lid) {
                let t = self.read_back(tv);
                out_l.insert(lid, t);
            }
        }
        (out_e, out_l)
    }

    /// Same solved inference as annotated tables, but only Task head booleans
    /// for selected expressions. No type readback or table drain is needed.
    pub(crate) fn infer_def_task_heads(
        &mut self,
        body: &Body,
        selected: &std::collections::BTreeSet<ExprId>,
    ) -> std::collections::BTreeSet<ExprId> {
        if selected.is_empty() || self.infer_def_vars(body).is_none() {
            return Default::default();
        }
        self.selected_task_heads(selected)
    }

    fn selected_task_heads(
        &mut self,
        selected: &std::collections::BTreeSet<ExprId>,
    ) -> std::collections::BTreeSet<ExprId> {
        let mut tasks = std::collections::BTreeSet::new();
        for (expr, var) in std::mem::take(&mut self.expr_vars) {
            if !selected.contains(&expr) {
                continue;
            }
            if self
                .uf
                .app_name(var)
                .is_some_and(|name| crate::nominal::base(name.as_str()) == "Task")
            {
                tasks.insert(expr);
            } else {
                // Match infer_def_tables' last-write-wins ExprId map, even
                // when a later record replaces an earlier Task classification.
                tasks.remove(&expr);
            }
        }
        tasks
    }

    /// The inference half of [`Infer::infer_def_typed`]: type the params, seed
    /// them from the expected scheme (tooling path), infer the body, and unify
    /// the expected result. Returns the body's result var and the param vars;
    /// every expression / local var is recorded for read-back. `None` for a
    /// bodyless def.
    fn infer_def_vars(&mut self, body: &Body) -> Option<(TyVarId, Vec<TyVarId>)> {
        self.record_exprs = true;
        let root = body.root?;
        // Type + bind the top-level params first, so references in the body pick
        // up the same type-var and the locals table carries their inferred type.
        let param_pats: Vec<PatId> = body.params.clone();
        let param_vars: Vec<TyVarId> = param_pats
            .iter()
            .map(|&p| self.infer_pat_fresh(body, p))
            .collect();
        // Seed param types from the declared signature BEFORE inferring the body
        // (tooling path). The annotation is the source of truth for a param's
        // type, so it must win over a loose body-inferred one — e.g. `m : Model`
        // used as `String.fromInt m` (an incomplete edit) must still hover/field
        // -complete as `Model`, not the `Int` the misuse would infer. Peel one
        // arg per top-level param; the tail is the expected result, unified with
        // the body's type afterwards. Clashes are non-fatal (tooling only).
        let mut expected_result: Option<TyVarId> = None;
        if let Some(exp) = self.expected.take() {
            // The test reference reads a stored scheme as its owned rebuild.
            #[cfg(test)]
            let exp = match exp {
                Expected::Sig(s) if self.owned_schemes => Expected::Owned(s.to_scheme()),
                e => e,
            };
            let (vars, ty) = exp.parts();
            let mut sub: HashMap<String, TyVarId> = HashMap::new();
            for name in vars {
                if name.as_str() != "any" {
                    let number = SuperType::from_var_name(name.as_str())
                        .is_some_and(|b| b.has(SuperType::Number));
                    let fresh = if self.use_inferred && self.pin_number && number {
                        self.uf.fresh(Content::FlexSuper(SuperType::NumVar))
                    } else {
                        self.fresh_for_name(name.as_str())
                    };
                    sub.insert(name.as_str().to_string(), fresh);
                }
            }
            let mut cur = ty;
            for &pv in &param_vars {
                match cur.split_fun() {
                    Some((a, b)) => {
                        let av = self.anno_to_var(a, &mut sub);
                        self.unify(pv, av);
                        cur = b;
                    }
                    None => break,
                }
            }
            expected_result = Some(self.anno_to_var(cur, &mut sub));
        }
        let recursive_result = self.seed_shared_recursion(body, &param_vars);
        let v = self.infer_expr(body, root);
        if let Some(result) = recursive_result {
            self.unify(v, result);
        }
        if let Some(ev) = expected_result {
            self.unify(v, ev);
        }
        self.discharge_bounds(self.provisional_defs.is_empty());
        self.collapse_let_poly();
        Some((v, param_vars))
    }

    /// Enforce a top-level def's body against its DECLARED annotation (the
    /// accept/reject checker's annotation gate — the M3 residual). Seeds each
    /// param var from the annotation's arrow spine, infers the body, and unifies
    /// the body's result type against the annotation's result. A def whose body
    /// contradicts its own signature (`count : Int` / `count = "x"`, or
    /// `grab : Int -> String` / `grab n = n.name`) is a genuine type error the
    /// Haskell oracle rejects; the clash lands in `self.errors` (L7).
    ///
    /// Scoped by the CALLER to the modules under check (never the trusted
    /// stdlib), so this only tightens app-code annotations. It never LOOSENS:
    /// wildcard `any` is instantiated fresh-per-occurrence (so a signature that
    /// widens to `any` still accepts a concrete body), and any unknown/kernel
    /// reference in the body stays a fresh flex var — the enforcement adds
    /// constraints only where both the annotation AND the body are concrete,
    /// which is exactly the "unambiguous contradiction" the corpus targets.
    ///
    /// The owned form: the test reference of [`Infer::infer_def_against_sig`],
    /// which every caller uses (#350 C5).
    #[cfg(test)]
    pub(crate) fn infer_def_against(&mut self, body: &Body, scheme: &Scheme) {
        self.infer_def_against_anno(body, &scheme.vars, AnnoTy::Owned(&scheme.ty));
    }

    /// [`Infer::infer_def_against`] of a declared scheme read from the
    /// world's store (#350 C5): the arrows are peeled in the store, each
    /// parameter and the result are instantiated from their own node (the
    /// ground sub-trees frozen as [`Infer::ty_to_var`] freezes them), and the
    /// `any` check reads the store. Only a top-level value the relaxed value
    /// restriction inspects rebuilds its type. The run is the run of the owned
    /// scheme (the `infer_readback_tests` differential).
    pub(crate) fn infer_def_against_sig(&mut self, body: &Body, scheme: SchemeView<'_>) {
        #[cfg(test)]
        if self.owned_schemes {
            let owned = scheme.to_scheme();
            return self.infer_def_against(body, &owned);
        }
        self.infer_def_against_anno(body, scheme.vars(), AnnoTy::Sig(scheme.ty()));
    }

    fn infer_def_against_anno(&mut self, body: &Body, vars: &[Name], ty: AnnoTy<'_>) {
        let Some(root) = body.root else { return };
        let param_pats: Vec<PatId> = body.params.clone();
        let param_vars: Vec<TyVarId> = param_pats
            .iter()
            .map(|&p| self.infer_pat_fresh(body, p))
            .collect();
        // SKOLEMIZE every quantifier of the scheme (except the `any` wildcard,
        // fresh per occurrence) to a RIGID var.
        //
        // A rigid var BINDS a plain flex (so the body may keep the quantifier
        // genuinely polymorphic — `identity : a -> a`) but CLASHES with a
        // concrete Structure or a different rigid (so a body that PINS the
        // quantifier to a concrete type, or makes two quantifiers one type, is
        // rejected). Against a bounded flex it is checked by the bound its name
        // spells (`comparable` against `<`); a missing `Encodable` is inferred
        // (`rigid_needs`). Together that is the check that the inferred type is
        // at least as general as the annotation.
        //
        // Before v0.29.2 a quantifier that appeared only in ARGUMENT position
        // stayed flexible ("accept-parity" with the oracle), so the body could
        // pin it or merge it, and `coerce : a -> b; coerce x = x` turned a
        // `String` into an `Int` that `n + 1` then panicked on at run time, and
        // `show : a -> String; show v = "<" ++ v` printed `<1>` for
        // `show (Just 1)`. Top-level definitions have no enclosing scope, so no
        // escape check is needed. Let annotations are checked after the group
        // is inferred (`check_let_anno_generality`), where a variable joined
        // to an enclosing annotation's variable of the same name is Elm's
        // scoped type variable, sound now that the outer one is rigid.
        // Kernel and FFI signatures have no body and are instantiated fresh at
        // each call site, so they are not affected.
        self.uf.rigid_missing.clear();
        let mut sub: HashMap<String, TyVarId> = HashMap::new();
        for name in vars {
            if name.as_str() != "any" {
                let fresh = self.uf.fresh(Content::Rigid(Name::new(name.as_str())));
                sub.insert(name.as_str().to_string(), fresh);
            }
        }
        if let Some(raw) = &mut self.numeric {
            raw.params = param_vars.clone();
            raw.top_roots = vars
                .iter()
                .filter(|n| crate::numeric::numeric_name(n.as_str()))
                .filter_map(|n| sub.get(n.as_str()).copied())
                .collect();
        }
        // Peel one arrow per top-level param, seeding EVERY param's declared type
        // (including record-typed params) CLOSED via `ty_to_var` — a param `model
        // : Model` is exactly the closed record the user wrote. Real TEA record
        // threading (updates / subset field access) still resolves: an
        // `Expr::Update` / field `Expr::Access` on a closed record introduces an
        // OPEN row-poly constraint whose extra-field row absorbs into the closed
        // record's own fields, so `{ m | count = .. }` on a closed `Model`
        // unifies without a presence clash. Seeding closed catches the genuine
        // misuses the open seed silently accepted: an update / literal of a
        // NONEXISTENT field, a record passed where a wider closed record is
        // required, and the non-record-vs-record misuse.
        let mut cur = ty;
        let mut consumed = 0usize;
        for &pv in &param_vars {
            match cur.split_fun() {
                Some((a, b)) => {
                    let av = self.anno_to_var(a, &mut sub);
                    self.unify(pv, av);
                    cur = b;
                    consumed += 1;
                }
                None => break,
            }
        }
        // Arity gate (RC1 / audit #4): the body binds MORE top-level params than
        // the declared signature has arrows, AND the declared result is a
        // concrete non-function type that cannot absorb the extra params. This
        // is a genuine signature-vs-body arity mismatch — `f : Int -> Int;
        // f x y = x + y` — which the flexible-instantiation path (arrow-peel
        // stops at `_ => break`, silently dropping leftover params) would
        // otherwise ACCEPT, build, and then panic at runtime (`rt.AsInt: got
        // func(...)`, oracle rejects at compile time). We fire only when the
        // remaining result is DEFINITELY concrete-non-function: a `Ty::Var`
        // result (polymorphic return may itself be a function), `Ty::Error`
        // (cascade suppression), and the `any` wildcard stay lenient. Aliases
        // are already unfolded in `sig` (`getUser : Handler` → `Fun`), so a
        // function-typed alias result correctly presents as `Ty::Fun` and is
        // consumed by the loop, never reaching this gate.
        let cur_is_concrete_non_fun = cur.is_concrete_non_fun();
        if consumed < param_vars.len() && cur_is_concrete_non_fun {
            self.errors.push(TypeError {
                message: format!(
                    "the body binds {} parameter(s) but the type signature declares only {}",
                    param_vars.len(),
                    consumed
                ),
                span: body.expr_span(root),
                code: "E2001",
            });
        }
        // (The bespoke record-literal-vs-closed strictness check that used to
        // sit here — RC2 / audit #1,#2 — is now redundant: with the record-param
        // and expected-result seeds both CLOSED (`ty_to_var`) and the extras
        // rules in `unify_records` unconditional, a bare record literal bound to
        // a closed annotation that omits or adds a field is rejected by the
        // general body-vs-annotation unify below — verified by the reject corpus
        // `record_literal_missing_field_direct` / `record_literal_extra_field`.)
        let expected_result = self.anno_to_var(cur, &mut sub);
        // Body inference stays STRICT (record-presence clashes inside the body —
        // e.g. a call passing a record that lacks a required field — must still
        // reject; that is exactly `record_missing_field` at its call site).
        let recursive_result = self.seed_shared_recursion(body, &param_vars);
        let errs_before = self.errors.len();
        // A block of bind lines in tail position of the body has the
        // annotated result: the block's type is the annotation's, so a line
        // of another head is the one blamed, and every note tries its fix
        // against it.
        let saved_root = std::mem::replace(
            &mut self.root_bind_block,
            crate::bind::root_bind_calls(body, root)
                .into_iter()
                .map(|c| (c, expected_result))
                .collect(),
        );
        let v = self.infer_expr(body, root);
        self.root_bind_block = saved_root;
        if let Some(result) = recursive_result {
            self.unify(v, result);
        }
        // Body-vs-annotation unification — ONLY when the body itself type-checked
        // cleanly (T2.4). A body that already clashed internally has a poisoned
        // result var; unifying it against the annotation emits a DUPLICATE error
        // that is ALSO span-less (`infer_expr` restored `cur_span` to `None` on
        // exit). The guard removes the cascade; anchoring `cur_span` at the body
        // root gives the primary annotation-mismatch its Elm-style caret + source
        // location instead of a bare header. Record-presence clashes are surfaced
        // by the (now unconditional) extras rules in `unify_records`; real TEA
        // threading still resolves because an `Expr::Update` / field `Expr::Access`
        // introduces an OPEN row-poly constraint that absorbs into the closed
        // record's own fields, while a genuine field-type clash, a
        // non-record-vs-record clash, or a closed-vs-closed field-presence
        // mismatch rejects.
        if self.errors.len() == errs_before {
            let prev = self.cur_span;
            self.cur_span = body.expr_span(root);
            let before = self.errors.len();
            self.unify(v, expected_result);
            if self.errors.len() > before {
                let note = self.any_fill_note(body, root);
                self.append_note(before, note);
            }
            self.cur_span = prev;
        }
        // v0.27.0 qualified bounds: decide the deferred obligations, then
        // check that every annotation variable the body bounded says so.
        self.discharge_bounds(true);
        // One "the annotation is too general" error per variable: a body that
        // pins `a` meets it at every later use too (`"<" ++ v ++ ">"` unifies
        // `a` with `String` twice), and the repeats say nothing new.
        let mut seen_rigid: Vec<String> = Vec::new();
        let mut i = errs_before;
        while i < self.errors.len() {
            let m = &self.errors[i].message;
            if m.starts_with("the type annotation says `") {
                if seen_rigid.contains(m) {
                    self.errors.remove(i);
                    continue;
                }
                seen_rigid.push(m.clone());
            }
            i += 1;
        }
        if self.errors.len() == errs_before {
            self.check_annotation_bounds(body, root);
        } else {
            // A clearer error came first: the deferred bound refusals of this
            // definition are dropped with it.
            self.uf.rigid_missing.clear();
        }
        // C-2: the relaxed value restriction for a top-level CAF, checked
        // against the type callers see (the annotation, its `any` holes filled
        // by pass 6).
        if self.errors.len() == errs_before {
            let annotated_any = ty.contains_any();
            // With `any` holes, read the type back from this run: the holes are
            // filled exactly as pass 6 fills them, and the names match the
            // sub-expression types the restriction inspects.
            if annotated_any {
                let exported = self.read_back_scheme(v, true);
                self.check_value_restriction(body, &exported, annotated_any);
            } else if self.value_restriction_applies(body) {
                // The annotation as written: rebuilt only for a top-level
                // value the restriction inspects (#350 C5).
                let exported = ty.to_ty();
                self.check_value_restriction(body, &exported, false);
            } else {
                // `check_value_restriction` returns at its first test here.
                self.last_vr = None;
            }
        }
    }

    /// Does [`Infer::check_value_restriction`] inspect this def (a top-level
    /// value with no parameter that is not a syntactic value)?
    fn value_restriction_applies(&self, body: &Body) -> bool {
        self.self_def.is_some()
            && body.params.is_empty()
            && body
                .root
                .is_some_and(|root| !is_syntactic_value(body, root))
    }

    /// [`Infer::ty_to_var`] of a declared type an annotation gate reads,
    /// owned or stored ([`AnnoTy`]): each part gets its own ground mask, as
    /// `ty_to_var` of the owned part did.
    fn anno_to_var(&mut self, t: AnnoTy<'_>, sub: &mut HashMap<String, TyVarId>) -> TyVarId {
        match t {
            AnnoTy::Owned(t) => self.ty_to_var(t, sub),
            AnnoTy::Sig(v) => self.sig_to_var(v, sub, 0),
        }
    }

    /// Infer the FULL scheme of a (typically unannotated) top-level def:
    /// `param0 -> … -> paramN -> result`, generalised over its residual vars.
    /// Used to give unannotated stdlib combinators (`Result.map3`, `List.foldl`,
    /// `List.map`, …) a real polymorphic signature so that applying them at a
    /// call site pins the result type from the argument types (proper HM). The
    /// scheme read-back maps every unbound flex/super var to a *distinct*
    /// quantifier so two independent vars never collapse into one.
    /// `concretize_super`: when true, an unresolved `Number` super reads back as
    /// concrete `Int` (oracle-faithful, Solve.hs:1457) so numeric helpers infer
    /// monomorphic sigs. Passed `true` on the checker's `app_check_sigs` channel
    /// and `false` on `inferred_sigs` (lowerer — must stay byte-identical).
    pub fn infer_def_scheme(&mut self, body: &Body, concretize_super: bool) -> Option<Scheme> {
        let root = body.root?;
        let param_vars: Vec<TyVarId> = body
            .params
            .iter()
            .map(|&p| self.infer_pat_fresh(body, p))
            .collect();
        if let Some(raw) = &mut self.numeric {
            raw.params = param_vars.clone();
        }
        let recursive_result = self.seed_shared_recursion(body, &param_vars);
        let rv = self.infer_expr(body, root);
        if let Some(result) = recursive_result {
            self.unify(rv, result);
        }
        self.discharge_bounds(true);
        self.collapse_let_poly();
        let full = param_vars
            .into_iter()
            .rev()
            .fold(rv, |acc, pv| self.fun(pv, acc));
        // v0.29.2: a FUNCTION keeps an unresolved `number` as a bounded
        // quantifier (`add a b = a + b` exports `number -> number -> number`,
        // so `add 1.0 2.0` checks and `add "s" "t"` is refused). Reading it
        // back as `Int` made a Float caller a false rejection once `+` carried
        // the bound. An expansive CAF still reads `Int` (the value
        // restriction keeps one type). An integer literal is an `Int` either
        // way (`SuperType::IntLit`).
        let concretize_super =
            concretize_super && body.params.is_empty() && !is_syntactic_value(body, root);
        let ty = self.read_back_scheme(full, concretize_super);
        Some(Scheme::generalize(ty))
    }

    /// Refine an already solved signature without reopening its structural
    /// constraints. Quantifiers are instantiated flexibly once across the
    /// parameters and result, so bounds may grow but sharing cannot loosen.
    pub(crate) fn refine_def_scheme(&mut self, body: &Body, previous: &Scheme) -> Option<Scheme> {
        self.expected = Some(Expected::Owned(previous.clone()));
        self.cur_span = body.root.and_then(|r| body.expr_span(r));
        let (result, params) = self.infer_def_vars(body)?;
        let full = params
            .into_iter()
            .rev()
            .fold(result, |rest, p| self.fun(p, rest));
        let expansive =
            body.params.is_empty() && body.root.is_some_and(|r| !is_syntactic_value(body, r));
        Some(Scheme::generalize(self.read_back_scheme(full, expansive)))
    }

    /// Infer a recursive component monomorphically before publishing any
    /// member's scheme. Local IDs and expression IDs belong to each body;
    /// only the solver, provisional types and pending obligations are shared.
    pub(crate) fn infer_definition_group(
        world: &'a World,
        db: &'a dyn SkyDb,
        members: &[(DefId, &Body)],
    ) -> Vec<(DefId, Scheme, Vec<TypeError>)> {
        let mut solver = UnionFind::new();
        let provisional: std::rc::Rc<HashMap<_, _>> = std::rc::Rc::new(
            members
                .iter()
                .map(|(d, _)| (*d, solver.fresh_flex()))
                .collect(),
        );
        let mut pending = Vec::new();
        let mut page_ties = Vec::new();
        let mut pending_binds = Vec::new();
        let mut errors = HashMap::new();
        for &(def, body) in members {
            let mut infer = Infer::new(world, db).with_self_def(Some(def));
            std::mem::swap(&mut infer.uf, &mut solver);
            infer.provisional_defs = provisional.clone();
            infer.obligations = std::mem::take(&mut pending);
            infer.pending_binds = std::mem::take(&mut pending_binds);
            infer.page_ties = std::mem::take(&mut page_ties);
            infer.cur_span = body.root.and_then(|r| body.expr_span(r));
            infer.infer_def_vars(body);
            pending = std::mem::take(&mut infer.obligations);
            pending_binds = std::mem::take(&mut infer.pending_binds);
            page_ties = std::mem::take(&mut infer.page_ties);
            errors.insert(def, std::mem::take(&mut infer.errors));
            std::mem::swap(&mut infer.uf, &mut solver);
        }
        let mut finish = Infer::new(world, db);
        std::mem::swap(&mut finish.uf, &mut solver);
        finish.obligations = pending;
        finish.pending_binds = pending_binds;
        finish.provisional_defs = provisional.clone();
        finish.page_ties = page_ties;
        finish.discharge_bounds(true);
        for error in finish.errors.drain(..) {
            let owner = error
                .span
                .and_then(|span| {
                    members.iter().find_map(|(def, body)| {
                        let root = body.root.and_then(|r| body.expr_span(r))?;
                        (root.file == span.file
                            && root.range.0 <= span.range.0
                            && root.range.1 >= span.range.1)
                            .then_some(*def)
                    })
                })
                .or_else(|| members.last().map(|(d, _)| *d));
            if let Some(def) = owner {
                errors.entry(def).or_default().push(error);
            }
        }
        members
            .iter()
            .map(|&(def, body)| {
                let expansive = body.params.is_empty()
                    && body.root.is_some_and(|r| !is_syntactic_value(body, r));
                let ty = finish.read_back_scheme(provisional[&def], expansive);
                (
                    def,
                    Scheme::generalize(ty),
                    errors.remove(&def).unwrap_or_default(),
                )
            })
            .collect()
    }

    /// D-ANY (v0.27.0): `any` in a USER annotation is a partial-signature hole.
    ///
    /// Before v0.27.0 every `any` in a signature was a fresh variable at every
    /// use, so `coerce : a -> any; coerce x = x` was an unchecked cast (a caller
    /// could read the result at any type), and `List any` at a CAF escaped the
    /// value restriction. Now each `any` occurrence is filled by inference from
    /// the body, and the def's exported (check-only) scheme carries the filled
    /// type: `coerce` exports `a -> a`, `routes : List any` exports
    /// `List (Route Page)`. A hole the body leaves open stays a quantified
    /// variable, subject to the value restriction (C-2) at a CAF.
    ///
    /// How: the annotation is instantiated with every named variable FLEXIBLE
    /// and every `any` occurrence (and every record whose row is `any`) recorded
    /// as a hole, the body is inferred against it, and each hole is read back.
    /// A named variable the body left unbound reads back under its own name, so
    /// `a -> any` with `x = x` fills to `a -> a`, not `a -> t17`. Everything
    /// outside the holes is the annotation, byte for byte.
    ///
    /// Returns `None` when the body does not check against the annotation (the
    /// annotation gate then reports the error). Check-only: the result goes to
    /// `World::any_result_check_sigs`, which the lowerer never reads, so Go
    /// emission is unchanged. Stdlib and kernel signatures keep per-occurrence
    /// `any` (the caller skips them; the CAST gate audits them).
    pub fn infer_any_fill(&mut self, body: &Body, anno: &Scheme) -> Option<Scheme> {
        let root = body.root?;
        let param_vars: Vec<TyVarId> = body
            .params
            .iter()
            .map(|&p| self.infer_pat_fresh(body, p))
            .collect();
        let mut named: Vec<(String, TyVarId)> = Vec::new();
        let mut sub: HashMap<String, TyVarId> = HashMap::new();
        for name in &anno.vars {
            if name.as_str() != "any" {
                let v = self.fresh_for_name(name.as_str());
                sub.insert(name.as_str().to_string(), v);
                named.push((name.as_str().to_string(), v));
            }
        }
        let mut holes: Vec<TyVarId> = Vec::new();
        let full = self.ty_to_var_holes(&anno.ty, &mut sub, &mut holes);
        let mut cur = full;
        for &pv in &param_vars {
            let r = self.uf.find(cur);
            match self.uf.content(r) {
                Content::Structure(FlatTy::Fun(a, b)) => {
                    self.unify(pv, a);
                    cur = b;
                }
                _ => break,
            }
        }
        let errs_before = self.errors.len();
        let rv = self.infer_expr(body, root);
        self.collapse_let_poly();
        if self.errors.len() != errs_before {
            return None;
        }
        self.unify(rv, cur);
        self.discharge_bounds(true);
        if self.errors.len() != errs_before {
            return None;
        }
        // A named variable still unbound reads back as `t<root>` / `r<root>`;
        // map it to the name the user wrote (first name, alphabetically, when
        // the body unified two named variables).
        named.sort();
        let mut names: HashMap<Name, Name> = HashMap::new();
        for (n, v) in &named {
            let r = self.uf.find(*v);
            let c = self.uf.content(r);
            if matches!(c, Content::Flex | Content::FlexSuper(_)) {
                names
                    .entry(Name::new(&format!("t{}", r.0)))
                    .or_insert_with(|| Name::new(n));
                names
                    .entry(Name::new(&format!("r{}", r.0)))
                    .or_insert_with(|| Name::new(n));
                if let Content::FlexSuper(b) = c {
                    // A bounded root reads back as `<label><id>`; the user's
                    // name keeps the bound only when it spells it, which the
                    // annotation gate enforces (or, for `Encodable`, pass 6c
                    // adds).
                    names
                        .entry(Name::new(&format!("{}{}", b.label(), r.0)))
                        .or_insert_with(|| Name::new(n));
                }
            }
        }
        let mut it = holes.into_iter();
        let filled = self.fill_holes(&anno.ty, &mut it, &names);
        Some(Scheme::generalize(filled))
    }

    /// [`Infer::ty_to_var`] that also records, in pre-order, the variable made
    /// for every `any` occurrence and for every record whose row is `any`.
    /// [`Infer::fill_holes`] walks the same order.
    fn ty_to_var_holes(
        &mut self,
        ty: &Ty,
        sub: &mut HashMap<String, TyVarId>,
        holes: &mut Vec<TyVarId>,
    ) -> TyVarId {
        let mask = ground_mask(ty);
        let mut at = 0;
        let v = self.ty_to_var_holes_at(ty, sub, holes, &mask, &mut at);
        debug_assert_eq!(at, mask.len());
        v
    }

    /// [`Infer::ty_to_var_holes`] at the pre-order position `at` of `mask`.
    /// A ground sub-tree holds no `any`, so it has no hole.
    fn ty_to_var_holes_at(
        &mut self,
        ty: &Ty,
        sub: &mut HashMap<String, TyVarId>,
        holes: &mut Vec<TyVarId>,
        mask: &[u32],
        at: &mut usize,
    ) -> TyVarId {
        // One level per level of the tree it walks: grow the stack on demand.
        base::ensure_stack(|| {
            let ground = mask[*at] as usize;
            if ground >= 2 && self.freezes_ground_subtrees() {
                *at += ground;
                return self.fresh_ground_subtree(ty);
            }
            match ty {
                Ty::Var(n) if n.as_str() == "any" => {
                    *at += 1;
                    let v = self.uf.fresh_flex();
                    holes.push(v);
                    v
                }
                Ty::Fun(a, b) => {
                    *at += 1;
                    let va = self.ty_to_var_holes_at(a, sub, holes, mask, at);
                    let vb = self.ty_to_var_holes_at(b, sub, holes, mask, at);
                    self.fun(va, vb)
                }
                Ty::App(name, args) => {
                    *at += 1;
                    let vs: Vec<TyVarId> = args
                        .iter()
                        .map(|a| self.ty_to_var_holes_at(a, sub, holes, mask, at))
                        .collect();
                    self.uf
                        .fresh(Content::Structure(FlatTy::App(name.clone(), vs)))
                }
                Ty::Tuple(xs) => {
                    *at += 1;
                    let vs: Vec<TyVarId> = xs
                        .iter()
                        .map(|x| self.ty_to_var_holes_at(x, sub, holes, mask, at))
                        .collect();
                    self.uf.fresh(Content::Structure(FlatTy::Tuple(vs)))
                }
                Ty::Record(fields, ext) => {
                    *at += 1;
                    let mut map = std::collections::BTreeMap::new();
                    for (n, t) in fields {
                        let v = self.ty_to_var_holes_at(t, sub, holes, mask, at);
                        map.insert(n.clone(), v);
                    }
                    let any_row = ext.as_ref().is_some_and(|e| e.as_str() == "any");
                    let ext_var = ext.as_ref().map(|e| {
                        if e.as_str() == "any" {
                            self.uf.fresh_flex()
                        } else if let Some(&v) = sub.get(e.as_str()) {
                            v
                        } else {
                            let v = self.fresh_for_name(e.as_str());
                            sub.insert(e.as_str().to_string(), v);
                            v
                        }
                    });
                    let rv = self
                        .uf
                        .fresh(Content::Structure(FlatTy::Record(map, ext_var)));
                    if any_row {
                        holes.push(rv);
                    }
                    rv
                }
                // A leaf (a named variable, `()`, the error type): one entry.
                other => self.ty_to_var_at(other, sub, mask, at),
            }
        })
    }

    /// Every variable name reachable from `v`, spelt as read-back spells it:
    /// a rigid variable by its name, an unbound flex root as `t<id>` (and
    /// `r<id>`, its spelling as a record row). See [`Infer::read_back_scheme`].
    fn collect_var_names(
        &mut self,
        v: TyVarId,
        out: &mut std::collections::HashSet<String>,
        seen: &mut std::collections::HashSet<TyVarId>,
    ) {
        // One level per level of the tree it walks: grow the stack on demand.
        base::ensure_stack(|| {
            let r = self.uf.find(v);
            if !seen.insert(r) {
                return;
            }
            // A frozen ground node holds no variable (#350 1d): nothing to
            // collect, and reading it would thaw it.
            if self.uf.frozen_root(r).is_some() {
                return;
            }
            match self.uf.content(r) {
                Content::Flex => {
                    out.insert(format!("t{}", r.0));
                    out.insert(format!("r{}", r.0));
                }
                // Spelt as `read_back_scheme` spells a bounded root.
                Content::FlexSuper(b) => {
                    out.insert(format!("{}{}", b.label(), r.0));
                }
                Content::Rigid(n) => {
                    out.insert(n.as_str().to_string());
                }
                Content::Structure(ft) => {
                    for k in crate::unify::flat_children(&ft) {
                        self.collect_var_names(k, out, seen);
                    }
                }
                Content::Error => {}
            }
        })
    }

    /// Rebuild `ty` with every hole (see [`Infer::ty_to_var_holes`]) replaced by
    /// the read-back of its solved variable, renamed through `names`.
    fn fill_holes(
        &mut self,
        ty: &Ty,
        holes: &mut std::vec::IntoIter<TyVarId>,
        names: &HashMap<Name, Name>,
    ) -> Ty {
        // One level per level of the tree it walks: grow the stack on demand.
        base::ensure_stack(|| match ty {
            Ty::Var(n) if n.as_str() == "any" => match holes.next() {
                Some(v) => {
                    let t = self.read_back_scheme(v, true);
                    crate::variance::rename_vars(&t, names)
                }
                None => ty.clone(),
            },
            Ty::Fun(a, b) => Ty::Fun(
                Box::new(self.fill_holes(a, holes, names)),
                Box::new(self.fill_holes(b, holes, names)),
            ),
            Ty::App(n, args) => Ty::App(
                n.clone(),
                args.iter()
                    .map(|a| self.fill_holes(a, holes, names))
                    .collect(),
            ),
            Ty::Tuple(xs) => Ty::Tuple(
                xs.iter()
                    .map(|x| self.fill_holes(x, holes, names))
                    .collect(),
            ),
            Ty::Record(fields, ext) => {
                let filled: Vec<(Name, Ty)> = fields
                    .iter()
                    .map(|(n, t)| (n.clone(), self.fill_holes(t, holes, names)))
                    .collect();
                if ext.as_ref().is_some_and(|e| e.as_str() == "any") {
                    match holes.next() {
                        Some(v) => {
                            let t = self.read_back_scheme(v, true);
                            crate::variance::rename_vars(&t, names)
                        }
                        None => Ty::Record(filled, ext.clone()),
                    }
                } else {
                    Ty::Record(filled, ext.clone())
                }
            }
            other => other.clone(),
        })
    }

    /// C-2 (v0.27.0): the relaxed value restriction for a top-level CAF.
    ///
    /// A top-level def with no parameters is evaluated once and shared by every
    /// use. When its body is EXPANSIVE (not a syntactic value, see
    /// [`is_syntactic_value`]) the one value may hold mutable state, so the
    /// def may be generalised only over type variables that occur in covariant
    /// positions (`crate::variance`). `ty` is the def's exported type: the
    /// annotation (with `any` holes filled), or the inferred scheme of an
    /// unannotated def. Let groups keep the strict restriction
    /// ([`Infer::generalise_let_group`]); only top-level CAFs are relaxed.
    ///
    /// A second, independent relaxation: a variable that occurs in the type of
    /// no EXPANSIVE sub-expression is generalisable at any variance. The body
    /// is a value built (by records, tuples, lists, constructors and lambdas)
    /// around its maximal expansive sub-expressions; only those run, so only
    /// their types can carry state. `noDurableWiring = { setup = Task.succeed
    /// (), persist = \_ _ -> … }` is expansive only through `Task.succeed ()`,
    /// whose type mentions no `model`, so `DurableWiring model` stays
    /// polymorphic. The sub-expression types come from this run's recorded
    /// per-expression table; without it every variable counts as reached,
    /// which is the plain rule.
    ///
    /// What happens to a variable that may not be generalised:
    ///
    /// * **App and dependency code: it becomes a WEAK variable.** Pass 6b
    ///   (`World::apply_value_restriction`) replaces it, in the scheme callers
    ///   see, by an opaque type of its own (`variance::WEAK_PREFIX`), exactly as OCaml
    ///   keeps a `'_weak` variable. A use that needs a specific type there
    ///   (`Sync.set [ 1, 2, 3 ] r`) is rejected `[E2012]` at that use; a use
    ///   that does not care (`App.run appDef`, whose `key` no builder set)
    ///   stays legal. This is the whole soundness property (no two uses can
    ///   pick two types) with no false rejection of a value used opaquely.
    /// * **Stdlib code: the definition itself is rejected `[E2012]`.** The
    ///   stdlib is trusted, so its CAFs must be clean at the definition (the
    ///   stdlib annotation gate checks every stdlib module).
    ///
    /// The result is left in [`Infer::last_vr`] for pass 6b to read.
    fn check_value_restriction(&mut self, body: &Body, ty: &Ty, annotated_any: bool) {
        self.last_vr = None;
        let Some(root) = body.root else { return };
        let Some(def) = self.self_def else { return };
        if !body.params.is_empty() || is_syntactic_value(body, root) {
            return;
        }
        let dangerous: Option<std::collections::HashSet<String>> = if self.record_exprs {
            let mut exp = Vec::new();
            collect_expansive(body, root, &mut exp);
            let ids: std::collections::HashSet<ExprId> = exp.into_iter().collect();
            let vars: Vec<TyVarId> = self
                .expr_vars
                .iter()
                .filter(|(e, _)| ids.contains(e))
                .map(|(_, v)| *v)
                .collect();
            let mut names = std::collections::HashSet::new();
            let mut seen = std::collections::HashSet::new();
            for v in vars {
                self.collect_var_names(v, &mut names, &mut seen);
            }
            Some(names)
        } else {
            None
        };
        let (shown, viols) =
            crate::variance::violations(self.world, self.db, ty, dangerous.as_ref());
        if viols.is_empty() {
            return;
        }
        let Some(loc) = self.db.def_loc(def) else {
            return;
        };
        let stdlib = crate::variance::is_stdlib_module(self.db.module_name(loc.module));
        let name = loc.name.as_str().to_string();
        let info = crate::variance::vr_info(&name, &shown, ty, &viols, annotated_any);
        if stdlib {
            let vars: Vec<String> = viols
                .iter()
                .map(|v| format!("`{}` ({})", v.var, v.reason))
                .collect();
            self.errors.push(TypeError {
                message: format!(
                    "`{name}` has no parameters, so its body runs once and every use shares \
                     that one value. Since v0.27.0 such a value may be polymorphic only in \
                     covariant positions (the value restriction: `List a`, `Cmd msg` and \
                     `Html msg` are fine), and its type `{}` leaves {} open, so two uses \
                     could store and read that one value at two different types.{}",
                    shown.render(),
                    vars.join(", "),
                    info.fix
                ),
                span: body.expr_span(root),
                code: "E2012",
            });
        }
        self.last_vr = Some((ty.clone(), viols, info));
    }

    /// If `message` names a weak variable (`variance::WEAK_PREFIX`), the `[E2012]`
    /// message for a use that fixed it to a specific type.
    fn weak_use_message(&self, message: &str) -> Option<String> {
        let start = message.find(crate::variance::WEAK_PREFIX)?;
        let tail = &message[start..];
        let end = tail
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(tail.len());
        let weak = &tail[..end];
        let w = self.world.weak_vars.get(weak)?;
        let shown = message.replace(weak, &format!("<the one type of `{}`>", w.var));
        Some(format!(
            "`{def}` has no parameters, so its body runs once and every use shares that \
             one value. Since v0.27.0 its type variable `{var}` ({reason}) is therefore \
             one fixed type, not chosen by each use (the value restriction: only \
             covariant positions such as `List a`, `Cmd msg` and `Html msg` stay \
             polymorphic), and this use needs a specific type there ({shown}).{fix}",
            def = w.def,
            var = w.var,
            reason = w.reason,
            fix = w.fix,
        ))
    }
    /// D-ANY migration note. When `e` (or the callee `e` applies) is a def
    /// whose signature had `any` filled from its body (pass 6, check path),
    /// the sentence to append to a clash there: before v0.27.0 that `any` was
    /// a cast to whatever type the caller wanted, so code that compiled on
    /// v0.26 can fail here.
    fn any_fill_note(&self, body: &Body, e: ExprId) -> Option<String> {
        if self.use_inferred {
            return None;
        }
        let head = match &body.exprs[e] {
            Expr::Call(f, _) => *f,
            _ => e,
        };
        let Expr::Var(Res::Def(d)) = &body.exprs[head] else {
            return None;
        };
        if self.self_def == Some(*d) {
            return None;
        }
        let filled = self.world.any_result_check_sigs().get_scheme(d)?;
        let name = self.db.def_loc(*d)?.name.as_str().to_string();
        Some(format!(
            ". `{name}`'s signature uses `any`. Since v0.27.0 each `any` in a signature \
             is filled from the body, so `{name} : {}`; `any` is no longer a cast to \
             whatever type a caller wants. Fix: write that type in the signature of \
             `{name}` instead of `any`, and convert the value explicitly where another \
             type is needed. See docs/migration/v0.27.md#any-in-annotations",
            filled.ty.render_pretty()
        ))
    }

    /// Append `note` to every error recorded since `from` that does not carry
    /// it yet.
    pub(crate) fn append_note(&mut self, from: usize, note: Option<String>) {
        let Some(note) = note else { return };
        for err in &mut self.errors[from..] {
            if !err.message.contains("#any-in-annotations") {
                err.message.push_str(&note);
            }
        }
    }

    pub(crate) fn unify(&mut self, a: TyVarId, b: TyVarId) {
        if self.over_budget() {
            return;
        }
        let res = self.uf.unify(a, b);
        self.finish_unify(res);
    }

    /// [`Infer::unify`] of `base` with the fresh constraint node `rec =
    /// { fields | row }` built by a field access or a record update, through
    /// the unifier's fast form when the base is a closed record holding the
    /// fields (`UnionFind::unify_closed_record_fresh_row`, same result and the
    /// same live union-find state), else the general unify.
    fn unify_record_constraint(
        &mut self,
        base: TyVarId,
        rec: TyVarId,
        row: TyVarId,
        fields: &std::collections::BTreeMap<Name, TyVarId>,
        fresh_values: bool,
    ) {
        #[cfg(test)]
        if self.no_fast_paths {
            self.unify(base, rec);
            return;
        }
        match self
            .uf
            .unify_closed_record_fresh_row(base, rec, row, fields, fresh_values)
        {
            Some(res) => self.finish_unify(res),
            None => self.unify(base, rec),
        }
    }

    /// The D2 / #166 close of an update's base `tb` with a fresh instance of
    /// the declared record `ty` is a no-op when `tb` already IS `ty`: every
    /// node reachable from `tb` along `ty` is a structure equal to `ty`'s node
    /// (same nominal names, same closed field sets), and `ty` holds no type
    /// variable and no `Error` (`UnionFind::ground_instance_nodes`). Then the
    /// skipped `ty_to_var` + `unify` would have allocated one fresh node per
    /// node of `ty`, linked each under the matching node of `tb` (a fresh
    /// node has rank 0, so `tb`'s side stays the root), and re-set each `tb`
    /// root's content to an equal value. Nothing else refers to the fresh
    /// nodes. The only other change is a root's rank rising from 0 to 1 on
    /// structured classes; a rank only decides which member of a class is its
    /// root, and a structured class never becomes `Flex` again, so the choice
    /// is never printed (`t<id>` names come only from `Flex` / `FlexSuper`
    /// roots) and never reaches a `Flex` class's root. The skip reserves the
    /// same number of variables, so every later id, and so every later `t<id>`
    /// name, is unchanged. Returns whether it skipped.
    fn skip_ground_close(&mut self, tb: TyVarId, ty: &Ty) -> bool {
        #[cfg(test)]
        if self.no_fast_paths {
            return false;
        }
        match self.uf.ground_instance_nodes(tb, ty) {
            Some(n) => {
                self.uf.reserve_unreachable(n);
                #[cfg(test)]
                {
                    self.ground_close_skips += 1;
                }
                true
            }
            None => false,
        }
    }

    /// Record the outcome of a unification: drain deferred obligations, then
    /// report a clash.
    fn finish_unify(&mut self, res: Result<(), crate::unify::Mismatch>) {
        // Obligations the unifier deferred are anchored where they arose.
        self.drain_pending();
        if let Err(m) = res {
            // A clash on a weak variable (C-2) is the value restriction at a
            // use: say so, with the migration fix.
            if let Some(message) = self.weak_use_message(&m.message) {
                self.errors.push(TypeError {
                    message,
                    span: self.cur_span,
                    code: "E2012",
                });
                return;
            }
            // A Sky value in a Go interface slot has its own code.
            let code = if m.message.ends_with(crate::unify::GO_INTERFACE_ANCHOR) {
                "E2013"
            } else {
                "E2001"
            };
            self.errors.push(TypeError {
                message: m.message,
                span: self.cur_span,
                code,
            });
        }
    }

    // ---- expressions ----------------------------------------------------

    fn infer_expr(&mut self, body: &Body, e: ExprId) -> TyVarId {
        let key = body as *const Body as usize;
        if !self.bodies_seen.contains(&key) {
            self.bodies_seen.push(key);
            self.exprs_seen = self.exprs_seen.saturating_add(body.exprs.len() as u64);
        }
        // Track the span of the sub-expression under inference so a unify clash
        // deeper in the tree anchors its diagnostic here. Save/restore so the
        // parent's span is reinstated as the recursion unwinds. `.or(prev)`
        // keeps a parent's span when this node has no recorded range.
        let prev = self.cur_span;
        self.cur_span = body.expr_span(e).or(prev);
        let prev_reference = if let Some(raw) = &mut self.numeric {
            raw.expr_owners.insert(e, raw.owner);
            let prev = raw.reference;
            raw.reference = if let Expr::Var(res) = &body.exprs[e] {
                raw.resolutions.insert(e, res.clone());
                Some(e)
            } else {
                None
            };
            prev
        } else {
            None
        };
        let tv = base::ensure_stack(|| self.infer_expr_inner(body, e));
        if let Some(raw) = &mut self.numeric {
            raw.reference = prev_reference;
        }
        self.cur_span = prev;
        if self.record_exprs {
            self.expr_vars.push((e, tv));
        }
        tv
    }

    fn infer_expr_inner(&mut self, body: &Body, e: ExprId) -> TyVarId {
        match &body.exprs[e] {
            // Integer literals are CONCRETE `Int` — Sky fully separates Int and
            // Float (no implicit numeric widening). A bare `1` in a Float slot is
            // a type error; write `1.0`. This is INTENTIONALLY stricter than the
            // Haskell oracle, whose int-literal model is inconsistent (concrete
            // Int for same-module/kernel/binding contexts — it rejects `1 + 2.0`,
            // `v : Float = 1`, `Math.sqrt 4` — but leniently widens an int literal
            // into a CROSS-MODULE external Float param, e.g. `Css.pct 100` where
            // `pct : Float`). That convenience does not scale; Sky separates the
            // two types uniformly. Float literals are already concrete (below).
            //
            // v0.29.2: on the CHECK path a literal is an `Int` that may also
            // stand for a rigid `number` annotation variable
            // (`isPositive : number -> Bool; isPositive x = x > 0`, Elm's
            // rule). It is `Int` against everything else, so the separation
            // above holds (`SuperType::IntLit`). The lowering path keeps the
            // concrete `Int`, so emitted Go does not change.
            Expr::Int(_) => {
                if self.use_inferred {
                    self.con("Int", vec![])
                } else {
                    self.uf.fresh(Content::FlexSuper(SuperType::IntLit))
                }
            }
            Expr::Float(_) => self.con("Float", vec![]),
            Expr::Str(_) => self.con("String", vec![]),
            Expr::Chr(_) => self.con("Char", vec![]),
            Expr::Bool(_) => self.con("Bool", vec![]),
            Expr::Unit => self.uf.fresh(Content::Structure(FlatTy::Unit)),
            Expr::List(elems) => {
                let elem = self.uf.fresh_flex();
                for &el in elems {
                    let te = self.infer_expr(body, el);
                    self.unify(te, elem);
                }
                self.con("List", vec![elem])
            }
            Expr::Tuple(elems) => {
                let vs: Vec<TyVarId> = elems.iter().map(|&el| self.infer_expr(body, el)).collect();
                self.uf.fresh(Content::Structure(FlatTy::Tuple(vs)))
            }
            Expr::Record(fields) => {
                let mut map = std::collections::BTreeMap::new();
                for (n, val) in fields {
                    let tv = self.infer_expr(body, *val);
                    map.insert(n.clone(), tv);
                }
                self.uf.fresh(Content::Structure(FlatTy::Record(map, None)))
            }
            Expr::Update { base, fields } => {
                let tb = self.infer_expr(body, *base);
                let mut map = std::collections::BTreeMap::new();
                for (n, val) in fields {
                    let tv = self.infer_expr(body, *val);
                    map.insert(n.clone(), tv);
                }
                // base must be an open record carrying at least the updated fields
                let row = self.uf.fresh_flex();
                let constraint = self
                    .uf
                    .fresh(Content::Structure(FlatTy::Record(map.clone(), Some(row))));
                self.unify_record_constraint(tb, constraint, row, &map, false);
                // D2 (lowering-path only): if the base is an unannotated sibling
                // `Res::Def`, it resolved to a fresh flex above, so `tb`'s row
                // stays open and reads back as the SUBSET of updated fields — but
                // the emitted value is the FULL record → `go build` mismatch. Close
                // the row by unifying `tb` with the base def's full closed-record
                // result. Gated on `use_inferred` so the check path (accept/reject
                // + LSP) is untouched and acceptance stays byte-identical; it only
                // ADDS already-committed field info, so it can't clash.
                if self.use_inferred {
                    match &body.exprs[*base] {
                        Expr::Var(Res::Def(d)) => {
                            // The overlay's entry is borrowed for the run's
                            // lifetime; the world's is rebuilt from its store.
                            let (world, overlay) = (self.world, self.overlay);
                            let from_overlay: Option<&Scheme> =
                                overlay.and_then(|o| o.record_result_sigs.get(d));
                            let from_world: Option<std::sync::Arc<Scheme>> =
                                if from_overlay.is_some() {
                                    None
                                } else {
                                    self.record_result_memo
                                        .entry(*d)
                                        .or_insert_with(|| {
                                            world
                                                .record_result_sigs()
                                                .get_scheme(d)
                                                .map(std::sync::Arc::new)
                                        })
                                        .clone()
                                };
                            let sig = from_overlay.or(from_world.as_deref());
                            if let Some(s) = sig {
                                // A scheme with quantifiers allocates one
                                // variable per quantifier first: never skipped.
                                if !(s.vars.is_empty() && self.skip_ground_close(tb, &s.ty)) {
                                    let full = self.instantiate(s);
                                    self.unify(tb, full);
                                }
                            }
                        }
                        // #166: the base is a PARAM of this def. Close the update's
                        // row with that param's DECLARED record from the def's
                        // signature — the local-param analogue of the `Res::Def`
                        // close above. The lowering path (unlike the check path)
                        // does NOT seed params from the sig, so without this an
                        // annotated `{ model | f = v }` leaves the row open and
                        // reads back as the NARROW subset of updated fields, and
                        // codegen drops every un-updated field (silent for value
                        // fields; a nil-interface `case` panic for an ADT field).
                        // SCOPED to the single updated param + additive (only
                        // unifies already-committed field info), so it does NOT
                        // perturb unrelated inference the way whole-def param
                        // seeding did (that broke a `List (Dict String String)`
                        // field in 12-skyvote/16-skychess). Only a DECLARED record
                        // param closes; a bare type var adds nothing.
                        Expr::Var(Res::Local(id)) => {
                            let id = *id;
                            if let Some(def) = self.self_def {
                                let pidx = body.params.iter().position(
                                    |p| matches!(&body.pats[*p], Pattern::Var(pid) if *pid == id),
                                );
                                if let Some(idx) = pidx {
                                    // The param's full record comes from EITHER the
                                    // declared sig (annotated) OR the concrete
                                    // record its callers pass (unannotated —
                                    // harvested into `callsite_param_records`,
                                    // #166). Both give the full record so the
                                    // update's open row closes to it.
                                    let (world, overlay) = (self.world, self.overlay);
                                    let declared = self
                                        .param_record_memo
                                        .entry((def, idx))
                                        .or_insert_with(|| {
                                            crate::sig::declared_param_record(world, def, idx)
                                                .map(std::sync::Arc::new)
                                        })
                                        .clone();
                                    let param_record: Option<std::borrow::Cow<'_, Ty>> = declared
                                        .as_deref()
                                        .map(std::borrow::Cow::Borrowed)
                                        .or_else(|| {
                                            overlay
                                                .and_then(|o| o.callsite_param_records.get(&def))
                                                .or_else(|| world.callsite_param_records.get(&def))
                                                .and_then(|v| v.get(idx))
                                                .and_then(|o| o.as_ref())
                                                .map(std::borrow::Cow::Borrowed)
                                        });
                                    if let Some(rec) = param_record {
                                        if !self.skip_ground_close(tb, &rec) {
                                            let mut sub: HashMap<String, TyVarId> = HashMap::new();
                                            let av = self.ty_to_var(&rec, &mut sub);
                                            self.unify(tb, av);
                                        }
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
                tb
            }
            Expr::Var(res) => self.infer_res(res.clone()),
            Expr::Negate(inner) => {
                let ti = self.infer_expr(body, *inner);
                // Like `+ - *`: the `number` bound is check-only. On the
                // lowering path an unannotated `neg x = -x` used to concretise
                // the bound to `Int` and lowered `Main_neg(v_0 int) int`, so
                // `neg 2.5` truncated its argument to `-2` (v0.29.2). The
                // unconstrained operand lowers to `rt.Negate` (lower.rs).
                if !self.use_inferred {
                    let num = self.uf.fresh(Content::FlexSuper(SuperType::Number));
                    self.unify(ti, num);
                }
                ti
            }
            Expr::Lambda { params, body: lb } => {
                let param_vars: Vec<TyVarId> = params
                    .iter()
                    .map(|&p| self.infer_pat_fresh(body, p))
                    .collect();
                // The continuation of a bind line: keep its parameter. When
                // the line's `andThen` is chosen already, the parameter takes
                // the type it gives now, before the body is inferred, so a
                // misuse of the bound name is blamed at the use.
                let mut seed = None;
                if let Some(f) = self.bind_stack.last_mut() {
                    if f.lam == e && f.param.is_none() {
                        f.param = param_vars.first().copied();
                        seed = f.seed.take().map(|sp| (sp, f.tlam));
                    }
                }
                if let (Some((sp, tlam)), Some(&pv)) = (seed, param_vars.first()) {
                    if let Some((pw, _)) = self.fun_parts(tlam) {
                        let saved = self.cur_span;
                        self.cur_span = sp.or(saved);
                        self.unify(pv, pw);
                        self.cur_span = saved;
                    }
                }
                let rb = self.infer_expr(body, *lb);
                param_vars
                    .into_iter()
                    .rev()
                    .fold(rb, |acc, pv| self.fun(pv, acc))
            }
            // A bind line `p <- e` (docs/design/let-bind-lines.md §4): the
            // `andThen` is chosen from the type of `e`, at once when its head
            // is known, else at the end of the def (`crate::bind`).
            Expr::Call(callee, args)
                if args.len() == 2
                    && matches!(body.exprs[*callee], Expr::Var(Res::BindAndThen)) =>
            {
                let (lam, ex) = (args[0], args[1]);
                let refused_in_block = self.bind_lines_refused;
                let errors_in_e = self.errors.len();
                let unresolved_in_e = self.unresolved_seen;
                let failed_in_e = self.failed_def_seen;
                let te = self.infer_expr(body, ex);
                // A type error inside `e`, or a name in it the resolver could
                // not bind (`[E1001]`, typed as a fresh variable), already
                // reported this line: a head left unknown or wrong by it is
                // no second report (like `Ty::Error`).
                let e_errored =
                    self.errors.len() > errors_in_e || self.unresolved_seen > unresolved_in_e;
                let tlam = self.uf.fresh_flex();
                let result = self.uf.fresh_flex();
                let rest = self.fun(te, result);
                let callee_ty = self.fun(tlam, rest);
                if self.record_exprs {
                    self.expr_vars.push((*callee, callee_ty));
                }
                let pat_text = match &body.exprs[lam] {
                    Expr::Lambda { params, .. } if params.len() == 1 => {
                        crate::bind::pat_text(self.db, self.self_def, body, params[0])
                    }
                    _ => "…".to_string(),
                };
                let span = body.expr_span(*callee).or(self.cur_span);
                // A later line of a block: its result is the block's, which
                // the enclosing bind line fixed. A line of another type is
                // refused here, at its own `<-`, when its `andThen` is chosen.
                // The annotated result, when this block is in tail position
                // of an annotated body.
                let expected = self.root_bind_block.remove(&e);
                let continues = self.bind_expects.contains_key(&e);
                if let Some(block) = self.bind_expects.remove(&e) {
                    self.unify(result, block);
                } else if let Some(x) = expected {
                    // The first line: the block's type is the expected type,
                    // so a line whose head differs is refused at its own
                    // `<-` with the conversion of that line. `result` is
                    // fresh here, so this never fails, and the `andThen` is
                    // still chosen from the type of `e` alone.
                    self.unify(result, x);
                }
                let errors_before = self.errors.len();
                let chosen_before = self.bind_choices.len();
                let pb = crate::bind::PendingBind {
                    call: e,
                    callee_ty,
                    e_ty: te,
                    e_errored,
                    e_calls_failed: self.failed_def_seen > failed_in_e,
                    e_expr: ex,
                    e_span: body.expr_span(ex),
                    span,
                    module: self
                        .self_def
                        .and_then(|d| self.db.def_loc(d))
                        .map(|l| l.module),
                    pat_text,
                };
                // Kept for the note on a clash of the `in` expression, which
                // names this line (`Infer::body_note`).
                let line = pb.clone();
                self.start_bind(pb);
                let head = (self.bind_choices.len() > chosen_before)
                    .then(|| self.read_back(te))
                    .and_then(|t| match &t {
                        Ty::App(n, _) => Some(n.as_str().to_string()),
                        _ => None,
                    });
                // This line refused already (its type does not fit the
                // block): one error per mixed block, at that line.
                let refused = self.errors.len() > errors_before;
                if refused {
                    self.bind_lines_refused += 1;
                }
                if let Some(next) = crate::bind::next_bind_line(body, lam) {
                    self.bind_expects.insert(next, result);
                    if let Some(v) = expected {
                        self.root_bind_block.insert(next, v);
                    }
                }
                let errors_in_rest = self.errors.len();
                self.bind_stack.push(crate::bind::BindFrame {
                    lam,
                    tlam,
                    param: None,
                    continues,
                    seed: (head.is_some() && !refused).then_some(span),
                });
                let tl = self.infer_expr(body, lam);
                // The last line of a block: the earlier lines' names take the
                // types their `andThen`s give them now, so the `in` body is
                // checked against the block with them (one line or many).
                if crate::bind::final_body(body, lam).is_some() && !refused {
                    self.type_block_names();
                }
                self.bind_stack.pop();
                // The rest of a block with an expected type already reported
                // a clash inside it: its type is poisoned, and a second
                // report against the block's type is a cascade (as the def's
                // own body-vs-annotation check is skipped then).
                let rest_errored = expected.is_some() && self.errors.len() > errors_in_rest;
                // The conversion note only when the rest of the block has
                // another head; a clash inside one head is a plain mismatch.
                let mixed = head.as_deref().is_some_and(|h| {
                    crate::bind::other_head(crate::bind::final_result(&self.read_back(tl)), h)
                });
                let before = self.errors.len();
                // The union-find before the clash, to decide the note's fix
                // by unifying it on a copy (the last bind line of a block).
                let snap =
                    (head.is_some() && !refused && crate::bind::final_body(body, lam).is_some())
                        .then(|| self.uf.clone());
                // A clash here is the rest of the block against this line's
                // type: report it at the `<-`.
                let saved = self.cur_span;
                self.cur_span = span;
                self.unify(tl, tlam);
                self.cur_span = saved;
                // When this is the block's last bind line and the `in`
                // expression has the wrong type, the clash is that
                // expression's: report it there, with the fix for the
                // block's type.
                let body_fix = (self.errors.len() > before && !refused)
                    .then_some(())
                    .and(head.as_deref())
                    .and_then(|h| {
                        let fb = crate::bind::final_body(body, lam)?;
                        let snap = snap.as_ref()?;
                        let module = self
                            .self_def
                            .and_then(|d| self.db.def_loc(d))
                            .map(|l| l.module);
                        let text = self.span_text(module, body.expr_span(fb));
                        let note =
                            self.body_note(snap, &line, h, tl, tlam, expected, fb, text)??;
                        Some((body.expr_span(fb), note))
                    });
                if refused || rest_errored {
                    self.errors.truncate(before);
                } else if let Some((at, note)) = body_fix {
                    if let Some(at) = at {
                        for err in &mut self.errors[before..] {
                            err.span = Some(at);
                        }
                    }
                    self.append_note(before, Some(note));
                } else if let Some(head) = head.filter(|_| mixed) {
                    let note = crate::bind::mixed_note(crate::nominal::strip(&head));
                    self.append_note(before, Some(note));
                }
                // A clash of the rest of the block (the `in` expression, or a
                // later line of another type) is the block's error, as a
                // refused line is.
                if !refused && self.errors.len() > before {
                    self.bind_lines_refused += 1;
                }
                // The first line of a block that reported an error (a refused
                // line, or a clash of its `in` expression): that error is the
                // block's one error. The hand-written chain with the same
                // clash leaves its result free, so the block's type is free
                // too, and the `case` around it, a caller of an unannotated
                // def or the rest of the body report no second clash on it.
                if !continues && self.bind_lines_refused > refused_in_block {
                    return self.uf.fresh_flex();
                }
                result
            }
            Expr::Call(callee, args) => {
                let mut tf = self.infer_expr(body, *callee);
                // E2007 arity gate: a NAMED callee applied to MORE args than its
                // resolved (alias-unfolded) arrow count is over-application. Emit
                // a precise arity error + recover, instead of the generic "T vs
                // function" unify clash and its downstream cascade. Over-application
                // is always already a type error, so this only swaps the message on
                // a rejected program — accept-parity is untouched. The unfolded
                // arrow count means a function-RETURNING callee (`withCors o h
                // extra`, whose result is itself applied) is never mis-flagged.
                let callee_name = match &body.exprs[*callee] {
                    Expr::Var(res) => self.callee_name(res),
                    _ => None,
                };
                if let Some(name) = callee_name {
                    let ty = self.read_back(tf);
                    if !matches!(ty, Ty::Var(_) | Ty::Error) {
                        let arity = count_fun_arrows(&ty);
                        if args.len() > arity {
                            for &arg in args {
                                self.infer_expr(body, arg);
                            }
                            self.errors.push(TypeError {
                                message: format!(
                                    "`{name}` is declared as {arity}-arg, called with {} arg(s)",
                                    args.len()
                                ),
                                span: body.expr_span(e),
                                code: "E2007",
                            });
                            return self.uf.fresh_flex();
                        }
                    }
                }
                for &arg in args {
                    let ta = self.infer_expr(body, arg);
                    let res = self.uf.fresh_flex();
                    // A record-literal argument (`App.app { init = init, … }`):
                    // unify each field against the parameter's field first, at
                    // the field's value, so a clash names the field instead of
                    // the whole call. Only the diagnostic's place changes: the
                    // same fields are unified either way.
                    let before = self.errors.len();
                    if let Expr::Record(fields) = &body.exprs[arg] {
                        self.unify_record_arg_fields(body, *callee, tf, ta, fields);
                    }
                    let field_clash = self.errors.len() > before;
                    let want = if field_clash {
                        // Already reported at the field; bind the result
                        // without a second report of the same clash.
                        let param = self.uf.fresh_flex();
                        self.fun(param, res)
                    } else {
                        self.fun(ta, res)
                    };
                    // A name bound with `=` to a Task (or another type with
                    // an `andThen`) passed where its result may be wanted:
                    // keep the union-find before the clash, to try the bind
                    // line's result in the slot. A parameter that is a free
                    // variable or has the same head takes the value itself.
                    let bound = (!field_clash)
                        .then(|| self.eq_bound_value(body, arg, ta))
                        .flatten()
                        .filter(|c| self.param_may_refuse(tf, c));
                    let snap = bound.as_ref().map(|_| self.uf.clone());
                    self.unify(tf, want);
                    // D-ANY migration note: a clash against a signature whose
                    // `any` was filled from its body (v0.27.0) says so.
                    if self.errors.len() > before {
                        let note = self
                            .any_fill_note(body, *callee)
                            .or_else(|| self.any_fill_note(body, arg))
                            .or_else(|| {
                                let (c, snap) = (bound.as_ref()?, snap.as_ref()?);
                                self.bind_result_note(body, c, snap, |s, x| {
                                    let r = s.uf.fresh_flex();
                                    let w = s.fun(x, r);
                                    s.uf.unify(tf, w).is_ok()
                                })
                            });
                        self.append_note(before, note);
                    }
                    tf = res;
                }
                tf
            }
            Expr::Binop { op, lhs, rhs, .. } => {
                let tl = self.infer_expr(body, *lhs);
                let tr = self.infer_expr(body, *rhs);
                let before = self.errors.len();
                // An operand bound with `=` to a Task (or another type with
                // an `andThen`): keep the union-find before the clash, to
                // try the bind line's result as that operand.
                let bound: Vec<(bool, crate::bind::EqBound)> =
                    [(true, *lhs, tl), (false, *rhs, tr)]
                        .into_iter()
                        .filter_map(|(left, x, tx)| {
                            let c = self.eq_bound_value(body, x, tx)?;
                            // The other operand of the same head (`t1 == t2`)
                            // takes the value itself.
                            let other = if left { tr } else { tl };
                            let same = self
                                .uf
                                .app_name(other)
                                .is_some_and(|n| crate::nominal::same(n.as_str(), c.head()));
                            (!same).then_some((left, c))
                        })
                        .collect();
                let snap = (!bound.is_empty()).then(|| self.uf.clone());
                let t = self.infer_binop(op.as_str(), tl, tr);
                if self.errors.len() > before {
                    let note = snap.as_ref().and_then(|snap| {
                        bound.iter().find_map(|(left, c)| {
                            self.bind_result_note(body, c, snap, |s, x| {
                                let (l, r) = if *left { (x, tr) } else { (tl, x) };
                                s.infer_binop(op.as_str(), l, r);
                                true
                            })
                        })
                    });
                    self.append_note(before, note);
                }
                t
            }
            Expr::If { arms, els } => {
                let result = self.uf.fresh_flex();
                for (cond, then) in arms {
                    let tc = self.infer_expr(body, *cond);
                    let boolt = self.con("Bool", vec![]);
                    self.unify(tc, boolt);
                    let tt = self.infer_expr(body, *then);
                    self.unify(tt, result);
                }
                let te = self.infer_expr(body, *els);
                self.unify(te, result);
                result
            }
            Expr::Let { defs, body: lb } => {
                for d in defs {
                    if let ([(name, lid)], None, true) =
                        (d.binders.as_slice(), &d.pat, d.params.is_empty())
                    {
                        self.eq_bound.insert(*lid, (name.clone(), d.body));
                    }
                }
                // pre-bind binder names for forward reference / recursion.
                for d in defs {
                    for (_, lid) in &d.binders {
                        self.locals
                            .entry(*lid)
                            .or_insert_with(|| self.uf.fresh_flex());
                    }
                }
                // Infer the defs one dependency group (SCC) at a time, callees
                // first, so a group is generalised before the defs that use it
                // are inferred (`y = twice 1` and `z = twice "a"` beside `twice`).
                for group in let_def_groups(body, defs) {
                    let group_defs: Vec<&hir::LocalDef> = group.iter().map(|&i| &defs[i]).collect();
                    self.infer_let_defs(body, &group_defs);
                    self.generalise_let_group(body, defs, &group);
                }
                self.infer_expr(body, *lb)
            }
            Expr::Case { subject, branches } => {
                let ts = self.infer_expr(body, *subject);
                // E-18 / M-2: type the arms' patterns together first, then meet
                // the scrutinee ONCE. Unifying each arm's pattern with the
                // scrutinee separately reported one wrong scrutinee type once
                // per arm (`case Crypto.aesGcmEncrypt k p of Ok … ; Err …` on
                // the Task it now returns printed the same `[E2001]` twice).
                // Patterns that disagree with each other are still an error,
                // reported between the arms. Every pattern is typed before any
                // arm body, so each body sees its locals already tied to the
                // scrutinee, as before.
                let pats: Vec<TyVarId> = branches
                    .iter()
                    .map(|br| self.infer_pat_fresh(body, br.pat))
                    .collect();
                if let Some((&first, rest)) = pats.split_first() {
                    for &p in rest {
                        self.unify(p, first);
                    }
                    self.unify(first, ts);
                }
                let result = self.uf.fresh_flex();
                for br in branches {
                    let tb = self.infer_expr(body, br.body);
                    self.unify(tb, result);
                }
                result
            }
            Expr::Accessor(field) => {
                #[cfg(test)]
                if self.no_fast_paths {
                    return self.uf.fresh_accessor_reference(field.clone());
                }
                self.uf.fresh_accessor(field.clone())
            }
            Expr::Access(base, field) => {
                let tb = self.infer_expr(body, *base);
                let fv = self.uf.fresh_flex();
                let row = self.uf.fresh_flex();
                let mut map = std::collections::BTreeMap::new();
                map.insert(field.clone(), fv);
                let rec = self
                    .uf
                    .fresh(Content::Structure(FlatTy::Record(map.clone(), Some(row))));
                // A base bound with `=` to a Task (or another type with an
                // `andThen`): keep the union-find before the clash, to try
                // the field on the bind line's result.
                let bound = self.eq_bound_value(body, *base, tb);
                let snap = bound.as_ref().map(|_| self.uf.clone());
                let before = self.errors.len();
                self.unify_record_constraint(tb, rec, row, &map, true);
                if self.errors.len() > before {
                    let note = bound.as_ref().zip(snap.as_ref()).and_then(|(c, snap)| {
                        self.bind_result_note(body, c, snap, |s, x| {
                            let fv = s.uf.fresh_flex();
                            let row = s.uf.fresh_flex();
                            let mut map = std::collections::BTreeMap::new();
                            map.insert(field.clone(), fv);
                            let rec =
                                s.uf.fresh(Content::Structure(FlatTy::Record(map, Some(row))));
                            s.uf.unify(x, rec).is_ok()
                        })
                    });
                    self.append_note(before, note);
                }
                fv
            }
            Expr::Error => {
                self.unresolved_seen += 1;
                self.uf.fresh_flex()
            }
        }
    }

    /// Infer the defs of ONE let dependency group (see [`let_def_groups`]).
    fn infer_let_defs(&mut self, body: &Body, defs: &[&hir::LocalDef]) {
        // Annotated defines (`n : Int` before `n = …`): read each annotation
        // and tie the binder to an instance of it BEFORE any def of the group
        // is inferred, so a recursive reference, a sibling's reference and the
        // body's parameters all see the annotated type. Every named variable
        // of the instance is flexible here; that the body keeps it as general
        // as the annotation says is checked after the group (Elm's rule: the
        // variables of a let annotation are rigid in its definition).
        let mut annotated: Vec<Option<LetAnnoInst>> = Vec::with_capacity(defs.len());
        for &d in defs {
            let inst = self.let_anno_inst(d);
            if let (Some(a), Some((_, lid))) = (&inst, d.binders.first()) {
                if let Some(&placeholder) = self.locals.get(lid) {
                    self.unify(placeholder, a.var);
                }
            }
            annotated.push(inst);
        }
        for (i, &d) in defs.iter().enumerate() {
            let previous_owner = self.numeric.as_ref().and_then(|raw| raw.owner);
            if let Some(raw) = &mut self.numeric {
                if let Some((_, binder)) = d.binders.first() {
                    raw.parents.insert(*binder, raw.owner);
                    raw.owner = Some(*binder);
                }
            }
            let errs_before = self.errors.len();
            // parameters (function let-binding) get fresh vars, then body.
            let param_vars: Vec<TyVarId> = d
                .params
                .iter()
                .map(|&p| self.infer_pat_fresh(body, p))
                .collect();
            // Seed the parameters from the annotation's arrow spine, as a
            // top-level signature seeds its def's parameters.
            if let Some(a) = annotated[i].as_mut() {
                let mut cur = a.ty.clone();
                for &pv in &param_vars {
                    match cur.into_fun() {
                        Ok((arg, rest)) => {
                            let av = self.ty_to_var(&arg, &mut a.sub);
                            self.unify(pv, av);
                            cur = rest;
                        }
                        Err(_) => break,
                    }
                }
            }
            let tv = self.infer_expr(body, d.body);
            let full = param_vars
                .into_iter()
                .rev()
                .fold(tv, |acc, pv| self.fun(pv, acc));
            if let Some(pat) = d.pat {
                // destructure binding: pattern typed against the value.
                self.infer_pat_against(body, pat, full);
            }
            // The definition against its annotation: the body is the actual
            // side, the annotation the declared one (the same order and the
            // same wording as a top-level signature). Only when the body
            // checked cleanly, so one fault is one error.
            if let Some(a) = &annotated[i] {
                if self.errors.len() == errs_before {
                    let prev = self.cur_span;
                    self.cur_span = body.expr_span(d.body).or(prev);
                    self.unify(full, a.var);
                    self.cur_span = prev;
                }
            }
            for (_, lid) in &d.binders {
                if let Some(&placeholder) = self.locals.get(lid) {
                    if annotated[i].is_none() {
                        self.unify(placeholder, full);
                    }
                    // Tooling table only (inlay hints / hover on a let
                    // binding): record the binder's type var so the
                    // per-local table carries it. Guarded by
                    // `record_exprs`, so the check/build path (which never
                    // sets it) is byte-for-byte unchanged.
                    if self.record_exprs {
                        self.record_local_type(*lid, placeholder);
                    }
                }
            }
            if let Some(raw) = &mut self.numeric {
                raw.owner = previous_owner;
            }
        }
        // Decide the deferred bounds, then check each annotation's variables
        // stayed as general as it says.
        if annotated.iter().any(Option::is_some) {
            self.discharge_bounds(false);
            for (i, &d) in defs.iter().enumerate() {
                if let Some(a) = &annotated[i] {
                    self.check_let_anno_generality(body, d, a);
                }
            }
        }
    }

    /// An instance of a let define's annotation, its named variables flexible
    /// (a name that spells a bound, `comparable`, carries it). `None` for a
    /// binding with no annotation, or when the annotation cannot be read.
    fn let_anno_inst(&mut self, d: &hir::LocalDef) -> Option<LetAnnoInst> {
        self.uf.revoke_accessor_rows();
        let anno = d.anno.as_ref()?;
        if d.pat.is_some() || d.binders.len() != 1 {
            return None;
        }
        let module = self.db.def_loc(self.self_def?)?.module;
        let ty = match self.world.let_annotation_ty(self.db, module, anno.span)? {
            Ok(ty) => ty,
            Err(crate::sig::TypeTooLarge) => {
                self.errors.push(TypeError {
                    message: crate::sig::type_too_large_message(),
                    span: Some(anno.span),
                    code: "E2001",
                });
                return None;
            }
        };
        let mut sub: HashMap<String, TyVarId> = HashMap::new();
        let mut vars: Vec<Name> = Vec::new();
        for n in ty.free_vars() {
            if n.as_str() != "any" && !sub.contains_key(n.as_str()) {
                let v = self.fresh_for_name(n.as_str());
                sub.insert(n.as_str().to_string(), v);
                vars.push(n);
            }
        }
        let var = self.ty_to_var(&ty, &mut sub);
        Some(LetAnnoInst { ty, var, sub, vars })
    }

    /// A let annotation's named variables are rigid in its definition: after
    /// the group is inferred, each must still be a distinct unbound variable
    /// (a body that pins `a` to `Int`, or makes `a` and `b` one type, is less
    /// general than its annotation), and must carry no bound its name does not
    /// spell (`a -> a` with `x + 1`). The wording is the top-level gate's. A
    /// variable joined to an enclosing scope's variable, or to an enclosing
    /// signature's variable of the same name, is left alone (lenient: it is
    /// never generalised there, so it stays sound).
    fn check_let_anno_generality(&mut self, body: &Body, d: &hir::LocalDef, a: &LetAnnoInst) {
        let span = body.expr_span(d.body).or(self.cur_span);
        let mut seen: HashMap<TyVarId, &str> = HashMap::new();
        for n in &a.vars {
            let Some(&v) = a.sub.get(n.as_str()) else {
                continue;
            };
            let r = self.uf.find(v);
            let message = match self.uf.content(r) {
                Content::Error => continue,
                Content::Structure(_) => {
                    let shown = self.uf.describe_advice(r);
                    Some(crate::unify::rigid_concrete_message(n.as_str(), &shown))
                }
                Content::Rigid(other) => (other.as_str() != n.as_str())
                    .then(|| crate::unify::rigid_pair_message(n.as_str(), other.as_str())),
                Content::FlexSuper(s) => {
                    let have = SuperType::from_var_name(n.as_str()).unwrap_or_default();
                    if s.has(SuperType::IntLit) && !have.has(SuperType::Number) {
                        // An integer literal is an `Int` unless it stands for
                        // a `number` variable.
                        Some(crate::unify::rigid_concrete_message(n.as_str(), "Int"))
                    } else {
                        let missing = s
                            .minus(SuperType::IntLit)
                            .closure()
                            .minus(have.closure())
                            .minus(SuperType::GoValue)
                            .minus(SuperType::Encodable);
                        (!missing.is_empty())
                            .then(|| crate::unify::rigid_bound_message(n.as_str(), missing))
                    }
                }
                Content::Flex => None,
            };
            let message = message.or_else(|| {
                seen.insert(r, n.as_str())
                    .map(|first| crate::unify::rigid_pair_message(first, n.as_str()))
            });
            if let Some(message) = message {
                self.errors.push(TypeError {
                    message,
                    span,
                    code: "E2001",
                });
            } else if SuperType::from_var_name(n.as_str()).is_some_and(|b| b.has(SuperType::Number))
            {
                self.uf.generalise_annotated_number_literal(v);
            }
        }
    }

    // ---- let-generalisation (doc 06 §"Let-generalisation") ---------------

    /// Generalise one let dependency group once it is inferred, under the
    /// VALUE RESTRICTION: a binding generalises only when it is a function
    /// (`f x = …`) or its right-hand side is a syntactic value (a lambda, a
    /// literal, a reference, a constructor applied to values, a list / tuple /
    /// record of values). An application (`r = Task.run t`, `d = decode s`)
    /// stays monomorphic, and so does a destructuring binding. See doc 06
    /// §"Let-generalisation" for why Sky keeps the restriction.
    ///
    /// The quantified vars are the unbound flex vars of each binder's type that
    /// are NOT reachable from the enclosing scope or from the let's other
    /// binders — HM's `ftv(τ) \ ftv(Γ)`.
    fn generalise_let_group(&mut self, body: &Body, defs: &[hir::LocalDef], group: &[usize]) {
        self.uf.revoke_accessor_rows();
        // Decide the deferred bound obligations first, so a bound on a custom
        // type's argument reaches the variable before it is quantified (an
        // instance copies a bounded variable, not a pending obligation).
        self.discharge_bounds(false);
        let generalisable = |d: &hir::LocalDef| {
            d.pat.is_none()
                && d.binders.len() == 1
                && (!d.params.is_empty() || is_syntactic_value(body, d.body))
        };
        if !group.iter().all(|&i| generalisable(&defs[i])) {
            return;
        }
        let group_binders: Vec<LocalId> = group.iter().map(|&i| defs[i].binders[0].1).collect();
        // Candidate quantifiers first: a binder with no unbound flex var (the
        // common, fully-concrete helper) needs no scope walk at all.
        let mut candidates: Vec<(LocalId, TyVarId, Vec<TyVarId>)> = Vec::new();
        for &b in &group_binders {
            let Some(&v) = self.locals.get(&b) else {
                continue;
            };
            let mut fv = Vec::new();
            let mut seen = std::collections::HashSet::new();
            self.collect_flex(v, &mut fv, &mut seen);
            if !fv.is_empty() {
                candidates.push((b, v, fv));
            }
        }
        if candidates.is_empty() {
            return;
        }
        // Γ: every local typed so far EXCEPT the ones bound inside this group
        // (its binders, their parameters, and every lambda / case / let binder
        // in their bodies). That is the enclosing scope — including a scope
        // local first typed while inferring this group, as an outer parameter
        // is on the check path, which types parameters lazily at their first
        // reference — plus the let's other binders. Locals of sibling scopes
        // typed earlier are included too, which is conservative, never unsound.
        let mut bound_inside: std::collections::HashSet<LocalId> =
            group_binders.iter().copied().collect();
        for &i in group {
            let d = &defs[i];
            for &p in &d.params {
                collect_pat_binders(body, p, &mut bound_inside);
            }
            collect_expr_binders(body, d.body, &mut bound_inside);
        }
        let mut env_seen = std::collections::HashSet::new();
        let mut env_fv = Vec::new();
        let env_locals: Vec<LocalId> = self
            .locals
            .keys()
            .copied()
            .filter(|l| !bound_inside.contains(l))
            .collect();
        for l in env_locals {
            if let Some(&v) = self.locals.get(&l) {
                self.collect_flex(v, &mut env_fv, &mut env_seen);
            }
        }
        // A recursive top-level peer belongs to the enclosing monomorphic
        // environment, even when referenced only inside this local helper.
        for v in self.provisional_defs.values().copied().collect::<Vec<_>>() {
            self.collect_flex(v, &mut env_fv, &mut env_seen);
        }
        let env: std::collections::HashSet<TyVarId> = env_fv.into_iter().collect();
        let mut moved_ties = std::collections::HashSet::new();
        for (b, v, fv) in candidates {
            let quantified: Vec<TyVarId> = fv.into_iter().filter(|r| !env.contains(r)).collect();
            if !quantified.is_empty() {
                self.take_poly_local_ties(b, &quantified, &mut moved_ties);
                if self.numeric.is_some() {
                    let roots=quantified.iter().copied().filter(|q|matches!(self.uf.content(*q),Content::FlexSuper(s) if s.has(SuperType::Number) && !s.has(SuperType::IntLit))).collect();
                    self.numeric.as_mut().unwrap().local_roots.insert(b, roots);
                }
                self.poly_locals.insert(b, (v, quantified));
            }
        }
        if !moved_ties.is_empty() {
            let ties = std::mem::take(&mut self.page_ties);
            self.page_ties = ties
                .into_iter()
                .enumerate()
                .filter(|(i, _)| !moved_ties.contains(i))
                .map(|(_, t)| t)
                .collect();
        }
    }

    /// Give the generalised let binder `b` every pending routed page tie
    /// whose page or model reaches one of its `quantified` variables, and
    /// note the tie's index in `moved` (taken out of `page_ties` by the
    /// caller). Such a tie cannot be decided in the binder's body: its model
    /// is generic there, and a generic model is dropped at the end of the
    /// def. Each instance checks a copy instead ([`Infer::instantiate_local`]).
    /// A strict raw-API tie stays where it is and is refused if its model is
    /// still unknown at the end of the def. A served tie (a runner) moves and
    /// stays strict in each copy.
    fn take_poly_local_ties(
        &mut self,
        b: LocalId,
        quantified: &[TyVarId],
        moved: &mut std::collections::HashSet<usize>,
    ) {
        if self.page_ties.is_empty() {
            return;
        }
        let q: std::collections::HashSet<TyVarId> =
            quantified.iter().map(|&v| self.uf.find(v)).collect();
        let mut taken = Vec::new();
        for (i, tie) in self.page_ties.clone().into_iter().enumerate() {
            // A raw-API tie stays (its config type carries no page a use
            // could check). A served tie moves: each use is checked, and
            // stays strict there.
            if tie.strict && !tie.served {
                continue;
            }
            let mut fv = Vec::new();
            let mut seen = std::collections::HashSet::new();
            self.collect_flex(tie.page, &mut fv, &mut seen);
            self.collect_flex(tie.model, &mut fv, &mut seen);
            if fv.iter().any(|r| q.contains(r)) {
                moved.insert(i);
                taken.push(tie);
            }
        }
        if !taken.is_empty() {
            self.poly_local_ties.entry(b).or_default().extend(taken);
        }
    }

    /// The unbound (`Flex` / `FlexSuper`) roots reachable from `v`, in first-
    /// visit order. Rigid annotation vars never generalise here: they belong to
    /// the enclosing def's signature.
    fn collect_flex(
        &mut self,
        v: TyVarId,
        out: &mut Vec<TyVarId>,
        seen: &mut std::collections::HashSet<TyVarId>,
    ) {
        // One level per level of the tree it walks: grow the stack on demand.
        base::ensure_stack(|| {
            let r = self.uf.find(v);
            if !seen.insert(r) {
                return;
            }
            // A frozen ground node holds no variable (#350 1d): nothing to
            // collect, and reading it would thaw it.
            if self.uf.frozen_root(r).is_some() {
                return;
            }
            match self.uf.content(r) {
                Content::Flex | Content::FlexSuper(_) => out.push(r),
                Content::Structure(ft) => {
                    for k in crate::unify::flat_children(&ft) {
                        self.collect_flex(k, out, seen);
                    }
                }
                Content::Rigid(_) | Content::Error => {}
            }
        })
    }

    /// A fresh instance of a generalised let binder: copy its type graph,
    /// replacing each quantified root by a fresh var (keeping a super-var's
    /// constraint) and sharing everything else.
    /// The binder's routed page ties ([`Infer::take_poly_local_ties`]) are
    /// copied with the same substitution and tied at the use's span.
    fn instantiate_local(
        &mut self,
        id: LocalId,
        generic: TyVarId,
        quantified: &[TyVarId],
    ) -> TyVarId {
        self.uf.revoke_accessor_rows();
        let mut memo: HashMap<TyVarId, TyVarId> = HashMap::new();
        for &q in quantified {
            let r = self.uf.find(q);
            let fresh = match self.uf.content(r) {
                Content::FlexSuper(s) => self.uf.fresh(Content::FlexSuper(s)),
                _ => self.uf.fresh_flex(),
            };
            memo.insert(r, fresh);
        }
        if self.numeric.is_some() {
            let mut args = Vec::new();
            for &q in quantified {
                let root = self.uf.find(q);
                if matches!(self.uf.content(root),Content::FlexSuper(s) if s.has(SuperType::Number) && !s.has(SuperType::IntLit))
                {
                    args.push(memo[&root]);
                }
            }
            if !args.is_empty() {
                let raw = self.numeric.as_mut().unwrap();
                if let Some(e) = raw.reference {
                    raw.arguments.insert(e, args);
                }
            }
        }
        let inst = self.copy_generic(generic, &mut memo);
        if let Some(ties) = self.poly_local_ties.get(&id).cloned() {
            for tie in ties {
                let page = self.copy_generic(tie.page, &mut memo);
                let model = self.copy_generic(tie.model, &mut memo);
                self.page_ties.push(crate::obligations::PageTie {
                    page,
                    model,
                    span: self.cur_span.or(tie.span),
                    strict: tie.strict,
                    served: tie.served,
                });
            }
        }
        inst
    }

    fn copy_generic(&mut self, v: TyVarId, memo: &mut HashMap<TyVarId, TyVarId>) -> TyVarId {
        // One level per level of the tree it walks: grow the stack on demand.
        base::ensure_stack(|| {
            let r = self.uf.find(v);
            if let Some(&c) = memo.get(&r) {
                return c;
            }
            let out = match self.uf.content(r) {
                Content::Structure(ft) => {
                    let copied = match &ft {
                        FlatTy::App(n, args) => {
                            let a: Vec<TyVarId> =
                                args.iter().map(|&x| self.copy_generic(x, memo)).collect();
                            FlatTy::App(n.clone(), a)
                        }
                        FlatTy::Fun(a, b) => {
                            let (a, b) = (*a, *b);
                            FlatTy::Fun(self.copy_generic(a, memo), self.copy_generic(b, memo))
                        }
                        FlatTy::Record(fs, ext) => {
                            let mut m = std::collections::BTreeMap::new();
                            for (n, &t) in fs {
                                m.insert(n.clone(), self.copy_generic(t, memo));
                            }
                            let e = ext.map(|e| self.copy_generic(e, memo));
                            FlatTy::Record(m, e)
                        }
                        FlatTy::Tuple(xs) => {
                            FlatTy::Tuple(xs.iter().map(|&x| self.copy_generic(x, memo)).collect())
                        }
                        FlatTy::Unit => FlatTy::Unit,
                    };
                    // Share a sub-graph that holds no quantified var.
                    let old = crate::unify::flat_children(&ft);
                    let new = crate::unify::flat_children(&copied);
                    let unchanged = old.len() == new.len()
                        && old
                            .iter()
                            .zip(&new)
                            .all(|(&a, &b)| self.uf.find(a) == self.uf.find(b));
                    if unchanged {
                        r
                    } else {
                        self.uf.fresh(Content::Structure(copied))
                    }
                }
                _ => r,
            };
            memo.insert(r, out);
            out
        })
    }

    /// End-of-def step for the lowering table: a generalised let binder whose
    /// every instance solved to the SAME type is used monomorphically, so bind
    /// its quantifiers to that type. The binder (and every expression inside
    /// it) then reads back concrete, and the lowerer emits the typed closure it
    /// always emitted for a helper used at one type. A binder used at two
    /// different types stays generic and lowers erased, like a polymorphic
    /// top-level def (doc 07 §5.1: one emit per definition, no specialisation).
    ///
    /// Sound by construction: identical instances mean the unification binds
    /// only the quantified vars, which nothing outside the binder mentions, so
    /// no type in the enclosing scope changes. Repeated to a fixpoint, because
    /// collapsing an outer binder can make an inner binder's instances equal.
    fn collapse_let_poly(&mut self) {
        if self.numeric.is_some() {
            return;
        }
        loop {
            let mut progressed = false;
            let mut by_local: Vec<(LocalId, Vec<TyVarId>)> = Vec::new();
            for &(lid, inst) in &self.poly_insts {
                match by_local.iter_mut().find(|(l, _)| *l == lid) {
                    Some((_, v)) => v.push(inst),
                    None => by_local.push((lid, vec![inst])),
                }
            }
            for (lid, insts) in by_local {
                let Some((generic, _)) = self.poly_locals.get(&lid).cloned() else {
                    continue;
                };
                if self.uf.find(generic) == self.uf.find(insts[0]) {
                    continue;
                }
                let first = self.read_back_scheme(insts[0], false);
                let same = insts[1..]
                    .iter()
                    .all(|&i| self.read_back_scheme(i, false) == first);
                if !same {
                    continue;
                }
                let snapshot = self.uf.clone();
                if self.uf.unify(generic, insts[0]).is_ok() {
                    progressed = true;
                } else {
                    self.uf = snapshot;
                }
            }
            if !progressed {
                break;
            }
        }
    }

    /// A displayable name for a callee reference — `Module.func` for a kernel,
    /// the def's own name for a user def. `None` for anything unnameable (locals,
    /// foreign, errors), which suppresses the arity gate (no name to blame).
    /// Unify the fields of a record-literal argument against the callee's
    /// parameter record, one field at a time, each at its value's span. A
    /// clash names the field and the function (`init` of `Std.App.app`), so a
    /// wrong `init` is reported at `init`, not at the call or at a runner the
    /// build rewrote the call to. No-op unless the callee's type is already a
    /// function of a record.
    fn unify_record_arg_fields(
        &mut self,
        body: &Body,
        callee: ExprId,
        tf: TyVarId,
        ta: TyVarId,
        fields: &[(Name, ExprId)],
    ) {
        let Content::Structure(FlatTy::Fun(param, _)) = self.uf.content(tf) else {
            return;
        };
        let Content::Structure(FlatTy::Record(pf, pext)) = self.uf.content(param) else {
            return;
        };
        let (pf, _) = self.uf.normalize_record(pf, pext);
        let Content::Structure(FlatTy::Record(af, _)) = self.uf.content(ta) else {
            return;
        };
        let callee_label = match &body.exprs[callee] {
            Expr::Var(Res::Def(d)) => self
                .db
                .def_loc(*d)
                .map(|l| format!("{}.{}", self.db.module_name(l.module), l.name.as_str())),
            Expr::Var(res) => self.callee_name(res),
            _ => None,
        };
        for (n, val) in fields {
            let (Some(&want), Some(&got)) = (pf.get(n), af.get(n)) else {
                continue;
            };
            let prev = self.cur_span;
            self.cur_span = body.expr_span(*val).or(prev);
            let before = self.errors.len();
            self.unify(got, want);
            if self.errors.len() > before {
                if let Some(err) = self.errors.last_mut() {
                    err.message = match &callee_label {
                        Some(c) => format!(
                            "{}, in the `{}` field of the record passed to `{c}`",
                            err.message,
                            n.as_str()
                        ),
                        None => format!("{}, in the `{}` field", err.message, n.as_str()),
                    };
                }
            }
            self.cur_span = prev;
        }
    }

    fn callee_name(&self, res: &Res) -> Option<String> {
        match res {
            Res::Kernel { module, func } => Some(format!("{}.{}", module.as_str(), func.as_str())),
            Res::Def(d) => self.db.def_loc(*d).map(|l| l.name.as_str().to_string()),
            // A bind line is typed by its own `Call` arm and never named here.
            Res::BindAndThen => None,
            Res::Local(_) | Res::Ctor(_) | Res::Foreign { .. } | Res::Error => None,
        }
    }

    /// [`Self::infer_res_plain`], then (v0.30.0, CHECK-ONLY) the routed page
    /// ties of a use of a routing def (`crate::obligations::PageTie`).
    pub(crate) fn infer_res(&mut self, res: Res) -> TyVarId {
        let def = match &res {
            Res::Def(d) if !self.use_inferred && self.self_def != Some(*d) => Some(*d),
            _ => None,
        };
        let t = self.infer_res_plain(res);
        if let Some(d) = def {
            // A carrier whose `App` page and model are concrete in its scheme
            // (`app = App.app … |> App.withRoutes …`) was checked in its own
            // body; only one generic in them is tied here.
            // Read only for a carrier (#350 C5: never rebuilt per use).
            let generic = || {
                self.world
                    .caller_scheme(&d)
                    .is_none_or(|s| crate::obligations::app_page_or_model_is_generic(&s.ty))
            };
            if self.world.routed_page_runners.contains(&d) {
                // The served app (the guarantee): any helper shape that set
                // its routes or its navigation hook is covered here. The
                // tie is decided per served app: a def that neither
                // reaches a carrier nor is reached by one serves an app
                // whose model `page` field the runtime never reads or
                // writes (its `withNotFound` page may be any type).
                if crate::obligations::ties_served_app(self.world, self.self_def) {
                    self.tie_app_nodes(t, true);
                }
            } else if self.world.routed_page_carriers.contains(&d) && generic() {
                self.tie_app_nodes(t, false);
            } else if let Some(&api) = self.world.routed_page_apis.get(&d) {
                self.tie_routed_api(api, t);
            }
        }
        t
    }

    fn infer_res_plain(&mut self, res: Res) -> TyVarId {
        match res {
            Res::Local(id) => {
                // A generalised let-bound function: a fresh instance per use.
                if let Some((generic, quantified)) = self.poly_locals.get(&id).cloned() {
                    let inst = self.instantiate_local(id, generic, &quantified);
                    self.poly_insts.push((id, inst));
                    return inst;
                }
                *self
                    .locals
                    .entry(id)
                    .or_insert_with(|| self.uf.fresh_flex())
            }
            Res::Def(def) => {
                if let Some(&shared) = self.provisional_defs.get(&def) {
                    return shared;
                }
                if !self.use_inferred
                    && self.self_def != Some(def)
                    && self.world.app_failed_defs.contains(&def)
                {
                    self.failed_def_seen += 1;
                }

                // v0.27.0 qualified bounds — CHECK-ONLY. A def whose scheme
                // gained a bound it does not spell (a stdlib API that encodes
                // by reflection, `Codec.auto : encodable -> Codec encodable`;
                // an annotated helper whose body forces `Encodable`) is seen by
                // its callers with the bound. Never on the lowering path, never
                // for the def's own body.
                if !self.use_inferred && self.self_def != Some(def) {
                    if let Some(s) = self.world.bound_check_sigs().get(&def) {
                        return self.instantiate_sig(s, false);
                    }
                }
                // D1 (wildcard-`any` result pin) — CHECK-ONLY. When a def's
                // declared result contains `any` and its body returns a concrete
                // monomorphic type, use that pinned type at call sites so misuse
                // of the result is caught (`f : Int -> any; f x = x` →
                // `List.length (f 5)` rejects). Consulted only on the check path
                // (`!use_inferred`) so the lowerer still sees the annotation's
                // `Int -> any` and Go emission is byte-identical. Skipped for the
                // def's own body (`self_def`) to keep monomorphic-recursion parity.
                if !self.use_inferred && self.self_def != Some(def) {
                    if let Some(s) = self.world.any_result_check_sigs().get(&def) {
                        return self.instantiate_sig(s, false);
                    }
                }
                // Monomorphic recursion: the def's own body never instantiates
                // its own scheme (see `self_def`).
                // An ANNOTATED def uses its annotation even at a recursive
                // self-reference — annotated recursion is sound HM (the sig is
                // the fixed point). Only the def's own INFERRED (pass-3) scheme
                // is skipped for self, so unannotated recursive helpers stay
                // monomorphic (a polymorphic self-instantiation would split
                // e.g. `SkyResult[any,any]` vs `SkyResult[any,[]any]`).
                if let Some(s) = self.world.value_sigs().get(&def) {
                    return self.instantiate_record_constructor(def, s);
                }
                if self.self_def == Some(def) {
                    return self.recursive_type.unwrap_or_else(|| self.uf.fresh_flex());
                }
                if let Some(s) = self.world.inferred_sigs().get(&def) {
                    if self.use_inferred {
                        return self.instantiate_sig(s, false);
                    }
                }
                // CHECK-ONLY precise combinator sig (audit #3). Consulted only on
                // the accept/reject-check path (`!use_inferred`) so the lowerer's
                // lenient wildcard behaviour — and hence Go emission — is
                // unchanged. Pins e.g. `List.map`'s result element from its arg.
                if !self.use_inferred {
                    if let Some(s) = self.world.check_sigs().get(&def) {
                        return self.instantiate_sig(s, false);
                    }
                    // Inferred app schemes are CHECK-only. Unit parameters and
                    // numeric quantifiers remain visible to every caller.
                    if let Some(s) = self.world.app_check_sigs().get(&def) {
                        return self.instantiate_sig(s, false);
                    }
                }
                self.uf.fresh_flex()
            }
            Res::Kernel { module, func } => {
                let key = (module.as_str().to_string(), func.as_str().to_string());
                // v0.27.0 qualified bounds, the kernel face (see `Res::Def`).
                if !self.use_inferred {
                    if let Some(s) = self.world.bound_kernel_sigs().get(&key) {
                        return self.instantiate_sig(s, true);
                    }
                }
                if let Some(s) = self.world.kernel_sigs().get(&key) {
                    // Zero-arg kernel-shim class (Limitation #7 family:
                    // `loadEnv`/`uuidV4`/`timeNow`/`Pure.*`): a kernel
                    // `() -> X` accepts a call with or without the unit, so
                    // relax leading `Unit` params to flex. Narrow — only
                    // affects Unit-first-param kernel sigs.
                    return self.instantiate_sig(s, true);
                }
                // CHECK-ONLY precise combinator sig for a bare prelude-qualified
                // `List.map` that stayed `Res::Kernel` (audit #3). Same
                // `!use_inferred` gate + `relax` symmetry as the kernel path.
                if !self.use_inferred {
                    if let Some(s) = self.world.check_kernel_sigs().get(&key) {
                        return self.instantiate_sig(s, true);
                    }
                }
                self.uf.fresh_flex()
            }
            Res::Ctor(cr) => {
                // Disambiguate same-named ctors by DefId first, then by name
                // (builtins Just/Ok/… live in the by-name table only).
                if let Some(s) = self.world.ctors_by_def().get(&cr.def) {
                    return self.instantiate_sig(s, false);
                }
                let name = self.db.def_loc(cr.def).map(|l| l.name.as_str().to_string());
                match name.and_then(|n| self.world.ctors().get(&n)) {
                    Some(s) => self.instantiate_sig(s, false),
                    None => self.uf.fresh_flex(),
                }
            }
            Res::Foreign { package, name } => self.foreign_ref(&package, &name),
            // The placeholder of a bind line is typed by its `Call` (the bind
            // arm of `infer_expr_inner`). Anywhere else it is a resolver bug.
            Res::BindAndThen => {
                self.errors.push(TypeError {
                    message: "internal compiler error: a bind line placeholder outside its \
                              bind line (docs/design/let-bind-lines.md §2)"
                        .to_string(),
                    span: self.cur_span,
                    code: "E2001",
                });
                self.uf.fresh_flex()
            }
            Res::Error => {
                self.unresolved_seen += 1;
                self.uf.fresh_flex()
            }
        }
    }

    /// Type a Go-FFI reference from its pinned signature (see the module doc's
    /// leniency contract). A leading `()` parameter relaxes exactly as a
    /// kernel's does (`relax_unit_arg_spine`), so `Uuid.newString ()` and a
    /// real-value unit slot both check.
    fn foreign_ref(&mut self, package: &Name, name: &Name) -> TyVarId {
        let key = (package.clone(), name.clone());
        if let Some(s) = self.ffi_schemes.get(&key) {
            let s = s.clone();
            return self.instantiate(&s);
        }
        let Some(sig) = self.db.ffi_fn(package.as_str(), name.as_str()) else {
            return self.uf.fresh_flex();
        };
        let mut scheme = crate::ffi_sig::scheme_for(&sig.sky_type, sig.arity).scheme;
        // [E2013]: each non-empty Go interface slot (`goi@…`) becomes a
        // variable with the "Go value" bound. The bound is part of the scheme,
        // so it survives a binding bound to a name (generalised, then copied at
        // every use) or passed to a higher-order function, which the
        // application scan (`ffi_iface::scan_body`) cannot see.
        if let Some(slots) = crate::ffi_sig::iface_params(&sig.sky_type, sig.arity) {
            scheme =
                crate::Scheme::generalize(crate::ffi_iface::bound_iface_slots(&scheme.ty, &slots));
        }
        let scheme = relax_unit_arg_spine(&scheme);
        self.ffi_schemes.insert(key, scheme.clone());
        self.instantiate(&scheme)
    }

    fn infer_binop(&mut self, op: &str, tl: TyVarId, tr: TyVarId) -> TyVarId {
        match op {
            // arithmetic `+ - *`: fully polymorphic `a -> a -> a`, matching the
            // oracle (which accepts `add "s" "t"`, `add True False` — its `+/-/*`
            // are unconstrained). Result = the (unified) operand type. A concrete
            // misuse still clashes at unify (`add "s" 1` → String vs Int). Poly
            // helpers whose operands stay `any` lower via rt.Add/Sub/Mul
            // (lower.rs `both_prim` gate), so an unannotated `add a b = a + b`
            // builds and runs at Int AND Float — closing the false-reject class
            // (`add 1.0 2.0`) the old `FlexSuper(Number)`+concretize model caused.
            //
            // v0.29.2: on the CHECK path the operands must be numbers, as in
            // Elm (`number -> number -> number`). A rigid `a` is refused
            // ("add the `number` bound"), so `f : a -> a; f x = x + x` no
            // longer compiles and then panics on `f "s"`; an unannotated
            // `add a b = a + b` exports `number -> number -> number`, so
            // `add 1.0 2.0` checks and `add "s" "t"` is refused. The lowering
            // path keeps the unconstrained form, so emitted Go does not change.
            "+" | "-" | "*" => {
                if self.use_inferred {
                    self.unify(tl, tr);
                    tl
                } else {
                    let n = self.uf.fresh(Content::FlexSuper(SuperType::Number));
                    self.unify(tl, n);
                    self.unify(tr, n);
                    n
                }
            }
            // division is Float-only (`Float -> Float -> Float`): the oracle
            // rejects integer division via `/` (use `//`). Concrete-Int literals
            // then make `5 / 2` clash (Int vs Float) with oracle parity, while
            // `5.0 / 2.0` and `divh x y = x / y ; divh 1.0 2.0` type as Float.
            "/" => {
                let f = self.con("Float", vec![]);
                self.unify(tl, f);
                self.unify(tr, f);
                self.con("Float", vec![])
            }
            // power `^`: `number -> number -> number`, the bound check-only like
            // `+ - *`. On the lowering path a `number` bound concretised to
            // `Int` for an unannotated `pw b e = b ^ e`, which then lowered with
            // `int` params and truncated a Float argument (v0.29.2). The
            // unconstrained operands lower to `rt.Pow`.
            "^" => {
                if self.use_inferred {
                    self.unify(tl, tr);
                    tl
                } else {
                    let n = self.uf.fresh(Content::FlexSuper(SuperType::Number));
                    self.unify(tl, n);
                    self.unify(tr, n);
                    n
                }
            }
            "//" | "%" => {
                let int = self.con("Int", vec![]);
                self.unify(tl, int);
                self.unify(tr, int);
                self.con("Int", vec![])
            }
            // appendable a => a -> a -> a
            "++" => {
                let a = self.uf.fresh(Content::FlexSuper(SuperType::Appendable));
                self.unify(tl, a);
                self.unify(tr, a);
                a
            }
            // cons: a -> List a -> List a
            "::" => {
                let list = self.con("List", vec![tl]);
                self.unify(tr, list);
                tr
            }
            // equality: a -> a -> Bool (lenient — no super-gate)
            "==" | "/=" => {
                self.unify(tl, tr);
                self.con("Bool", vec![])
            }
            // ordering: comparable -> comparable -> Bool (v0.27.0, C-11). The
            // operands must be comparable: `Green 2 < Red` orders by the
            // derived constructor order, a function has no order.
            "<" | ">" | "<=" | ">=" => {
                if self.use_inferred {
                    // Lowering path: bounds are check-only (see
                    // `Infer::fresh_for_name`).
                    self.unify(tl, tr);
                } else {
                    let c = self.uf.fresh(Content::FlexSuper(SuperType::Comparable));
                    self.unify(tl, c);
                    self.unify(tr, c);
                }
                self.con("Bool", vec![])
            }
            "&&" | "||" => {
                let boolt = self.con("Bool", vec![]);
                self.unify(tl, boolt);
                self.unify(tr, boolt);
                self.con("Bool", vec![])
            }
            // Pipes use the private synchronous fresh-result factory.
            // Ordinary Call's diagnostic prepass remains on its original path.
            "|>" | "<|" => {
                let (function, argument) = if op == "|>" { (tr, tl) } else { (tl, tr) };
                #[cfg(test)]
                if self.no_fast_paths {
                    let b = self.uf.fresh_flex();
                    let f = self.fun(argument, b);
                    self.unify(function, f);
                    return b;
                }
                let (result, outcome) = self.uf.unify_application(function, argument);
                self.finish_unify(outcome);
                result
            }
            // composition: (a->b) >> (b->c) => a->c  ; (b->c) << (a->b) => a->c
            ">>" => {
                let (a, b, c) = (
                    self.uf.fresh_flex(),
                    self.uf.fresh_flex(),
                    self.uf.fresh_flex(),
                );
                let ab = self.fun(a, b);
                let bc = self.fun(b, c);
                self.unify(tl, ab);
                self.unify(tr, bc);
                self.fun(a, c)
            }
            "<<" => {
                let (a, b, c) = (
                    self.uf.fresh_flex(),
                    self.uf.fresh_flex(),
                    self.uf.fresh_flex(),
                );
                let bc = self.fun(b, c);
                let ab = self.fun(a, b);
                self.unify(tl, bc);
                self.unify(tr, ab);
                self.fun(a, c)
            }
            _ => self.uf.fresh_flex(),
        }
    }

    // ---- patterns -------------------------------------------------------

    /// Type a pattern, returning a fresh var for its type (used for lambda /
    /// function-let params: no external expected type).
    fn infer_pat_fresh(&mut self, body: &Body, p: PatId) -> TyVarId {
        let v = self.uf.fresh_flex();
        self.infer_pat_against(body, p, v);
        v
    }

    /// Type a pattern against an expected type var, binding its locals.
    fn infer_pat_against(&mut self, body: &Body, p: PatId, expected: TyVarId) {
        match &body.pats[p] {
            Pattern::Anything => {}
            Pattern::Var(id) => {
                let id = *id;
                self.locals.insert(id, expected);
                if self.record_exprs {
                    self.record_local_type(id, expected);
                }
            }
            Pattern::Unit => {
                let u = self.uf.fresh(Content::Structure(FlatTy::Unit));
                self.unify(expected, u);
            }
            Pattern::Bool(_) => {
                let b = self.con("Bool", vec![]);
                self.unify(expected, b);
            }
            Pattern::Int(_) => {
                // Concrete `Int` — see `Expr::Int` (Sky separates Int/Float).
                let n = self.con("Int", vec![]);
                self.unify(expected, n);
            }
            Pattern::Float(_) => {
                let f = self.con("Float", vec![]);
                self.unify(expected, f);
            }
            Pattern::Str(_) => {
                let s = self.con("String", vec![]);
                self.unify(expected, s);
            }
            Pattern::Chr(_) => {
                let c = self.con("Char", vec![]);
                self.unify(expected, c);
            }
            Pattern::Record(binders) => {
                let mut map = std::collections::BTreeMap::new();
                for (n, id) in binders {
                    let fv = self.uf.fresh_flex();
                    self.locals.insert(*id, fv);
                    if self.record_exprs {
                        self.record_local_type(*id, fv);
                    }
                    map.insert(n.clone(), fv);
                }
                let row = self.uf.fresh_flex();
                let rec = self
                    .uf
                    .fresh(Content::Structure(FlatTy::Record(map, Some(row))));
                self.unify(expected, rec);
            }
            Pattern::Alias(inner, id) => {
                let inner = *inner;
                let id = *id;
                self.locals.insert(id, expected);
                if self.record_exprs {
                    self.record_local_type(id, expected);
                }
                self.infer_pat_against(body, inner, expected);
            }
            Pattern::Tuple(pats) => {
                let vs: Vec<TyVarId> = pats.iter().map(|_| self.uf.fresh_flex()).collect();
                let pats: Vec<PatId> = pats.clone();
                let tup = self.uf.fresh(Content::Structure(FlatTy::Tuple(vs.clone())));
                self.unify(expected, tup);
                for (pat, v) in pats.iter().zip(vs) {
                    self.infer_pat_against(body, *pat, v);
                }
            }
            Pattern::List(pats) => {
                let elem = self.uf.fresh_flex();
                let list = self.con("List", vec![elem]);
                self.unify(expected, list);
                let pats: Vec<PatId> = pats.clone();
                for pat in pats {
                    self.infer_pat_against(body, pat, elem);
                }
            }
            Pattern::Cons(head, tail) => {
                let (head, tail) = (*head, *tail);
                let elem = self.uf.fresh_flex();
                let list = self.con("List", vec![elem]);
                self.unify(expected, list);
                self.infer_pat_against(body, head, elem);
                let list2 = self.con("List", vec![elem]);
                self.infer_pat_against(body, tail, list2);
            }
            Pattern::Ctor { ctor, name, args } => {
                let args: Vec<PatId> = args.clone();
                let cname = name.as_str().to_string();
                let by_def = ctor
                    .as_ref()
                    .and_then(|cr| self.world.ctors_by_def().get(&cr.def));
                // instantiate the ctor scheme: peel args, unify result w/ expected.
                // A pattern that gives a constructor the wrong number of
                // sub-patterns is an arity error AT THE PATTERN, naming the
                // constructor and both counts. Peeling the extra arguments off
                // the constructor's type instead reported a type mismatch at the
                // `case` head (`Result _ _` vs `a -> b`) that did not say which
                // pattern was wrong or why.
                let declared = ctor.as_ref().map(|cr| cr.arity as usize);
                if let (Some(n), Some(scheme)) = (
                    declared.filter(|&n| n != args.len()),
                    by_def.or_else(|| self.world.ctors().get(&cname)),
                ) {
                    let given = args.len();
                    let plural = |k: usize| if k == 1 { "argument" } else { "arguments" };
                    self.errors.push(TypeError {
                        message: format!(
                            "The constructor `{cname}` takes {n} {}, but this pattern gives it \
                             {given}. Write one sub-pattern per argument (use `_` for one you \
                             do not need).",
                            plural(n)
                        ),
                        span: body.pat_span(p).or(self.cur_span),
                        code: "E2007",
                    });
                    let mut cur = self.instantiate_sig(scheme, false);
                    for _ in 0..n {
                        let a = self.uf.fresh_flex();
                        let r = self.uf.fresh_flex();
                        let want = self.fun(a, r);
                        self.unify(cur, want);
                        cur = r;
                    }
                    self.unify(cur, expected);
                    for pat in &args {
                        let _ = self.infer_pat_fresh(body, *pat);
                    }
                    return;
                }
                if let Some(scheme) = by_def.or_else(|| self.world.ctors().get(&cname)) {
                    let mut cur = self.instantiate_sig(scheme, false);
                    let mut arg_vars = Vec::new();
                    for _ in &args {
                        let a = self.uf.fresh_flex();
                        let r = self.uf.fresh_flex();
                        let want = self.fun(a, r);
                        self.unify(cur, want);
                        arg_vars.push(a);
                        cur = r;
                    }
                    self.unify(cur, expected);
                    for (pat, av) in args.iter().zip(arg_vars) {
                        self.infer_pat_against(body, *pat, av);
                    }
                } else {
                    // unknown ctor — type args leniently, no result constraint.
                    for pat in &args {
                        let _ = self.infer_pat_fresh(body, *pat);
                    }
                }
            }
            Pattern::Error => {}
        }
    }

    // ---- helpers --------------------------------------------------------

    fn con(&mut self, name: &str, args: Vec<TyVarId>) -> TyVarId {
        self.uf
            .fresh(Content::Structure(FlatTy::App(Name::new(name), args)))
    }

    fn fun(&mut self, from: TyVarId, to: TyVarId) -> TyVarId {
        self.uf.fresh(Content::Structure(FlatTy::Fun(from, to)))
    }

    // ---- instantiation (doc 06 §"Generalisation & instantiation") -------

    fn instantiate_record_constructor(&mut self, def: DefId, s: SchemeView<'_>) -> TyVarId {
        #[cfg(test)]
        if self.no_fast_paths || self.no_ground_constructor {
            return self.instantiate_sig(s, false);
        }
        if !s.vars().is_empty()
            || !matches!(s.ty().node(), TyNode::Fun(..))
            || !self.world.is_record_constructor(self.db, def)
        {
            return self.instantiate_sig(s, false);
        }
        #[cfg(test)]
        let owned = self.owned_schemes;
        #[cfg(not(test))]
        let owned = false;
        let shape = match self.ground_constructors.get(&def) {
            Some(shape) => shape.clone(),
            None => {
                let shape = if owned {
                    self.shapes.borrow_mut().interner().from_ty(&s.to_ty())
                } else {
                    let mut cache = self.shapes.borrow_mut();
                    cache.from_sig(s.ty(), &mut self.ground_sig_subtrees)
                };
                self.ground_constructors.insert(def, shape.clone());
                shape
            }
        };
        match shape {
            Some(shape) => self.fresh_ground_instance(shape),
            None => self.instantiate_sig(s, false),
        }
    }

    /// Instantiate a declared scheme read from the world's store (#350 P2c).
    /// `relax` relaxes each `()` parameter of the function spine to a fresh
    /// variable, as [`relax_unit_arg_spine`] does to an owned kernel scheme.
    /// The variables are allocated in exactly the order [`Infer::instantiate`]
    /// of the owned rebuild allocates them, so the run is the same run.
    pub(crate) fn instantiate_sig(&mut self, s: SchemeView<'_>, relax: bool) -> TyVarId {
        #[cfg(test)]
        if self.owned_schemes {
            let s = s.to_scheme();
            let s = if relax { relax_unit_arg_spine(&s) } else { s };
            return self.instantiate(&s);
        }
        let mut sub = self.instantiate_vars(s.vars());
        // The spine levels, from the top, down to the last `()` parameter:
        // relaxed, so none of them is ground.
        let relaxed = if relax {
            relaxed_spine_levels(s.ty())
        } else {
            0
        };
        self.sig_to_var(s.ty(), &mut sub, relaxed)
    }

    /// The fresh variable of each quantifier of a scheme, keyed by name
    /// (`any` is fresh per occurrence, never here), and the numeric
    /// quantifiers recorded for the reference being typed.
    fn instantiate_vars(&mut self, vars: &[Name]) -> HashMap<String, TyVarId> {
        let mut sub: HashMap<String, TyVarId> = HashMap::new();
        for v in vars {
            if v.as_str() == "any" {
                continue; // per-occurrence: never shared (Instantiate.hs:43)
            }
            let fresh = self.fresh_for_name(v.as_str());
            sub.insert(v.as_str().to_string(), fresh);
        }
        if let Some(raw) = &mut self.numeric {
            if let Some(e) = raw.reference {
                let args = vars
                    .iter()
                    .filter(|n| crate::numeric::numeric_name(n.as_str()))
                    .filter_map(|n| sub.get(n.as_str()).copied())
                    .collect::<Vec<_>>();
                if !args.is_empty() {
                    raw.arguments.insert(e, args);
                }
            }
        }
        sub
    }

    pub(crate) fn instantiate(&mut self, s: &Scheme) -> TyVarId {
        let mut sub = self.instantiate_vars(&s.vars);
        self.ty_to_var(&s.ty, &mut sub)
    }

    /// [`Infer::ty_to_var`] of the type a declaration store holds at `v`
    /// (#350 P2c): the same walk, node for node, without an owned copy. A
    /// shared sub-tree is walked once per occurrence (its variables and its
    /// `any`s are fresh per occurrence); only a ground sub-tree is cached, as
    /// one descriptor. `relaxed` counts the function-spine levels left whose
    /// `()` parameter is relaxed to a fresh variable (`instantiate_sig`).
    fn sig_to_var(
        &mut self,
        v: SigView<'_>,
        sub: &mut HashMap<String, TyVarId>,
        relaxed: usize,
    ) -> TyVarId {
        if self.over_budget() {
            return self.uf.fresh(Content::Error);
        }
        base::ensure_stack(|| {
            // A relaxed spine level holds a variable, so it is not ground.
            let ground = if relaxed > 0 { 0 } else { v.ground() as usize };
            if ground >= 2 && self.freezes_ground_subtrees() {
                return self.fresh_ground_sig_subtree(v, ground);
            }
            match v.node() {
                TyNode::Var(n) => {
                    if n.as_str() == "any" {
                        // wildcard: a fresh var at EVERY occurrence (buildEnv).
                        return self.uf.fresh_flex();
                    }
                    if let Some(&tv) = sub.get(n.as_str()) {
                        tv
                    } else {
                        let tv = self.fresh_for_name(n.as_str());
                        sub.insert(n.as_str().to_string(), tv);
                        tv
                    }
                }
                TyNode::Fun(a, b) => {
                    let (a, b) = (v.at(*a), v.at(*b));
                    let va = if relaxed > 0 && matches!(a.node(), TyNode::Unit) {
                        // `relax_unit_arg_spine` names it `__unitrelax<n>`, a
                        // name no bound spells: a plain fresh variable.
                        self.uf.fresh_flex()
                    } else {
                        self.sig_to_var(a, sub, 0)
                    };
                    let vb = self.sig_to_var(b, sub, relaxed.saturating_sub(1));
                    self.fun(va, vb)
                }
                TyNode::App(name, args) => {
                    let vs: Vec<TyVarId> = args
                        .iter()
                        .map(|a| self.sig_to_var(v.at(*a), sub, 0))
                        .collect();
                    self.uf
                        .fresh(Content::Structure(FlatTy::App(name.clone(), vs)))
                }
                TyNode::Tuple(xs) => {
                    let vs: Vec<TyVarId> = xs
                        .iter()
                        .map(|x| self.sig_to_var(v.at(*x), sub, 0))
                        .collect();
                    self.uf.fresh(Content::Structure(FlatTy::Tuple(vs)))
                }
                TyNode::Record(fields, ext) => {
                    // Fields in stored (declaration) order, as the owned walk.
                    let mut map = std::collections::BTreeMap::new();
                    for (n, t) in fields.iter() {
                        let tv = self.sig_to_var(v.at(*t), sub, 0);
                        map.insert(n.clone(), tv);
                    }
                    let ext_var = ext.as_ref().map(|e| {
                        if e.as_str() == "any" {
                            self.uf.fresh_flex()
                        } else if let Some(&tv) = sub.get(e.as_str()) {
                            tv
                        } else {
                            let tv = self.fresh_for_name(e.as_str());
                            sub.insert(e.as_str().to_string(), tv);
                            tv
                        }
                    });
                    self.uf
                        .fresh(Content::Structure(FlatTy::Record(map, ext_var)))
                }
                TyNode::Unit => self.uf.fresh(Content::Structure(FlatTy::Unit)),
                TyNode::Error => self.uf.fresh(Content::Error),
            }
        })
    }

    /// [`Infer::fresh_ground_subtree`] of a store node: one frozen descriptor
    /// instance, the descriptor built once per node per run.
    fn fresh_ground_sig_subtree(&mut self, v: SigView<'_>, ground: usize) -> TyVarId {
        let shape = {
            let mut cache = self.shapes.borrow_mut();
            cache.from_sig(v, &mut self.ground_sig_subtrees)
        };
        let Some(shape) = shape else {
            // Only a node whose expansion passes `usize` (an alias chain
            // doubling 64 times): too large, never a panic.
            return self.ground_too_large(usize::MAX);
        };
        // The store saturates a count past `u32::MAX`.
        debug_assert!(
            ground == u32::MAX as usize || shape.len() == ground,
            "a ground descriptor has the tree node count of its node"
        );
        self.fresh_ground_instance(shape)
    }

    /// One frozen instance of `shape`, or, when it is larger than the
    /// union-find takes ([`crate::unify::MAX_GROUND_NODES`]), a diagnostic
    /// and the error type (#350 C2: never a panic).
    fn fresh_ground_instance(
        &mut self,
        shape: std::sync::Arc<crate::unify::GroundShape>,
    ) -> TyVarId {
        let nodes = shape.len();
        match self.uf.try_fresh_ground(shape) {
            Some(v) => v,
            None => self.ground_too_large(nodes),
        }
    }

    /// The diagnostic of a ground type too large to check, and the error
    /// type in its place.
    fn ground_too_large(&mut self, nodes: usize) -> TyVarId {
        let size = if nodes == usize::MAX {
            "more nodes than can be counted".to_string()
        } else {
            format!("{nodes} nodes")
        };
        self.errors.push(TypeError {
            message: format!(
                "This type is too large to check: written out, it has {size}, and the \
                 limit is {} nodes. A chain of type aliases in which each alias uses the \
                 one before it more than once doubles the type at each step. Shorten the \
                 chain, or make a step a custom type (`type Pair = Pair T T`), which is \
                 not expanded. See docs/errors/E2001-type-too-large.md",
                crate::unify::MAX_GROUND_NODES
            ),
            span: self.cur_span,
            code: "E2001",
        });
        self.uf.fresh(Content::Error)
    }

    /// A fresh variable for a quantifier named `name`: bounded when the name
    /// spells a bound (`comparable`, `number`, `appendable`, `compappend`,
    /// `encodable`, and the unifier's own `comparable12`), else plain. This is
    /// how a bound survives a scheme (v0.27.0 qualified bounds).
    ///
    /// Bounds are a CHECK-only concept: the lowering path (`use_inferred`)
    /// never mints one, so its per-expression types, and hence Go emission,
    /// are exactly what they were before bounds were qualified.
    pub(crate) fn fresh_for_name(&mut self, name: &str) -> TyVarId {
        if self.use_inferred {
            return self.uf.fresh_flex();
        }
        match SuperType::from_var_name(name) {
            Some(b) => self.uf.fresh(Content::FlexSuper(b)),
            None => self.uf.fresh_flex(),
        }
    }

    fn ty_to_var(&mut self, ty: &Ty, sub: &mut HashMap<String, TyVarId>) -> TyVarId {
        let mask = ground_mask(ty);
        let mut at = 0;
        let v = self.ty_to_var_at(ty, sub, &mask, &mut at);
        debug_assert_eq!(at, mask.len());
        v
    }

    /// Are maximal ground sub-trees frozen (#350)? Off only in the test
    /// reference and with every fast path off.
    fn freezes_ground_subtrees(&self) -> bool {
        #[cfg(test)]
        if self.no_ground_subtrees || self.no_fast_paths {
            return false;
        }
        true
    }

    /// The ground sub-tree `ty` (a `ground_mask` entry of at least two nodes)
    /// as ONE frozen descriptor instance (#350, cause 1). The union-find gives
    /// its nodes the dense ids, in postorder, that the node-by-node build
    /// gives them, and stores them without their content: a node is thawed
    /// one level at a time only when something reads or rewrites it
    /// (`UnionFind::materialize_ground`).
    fn fresh_ground_subtree(&mut self, ty: &Ty) -> TyVarId {
        // Hash-consed on (head, children's identity): no key clone of `ty`
        // (#350 C2).
        // `ground_mask` marked it ground, so only a size past `usize` refuses.
        let Some(shape) = self.shapes.borrow_mut().interner().from_ty(ty) else {
            return self.ground_too_large(usize::MAX);
        };
        debug_assert_eq!(
            shape.len(),
            count_nodes(ty),
            "a ground descriptor has the shape of its type"
        );
        self.fresh_ground_instance(shape)
    }

    /// [`Infer::ty_to_var`] at the pre-order position `at` of `mask`
    /// ([`ground_mask`] of the top type). A maximal ground sub-tree of two or
    /// more nodes is one frozen instance; every other node is built as before.
    fn ty_to_var_at(
        &mut self,
        ty: &Ty,
        sub: &mut HashMap<String, TyVarId>,
        mask: &[u32],
        at: &mut usize,
    ) -> TyVarId {
        // One level per level of the tree it walks: grow the stack on demand.
        base::ensure_stack(|| {
            let ground = mask[*at] as usize;
            if ground >= 2 && self.freezes_ground_subtrees() {
                *at += ground;
                return self.fresh_ground_subtree(ty);
            }
            *at += 1;
            match ty {
                Ty::Var(n) => {
                    if n.as_str() == "any" {
                        // wildcard: a fresh var at EVERY occurrence (buildEnv).
                        return self.uf.fresh_flex();
                    }
                    if let Some(&v) = sub.get(n.as_str()) {
                        v
                    } else {
                        let v = self.fresh_for_name(n.as_str());
                        sub.insert(n.as_str().to_string(), v);
                        v
                    }
                }
                Ty::Fun(a, b) => {
                    let va = self.ty_to_var_at(a, sub, mask, at);
                    let vb = self.ty_to_var_at(b, sub, mask, at);
                    self.fun(va, vb)
                }
                Ty::App(name, args) => {
                    let vs: Vec<TyVarId> = args
                        .iter()
                        .map(|a| self.ty_to_var_at(a, sub, mask, at))
                        .collect();
                    self.uf
                        .fresh(Content::Structure(FlatTy::App(name.clone(), vs)))
                }
                Ty::Tuple(xs) => {
                    let vs: Vec<TyVarId> = xs
                        .iter()
                        .map(|x| self.ty_to_var_at(x, sub, mask, at))
                        .collect();
                    self.uf.fresh(Content::Structure(FlatTy::Tuple(vs)))
                }
                Ty::Record(fields, ext) => {
                    let mut map = std::collections::BTreeMap::new();
                    for (n, t) in fields {
                        let v = self.ty_to_var_at(t, sub, mask, at);
                        map.insert(n.clone(), v);
                    }
                    let ext_var = ext.as_ref().map(|e| {
                        if e.as_str() == "any" {
                            self.uf.fresh_flex()
                        } else if let Some(&v) = sub.get(e.as_str()) {
                            v
                        } else {
                            let v = self.fresh_for_name(e.as_str());
                            sub.insert(e.as_str().to_string(), v);
                            v
                        }
                    });
                    self.uf
                        .fresh(Content::Structure(FlatTy::Record(map, ext_var)))
                }
                Ty::Unit => self.uf.fresh(Content::Structure(FlatTy::Unit)),
                Ty::Error => self.uf.fresh(Content::Error),
            }
        })
    }

    // ---- read-back (variableToType, Solve.hs:1428) ----------------------

    pub fn read_back(&mut self, v: TyVarId) -> Ty {
        let mut seen = std::collections::HashSet::new();
        self.read_back_seen(v, &mut seen, false, false)
    }

    /// Read-back for scheme generation: every unbound flex/super var becomes a
    /// *distinct* quantifier `t<repr>` (super-constraints are dropped — lenient,
    /// accept-more). This avoids (a) `Number → App("number")` unifying wrongly
    /// against `Int`/`Float`, and (b) two independent `comparable`/`appendable`
    /// vars collapsing onto one shared name and over-constraining the scheme.
    ///
    /// `concretize_super` opts into the ORACLE's read-back semantics for an
    /// unresolved `Number` super: it DEFAULTS TO CONCRETE `Int`
    /// (`Sky/Type/Solve.hs:1457`) rather than dropping to a fresh quantifier.
    /// This is used ONLY on the checker's `app_check_sigs` channel so an
    /// unannotated numeric helper (`mkBadge n = { lvl = n + 1 }`) infers a
    /// MONOMORPHIC `Int -> {…}` and no longer escapes the F1c monomorphism
    /// filter — matching the oracle, which rejects `mkBadge "s"`. The
    /// `inferred_sigs` channel (consumed by the lowerer) passes `false` so
    /// emitted Go stays byte-identical. Only `Number` has an unambiguous
    /// single concrete default; `Comparable`/`Appendable`/`CompAppend` keep the
    /// drop-to-quantifier behaviour even under `concretize_super`.
    pub(crate) fn read_back_scheme(&mut self, v: TyVarId, concretize_super: bool) -> Ty {
        let mut seen = std::collections::HashSet::new();
        self.read_back_seen(v, &mut seen, true, concretize_super)
    }

    fn read_back_seen(
        &mut self,
        v: TyVarId,
        seen: &mut std::collections::HashSet<TyVarId>,
        scheme: bool,
        concretize_super: bool,
    ) -> Ty {
        // A type is as deep as a curried constructor's arity (one arrow per field of
        // a record constructor): grow the stack on demand rather than overflow it.
        base::ensure_stack(|| self.read_back_seen_guarded(v, seen, scheme, concretize_super))
    }

    fn read_back_seen_guarded(
        &mut self,
        v: TyVarId,
        seen: &mut std::collections::HashSet<TyVarId>,
        scheme: bool,
        concretize_super: bool,
    ) -> Ty {
        crate::counters::READBACK_NODES.bump();
        if self.over_budget() {
            return Ty::Error;
        }
        let r = self.uf.find(v);
        // A frozen ground node reads straight from its descriptor (#350 1d).
        if let Some(shape) = self.uf.frozen_root(r) {
            return shape.to_ty();
        }
        if !seen.insert(r) {
            return Ty::Error; // cycle guard (anyEquivSeen, Solve.hs:1449)
        }
        let out = match self.uf.content(r) {
            Content::Flex => Ty::Var(Name::new(&format!("t{}", r.0))),
            Content::Rigid(n) => Ty::Var(n),
            // Oracle-faithful concrete default: unresolved `Number` super reads
            // back as concrete `Int` (Solve.hs:1457) on the concretize channel.
            // `Int` (not `App("number")`) so a `Number` bound still admits valid
            // `Int` uses at call sites.
            // An integer literal nothing resolved is an `Int` (v0.29.2).
            Content::FlexSuper(b) if b.has(SuperType::IntLit) => Ty::app("Int", vec![]),
            // An annotation's `number` variable on the lowering path stays the
            // generic type variable it is (`SuperType::NumVar`).
            Content::FlexSuper(b) if b.has(SuperType::NumVar) => Ty::var("number"),
            Content::FlexSuper(b) if scheme && concretize_super && b.has(SuperType::Number) => {
                Ty::app("Int", vec![])
            }
            // v0.27.0 qualified bounds: a bounded quantifier is spelt with its
            // bound (`comparable12`), so instantiating the scheme restores it
            // (`Infer::fresh_for_name`). Distinct roots stay distinct names.
            Content::FlexSuper(b) if scheme => Ty::Var(Name::new(&format!("{}{}", b.label(), r.0))),
            // Expression-level read-back (the lowerer's table): unchanged from
            // before bounds were qualified, so Go emission is byte-identical.
            // `Comparable`/`Encodable` alone read back as the plain variable
            // they were before `<` and `Codec.auto` carried a bound.
            Content::FlexSuper(b) if b.has(SuperType::Number) => Ty::app("number", vec![]),
            Content::FlexSuper(b) if b.has(SuperType::Appendable) => Ty::var("appendable"),
            Content::FlexSuper(_) => Ty::Var(Name::new(&format!("t{}", r.0))),
            Content::Error => Ty::Error,
            Content::Structure(ft) => match ft {
                FlatTy::App(name, args) => Ty::App(
                    name,
                    args.into_iter()
                        .map(|a| self.read_back_seen(a, seen, scheme, concretize_super))
                        .collect(),
                ),
                FlatTy::Fun(a, b) => Ty::Fun(
                    Box::new(self.read_back_seen(a, seen, scheme, concretize_super)),
                    Box::new(self.read_back_seen(b, seen, scheme, concretize_super)),
                ),
                FlatTy::Tuple(xs) => Ty::Tuple(
                    xs.into_iter()
                        .map(|x| self.read_back_seen(x, seen, scheme, concretize_super))
                        .collect(),
                ),
                FlatTy::Unit => Ty::Unit,
                FlatTy::Record(fs, ext) => {
                    // Flatten any resolved-Record extension before reading back.
                    // A generalised row-poly result (`bump {name, age}` yields
                    // `{age | {name}}` where the ext var has bound to
                    // `Record({name})`) must read back as the closed `{age,
                    // name}` — dropping the ext (the pre-fix behaviour) silently
                    // lost every row-carried field, closing the scheme to its
                    // literal fields only. See `UnionFind::normalize_record`.
                    let (fs, ext) = self.uf.normalize_record(fs, ext);
                    let mut fields: Vec<(Name, Ty)> = fs
                        .into_iter()
                        .map(|(n, t)| (n, self.read_back_seen(t, seen, scheme, concretize_super)))
                        .collect();
                    fields.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
                    let ext_name = ext.and_then(|e| match self.uf.content(e) {
                        Content::Flex => Some(Name::new(&format!("r{}", self.uf.find(e).0))),
                        // A bounded row (an open record passed to `Codec.auto`)
                        // keeps its bound in a scheme.
                        Content::FlexSuper(b) if scheme => {
                            Some(Name::new(&format!("{}{}", b.label(), self.uf.find(e).0)))
                        }
                        Content::FlexSuper(_) => {
                            Some(Name::new(&format!("r{}", self.uf.find(e).0)))
                        }
                        _ => None,
                    });
                    Ty::Record(fields, ext_name)
                }
            },
        };
        seen.remove(&r);
        out
    }

    /// Read `v` back straight into the drain's table. The value stored is the
    /// one [`Infer::read_back`] returns for `v` (`TyTable::get` of the result
    /// equals `read_back(v)`), without building an owned tree.
    ///
    /// A top-level read of a union-find root already read in this drain is a
    /// memo hit. The memo holds only UNTAINTED results (see
    /// [`Infer::read_back_into`]), so a hit is exactly the value a fresh read
    /// would produce.
    pub(crate) fn read_back_ref(&mut self, v: TyVarId, sink: &mut ReadBackSink) -> TyRef {
        let r = self.uf.find(v);
        if let Some(&t) = sink.memo.get(&r) {
            return t;
        }
        let mut seen = std::collections::HashSet::new();
        let (t, tainted) = self.read_back_into(v, &mut seen, sink);
        if !tainted {
            sink.memo.insert(r, t);
        }
        t
    }

    /// [`Infer::read_back_seen`] (expression-level: `scheme = false`), writing
    /// nodes into `sink` instead of building a `Ty`. Returns the node and
    /// whether the read was TAINTED: a frame is tainted when it, or any frame
    /// below it, met the cycle guard (a root already on `seen`, read back as
    /// `Error`). A tainted value depends on the path that reached it — the same
    /// root read from elsewhere can come back different — so it is never
    /// memoised. An untainted value never met a node on its own path, so it is
    /// on no cycle, and reading its root again from any other path visits the
    /// same nodes and builds the same value.
    fn read_back_into(
        &mut self,
        v: TyVarId,
        seen: &mut std::collections::HashSet<TyVarId>,
        sink: &mut ReadBackSink,
    ) -> (TyRef, bool) {
        // A type is as deep as a curried constructor's arity (one arrow per field of
        // a record constructor): grow the stack on demand rather than overflow it.
        base::ensure_stack(|| self.read_back_into_guarded(v, seen, sink))
    }

    fn read_back_into_guarded(
        &mut self,
        v: TyVarId,
        seen: &mut std::collections::HashSet<TyVarId>,
        sink: &mut ReadBackSink,
    ) -> (TyRef, bool) {
        crate::counters::READBACK_NODES.bump();
        sink.frames += 1;
        if self.over_budget() {
            // Tainted, so the cut-short value is never memoised.
            return (sink.target().intern_node(TyNode::Error), true);
        }
        let r = self.uf.find(v);
        if seen.contains(&r) {
            // cycle guard (anyEquivSeen, Solve.hs:1449)
            return (sink.target().intern_node(TyNode::Error), true);
        }
        if sink.share_subroots {
            if let Some(&t) = sink.memo.get(&r) {
                return (t, false);
            }
        }
        // A frozen ground node reads straight from its descriptor (#350 1d):
        // no cycle, so never tainted.
        if let Some(shape) = self.uf.frozen_root(r) {
            let t = sink.target().intern_shape(shape);
            if sink.share_subroots {
                sink.memo.insert(r, t);
            }
            return (t, false);
        }
        seen.insert(r);
        let mut tainted = false;
        let node = match self.uf.content(r) {
            Content::Flex => TyNode::Var(Name::new(&format!("t{}", r.0))),
            Content::Rigid(n) => TyNode::Var(n),
            // An integer literal nothing resolved is an `Int` (v0.29.2).
            Content::FlexSuper(b) if b.has(SuperType::IntLit) => {
                TyNode::App(Name::new("Int"), Box::new([]))
            }
            Content::FlexSuper(b) if b.has(SuperType::NumVar) => TyNode::Var(Name::new("number")),
            Content::FlexSuper(b) if b.has(SuperType::Number) => {
                TyNode::App(Name::new("number"), Box::new([]))
            }
            Content::FlexSuper(b) if b.has(SuperType::Appendable) => {
                TyNode::Var(Name::new("appendable"))
            }
            Content::FlexSuper(_) => TyNode::Var(Name::new(&format!("t{}", r.0))),
            Content::Error => TyNode::Error,
            Content::Structure(ft) => match ft {
                FlatTy::App(name, args) => {
                    let mut refs = Vec::with_capacity(args.len());
                    for a in args {
                        let (t, ta) = self.read_back_into(a, seen, sink);
                        tainted |= ta;
                        refs.push(t);
                    }
                    TyNode::App(name, refs.into_boxed_slice())
                }
                FlatTy::Fun(a, b) => {
                    let (ta, xa) = self.read_back_into(a, seen, sink);
                    let (tb, xb) = self.read_back_into(b, seen, sink);
                    tainted |= xa | xb;
                    TyNode::Fun(ta, tb)
                }
                FlatTy::Tuple(xs) => {
                    let mut refs = Vec::with_capacity(xs.len());
                    for x in xs {
                        let (t, tx) = self.read_back_into(x, seen, sink);
                        tainted |= tx;
                        refs.push(t);
                    }
                    TyNode::Tuple(refs.into_boxed_slice())
                }
                FlatTy::Unit => TyNode::Unit,
                FlatTy::Record(fs, ext) => {
                    // As `read_back_seen`: flatten a resolved-record extension,
                    // read the fields in map order, then sort by name.
                    let (fs, ext) = self.uf.normalize_record(fs, ext);
                    let mut fields: Vec<(Name, TyRef)> = Vec::with_capacity(fs.len());
                    for (n, t) in fs {
                        let (tr, tt) = self.read_back_into(t, seen, sink);
                        tainted |= tt;
                        fields.push((n, tr));
                    }
                    fields.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
                    let ext_name = ext.and_then(|e| match self.uf.content(e) {
                        Content::Flex | Content::FlexSuper(_) => {
                            Some(Name::new(&format!("r{}", self.uf.find(e).0)))
                        }
                        _ => None,
                    });
                    TyNode::Record(fields.into_boxed_slice(), ext_name)
                }
            },
        };
        seen.remove(&r);
        let t = sink.target().intern_node(node);
        if sink.share_subroots && !tainted {
            sink.memo.insert(r, t);
        }
        (t, tainted)
    }
}

/// One def's recorded types as references into a [`ReadBackTarget`]
/// ([`Infer::infer_def_into`]).
#[derive(Default)]
pub(crate) struct StagedTables {
    pub(crate) result: Option<TyRef>,
    pub(crate) signature: Option<TyRef>,
    pub(crate) exprs: HashMap<ExprId, TyRef>,
    pub(crate) locals: HashMap<LocalId, TyRef>,
}

/// One def's recorded types, read back into one hash-consed table: what
/// [`crate::BodyTypes`] is built from.
#[derive(Default)]
pub(crate) struct TypedTables {
    pub(crate) result: Option<TyRef>,
    pub(crate) signature: Option<TyRef>,
    pub(crate) exprs: HashMap<ExprId, TyRef>,
    pub(crate) locals: HashMap<LocalId, TyRef>,
    pub(crate) table: TyTable,
}

/// A table being built by read-back drains, and the ground descriptors
/// already interned into it (#350 C3).
///
/// A drain of one def writes into the target it is given: a fresh one for a
/// def whose table is kept on its own (the `infer` memo, a tooling table),
/// the one target of a one-shot lowering ([`crate::BodyTableIntake`]), or the
/// one target of a check's recorded tables. A frozen ground sub-tree (the
/// `Model` of every whole-model def) is interned once per target, not once
/// per read: its reference is kept by descriptor ([`InternedShapes`], which
/// holds each descriptor so its address is never reused). A descriptor is
/// immutable, so that reference is the one a fresh walk gives, and the
/// numbering of the table is the one a walk without the memo gives.
pub(crate) struct ReadBackTarget {
    builder: TyTableBuilder,
    shapes: crate::unify::InternedShapes,
}

impl ReadBackTarget {
    pub(crate) fn new() -> Self {
        ReadBackTarget {
            builder: TyTableBuilder::new(),
            shapes: Default::default(),
        }
    }

    /// Intern one node whose children are already in this target.
    pub(crate) fn intern_node(&mut self, node: TyNode) -> TyRef {
        self.builder.intern_node(node)
    }

    /// Intern an owned type (tests).
    #[cfg(test)]
    pub(crate) fn intern_owned_for_test(&mut self, t: &Ty) -> TyRef {
        self.builder.intern(t)
    }

    /// The reference of a frozen ground sub-tree, interned once per target.
    fn intern_shape(&mut self, shape: &std::sync::Arc<crate::unify::GroundShape>) -> TyRef {
        shape.intern_memo(&mut self.builder, &mut self.shapes)
    }

    /// The nodes stored so far, readable while the target is still written.
    pub(crate) fn table(&self) -> &TyTable {
        self.builder.table()
    }

    /// Rebuild the owned type at `r`.
    pub(crate) fn get(&self, r: TyRef) -> Ty {
        self.builder.get(r)
    }

    pub(crate) fn finish(self) -> TyTable {
        self.builder.finish()
    }
}

/// The state of ONE read-back drain: the target it writes into and the memo
/// of union-find roots already read into it. It is created at the start of a
/// drain (`infer_def_tables`, the checker's recorded table) and dropped at its
/// end, never stored on [`Infer`]: an earlier read-back (the arity gate, the
/// value restriction, `collapse_let_poly`) runs before later unifications and
/// must not be served from, or feed, a memo (B3). The root memo is keyed by
/// a root of THIS def's union-find, so it never outlives the drain, even when
/// the target is shared by many defs (#350 C3, F7).
pub(crate) struct ReadBackSink<'t> {
    target: &'t mut ReadBackTarget,
    memo: FxHashMap<TyVarId, TyRef>,
    /// Memoise every untainted sub-root, not only the roots a drain asks for.
    share_subroots: bool,
    /// Read-back frames run by this drain (the per-drain view of
    /// `counters::READBACK_NODES`, safe to read in a parallel test run).
    pub(crate) frames: u64,
}

impl<'t> ReadBackSink<'t> {
    /// A drain into `target`, which outlives it.
    pub(crate) fn into_target(target: &'t mut ReadBackTarget) -> Self {
        ReadBackSink {
            target,
            memo: FxHashMap::default(),
            share_subroots: true,
            frames: 0,
        }
    }

    pub(crate) fn target(&mut self) -> &mut ReadBackTarget {
        self.target
    }

    /// Memoise every untainted sub-root as well (see `share_subroots`).
    #[cfg(test)]
    pub(crate) fn with_subroot_sharing(mut self, on: bool) -> Self {
        self.share_subroots = on;
        self
    }

    /// Rebuild the owned type at `r` (the target keeps every node it stored).
    #[cfg(test)]
    pub(crate) fn get(&mut self, r: TyRef) -> Ty {
        self.target().get(r)
    }
}

#[cfg(test)]
#[path = "infer_readback_tests.rs"]
mod readback_tests;

/// Every local a pattern binds.
fn collect_pat_binders(body: &Body, p: PatId, out: &mut std::collections::HashSet<LocalId>) {
    match &body.pats[p] {
        Pattern::Var(l) => {
            out.insert(*l);
        }
        Pattern::Alias(inner, l) => {
            out.insert(*l);
            collect_pat_binders(body, *inner, out);
        }
        Pattern::Record(fs) => {
            for (_, l) in fs {
                out.insert(*l);
            }
        }
        Pattern::Tuple(ps) | Pattern::List(ps) => {
            for &q in ps {
                collect_pat_binders(body, q, out);
            }
        }
        Pattern::Cons(h, t) => {
            collect_pat_binders(body, *h, out);
            collect_pat_binders(body, *t, out);
        }
        Pattern::Ctor { args, .. } => {
            for &q in args {
                collect_pat_binders(body, q, out);
            }
        }
        Pattern::Anything
        | Pattern::Unit
        | Pattern::Bool(_)
        | Pattern::Chr(_)
        | Pattern::Str(_)
        | Pattern::Int(_)
        | Pattern::Float(_)
        | Pattern::Error => {}
    }
}

/// Every local bound INSIDE expression `e`: lambda parameters, case-branch
/// patterns, and nested let binders, parameters and destructuring patterns.
fn collect_expr_binders(body: &Body, e: ExprId, out: &mut std::collections::HashSet<LocalId>) {
    // One level per level of the tree it walks: grow the stack on demand.
    base::ensure_stack(|| match &body.exprs[e] {
        Expr::Var(_)
        | Expr::Int(_)
        | Expr::Float(_)
        | Expr::Str(_)
        | Expr::Chr(_)
        | Expr::Bool(_)
        | Expr::Unit
        | Expr::Accessor(_)
        | Expr::Error => {}
        Expr::List(xs) | Expr::Tuple(xs) => {
            for &x in xs {
                collect_expr_binders(body, x, out);
            }
        }
        Expr::Record(fs) => {
            for (_, x) in fs {
                collect_expr_binders(body, *x, out);
            }
        }
        Expr::Update { base, fields } => {
            collect_expr_binders(body, *base, out);
            for (_, x) in fields {
                collect_expr_binders(body, *x, out);
            }
        }
        Expr::Negate(x) | Expr::Access(x, _) => collect_expr_binders(body, *x, out),
        Expr::Lambda { params, body: b } => {
            for &p in params {
                collect_pat_binders(body, p, out);
            }
            collect_expr_binders(body, *b, out);
        }
        Expr::Call(f, args) => {
            collect_expr_binders(body, *f, out);
            for &a in args {
                collect_expr_binders(body, a, out);
            }
        }
        Expr::Binop { lhs, rhs, .. } => {
            collect_expr_binders(body, *lhs, out);
            collect_expr_binders(body, *rhs, out);
        }
        Expr::If { arms, els } => {
            for (c, t) in arms {
                collect_expr_binders(body, *c, out);
                collect_expr_binders(body, *t, out);
            }
            collect_expr_binders(body, *els, out);
        }
        Expr::Let { defs, body: b } => {
            for d in defs {
                for (_, l) in &d.binders {
                    out.insert(*l);
                }
                if let Some(p) = d.pat {
                    collect_pat_binders(body, p, out);
                }
                for &p in &d.params {
                    collect_pat_binders(body, p, out);
                }
                collect_expr_binders(body, d.body, out);
            }
            collect_expr_binders(body, *b, out);
        }
        Expr::Case { subject, branches } => {
            collect_expr_binders(body, *subject, out);
            for br in branches {
                collect_pat_binders(body, br.pat, out);
                collect_expr_binders(body, br.body, out);
            }
        }
    })
}

/// ML's syntactic-value test (the value restriction): an expression whose
/// evaluation cannot run a computation. Only such a let binding generalises.
pub(crate) fn is_syntactic_value(body: &Body, e: ExprId) -> bool {
    // One level per level of the tree it walks: grow the stack on demand.
    base::ensure_stack(|| {
        match &body.exprs[e] {
            Expr::Lambda { .. }
            | Expr::Int(_)
            | Expr::Float(_)
            | Expr::Str(_)
            | Expr::Chr(_)
            | Expr::Bool(_)
            | Expr::Unit
            | Expr::Accessor(_)
            | Expr::Var(_) => true,
            Expr::Negate(x) => is_syntactic_value(body, *x),
            Expr::List(xs) | Expr::Tuple(xs) => xs.iter().all(|&x| is_syntactic_value(body, x)),
            Expr::Record(fs) => fs.iter().all(|(_, x)| is_syntactic_value(body, *x)),
            // A constructor applied to values builds data; it runs nothing.
            // `Ffi.kernel "Name"` names a runtime function: it is a reference, and
            // evaluating it runs nothing either (FINAL-PLAN §1, "varied").
            Expr::Call(f, args) => match &body.exprs[*f] {
                Expr::Var(Res::Ctor(_)) => args.iter().all(|&a| is_syntactic_value(body, a)),
                Expr::Var(Res::Kernel { module, func }) => {
                    module.as_str() == "Ffi"
                        && func.as_str() == "kernel"
                        && matches!(args.as_slice(), [a] if matches!(body.exprs[*a], Expr::Str(_)))
                }
                _ => false,
            },
            _ => false,
        }
    })
}

/// The MAXIMAL expansive sub-expressions of `e`: walk through the value
/// formers [`is_syntactic_value`] accepts (lists, tuples, records, a
/// constructor applied to arguments, negation) and collect every node that is
/// not itself a syntactic value. Lambdas are values and their bodies are not
/// walked (they run only when called). Empty iff `e` is a syntactic value.
fn collect_expansive(body: &Body, e: ExprId, out: &mut Vec<ExprId>) {
    // One level per level of the tree it walks: grow the stack on demand.
    base::ensure_stack(|| {
        if is_syntactic_value(body, e) {
            return;
        }
        match &body.exprs[e] {
            Expr::Negate(x) => collect_expansive(body, *x, out),
            Expr::List(xs) | Expr::Tuple(xs) => {
                for &x in xs {
                    collect_expansive(body, x, out);
                }
            }
            Expr::Record(fs) => {
                for (_, x) in fs {
                    collect_expansive(body, *x, out);
                }
            }
            Expr::Call(f, args) if matches!(body.exprs[*f], Expr::Var(Res::Ctor(_))) => {
                for &a in args {
                    collect_expansive(body, a, out);
                }
            }
            _ => out.push(e),
        }
    })
}

/// The defs of one `let`, grouped into strongly connected components of their
/// references to each other and ordered callees-first (Tarjan). Each inner vec
/// keeps source order. A def that references no sibling is its own group.
fn let_def_groups(body: &Body, defs: &[hir::LocalDef]) -> Vec<Vec<usize>> {
    let owner: HashMap<LocalId, usize> = defs
        .iter()
        .enumerate()
        .flat_map(|(i, d)| d.binders.iter().map(move |(_, l)| (*l, i)))
        .collect();
    let edges: Vec<Vec<usize>> = defs
        .iter()
        .map(|d| {
            let mut refs = Vec::new();
            collect_local_refs(body, d.body, &mut refs);
            let mut out: Vec<usize> = refs.iter().filter_map(|l| owner.get(l).copied()).collect();
            out.sort_unstable();
            out.dedup();
            out
        })
        .collect();
    dependency_groups(&edges)
}

/// Callees-first SCCs of an index graph. Members keep their input order.
pub(crate) fn dependency_groups(edges: &[Vec<usize>]) -> Vec<Vec<usize>> {
    struct Tarjan<'e> {
        edges: &'e [Vec<usize>],
        index: Vec<Option<usize>>,
        low: Vec<usize>,
        on_stack: Vec<bool>,
        stack: Vec<usize>,
        next: usize,
        out: Vec<Vec<usize>>,
    }
    impl Tarjan<'_> {
        fn visit(&mut self, v: usize) {
            // One level per level of the tree it walks: grow the stack on demand.
            base::ensure_stack(|| {
                self.index[v] = Some(self.next);
                self.low[v] = self.next;
                self.next += 1;
                self.stack.push(v);
                self.on_stack[v] = true;
                for k in 0..self.edges[v].len() {
                    let w = self.edges[v][k];
                    match self.index[w] {
                        None => {
                            self.visit(w);
                            self.low[v] = self.low[v].min(self.low[w]);
                        }
                        Some(iw) if self.on_stack[w] => self.low[v] = self.low[v].min(iw),
                        Some(_) => {}
                    }
                }
                if Some(self.low[v]) == self.index[v] {
                    let mut group = Vec::new();
                    while let Some(w) = self.stack.pop() {
                        self.on_stack[w] = false;
                        group.push(w);
                        if w == v {
                            break;
                        }
                    }
                    group.sort_unstable();
                    self.out.push(group);
                }
            })
        }
    }
    let n = edges.len();
    let mut t = Tarjan {
        edges,
        index: vec![None; n],
        low: vec![0; n],
        on_stack: vec![false; n],
        stack: Vec::new(),
        next: 0,
        out: Vec::new(),
    };
    for v in 0..n {
        if t.index[v].is_none() {
            t.visit(v);
        }
    }
    t.out
}

/// Every `Res::Local` referenced in expression `e` (including nested lets,
/// lambdas and case branches).
fn collect_local_refs(body: &Body, e: ExprId, out: &mut Vec<LocalId>) {
    // One level per level of the tree it walks: grow the stack on demand.
    base::ensure_stack(|| match &body.exprs[e] {
        Expr::Var(Res::Local(l)) => out.push(*l),
        Expr::Var(_)
        | Expr::Int(_)
        | Expr::Float(_)
        | Expr::Str(_)
        | Expr::Chr(_)
        | Expr::Bool(_)
        | Expr::Unit
        | Expr::Accessor(_)
        | Expr::Error => {}
        Expr::List(xs) | Expr::Tuple(xs) => {
            for &x in xs {
                collect_local_refs(body, x, out);
            }
        }
        Expr::Record(fs) => {
            for (_, x) in fs {
                collect_local_refs(body, *x, out);
            }
        }
        Expr::Update { base, fields } => {
            collect_local_refs(body, *base, out);
            for (_, x) in fields {
                collect_local_refs(body, *x, out);
            }
        }
        Expr::Negate(x) | Expr::Access(x, _) => collect_local_refs(body, *x, out),
        Expr::Lambda { body: b, .. } => collect_local_refs(body, *b, out),
        Expr::Call(f, args) => {
            collect_local_refs(body, *f, out);
            for &a in args {
                collect_local_refs(body, a, out);
            }
        }
        Expr::Binop { lhs, rhs, .. } => {
            collect_local_refs(body, *lhs, out);
            collect_local_refs(body, *rhs, out);
        }
        Expr::If { arms, els } => {
            for (c, t) in arms {
                collect_local_refs(body, *c, out);
                collect_local_refs(body, *t, out);
            }
            collect_local_refs(body, *els, out);
        }
        Expr::Let { defs, body: b } => {
            for d in defs {
                collect_local_refs(body, d.body, out);
            }
            collect_local_refs(body, *b, out);
        }
        Expr::Case { subject, branches } => {
            collect_local_refs(body, *subject, out);
            for br in branches {
                collect_local_refs(body, br.body, out);
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use hir::SourceDb;
    use std::collections::HashSet;

    #[test]
    fn selected_task_heads_use_last_record_for_duplicate_expression_ids() {
        let db = SourceDb::new();
        let world = World::build(&db);
        let mut infer = Infer::new(&world, &db);
        let mut body = Body::default();
        let expr = body.exprs.alloc(Expr::Int(0));
        let selected = std::collections::BTreeSet::from([expr]);
        let error = infer
            .uf
            .fresh(Content::Structure(FlatTy::App(Name::new("Error"), vec![])));
        let value = infer
            .uf
            .fresh(Content::Structure(FlatTy::App(Name::new("Int"), vec![])));
        let task = infer.uf.fresh(Content::Structure(FlatTy::App(
            Name::new("Task"),
            vec![error, value],
        )));
        let unknown = infer.uf.fresh_flex();
        infer.expr_vars = vec![(expr, task), (expr, unknown)];
        assert!(infer.selected_task_heads(&selected).is_empty());
        infer.expr_vars = vec![(expr, unknown), (expr, task)];
        assert_eq!(infer.selected_task_heads(&selected), selected);
    }

    const SRC: &str = "module Main exposing (main)\n\
        type alias P = { name : String, tags : List String, inner : { a : String, b : ( String, String ) } }\n\
        type Msg = Go P | Stop\n\
        mk n = { name = n, tags = [ n, n ], inner = { a = n, b = ( n, n ) } }\n\
        rename p n = { p | name = n }\n\
        pick m = case m of\n\
        \x20   Go p -> p.inner.b\n\
        \x20   Stop -> ( \"x\", \"y\" )\n\
        main =\n\
        \x20   let\n\
        \x20       p = mk \"a\"\n\
        \x20       q = rename p \"b\"\n\
        \x20       f = \\x -> ( x, q.tags )\n\
        \x20   in\n\
        \x20   ( pick (Go q), f p.name, [ mk \"c\", q ] )\n";

    /// `infer_def_selected` returns exactly the entries `infer_def_typed`
    /// records, for the full key set and for a sparse subset.
    #[test]
    fn selected_readback_matches_full_readback() {
        let mut db = SourceDb::new();
        let m = db.add_module("Main", syntax::parse(SRC, base::FileId(0)));
        let world = World::build(&db);
        let resolved = db.resolve(m);
        assert!(resolved.bodies.len() >= 4, "fixture defs resolved");
        for (def, body) in resolved.bodies.iter() {
            let (_, _, all_e, all_l) = Infer::new(&world, &db)
                .with_self_def(Some(*def))
                .with_inferred(true)
                .infer_def_typed(body);
            let keys_e: HashSet<ExprId> = all_e.keys().copied().collect();
            let keys_l: HashSet<LocalId> = all_l.keys().copied().collect();
            let (sel_e, sel_l) = Infer::new(&world, &db)
                .with_self_def(Some(*def))
                .with_inferred(true)
                .infer_def_selected(body, &keys_e, &keys_l);
            assert_eq!(sel_e, all_e);
            assert_eq!(sel_l, all_l);

            // Every other expression / local only.
            let half_e: HashSet<ExprId> = keys_e.iter().copied().step_by(2).collect();
            let half_l: HashSet<LocalId> = keys_l.iter().copied().step_by(2).collect();
            let (sub_e, sub_l) = Infer::new(&world, &db)
                .with_self_def(Some(*def))
                .with_inferred(true)
                .infer_def_selected(body, &half_e, &half_l);
            let want_e: HashMap<ExprId, Ty> = all_e
                .iter()
                .filter(|(k, _)| half_e.contains(k))
                .map(|(k, v)| (*k, v.clone()))
                .collect();
            let want_l: HashMap<LocalId, Ty> = all_l
                .iter()
                .filter(|(k, _)| half_l.contains(k))
                .map(|(k, v)| (*k, v.clone()))
                .collect();
            assert_eq!(sub_e, want_e);
            assert_eq!(sub_l, want_l);
        }
    }
}

/// Does `t` contain the wildcard `any` anywhere (a type or a record row)?
/// The declared scheme of a tooling or lowering run ([`Infer::with_expected`]):
/// owned, or read from the world's store (#350 C5).
pub(crate) enum Expected<'a> {
    Owned(Scheme),
    Sig(SchemeView<'a>),
}

impl Expected<'_> {
    /// The quantified variables and the type.
    fn parts(&self) -> (&[Name], AnnoTy<'_>) {
        match self {
            Expected::Owned(s) => (&s.vars, AnnoTy::Owned(&s.ty)),
            Expected::Sig(s) => (s.vars(), AnnoTy::Sig(s.ty())),
        }
    }
}

/// A declared type an annotation gate reads: an owned tree, or a node of the
/// world's declaration store read in place (#350 C5).
#[derive(Clone, Copy)]
pub(crate) enum AnnoTy<'s> {
    Owned(&'s Ty),
    Sig(SigView<'s>),
}

impl<'s> AnnoTy<'s> {
    /// The argument and result of a function type.
    fn split_fun(self) -> Option<(AnnoTy<'s>, AnnoTy<'s>)> {
        match self {
            AnnoTy::Owned(Ty::Fun(a, b)) => Some((AnnoTy::Owned(a), AnnoTy::Owned(b))),
            AnnoTy::Owned(_) => None,
            AnnoTy::Sig(v) => v.split_fun().map(|(a, b)| (AnnoTy::Sig(a), AnnoTy::Sig(b))),
        }
    }

    /// Is this a concrete type that is not a function (not a variable, the
    /// error type, a function or an application named `any`)? The arity gate
    /// of [`Infer::infer_def_against`].
    fn is_concrete_non_fun(self) -> bool {
        match self {
            AnnoTy::Owned(t) => match t {
                Ty::Var(_) | Ty::Error | Ty::Fun(..) => false,
                Ty::App(name, _) if name.as_str() == "any" => false,
                _ => true,
            },
            AnnoTy::Sig(v) => match v.node() {
                TyNode::Var(_) | TyNode::Error | TyNode::Fun(..) => false,
                TyNode::App(name, _) if name.as_str() == "any" => false,
                _ => true,
            },
        }
    }

    /// [`ty_contains_any`].
    fn contains_any(self) -> bool {
        match self {
            AnnoTy::Owned(t) => ty_contains_any(t),
            AnnoTy::Sig(v) => v.contains_any(),
        }
    }

    /// The type as an owned tree.
    fn to_ty(self) -> Ty {
        match self {
            AnnoTy::Owned(t) => t.clone(),
            AnnoTy::Sig(v) => v.to_ty(),
        }
    }
}

pub(crate) fn ty_contains_any(t: &Ty) -> bool {
    // One level per level of the tree it walks: grow the stack on demand.
    base::ensure_stack(|| match t {
        Ty::Var(n) => n.as_str() == "any",
        Ty::Fun(a, b) => ty_contains_any(a) || ty_contains_any(b),
        Ty::App(_, xs) | Ty::Tuple(xs) => xs.iter().any(ty_contains_any),
        Ty::Record(fs, ext) => {
            ext.as_ref().is_some_and(|e| e.as_str() == "any")
                || fs.iter().any(|(_, t)| ty_contains_any(t))
        }
        Ty::Unit | Ty::Error => false,
    })
}

/// The pre-order ground mask of `ty` (#350): one entry per node of the tree,
/// in pre-order. An entry is the node count of the sub-tree rooted there when
/// that sub-tree is ground and a frozen descriptor can hold it
/// (`GroundShape::constructor` accepts it: no variable, no error type, no
/// open row, no record with a field twice), else 0. The node count is also
/// the number of entries the sub-tree spans, so a walk that freezes it skips
/// that many. One pass, linear in the size of `ty`.
pub(crate) fn ground_mask(ty: &Ty) -> Vec<u32> {
    let mut out = Vec::new();
    ground_mask_into(ty, &mut out);
    out
}

fn ground_mask_into(ty: &Ty, out: &mut Vec<u32>) -> bool {
    base::ensure_stack(|| {
        let at = out.len();
        out.push(0);
        let mut ground = true;
        match ty {
            Ty::Var(_) | Ty::Error => ground = false,
            Ty::Unit => {}
            Ty::Fun(a, b) => {
                ground &= ground_mask_into(a, out);
                ground &= ground_mask_into(b, out);
            }
            Ty::App(_, xs) | Ty::Tuple(xs) => {
                for x in xs {
                    ground &= ground_mask_into(x, out);
                }
            }
            Ty::Record(fields, ext) => {
                ground &= ext.is_none();
                let mut seen = std::collections::HashSet::new();
                for (name, t) in fields {
                    ground &= seen.insert(name);
                    ground &= ground_mask_into(t, out);
                }
            }
        }
        let size = out.len() - at;
        if ground {
            out[at] = u32::try_from(size).expect("type node limit");
        }
        ground
    })
}

/// The nodes of `ty` (debug check of a cached descriptor).
fn count_nodes(ty: &Ty) -> usize {
    base::ensure_stack(|| {
        1 + match ty {
            Ty::Var(_) | Ty::Error | Ty::Unit => 0,
            Ty::Fun(a, b) => count_nodes(a) + count_nodes(b),
            Ty::App(_, xs) | Ty::Tuple(xs) => xs.iter().map(count_nodes).sum(),
            Ty::Record(fields, _) => fields.iter().map(|(_, t)| count_nodes(t)).sum(),
        }
    })
}
