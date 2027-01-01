//! Orchestration: typecheck a set of modules against the loaded world (doc 06).
//! Produces the type-error diagnostics + per-def type table (the "per-region
//! type map output (name → inferred type)" the lowerer will consume).

use crate::codec_elem;
use crate::db::TyDb;
use crate::dictkey;
use crate::exhaustive;
use crate::infer::Infer;
use crate::sig::World;
use crate::tytable::{NodeRef, TyRef, TyTable, TyTableBuilder};
use crate::{Scheme, Ty};
use base::{DefId, ModuleId, Span};
use diagnostics::{Code, Diagnostic, Severity};
use hir::{Body, Expr, ExprId, LocalId, Res};
use std::collections::HashMap;
use std::sync::Arc;

/// The kind of type-error emitted (all currently map to a unify clash).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum TypeErrorKind {
    Mismatch,
}

/// A def's inferred (or declared) type — the entry in the per-def type table.
#[derive(Clone, Debug)]
pub struct DefType {
    pub module: String,
    pub name: String,
    pub ty: Ty,
    /// True when the type came from the def's own annotation, false when it was
    /// inferred from the body.
    pub declared: bool,
}

/// The result of typechecking a group of modules.
#[derive(Default)]
pub struct CheckOutput {
    /// Type-error diagnostics (severity Error). The M3 accept-parity count.
    pub type_errors: usize,
    /// Exhaustiveness warnings (E3001) — NOT counted as type errors.
    pub exhaustiveness_warnings: usize,
    /// Name-resolution errors (unresolved names — `[E1001]`-class) from
    /// `hir::resolve` over the checked modules. Surfaced additively so the
    /// accept/reject gate can treat an unresolved reference as a rejection
    /// (the oracle rejects at canonicalisation) WITHOUT changing the M3
    /// accept-parity `type_errors` count.
    pub name_errors: usize,
    pub diagnostics: Vec<Diagnostic>,
    pub def_types: Vec<DefType>,
}

/// The per-body type table the lowerer (doc 07 §2) consumes: the def's result
/// type, its full signature, plus a per-expression and per-local type map keyed
/// by arena id.
///
/// This is the value of the `infer(DefId)` tracked query (Stage D-2 — doc 01's
/// `infer(DefId) -> types, per-region type map`). It is deliberately `no_eq` as
/// a salsa output (recompute-on-demand is fine; the lowerer is not yet a query),
/// and the query and database accessor share it behind an `Arc`. A clone is
/// cheap: it shares the tables.
///
/// Every type (the result, the signature, each expression and each local) is
/// stored hash-consed in ONE [`TyTable`] (see `tytable.rs` for the measurement
/// that motivates it) behind an `Arc`, so a table costs O(distinct types), not
/// O(sum of type sizes), and the result's sub-trees are the nodes the
/// expressions already hold (#350 cause 5a). [`BodyTypes::result`],
/// [`BodyTypes::signature`], [`BodyTypes::expr`] and [`BodyTypes::local`]
/// rebuild the stored owned `Ty`, so every reader sees exactly the value
/// inference produced.
#[derive(Default, Clone)]
pub struct BodyTypes {
    tables: Arc<BodyTables>,
}

#[derive(Default)]
struct BodyTables {
    /// The type of the body root.
    result: Option<TyRef>,
    /// The def's FULL inferred type: the arrow spine of the (read-back) param
    /// types folded over `result` (`p0 -> p1 -> … -> result`). For a nullary
    /// def this equals `result`. Read by the tooling layer (hover / inlay) so an
    /// unannotated function presents `foo : Int -> Int -> Int`, not the
    /// body-root `result` alone. The lowerer never reads it, so codegen does
    /// not depend on it.
    signature: Option<TyRef>,
    exprs: HashMap<ExprId, TyRef>,
    locals: HashMap<LocalId, TyRef>,
    /// The def's own table, or the one table a one-shot lowering shares
    /// among all its defs ([`BodyTableIntake`]).
    table: Arc<TyTable>,
}

impl BodyTypes {
    /// Build a table from inference's owned types, interning every type into
    /// one shared [`TyTable`].
    pub fn new(
        result: Option<Ty>,
        signature: Option<Ty>,
        exprs: HashMap<ExprId, Ty>,
        locals: HashMap<LocalId, Ty>,
    ) -> Self {
        let mut b = TyTableBuilder::new();
        // Intern in a fixed key order, so the table layout is deterministic
        // (the values read back are identical in any order).
        let mut es: Vec<(ExprId, Ty)> = exprs.into_iter().collect();
        es.sort_by_key(|(k, _)| u32::from(k.into_raw()));
        let exprs = es.iter().map(|(k, t)| (*k, b.intern(t))).collect();
        let mut ls: Vec<(LocalId, Ty)> = locals.into_iter().collect();
        ls.sort_by_key(|(k, _)| k.0);
        let locals = ls.iter().map(|(k, t)| (*k, b.intern(t))).collect();
        let result = result.as_ref().map(|t| b.intern(t));
        let signature = signature.as_ref().map(|t| b.intern(t));
        BodyTypes {
            tables: Arc::new(BodyTables {
                result,
                signature,
                exprs,
                locals,
                table: Arc::new(b.finish()),
            }),
        }
    }

    /// A def's references into a table of its own.
    pub(crate) fn from_staged(s: crate::infer::StagedTables, table: TyTable) -> Self {
        BodyTypes {
            tables: Arc::new(BodyTables {
                result: s.result,
                signature: s.signature,
                exprs: s.exprs,
                locals: s.locals,
                table: Arc::new(table),
            }),
        }
    }

    /// Build a table from a drain that read every type straight into one
    /// hash-consed [`TyTable`] (`Infer::infer_def_tables`).
    pub(crate) fn from_tables(t: crate::infer::TypedTables) -> Self {
        BodyTypes {
            tables: Arc::new(BodyTables {
                result: t.result,
                signature: t.signature,
                exprs: t.exprs,
                locals: t.locals,
                table: Arc::new(t.table),
            }),
        }
    }

    /// Count this value's table as one a build keeps (`body_table_nodes`):
    /// a def table the `infer` memo holds, or a tooling table. A one-shot
    /// lowering's per-def tables are dropped as they are taken in, so they
    /// are not counted; [`BodyTableIntake::freeze`] counts the shared one.
    pub(crate) fn count_retained(self) -> Self {
        crate::counters::BODY_TABLE_NODES.add(self.tables.table.payload_units());
        self
    }

    /// Every reference this value holds, keys sorted (tests that compare two
    /// ways of building one table).
    #[cfg(test)]
    #[allow(clippy::type_complexity)]
    pub(crate) fn refs_for_test(
        &self,
    ) -> (
        Option<TyRef>,
        Option<TyRef>,
        Vec<(ExprId, TyRef)>,
        Vec<(LocalId, TyRef)>,
    ) {
        let t = &self.tables;
        let mut es: Vec<(ExprId, TyRef)> = t.exprs.iter().map(|(k, r)| (*k, *r)).collect();
        es.sort_by_key(|(k, _)| u32::from(k.into_raw()));
        let mut ls: Vec<(LocalId, TyRef)> = t.locals.iter().map(|(k, r)| (*k, *r)).collect();
        ls.sort_by_key(|(k, _)| k.0);
        (t.result, t.signature, es, ls)
    }

    /// Whether `self` and `other` point into the same table, so a reference
    /// of one is valid in the other.
    pub fn shares_table(&self, other: &BodyTypes) -> bool {
        Arc::ptr_eq(&self.tables.table, &other.tables.table)
    }

    /// The identity of the table this value points into (its address), for
    /// a reader that memoises by [`TyRef`] to check that every reference it
    /// was given came from that one table.
    pub fn table_id(&self) -> usize {
        Arc::as_ptr(&self.tables.table) as usize
    }

    /// The type of the body root, rebuilt. A nullary def's whole type; a
    /// function's type after its value parameters.
    pub fn result(&self) -> Option<Ty> {
        let t = &self.tables;
        t.result.map(|r| t.table.get(r))
    }

    /// The table reference of the body root's type.
    pub fn result_ref(&self) -> Option<TyRef> {
        self.tables.result
    }

    /// The head name of the result type when it is a nominal application
    /// (`Ty::App(name, _)`), without rebuilding its arguments.
    pub fn result_app_name(&self) -> Option<&base::Name> {
        let t = &self.tables;
        t.result.and_then(|r| t.table.app_name(r))
    }

    /// The def's full inferred type (`p0 -> … -> result`), rebuilt. For the
    /// tooling layer: the lowerer reads [`BodyTypes::result`].
    pub fn signature(&self) -> Option<Ty> {
        let t = &self.tables;
        t.signature.map(|r| t.table.get(r))
    }

    /// The inferred type of expression `e`, if one was recorded.
    pub fn expr(&self, e: ExprId) -> Option<Ty> {
        let t = &self.tables;
        t.exprs.get(&e).map(|r| t.table.get(*r))
    }

    /// The inferred type of local `l`, if one was recorded.
    pub fn local(&self, l: LocalId) -> Option<Ty> {
        let t = &self.tables;
        t.locals.get(&l).map(|r| t.table.get(*r))
    }

    /// The table reference of expression `e`'s type, if one was recorded. Two
    /// expressions of one table with equal types have the same reference, so a
    /// reader can memoise per reference (the lowerer's `goty`) and pay for each
    /// DISTINCT type once instead of once per expression.
    pub fn expr_ref(&self, e: ExprId) -> Option<TyRef> {
        self.tables.exprs.get(&e).copied()
    }

    /// The table reference of local `l`'s type, if one was recorded.
    pub fn local_ref(&self, l: LocalId) -> Option<TyRef> {
        self.tables.locals.get(&l).copied()
    }

    /// Rebuild the owned type at `r` (a reference from [`BodyTypes::expr_ref`],
    /// [`BodyTypes::local_ref`] or [`BodyTypes::result_ref`] of THIS value).
    pub fn get_ref(&self, r: TyRef) -> Ty {
        self.tables.table.get(r)
    }

    /// The hash-consed table every reference of this value points into: the
    /// result, the signature, the expressions and the locals of this def, and,
    /// after a one-shot lowering's [`BodyTableIntake`], those of every other
    /// def of the lowering too. A reader that walks it node by node (the
    /// lowerer's `goty_ref`) must use it only with references from a value
    /// that [`BodyTypes::shares_table`] with this one.
    pub fn table(&self) -> &TyTable {
        &self.tables.table
    }

    /// The head name of expression `e`'s type when it is a nominal application
    /// (`Ty::App(name, _)`) — a cheap test that does not rebuild the arguments.
    pub fn expr_app_name(&self, e: ExprId) -> Option<&base::Name> {
        let t = &self.tables;
        t.exprs.get(&e).and_then(|r| t.table.app_name(*r))
    }

    /// Every recorded expression type (unordered).
    pub fn exprs(&self) -> impl Iterator<Item = (ExprId, Ty)> + '_ {
        let t = &self.tables;
        t.exprs.iter().map(|(k, r)| (*k, t.table.get(*r)))
    }

    /// Every recorded local type (unordered).
    pub fn locals(&self) -> impl Iterator<Item = (LocalId, Ty)> + '_ {
        let t = &self.tables;
        t.locals.iter().map(|(k, r)| (*k, t.table.get(*r)))
    }

    /// Number of recorded expression types.
    pub fn expr_count(&self) -> usize {
        self.tables.exprs.len()
    }

    /// Distinct type nodes of the table this value points into (the result,
    /// the signature, the expressions and the locals together, of this def
    /// alone or of every def sharing the table): its memory measure.
    pub fn distinct_type_nodes(&self) -> usize {
        self.tables.table.node_count()
    }
}

/// One type table for every def a lowering reads (#350 cause 5).
///
/// A one-shot lowering (`lower::LowerConfig::one_shot`, the CLI build) infers
/// each def once and reads its types straight into this ONE table
/// ([`crate::compute_body_types_into`], #350 C3): no def has a table of its
/// own, and nothing is interned twice. The defs of a program hold each
/// distinct type once between them: the `Model` every whole-model def
/// mentions is one record node, not one per def, and is read out of its
/// ground descriptor once for the lowering. [`BodyTableIntake::freeze`] turns
/// the builder into one shared [`TyTable`] and hands back, in intake order, a
/// [`BodyTypes`] per def whose maps point into it.
///
/// The defs are read in DefId order, so the table is numbered as
/// re-interning each def's own table in that order numbers it
/// ([`BodyTableIntake::add`], the reference the property test
/// `one_shot_numbering_is_the_reintern_numbering` compares with): a node is
/// numbered at its first intern in either form, and the memos of the direct
/// form only skip nodes the table already holds. A reference never changes
/// after it is handed out: freezing moves the nodes, it never renumbers them.
#[derive(Default)]
pub struct BodyTableIntake {
    target: crate::infer::ReadBackTarget,
    staged: Vec<crate::infer::StagedTables>,
}

impl Default for crate::infer::ReadBackTarget {
    fn default() -> Self {
        Self::new()
    }
}

impl BodyTableIntake {
    pub fn new() -> Self {
        Self::default()
    }

    /// Re-intern `types` (a def's own table) into the shared builder and drop
    /// its own table. Returns the def's position in the
    /// [`BodyTableIntake::freeze`] output. The reference form of the direct
    /// intake ([`crate::compute_body_types_into`]), kept for the tests that
    /// compare the two.
    pub fn add(&mut self, types: BodyTypes) -> usize {
        let t = &types.tables;
        // A table stores a node after its children (`TableBuilder::intern_node`
        // is only ever given interned children), so one pass in storage order
        // maps every node: a child's new reference is known before its parent.
        let mut remap: Vec<TyRef> = Vec::with_capacity(t.table.node_count());
        for (r, node) in t.table.iter_nodes() {
            let node = node.map_refs(|c| {
                assert!(
                    c.index() < r.index(),
                    "a body table stores a child after its parent"
                );
                remap[c.index()]
            });
            remap.push(self.target.intern_node(node));
        }
        let map = |r: &TyRef| remap[r.index()];
        self.push(crate::infer::StagedTables {
            result: t.result.as_ref().map(map),
            signature: t.signature.as_ref().map(map),
            exprs: t.exprs.iter().map(|(k, r)| (*k, map(r))).collect(),
            locals: t.locals.iter().map(|(k, r)| (*k, map(r))).collect(),
        })
    }

    /// The table the defs are read into.
    pub(crate) fn target(&mut self) -> &mut crate::infer::ReadBackTarget {
        &mut self.target
    }

    /// Take one def's references (into [`BodyTableIntake::target`]).
    /// Returns its position in the [`BodyTableIntake::freeze`] output.
    pub(crate) fn push(&mut self, staged: crate::infer::StagedTables) -> usize {
        self.staged.push(staged);
        self.staged.len() - 1
    }

    /// Freeze the builder into the one shared table and return each def's
    /// [`BodyTypes`], in the order the defs were added. Every one shares the
    /// same table ([`BodyTypes::shares_table`]). Adds the shared table's
    /// payload to `body_table_nodes` once: no def had a table of its own.
    pub fn freeze(self) -> Vec<BodyTypes> {
        let table = Arc::new(self.target.finish());
        crate::counters::BODY_TABLE_NODES.add(table.payload_units());
        self.staged
            .into_iter()
            .map(|s| BodyTypes {
                tables: Arc::new(BodyTables {
                    result: s.result,
                    signature: s.signature,
                    exprs: s.exprs,
                    locals: s.locals,
                    table: Arc::clone(&table),
                }),
            })
            .collect()
    }
}

/// The head of a value signature ([`Typer::value_sig_head`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SigHead {
    /// A nominal application, by its folded name.
    App(crate::Name),
    /// A function, a record, a tuple or the unit type.
    Structural,
    /// A type variable, or an error.
    Open,
}

/// A reusable typed view of a whole program (stdlib + deps + entry). The world
/// comes from `db.type_world()` — a single memoised assembly on the salsa backend
/// (so the build's several `Typer::new` sites share one world), or an eager build
/// on `SourceDb`. `body_types` routes through the `infer(DefId)` query, so a def's
/// typed table is memoised at per-def granularity on the salsa backend.
pub struct Typer<'a> {
    world: Arc<World>,
    db: &'a dyn TyDb,
}

impl<'a> Typer<'a> {
    pub fn new(db: &'a dyn TyDb) -> Self {
        Typer {
            world: db.type_world(),
            db,
        }
    }

    /// The per-expression + per-local type table for `def` (in `module`) — routed
    /// through the `infer(DefId)` query (`TyDb::body_types_of`), so it is memoised
    /// per def on the salsa backend. `module` is the def's own module (the caller
    /// has it from its `resolve` walk); it lets the query reach the body without a
    /// revision-unsafe interned-`DefKey` read. The `body` argument is retained for
    /// call-site compatibility with the lowerer (which has it in hand); the query
    /// refetches the identical body from `resolve`, so both agree. Recursive
    /// self-references stay monomorphic inside the query body (its `with_self_def`).
    pub fn body_types(&self, module: ModuleId, def: DefId, _body: &Body) -> BodyTypes {
        (*self.db.body_types_of(module, def)).clone()
    }

    /// Like [`Typer::body_types`], but additionally seeds param/local types from
    /// the def's declared signature (the annotation). Used by the tooling layer
    /// (hover / completion) so a param reflects `f : Int -> Int` rather than the
    /// body-only-inferred `number`. Kept SEPARATE from `body_types` so the
    /// lowerer's typed table — and therefore codegen — is byte-for-byte
    /// unchanged (the LSP is additive).
    /// The body of top-level `def` as every pass after inference reads it
    /// ([`crate::TyDb::elaborated_body_of`]): a bind line carries the `andThen`
    /// the check path chose, so typing it here never chooses again.
    pub fn elaborated_body(&self, def: DefId) -> Option<crate::ElaboratedBody> {
        let module = self.db.def_loc(def)?.module;
        self.db.elaborated_body_of(module, def)
    }

    pub fn body_types_annotated(&self, def: DefId, body: &Body) -> BodyTypes {
        let mut infer = Infer::new(&self.world, self.db.as_sky_db())
            .with_self_def(Some(def))
            .with_inferred(true)
            .with_expected_sig(self.world.value_sigs().get(&def));
        BodyTypes::from_tables(infer.infer_def_tables(body)).count_retained()
    }

    /// Logical Task heads at selected sites, with exactly the signature/self
    /// seeding of body_types_annotated but no owned types or tables read back.
    pub fn task_typed_expressions(
        &self,
        def: DefId,
        body: &Body,
        selected: &std::collections::BTreeSet<ExprId>,
    ) -> std::collections::BTreeSet<ExprId> {
        let mut infer = Infer::new(&self.world, self.db.as_sky_db())
            .with_self_def(Some(def))
            .with_inferred(true)
            .with_expected_sig(self.world.value_sigs().get(&def));
        infer.infer_def_task_heads(body, selected)
    }

    /// Share the exact immutable declaration owner already held by this typer.
    /// This performs no database query and does not deep-copy any scheme. A
    /// lowering signature can retain this owner instead of cloning its Ty.
    pub fn declaration_world_owner(&self) -> Arc<World> {
        Arc::clone(&self.world)
    }

    /// The declared/derived scheme for a top-level value def, if known.
    pub fn value_sig(&self, def: DefId) -> Option<Scheme> {
        self.world.value_sigs().get_scheme(&def)
    }

    /// The head of `def`'s value signature (declared, else derived), read
    /// from the store without building the type. `None` when the def has no
    /// signature.
    pub fn value_sig_head(&self, def: DefId) -> Option<SigHead> {
        use crate::tytable::TyNode;
        let s = self.world.value_sigs().get(&def)?;
        Some(match s.ty().node() {
            TyNode::App(n, _) => SigHead::App(n.clone()),
            TyNode::Fun(..) | TyNode::Record(..) | TyNode::Tuple(_) | TyNode::Unit => {
                SigHead::Structural
            }
            TyNode::Var(_) | TyNode::Error => SigHead::Open,
        })
    }

    /// The scheme for a constructor by its own DefId (union member).
    pub fn ctor_sig_by_def(&self, def: DefId) -> Option<Scheme> {
        self.world.ctors_by_def().get_scheme(&def)
    }

    /// A compiler-builtin constructor's scheme (`Just`, `Ok`, `True`, …). The
    /// builtins are seeded by bare name and carry no per-def entry, so
    /// `ctor_sig_by_def` misses them; the tooling layer asks by name.
    pub fn builtin_ctor_sig(&self, name: &str) -> Option<Scheme> {
        self.world.ctors().get_scheme(name)
    }

    /// A kernel function's scheme, keyed as `Res::Kernel { module, func }` is
    /// (pseudo-module, func) — the tooling layer's hover on a stdlib call.
    pub fn kernel_sig(&self, module: &str, func: &str) -> Option<Scheme> {
        self.world
            .kernel_sigs()
            .get_scheme(&(module.to_string(), func.to_string()))
    }

    /// The CHECK-ONLY precise scheme of a kernel function (`modBy`), when the
    /// lowering-facing `kernel_sig` has none — what the checker holds a call to.
    pub fn check_kernel_sig(&self, module: &str, func: &str) -> Option<Scheme> {
        self.world
            .check_kernel_sigs()
            .get_scheme(&(module.to_string(), func.to_string()))
    }

    /// The pass-3 inferred scheme for an unannotated stdlib combinator, if any.
    pub fn inferred_sig(&self, def: DefId) -> Option<Scheme> {
        self.world.inferred_sigs().get_scheme(&def)
    }

    /// The checker's scheme for an UNANNOTATED def, when it carries a
    /// qualified bound (`comparable`, `number`, `appendable`, …). The tooling
    /// views (`body_types*`) infer in the lowerer's mode, where a bounded
    /// variable is a plain one so Go emission stays byte-identical; the bound
    /// is then lost and `sortedNames xs = List.sort xs` hovers `List a ->
    /// List a` although the checker rejects `sortedNames [ Op identity ]`.
    /// This re-infers the body the way the checker does (check world, bounded
    /// quantifiers, no `Number` defaulting) and returns the scheme only when a
    /// bound survives, so every other hover is unchanged. Tooling only.
    pub fn bounded_scheme(&self, def: DefId, body: &Body) -> Option<Scheme> {
        let world = self.db.check_world();
        let mut infer = Infer::new(&world, self.db.as_sky_db()).with_self_def(Some(def));
        let s = infer.infer_def_scheme(body, false)?;
        s.ty.free_vars()
            .iter()
            .any(|n| crate::unify::SuperType::minted_label(n.as_str()).is_some())
            .then_some(s)
    }

    /// The type the checker filled in for a USER annotation with `any` holes
    /// (D-ANY, v0.27.0: each `any` is inferred from the body, so
    /// `toLabel : Int -> any` exports `Int -> String`). It lives in the
    /// check world (pass 6), not in the declarations-only world this view
    /// holds, so it is read from `check_world`. Tooling only (hover).
    pub fn any_filled_sig(&self, def: DefId) -> Option<Scheme> {
        self.db
            .check_world()
            .any_result_check_sigs()
            .get_scheme(&def)
    }
}

/// `Sky.Ffi` members that bind a runtime kernel or a registered Go binding by
/// name. Stdlib-only (see the `[E1011]` scan in [`check_modules_with_world`]).
/// One list with the resolver's (`hir::FFI_PLUMBING`), so the two cannot drift.
const STDLIB_ONLY_FFI: &[&str] = hir::FFI_PLUMBING;

/// The `[E1011]` diagnostic text for an app-code `Sky.Ffi.<member>` reference.
/// `symbol` is the literal kernel symbol of an `Ffi.kernel "Sym"` application.
/// The hint names the typed stdlib function only when the stdlib declares one
/// for that kernel (`Crypto_sha256` is `Crypto.sha256`).
fn ffi_stdlib_only_text(world: &World, member: &str, symbol: Option<&str>) -> (String, String) {
    if member == "kernel" {
        let wrapper = symbol
            .and_then(|s| s.split_once('_'))
            .filter(|(m, f)| {
                world
                    .kernel_sigs()
                    .contains_key(&(m.to_string(), f.to_string()))
            })
            .map(|(m, f)| format!(" (for `{}`, that is `{m}.{f}`)", symbol.unwrap_or_default()))
            .unwrap_or_default();
        (
            "`Ffi.kernel` is not exposed to application code. It binds a runtime kernel \
             by name and trusts the annotation you give it, which the checker cannot \
             compare with the kernel's real signature, so a wrong annotation compiles \
             and fails at run time."
                .to_string(),
            format!(
                "call the typed stdlib function that wraps the kernel{wrapper}, or for Go \
                 code `sky add <go/module>` and `import` the binding: its pinned signature \
                 returns `Result Error a`."
            ),
        )
    } else {
        (
            format!(
                "`Ffi.{member}` is not exposed to application code. It calls a Go \
                 binding by name with an unchecked type, which would bypass \
                 the `Result Error a` every Go FFI call returns."
            ),
            "call the Go binding directly (`sky add <go/module>`, then \
             `import` it): its pinned signature returns `Result Error a`, \
             handled with `case`, `Result.withDefault` or `Result.andThen`."
                .to_string(),
        )
    }
}

/// Advance a span's start byte past any leading whitespace (within the span),
/// so a diagnostic caret anchors under the first real character of the offending
/// expression rather than the trailing newline / indentation trivia the CST
/// carries at the head of a body-RHS region. The end byte is untouched. If the
/// span is entirely whitespace (never expected for a real expression) or already
/// tight, it is returned unchanged.
/// When a type error is an `AppConfig` vs `record` mismatch, the user almost
/// certainly wrote the pre-v0.19 row-open record form for `Live.app` / `Tui.app`
/// / `Cli.program`. Turn the cryptic `type mismatch: AppConfig _ _ vs record`
/// into an actionable migration hint (rendered as `Try: …`).
fn builder_cfg_migration_hint(message: &str) -> Option<String> {
    if message.contains("AppConfig") && message.contains("record") {
        Some(
            "the app config is a typed BUILDER since v0.19, not a record — wrap it: \
             `Live.app (Live.config { …required… } |> Live.withHead … )`. Optional \
             fields (head / guard / analytics / onKey / onLine / …) become `|> withX …`. \
             Same for Tui.app / Tui.program / Cli.program. \
             See docs/history/v0.19/migration-builder-cfg.md"
                .to_string(),
        )
    } else {
        None
    }
}

/// When a `String` is supplied where a `Secret` is now required (or vice
/// versa), the caller almost certainly wrote pre-Secret code passing a raw
/// String secret to `Auth.signToken` / `Auth.verifyToken` / `Jwt.hs256` /
/// `signSlidingToken`, or (v0.33.0) a String password or token to
/// `Auth.login` / `Auth.hashPassword` / `Auth.verifyToken` / `Jwt.decode`. Turn the bare `type mismatch: Secret vs String` into an
/// actionable migration hint (rendered as `Try: …`).
fn secret_migration_hint(message: &str) -> Option<String> {
    if message.contains("Secret") && message.contains("String") {
        Some(
            "secret-bearing arguments are the opaque `Secret` type now, not \
             `String` — a raw String secret can no longer leak into a log or a \
             response. Wrap it at the boundary: `Secret.fromEnv \"MY_SECRET\"` \
             (read from the environment), or `Secret.fromString someRuntimeString` \
             when you already hold the value. `import Sky.Core.Secret as Secret \
             exposing (Secret)`; the raw bytes come back only through \
             `Secret.reveal`. Since v0.33.0 a password or a token is a `Secret` \
             too (Std.Auth, `Jwt.decode`, `Middleware.withBasicAuth`, Std.Email): a \
             `Ui.form` field stays a String, so wrap it where it enters, in the \
             server arm: `Auth.login db form.email (Secret.fromString form.password)`. \
             See docs/migration/v0.33.md and \
             https://github.com/anzellai/sky/blob/main/docs/security/secret-migration.md"
                .to_string(),
        )
    } else {
        None
    }
}

/// The `Try:` line of an `[E2014]`: how a pattern is written in Sky source.
const REGEX_LITERAL_TIP: &str = "write the pattern in RE2 syntax \
     (https://github.com/google/re2/wiki/Syntax). In a triple-quoted string a backslash \
     is kept as it is (`\"\"\"\\d+\"\"\"`) and a literal `{{` is written `\\{{`; in a \
     plain string write each backslash twice (`\"\\\\d+\"`).";

/// The `Try:` line of an `[E2023]`.
const ORIGIN_LITERAL_TIP: &str = "write the origin as a string literal, \
     `Origin.fromString \"https://api.example.com\"` (scheme, host and an optional port, \
     no path), or read it from the environment with `Origin.fromEnv \"API_URL\"`. Give the \
     path to `Http.atOrigin origin [ \"v1\", id ]`. For a URL that a user supplies, use \
     `Http.defaultRequest url |> Http.publicOnly`.";

/// Is `e` a reference to `Sky.Core.Regex.fromString` (through the kernel
/// qualifier `Regex`, an import alias, or `exposing (fromString)`)?
fn is_regex_from_string(e: &Expr, sky: &dyn hir::SkyDb) -> bool {
    match e {
        Expr::Var(Res::Kernel { module, func }) => {
            module.as_str() == "Regex" && func.as_str() == "fromString"
        }
        Expr::Var(Res::Def(d)) => sky.def_loc(*d).is_some_and(|loc| {
            loc.name.as_str() == "fromString" && sky.module_name(loc.module) == "Sky.Core.Regex"
        }),
        _ => false,
    }
}

/// Every literal pattern given to `Regex.fromString` in `body`: the literal's
/// expression and its value. A plain string and a triple-quoted string with no
/// interpolation are both `Expr::Str`; an interpolated one is a `++` chain and
/// is left to the run-time Result. `Regex.fromString "…"`, `"…" |>
/// Regex.fromString` and `Regex.fromString <| "…"` are all found.
fn regex_literals(body: &Body, sky: &dyn hir::SkyDb) -> Vec<(ExprId, String)> {
    let lit = |e: ExprId| match &body.exprs[e] {
        Expr::Str(s) => Some((e, s.to_string())),
        _ => None,
    };
    let mut out = Vec::new();
    for (_, expr) in body.exprs.iter() {
        let found = match expr {
            Expr::Call(f, args) if is_regex_from_string(&body.exprs[*f], sky) => {
                args.first().and_then(|a| lit(*a))
            }
            Expr::Binop { res, lhs, rhs, .. } => match res {
                Res::Kernel { func, .. }
                    if func.as_str() == "apR" && is_regex_from_string(&body.exprs[*rhs], sky) =>
                {
                    lit(*lhs)
                }
                Res::Kernel { func, .. }
                    if func.as_str() == "apL" && is_regex_from_string(&body.exprs[*lhs], sky) =>
                {
                    lit(*rhs)
                }
                // An operator resolves to a kernel or a def, never to a bind line
                // placeholder (that is only ever a `Call` head).
                Res::BindAndThen => unreachable!("a bind line placeholder as an operator"),
                _ => None,
            },
            _ => None,
        };
        out.extend(found);
    }
    out
}

/// The comparators that return `Order` since v0.35.0 (an `Int` before):
/// `(module, name)` of each Sky definition.
const ORDER_FUNCTIONS: &[(&str, &str)] = &[
    ("Sky.Core.Basics", "compare"),
    ("Sky.Core.List", "sortWith"),
    ("Std.Decimal", "compare"),
    ("Std.Money", "compare"),
];

/// When a type error sets `Order` against an `Int` in a def that calls one of
/// [`ORDER_FUNCTIONS`], the code was written before v0.35.0, when `compare`
/// returned an `Int` and `List.sortWith` took an `Int` comparator. Show the
/// one-line fix (rendered as `Try: …`).
fn order_migration_hint(message: &str, body: &Body, sky: &dyn hir::SkyDb) -> Option<String> {
    if !(message.contains("`Order`")
        && (message.contains("`Int`") || message.contains("not a number")))
    {
        return None;
    }
    let calls_one = body.exprs.iter().any(|(_, x)| match x {
        Expr::Var(Res::Def(d)) => sky.def_loc(*d).is_some_and(|l| {
            ORDER_FUNCTIONS
                .iter()
                .any(|(m, n)| l.name.as_str() == *n && sky.module_name(l.module) == *m)
        }),
        _ => false,
    });
    if !calls_one {
        return None;
    }
    Some(
        "since v0.35.0 `compare`, `Decimal.compare` and `Money.compare` return an `Order` \
         (`LT`, `EQ` or `GT`), not an `Int`, and `List.sortWith` takes a comparator that \
         returns one. Return `compare` from the comparator: \
         `List.sortWith (\\a b -> compare a.age b.age) people` (swap `a` and `b` to sort \
         descending). A comparator that computes an Int `d`: \
         `if d < 0 then LT else if d > 0 then GT else EQ`. Code that read the Int of \
         `compare` matches `LT` / `EQ` / `GT` instead. \
         See docs/migration/v0.35.md#compare-and-listsortwith-use-order"
            .to_string(),
    )
}

/// When `Regex.contains` / `find` / … is given a `String` where a `Regex` is
/// now required, the caller wrote the pre-v0.29 form that took the pattern
/// itself. Name the migration (rendered as `Try: …`).
fn regex_migration_hint(message: &str) -> Option<String> {
    if message.contains("Regex") && message.contains("String") {
        Some(
            "Regex functions take a compiled `Regex` since v0.29.0, not the pattern \
             String. Compile the pattern once with `Regex.fromString`, which returns \
             `Result Error Regex`: `re = Regex.fromString \"\"\"\\d+\"\"\" |> \
             Result.withDefault Regex.never` (a literal pattern is checked when the program \
             compiles), then `Regex.contains re s`. `import Sky.Core.Regex as Regex \
             exposing (Regex)`. See docs/migration/v0.29.md#regex-takes-a-compiled-regex"
                .to_string(),
        )
    } else {
        None
    }
}

/// When a type error involves a `Result` in a def that calls a Go-FFI binding,
/// the likeliest cause is code written before v0.27.0, when a Go-FFI call was
/// not typed and its `Result Error a` could be used as the bare `a`. Say so,
/// with the three ways to handle it.
fn ffi_result_hint(message: &str, body: &Body) -> Option<String> {
    if !message.contains("Result") {
        return None;
    }
    let calls_ffi = body
        .exprs
        .iter()
        .any(|(_, e)| matches!(e, Expr::Var(Res::Foreign { .. })));
    calls_ffi.then(|| {
        "every Go FFI call returns `Result Error a` (since v0.27.0 the checker \
         enforces it): handle the Result with `case … of Ok v -> … ; Err e -> …`, \
         `Result.withDefault fallback`, or chain with `Result.andThen` / \
         `Result.map`. Background: docs/ffi/boundary-philosophy.md; \
         see docs/migration/v0.27.md#ffi-result-enforced"
            .to_string()
    })
}

/// The v0.27.0 migration hint for a type error in a def that calls Go FFI
/// (surface format 3). A Go FFI type prints with its package path
/// (`nominal::strip`), which is how an opaque Go value is recognised here.
fn ffi_format3_hint(message: &str, body: &Body, sky: &dyn hir::SkyDb) -> Option<String> {
    let foreign: Vec<(String, String)> = body
        .exprs
        .iter()
        .filter_map(|(_, e)| match e {
            Expr::Var(Res::Foreign { package, name }) => {
                Some((package.as_str().to_string(), name.as_str().to_string()))
            }
            _ => None,
        })
        .collect();
    if foreign.is_empty() {
        return None;
    }
    let link = |anchor: &str| format!(" see docs/migration/v0.27.md#{anchor}");
    if message.contains("Go.Go")
        || foreign
            .iter()
            .any(|(p, _)| message.contains(&format!("{p}.")))
    {
        return Some(format!(
            "since v0.27.0 an opaque Go value has its own type, named through its \
             package (`Pkg.Thing`): it is never an Int, a String or another Go type. \
             Fix: annotate it with its Go type (`thing : Pkg.Thing`) and pass it to the \
             bindings that take it.{}",
            link("ffi-opaque-go-types")
        ));
    }
    if message.contains("Result") {
        return None;
    }
    if message.contains("Maybe") {
        return Some(format!(
            "since v0.27.0 a Go pointer (`*string`) is a `Maybe`, and a nil pointer is \
             `Nothing`. Fix: `Maybe.withDefault \"\" value`, or a `case` on `Just` / \
             `Nothing`.{}",
            link("ffi-pointer-is-maybe")
        ));
    }
    let typed_key = foreign.iter().any(|(p, n)| {
        sky.ffi_fn(p, n).is_some_and(|s| {
            ["Dict Int", "Dict Float", "Dict Bool"]
                .iter()
                .any(|k| s.sky_type.contains(k))
        })
    });
    if message.contains("Dict") || typed_key {
        return Some(format!(
            "since v0.27.0 a Go map keeps its key type: `map[int]V` is `Dict Int V`, not \
             `Dict String V`. Fix: use the real key type (`Dict Int String`).{}",
            link("ffi-map-keys")
        ));
    }
    let has_callback = foreign.iter().any(|(p, n)| {
        sky.ffi_fn(p, n)
            .is_some_and(|s| crate::ffi_sig::has_callback_param(&s.sky_type, s.arity))
    });
    has_callback.then(|| {
        format!(
            "since v0.27.0 a function passed to Go is typed from the Go signature, its \
             result included. Fix: return the type the Go function expects (for a Go \
             `func(int) string`, `\\n -> String.fromInt n`).{}",
            link("ffi-callback-result")
        )
    })
}

/// True when `body` references the stdlib function `module.name`, through the
/// `.sky` module (`Std.Auth`) or a bare kernel pseudo-module (`import Auth`).
fn body_calls(body: &Body, sky: &dyn hir::SkyDb, module: &str, pseudo: &str, name: &str) -> bool {
    body.exprs.iter().any(|(_, e)| match e {
        Expr::Var(Res::Kernel { module: m, func }) => m.as_str() == pseudo && func.as_str() == name,
        Expr::Var(Res::Def(d)) => sky
            .def_loc(*d)
            .is_some_and(|l| l.name.as_str() == name && sky.module_name(l.module) == module),
        _ => false,
    })
}

/// Migration hints for v0.27.0 stdlib signature changes (the CAST finding and
/// the AEAD encrypts that became Tasks): old call sites now fail with a plain
/// mismatch. Say what changed, show the one-line fix and the migration anchor.
fn cast_migration_hint(message: &str, body: &Body, sky: &dyn hir::SkyDb) -> Option<String> {
    // M-2: the random-nonce AEAD encrypts became Tasks in v0.27.0 (drawing a
    // nonce is an effect). Old code used the result as a `Result` or a value.
    for f in ["aesGcmEncrypt", "chacha20Encrypt"] {
        if message.contains("Task") && body_calls(body, sky, "Sky.Core.Crypto", "Crypto", f) {
            return Some(format!(
                "`Crypto.{f}` returns a `Task Error String` since v0.27.0: it draws a random \
                 nonce, which is an effect. Wrap it: `Task.run (Crypto.{f} key plain)` gives \
                 the `Result`, or chain it with `Task.andThen`. \
                 See docs/migration/v0.27.md#aead-encrypt-is-a-task"
            ));
        }
    }
    // `App.app` / `web` / `cli` / `tui` fix `init`'s seed to `()` since v0.27.0.
    if message.contains("`init` field") && message.contains("Std.App.") && message.contains("()") {
        return Some(
            "since v0.27.0 `init` takes `()`: `init : Page -> ( Model, Cmd Msg )` -> \
             `init : () -> ( Model, Cmd Msg )`; read the route with `App.withRoutes` / \
             `App.withOnNavigate` and the request with `App.withRequest`. \
             see docs/migration/v0.27.md#init-takes-unit"
                .to_string(),
        );
    }
    // `Spa.rpc` / `Spa.rpcWith` take the request body as a value since v0.27.0.
    if message.contains("->")
        && (body_calls(body, sky, "Std.Spa", "Spa", "rpc")
            || body_calls(body, sky, "Std.Spa", "Spa", "rpcWith"))
    {
        return Some(
            "since v0.27.0 `Spa.rpc` and `Spa.rpcWith` take the request body as a value: \
             `Spa.rpc bodyCodec respCodec url (\\model -> body) toMsg` -> \
             `Spa.rpc bodyCodec respCodec url body toMsg`. \
             see docs/migration/v0.27.md#spa-rpc-body-value"
                .to_string(),
        );
    }
    // Records that gained fields in v0.27.0: a hand-written literal misses them.
    if message.contains("missing field")
        && [
            "embedded",
            "sessionTransport",
            "onFrame",
            "frameMode",
            "discard",
        ]
        .iter()
        .any(|f| message.contains(f))
    {
        return Some(
            "since v0.27.0 `App.WebOpts` has `embedded` and `sessionTransport`, \
             `WebSocketServerCfg` has `onFrame` and `frameMode`, and `App.DurableWiring` \
             has `discard`: add the fields, or start from the defaults \
             (`{ App.webDefaults | port = 8000 }`, `Ws.defaultCfg |> Ws.with...`, \
             `App.withDurable`). see docs/migration/v0.27.md#webopts-record-literals"
                .to_string(),
        );
    }
    if message.contains("Value") && body_calls(body, sky, "Std.Auth", "Auth", "verifyToken") {
        return Some(
            "`Auth.verifyToken` returns the claims as a JSON `Value` since v0.27.0 (it \
             was `Result Error a`, which let each caller pick any claims type unchecked). \
             Read a claim with a decoder: `Auth.verifyToken secret token |> Result.andThen \
             (Decode.decodeValue (Decode.field \"sub\" Decode.string))`. \
             See docs/migration/v0.27.md#auth-verifytoken-json"
                .to_string(),
        );
    }
    if (message.contains("Cookie") || message.contains("Response"))
        && body_calls(body, sky, "Sky.Http.Server", "Server", "withCookie")
    {
        return Some(
            "`Server.withCookie` takes `name value attrs response` since v0.27.0 (it was \
             typed `any`, an unchecked cast). Attach a built `Cookie` with \
             `Server.addCookie someCookie resp`, and write the 3-argument form as \
             `Server.addCookie (Server.cookie name value) resp`. \
             See docs/migration/v0.27.md#server-withcookie-typed"
                .to_string(),
        );
    }
    None
}

/// The stdlib combinators that were unchecked before v0.27.0 (no annotation
/// and no check-only scheme, so every call site was a wildcard): a type error
/// in a def that calls one names the change and its migration anchor.
fn checked_combinator_hint(
    body: &Body,
    sky: &dyn hir::SkyDb,
    at: Option<base::Span>,
) -> Option<String> {
    const NEWLY_CHECKED: [(&str, &str, &str); 9] = [
        ("Sky.Core.Result", "Result", "map"),
        ("Sky.Core.Result", "Result", "withDefault"),
        ("Sky.Core.Result", "Result", "andThen"),
        ("Sky.Core.Result", "Result", "mapError"),
        ("Sky.Core.Maybe", "Maybe", "isJust"),
        ("Sky.Core.Maybe", "Maybe", "isNothing"),
        ("Sky.Core.Basics", "Basics", "identity"),
        ("Sky.Core.Basics", "Basics", "always"),
        ("Sky.Core.Basics", "Basics", "not"),
    ];
    let at = at?;
    // The head of an application or a pipe (`f a b`, `x |> f a`).
    let head = |mut e: hir::ExprId| loop {
        match &body.exprs[e] {
            Expr::Call(callee, _) => e = *callee,
            Expr::Binop { op, rhs, .. } if op.as_str() == "|>" => e = *rhs,
            Expr::Binop { op, lhs, .. } if op.as_str() == "<|" => e = *lhs,
            _ => return e,
        }
    };
    let is = |e: hir::ExprId, module: &str, pseudo: &str, name: &str| match &body.exprs[e] {
        Expr::Var(Res::Kernel { module: m, func }) => m.as_str() == pseudo && func.as_str() == name,
        Expr::Var(Res::Def(d)) => sky
            .def_loc(*d)
            .is_some_and(|l| l.name.as_str() == name && sky.module_name(l.module) == module),
        _ => false,
    };
    // Only an error whose innermost enclosing call (or pipe) is a call of one
    // of them: a clash in a call nested in its arguments
    // (`Result.map f (Decode.decodeString dbDecoder s)`) is that call's, and
    // another mistake in the same def keeps its own message.
    let innermost = body
        .exprs
        .iter()
        .filter(|(_, x)| match x {
            Expr::Call(..) => true,
            Expr::Binop { op, .. } => matches!(op.as_str(), "|>" | "<|"),
            _ => false,
        })
        .filter_map(|(e, _)| {
            let sp = body.expr_span(e)?;
            (sp.file == at.file && sp.range.0 <= at.range.0 && at.range.1 <= sp.range.1)
                .then_some((sp.range.1 - sp.range.0, e))
        })
        .min_by_key(|(len, _)| *len)
        .map(|(_, e)| e)?;
    let (module, _, name) = NEWLY_CHECKED
        .iter()
        .find(|(m, p, n)| is(head(innermost), m, p, n))?;
    let short = module.rsplit('.').next().unwrap_or(module);
    Some(format!(
        "since v0.27.0 `{short}.{name}` is type-checked (it had no signature, so any \
         argument passed). Fix: give it the type it takes, for example a function from \
         the `Ok` value's type for `Result.map`. \
         See docs/migration/v0.27.md#stdlib-combinators-are-checked"
    ))
}

fn trim_leading_ws(src: &str, span: base::Span) -> base::Span {
    let start = span.range.0 as usize;
    let end = (span.range.1 as usize).min(src.len());
    if start >= end {
        return span;
    }
    let mut ns = start;
    for ch in src[start..end].chars() {
        if ch.is_whitespace() {
            ns += ch.len_utf8();
        } else {
            break;
        }
    }
    if ns == start || ns >= end {
        return span;
    }
    base::Span::new(span.file, ns as u32, span.range.1)
}

/// One accumulated `[E2008]` finding: the offending key type, the def it is
/// attributed to, and the span it is best reported at.
struct DictKeyFinding {
    /// `Ty::render_pretty()` of the key — the dedup identity.
    rendered: String,
    key: Ty,
    /// The def whose name tags the message (`[grid] …`).
    def_name: String,
    span: Option<Span>,
    /// The span came from a WRITTEN type annotation rather than an inferred
    /// expression type.
    from_annotation: bool,
}

/// Accumulates the `[E2008]` findings for ONE MODULE and picks the span each is
/// best reported at.
///
/// **Deduplication is by the KEY TYPE's rendering, per module — not per def, and
/// not per occurrence.** This is a UX decision with teeth. A single
/// `Dict ( Int, Int ) v` field on a Sky.Live `Model` flows into the inferred
/// type of EVERY def that touches the model — `init`, `update`, `view`, every
/// helper — and each of those defs mentions it in most of its expressions.
/// Reporting per occurrence would bury the user under dozens of copies of one
/// message; reporting per def would still emit one per handler. There is exactly
/// ONE defect (the key type) and exactly ONE fix (change how the key is
/// encoded), so there is one diagnostic. A second, genuinely DIFFERENT offending
/// key type in the same module still gets its own.
///
/// **Span preference** (best caret first):
///   1. the def's own WRITTEN annotation type — the text the user must edit;
///   2. otherwise the EARLIEST-STARTING inferred-expression span carrying the
///      type — the first place in the file the offending dictionary appears,
///      which is where it gets built (`Dict.insert ( 1, 2 ) "a" Dict.empty`)
///      rather than some later read of it. Shortest span breaks a start tie, so
///      the caret lands on the callee rather than spanning the whole call, and
///      the choice is deterministic (L4).
#[derive(Default)]
struct DictKeyScan {
    found: Vec<DictKeyFinding>,
}

impl DictKeyScan {
    /// Fold one type's offending keys (as [`dictkey::unsupported_keys`] lists
    /// them) into the scan: a declared signature's or one expression's
    /// inferred type's.
    fn add_keys(&mut self, keys: &[Ty], def_name: &str, span: Option<Span>, from_annotation: bool) {
        for key in keys.iter().cloned() {
            let rendered = key.render_pretty();
            match self.found.iter_mut().find(|f| f.rendered == rendered) {
                Some(slot) => {
                    if better_dict_key_span(span, from_annotation, slot.span, slot.from_annotation)
                    {
                        slot.span = span;
                        slot.from_annotation = from_annotation;
                        slot.def_name = def_name.to_string();
                    }
                }
                None => self.found.push(DictKeyFinding {
                    rendered,
                    key,
                    def_name: def_name.to_string(),
                    span,
                    from_annotation,
                }),
            }
        }
    }
}

/// Is `(cand, cand_anno)` a better anchor than the incumbent? See the span
/// preference documented on [`DictKeyScan`].
fn better_dict_key_span(
    cand: Option<Span>,
    cand_anno: bool,
    cur: Option<Span>,
    cur_anno: bool,
) -> bool {
    match (cand, cur) {
        (None, _) => false,
        (Some(_), None) => true,
        (Some(c), Some(k)) => {
            if cand_anno != cur_anno {
                return cand_anno;
            }
            let (cl, kl) = (c.range.1 - c.range.0, k.range.1 - k.range.0);
            (c.range.0, cl) < (k.range.0, kl)
        }
    }
}

/// `def name → span of the TYPE in its `name : Type` annotation`, read straight
/// off the CST.
///
/// `hir`'s `def_spans` records only a `Decl::Value`'s NAME token (it exists for
/// goto-definition), so an `[E2008]` anchored from it lands on `grid` in
/// `grid = …` — one line below the `grid : Dict Coord String` the user actually
/// has to edit. The annotation's type node is the honest caret for a defect that
/// IS the written type, and the CST already carries its range, so nothing in
/// `hir` or `ty::Ty` needs a new span channel to reach it.
///
/// `file` supplies the `FileId` (a `base::Span` carries one; a `text_range` does
/// not).
fn annotation_type_spans(parse: &syntax::Parse, file: base::FileId) -> HashMap<String, Span> {
    use syntax::ast::AstNode;
    let mut out = HashMap::new();
    for decl in parse.tree().decls() {
        let syntax::ast::Decl::TypeAnno(a) = decl else {
            continue;
        };
        let (Some(name), Some(ty)) = (a.name(), a.ty()) else {
            continue;
        };
        let r = ty.syntax().text_range();
        out.entry(name.text().to_string())
            .or_insert_with(|| Span::new(file, u32::from(r.start()), u32::from(r.end())));
    }
    out
}

/// Every unqualified type reference in a module of `to_check` that names no
/// type in the program: not in scope there (the resolver's
/// `lenient_types`), declared by no module, and used by no module outside
/// `to_check` (the stdlib's and dependencies' own lenient names are the
/// kernel-backed types such as `Dict`, which have no `.sky` declaration).
/// An un-imported type that some module declares stays accepted, as before.
pub fn undefined_types(
    sky: &dyn hir::SkyDb,
    to_check: &[ModuleId],
) -> Vec<(ModuleId, base::Name, base::Span)> {
    let checked: std::collections::HashSet<ModuleId> = to_check.iter().copied().collect();
    if !to_check
        .iter()
        .any(|m| !sky.resolve(*m).lenient_types.is_empty())
    {
        return Vec::new();
    }
    let mut known: std::collections::HashSet<String> = std::collections::HashSet::new();
    for m in sky.module_ids() {
        let resolved = sky.resolve(m);
        for k in resolved.type_refs.keys() {
            known.insert(crate::nominal::base(k).to_string());
        }
        if !checked.contains(&m) {
            for (n, _) in &resolved.lenient_types {
                known.insert(n.as_str().to_string());
            }
        }
    }
    let mut out = Vec::new();
    let mut seen: std::collections::HashSet<(ModuleId, base::Span)> =
        std::collections::HashSet::new();
    for &m in to_check {
        for (n, sp) in &sky.resolve(m).lenient_types {
            if !known.contains(n.as_str()) && seen.insert((m, *sp)) {
                out.push((m, n.clone(), *sp));
            }
        }
    }
    out
}

/// Typecheck `to_check` module ids against the world built from every module in
/// `db` (stdlib + deps + entry). Never panics; partial results + diagnostics (L7).
pub fn check_modules(db: &dyn TyDb, to_check: &[ModuleId]) -> CheckOutput {
    // The FULL world (passes 1-6): the accept/reject checker runs `!use_inferred`
    // inference, which consults the body-derived `app_check_sigs` /
    // `any_result_check_sigs` pins. `type_world` (declarations only) omits them so
    // it can backdate on the salsa backend — the checker takes `check_world`.
    check_modules_with_world(db, db.check_world(), to_check)
}

/// [`check_modules`] against an ALREADY-ASSEMBLED world.
///
/// The one seam the shared-world corpus path (`crate::shared`) needs: it forks a
/// prebuilt stdlib world and folds in the case's modules, so it must hand the
/// checker that world instead of having the checker demand a fresh
/// `db.check_world()` — which is the whole 1.29 s/case this exists to remove.
/// Everything after the world is obtained is shared verbatim between the two
/// paths, so a divergence can only come from the world, never from the checking.
pub fn check_modules_with_world(
    db: &dyn TyDb,
    world: std::sync::Arc<crate::sig::World>,
    to_check: &[ModuleId],
) -> CheckOutput {
    check_modules_with_world_reporting(db, world, to_check, true)
}

/// The build driver consumes the verdict and diagnostics, then discards all
/// reporting-only DefType trees before lowering. Avoid collecting those trees
/// at all; inference, authoritative scans, world and diagnostic ordering are
/// exactly the same as the reporting API. Tooling/reporting callers retain the
/// original check_modules_with_world behavior.
pub fn check_modules_with_world_without_report_types(
    db: &dyn TyDb,
    world: std::sync::Arc<crate::sig::World>,
    to_check: &[ModuleId],
) -> CheckOutput {
    check_modules_with_world_reporting(db, world, to_check, false)
}

fn check_modules_with_world_reporting(
    db: &dyn TyDb,
    world: std::sync::Arc<crate::sig::World>,
    to_check: &[ModuleId],
    report_types: bool,
) -> CheckOutput {
    // One ground descriptor cache for every inference run of this check
    // (#350 C2): a ground sub-tree many signatures share is built once.
    // Caller-owned, dropped when the check returns.
    let _shapes = crate::ground_shape_scope(&world);
    let sky = db.as_sky_db();
    let mut out = CheckOutput::default();
    // One table for the recorded expression types of every def this check
    // scans (#350 C3), with the `[E2008]` key lists of its nodes: a type many
    // defs share (the `Model` of every whole-model def) is read back and
    // scanned once for the check, not once per def. Local to this call: no
    // reference into it leaves the check (`CheckOutput` holds none).
    let mut recorded_target = crate::infer::ReadBackTarget::new();
    let mut key_memo = HashMap::new();
    // The `[E2008]` key lists of the declared signatures, per stored node of
    // the world (#350 C5): the `Model` every whole-model annotation names is
    // scanned once for the check. The keys name the world's store, which
    // outlives this call.
    let mut sig_key_memo = HashMap::new();

    // Elm-like import-cycle rejection. An app-module import cycle otherwise
    // leaves the cycle's unannotated defs at wildcard flex (the sig pass defers
    // cyclic SCCs), which defeats the `go build` backstop and lets cross-cycle
    // misuse slip through `sky check`. Reject each cycle once, attributed to a
    // member actually being checked. (The oracle types cycles; Sky deliberately
    // diverges — verified 0 cycles in the corpus + stdlib, so this rejects only
    // a future cycle a project might introduce.)
    let to_check_set: std::collections::HashSet<ModuleId> = to_check.iter().copied().collect();
    for group in crate::sig::app_import_cycle_groups(sky) {
        let Some(&anchor) = group.iter().find(|m| to_check_set.contains(m)) else {
            continue;
        };
        let mut names: Vec<String> = group
            .iter()
            .map(|m| sky.module_name(*m).to_string())
            .collect();
        names.sort();
        let labels = sky
            .resolve(anchor)
            .def_spans
            .first()
            .map(|(_, s)| {
                vec![diagnostics::Label {
                    span: *s,
                    message: "this module is part of an import cycle".into(),
                }]
            })
            .unwrap_or_default();
        out.name_errors += 1;
        out.diagnostics.push(Diagnostic {
            severity: Severity::Error,
            code: Code("E1010".to_string()),
            message: format!(
                "Import cycle: the modules {} import each other, forming a cycle. \
                 Sky rejects import cycles — break it by extracting the shared \
                 definitions into a separate module that both import.",
                names.join(" ↔ ")
            ),
            labels,
            suggestion: None,
        });
    }

    // `[E1001]` for an unqualified type name that names no type anywhere in
    // the program (see `undefined_types`). The resolver accepts such a name
    // leniently and the checker used to treat it as an opaque nominal, so
    // `type alias R = { card : CardView }` with no `CardView` was reported as
    // `type mismatch: CardView vs record` at a use site, never at the name.
    for (_, name, span) in undefined_types(sky, to_check) {
        out.name_errors += 1;
        out.diagnostics.push(
            Diagnostic::error("E1001", format!("Undefined name: {}", name.as_str()))
                .with_label(span, "not defined"),
        );
    }

    // `[E2011]` sites from every module under check, with the source text of
    // their module (for the label span trim).
    let mut topic_sites: Vec<crate::pubsub_topic::TopicSite> = Vec::new();
    let mut computed_topics: Vec<crate::pubsub_topic::ComputedTopic> = Vec::new();
    let mut topic_src: HashMap<String, String> = HashMap::new();
    // `[E2020]` session state sites, across every module under check.
    let mut session_scan = crate::session_state::SessionScan::default();
    let recursive_alias_declared = to_check.iter().any(|m| {
        sky.resolve(*m)
            .diagnostics
            .iter()
            .any(|d| d.code.0 == "E1016")
    });
    for &mid in to_check {
        let mname = sky.module_name(mid).to_string();
        // Module source text — used to tighten an E2001 label span to the first
        // non-whitespace byte of the offending expression's region (see
        // `trim_leading_ws`). A body-RHS span (e.g. the whole `main = <expr>`
        // binding) recorded by the resolver includes the leading newline +
        // indentation between `=` and the expression, so its start byte lands on
        // the `main =` line; trimming re-anchors the caret under the real
        // sub-expression (`"not an int"`), matching the Haskell oracle.
        let module_src = sky.module_parse(mid).syntax().text().to_string();
        let resolved = sky.resolve(mid);
        // Surface unresolved-name diagnostics (additive — see `name_errors`).
        for d in &resolved.diagnostics {
            if d.severity == Severity::Error {
                out.name_errors += 1;
                out.diagnostics.push(d.clone());
            }
        }
        // C-13: a recursive type alias (`[E1016]`) has no finite expansion, so
        // every type that mentions it is meaningless to infer against. Checking
        // on only buried the real cause under a `record vs Node` mismatch, and
        // the build driver reports type errors before name errors, so the user
        // never saw `[E1016]`. Stop at the declaration error instead.
        if recursive_alias_declared {
            continue;
        }
        // A declaration whose type is too large to expand (an alias chain
        // that grows at each step) was stored as the error type: report it
        // here, once per declaration (`World::expand_in_store`).
        let file = resolved.def_spans.first().map(|(_, s)| s.file);
        for o in world.oversized.iter().filter(|o| o.module == mid) {
            out.type_errors += 1;
            out.diagnostics.push(Diagnostic {
                severity: Severity::Error,
                code: Code("E2001".to_string()),
                message: crate::sig::type_too_large_message(),
                labels: file
                    .map(|f| {
                        vec![diagnostics::Label {
                            span: Span::new(f, o.range.0, o.range.1),
                            message: "this type".into(),
                        }]
                    })
                    .unwrap_or_default(),
                suggestion: None,
            });
        }
        let names: HashMap<base::DefId, String> = resolved
            .top_defs
            .iter()
            .map(|td| (td.def, td.name.as_str().to_string()))
            .collect();

        // `[E2008]` state, accumulated across the WHOLE module (see
        // `DictKeyScan` for why the dedup is per module, not per def).
        let anno_spans = resolved
            .def_spans
            .first()
            .map(|(_, s)| annotation_type_spans(&sky.module_parse(mid), s.file))
            .unwrap_or_default();
        let mut dict_keys = DictKeyScan::default();
        // `[E2009]` state, accumulated across the WHOLE module (same per-module
        // dedup as `[E2008]`: one offending `Codec.auto`-family call, one
        // diagnostic).
        let mut codec_elems = codec_elem::CodecElemScan::default();
        // `[E2010]` state (per module, one diagnostic per offending call).
        let mut form_submits = crate::form_submit::FormSubmitScan::default();
        // `[E2013]` state (per module, one diagnostic per offending argument).
        let mut ffi_ifaces = crate::ffi_iface::IfaceScan::default();
        let mut eq_scan = crate::eq_check::EqScan::default();
        // `[E2022]` state (per module, one diagnostic per offending call).
        let mut sql_scan = crate::sql_param_check::SqlScan::default();

        // `[E1011]` — `Sky.Ffi` is stdlib-only. `Ffi.call` / `Ffi.callPure` /
        // `Ffi.callTask` reach a registered Go binding by NAME and infer to a
        // free type, so in app code they would be an escape hatch around the
        // `Result Error a` every Go-FFI call is held to. `Ffi.kernel "Sym"`
        // binds a runtime kernel and trusts the def's annotation without
        // comparing it to the kernel's real signature: `probe : String -> Int =
        // Ffi.kernel "Crypto_sha256"` compiled and panicked at run time. The
        // stdlib uses them behind declared, audited signatures (`Std.Decimal`,
        // `Std.Time`, `Sky.Core.Crypto`, …); app code calls the typed stdlib
        // function or a `sky add` binding instead.
        //
        // Every module in `to_check` is app code by construction: the build
        // never re-checks the stdlib. A module is NOT exempt by its name — a
        // project module declared `module Sky.Evil` used to pass this scan
        // because its name sat in the reserved namespace. The only exemptions
        // are the build's explicit grants (`hir::FfiTrust`: compiler-owned
        // bundled source, and the Sky.Spa split's generated `Spa_*` plumbing).
        // `ty::stdlib_bodies` (the `stdlib-bodies` gate) checks the stdlib's
        // own bodies through this function and grants each stdlib module the
        // same way the editor does.
        {
            for body in resolved.bodies.values() {
                // The literal symbol of each `Ffi.kernel "Sym"` application in
                // this body, keyed by the callee expression (ids are per body).
                let mut kernel_syms: HashMap<ExprId, String> = HashMap::new();
                for (_, expr) in body.exprs.iter() {
                    let Expr::Call(f, args) = expr else {
                        continue;
                    };
                    let is_kernel = matches!(
                        &body.exprs[*f],
                        Expr::Var(Res::Kernel { module, func })
                            if module.as_str() == "Ffi" && func.as_str() == "kernel"
                    );
                    if !is_kernel {
                        continue;
                    }
                    if let Some(Expr::Str(sym)) = args.first().map(|a| &body.exprs[*a]) {
                        kernel_syms.insert(*f, sym.to_string());
                    }
                }
                for (e, expr) in body.exprs.iter() {
                    let Expr::Var(Res::Kernel { module, func }) = expr else {
                        continue;
                    };
                    // A member of a kernel pseudo-module with no static member
                    // list (`Webview`, `Live`, `Tui`, `Cli`, `Jobs`) resolves
                    // leniently when its module is not imported. With no
                    // signature it would type as a fresh variable and lower to
                    // `rt.<Mod>_<func>` — a runtime kernel bound with a type the
                    // checker cannot know, the `[E1011]` hole by another name.
                    // Every real member has a signature (the stdlib's own def
                    // of it), so a member without one is refused.
                    let key = (module.as_str().to_string(), func.as_str().to_string());
                    if module.as_str() != "Ffi"
                        && hir::kernel_functions(module.as_str()).is_none()
                        && !STDLIB_ONLY_FFI.contains(&func.as_str())
                        && !world.kernel_sigs().contains_key(&key)
                        && !world.check_kernel_sigs().contains_key(&key)
                    {
                        out.name_errors += 1;
                        out.diagnostics.push(Diagnostic {
                            severity: Severity::Error,
                            code: Code("E1001".to_string()),
                            message: format!(
                                "`{m}` has no member `{f}`",
                                m = module.as_str(),
                                f = func.as_str()
                            ),
                            labels: body
                                .expr_span(e)
                                .map(|sp| {
                                    vec![diagnostics::Label {
                                        span: trim_leading_ws(&module_src, sp),
                                        message: "no such member".into(),
                                    }]
                                })
                                .unwrap_or_default(),
                            suggestion: None,
                        });
                        continue;
                    }
                    if !STDLIB_ONLY_FFI.contains(&func.as_str()) {
                        continue;
                    }
                    // The resolver refuses plumbing spelled through another
                    // kernel qualifier (`Webview.kernel`) with its own `[E1011]`
                    // and never mints this `Res::Kernel`. A reference that still
                    // carries one (a future resolution path) is refused here
                    // too, and no grant opens it: a grant opens `Sky.Ffi` only.
                    let granted = module.as_str() == "Ffi" && {
                        let symbol = kernel_syms.get(&e).map(String::as_str);
                        sky.ffi_member_allowed(&mname, func.as_str(), symbol)
                    };
                    if granted {
                        continue;
                    }
                    let symbol = kernel_syms.get(&e).map(String::as_str);
                    let (message, suggestion) = ffi_stdlib_only_text(&world, func.as_str(), symbol);
                    out.name_errors += 1;
                    out.diagnostics.push(Diagnostic {
                        severity: Severity::Error,
                        code: Code("E1011".to_string()),
                        message,
                        labels: body
                            .expr_span(e)
                            .map(|sp| {
                                vec![diagnostics::Label {
                                    span: trim_leading_ws(&module_src, sp),
                                    message: "stdlib-only".into(),
                                }]
                            })
                            .unwrap_or_default(),
                        suggestion: Some(format!(
                            "{suggestion} see docs/migration/v0.27.md#sky-ffi-is-stdlib-only"
                        )),
                    });
                }
            }
        }

        // `[E1011]` — `Spa.withHoldFree` is generated-only (v0.29.0). It lets
        // the Sky.Spa client run an input Msg while a hold RPC is in flight,
        // which keeps Sky.Live's order only for the pairs the split proves
        // commute (`spa_partition::hold_free_pairs`). A hand-written call
        // could list any pair and bring back the reordering the hold exists to
        // prevent, so a reference is refused in every module the build did not
        // grant the split's `Spa_*` plumbing (a project the split generated,
        // `[spa] generated = true`, or compiler-owned source).
        if !sky.ffi_member_allowed(&mname, "kernel", Some("Spa_withHoldFree")) {
            for body in resolved.bodies.values() {
                for (e, expr) in body.exprs.iter() {
                    let Expr::Var(Res::Def(d)) = expr else {
                        continue;
                    };
                    let Some(loc) = sky.def_loc(*d) else {
                        continue;
                    };
                    if loc.name.as_str() != "withHoldFree"
                        || &*sky.module_name(loc.module) != "Std.Spa"
                    {
                        continue;
                    }
                    out.name_errors += 1;
                    out.diagnostics.push(Diagnostic {
                        severity: Severity::Error,
                        code: Code("E1011".to_string()),
                        message: "`Spa.withHoldFree` is not exposed to application code. Only the \
                                  Sky.Spa split writes it: it lets an input Msg run while a hold \
                                  RPC is in flight, which is safe only for the pairs the split \
                                  proves commute. A pair listed by hand can run a Msg out of \
                                  order."
                            .to_string(),
                        labels: body
                            .expr_span(e)
                            .map(|sp| {
                                vec![diagnostics::Label {
                                    span: trim_leading_ws(&module_src, sp),
                                    message: "generated-only".into(),
                                }]
                            })
                            .unwrap_or_default(),
                        suggestion: Some(
                            "remove the call: `sky build --target web:app` derives the pairs from \
                             `update` and adds them to the generated client. \
                             see docs/errors/E1011-not-exposed.md"
                                .to_string(),
                        ),
                    });
                }
            }
        }

        // `[E2014]` — a literal `Regex.fromString` pattern that is not valid
        // RE2. The same parse `regexp.Compile` runs (re2_syntax.rs), so the
        // program is refused with source context instead of an `Err` at run
        // time. A pattern built at run time (an interpolation, a variable) is
        // checked by the Result, not here.
        for body in resolved.bodies.values() {
            for (lit, pattern) in regex_literals(body, sky) {
                let Err(e) = crate::re2_syntax::validate(&pattern) else {
                    continue;
                };
                out.type_errors += 1;
                out.diagnostics.push(Diagnostic {
                    severity: Severity::Error,
                    code: Code("E2014".to_string()),
                    message: format!(
                        "This regular expression is not valid RE2, so `Regex.fromString` would \
                         return `Err` for it every time: {}. See docs/errors/E2014-invalid-regex.md",
                        e.message()
                    ),
                    labels: body
                        .expr_span(lit)
                        .map(|sp| {
                            vec![diagnostics::Label {
                                span: trim_leading_ws(&module_src, sp),
                                message: e.code.text().to_string(),
                            }]
                        })
                        .unwrap_or_default(),
                    suggestion: Some(REGEX_LITERAL_TIP.to_string()),
                });
            }
            // `[E2023]` — `Origin.fromString` takes a valid origin literal only
            // (origin_literal.rs): an invalid literal, a computed argument or a
            // reference passed as a value is refused, so the host of a request
            // never comes from data. One walk of the bodies with `[E2014]`.
            for r in crate::origin_literal::refused(body, sky) {
                out.type_errors += 1;
                out.diagnostics.push(Diagnostic {
                    severity: Severity::Error,
                    code: Code("E2023".to_string()),
                    message: format!("{}. See docs/errors/E2023-invalid-origin.md", r.why),
                    labels: body
                        .expr_span(r.expr)
                        .map(|sp| {
                            vec![diagnostics::Label {
                                span: trim_leading_ws(&module_src, sp),
                                message: "invalid origin".into(),
                            }]
                        })
                        .unwrap_or_default(),
                    suggestion: Some(ORIGIN_LITERAL_TIP.to_string()),
                });
            }
        }

        let module_diag_start = out.diagnostics.len();
        for (def, body) in &resolved.bodies {
            let dname = names.get(def).cloned().unwrap_or_default();
            // `with_record_exprs` makes the solved per-expression types readable
            // after inference WITHOUT changing inference (see its doc comment).
            // The `[E2008]` scan below needs them to catch a composite key that
            // exists only in an INFERRED type — `Dict.insert ( 1, 2 ) "a"
            // Dict.empty` in an unannotated binding writes no `Dict` type
            // anywhere, so an annotation-only check would miss it entirely.
            let mut infer = Infer::new(&world, sky)
                .with_self_def(Some(*def))
                .with_record_exprs(true);
            // Annotation gate (M3 residual): a def with a DECLARED signature is
            // checked against it (params seeded + body result unified with the
            // declared type), so a body that contradicts its own annotation is
            // rejected. Unannotated defs keep the lenient body-only inference
            // that preserves accept-parity. Scoped to `to_check` (never the
            // trusted stdlib) so only app-code annotations are tightened.
            // Read from the world's store, not rebuilt (#350 C5).
            let inferred = match world.value_sigs().get(def) {
                Some(scheme) => {
                    infer.infer_def_against_sig(body, scheme);
                    None
                }
                None => infer.infer_def(body),
            };
            // A recursive group's error that the def's own run also found
            // (the same code, place and text) is reported once.
            let own = &infer.errors;
            let group_only = world
                .app_group_errors
                .get(def)
                .into_iter()
                .flatten()
                .filter(|g| {
                    !own.iter()
                        .any(|e| e.code == g.code && e.span == g.span && e.message == g.message)
                });
            for err in own.iter().chain(group_only) {
                out.type_errors += 1;
                out.diagnostics.push(Diagnostic {
                    severity: Severity::Error,
                    code: Code(err.code.to_string()),
                    // The `-- TYPE MISMATCH --` header already names the category;
                    // don't repeat it in the message (was `Type mismatch — type
                    // mismatch: …`). Keep the `[def]` context tag.
                    message: format!("[{dname}] {}", err.message),
                    labels: err
                        .span
                        .map(|s| {
                            vec![diagnostics::Label {
                                span: trim_leading_ws(&module_src, s),
                                message: "this expression".into(),
                            }]
                        })
                        .unwrap_or_default(),
                    suggestion: builder_cfg_migration_hint(&err.message)
                        .or_else(|| order_migration_hint(&err.message, body, sky))
                        .or_else(|| secret_migration_hint(&err.message))
                        .or_else(|| regex_migration_hint(&err.message))
                        .or_else(|| ffi_format3_hint(&err.message, body, sky))
                        .or_else(|| ffi_result_hint(&err.message, body))
                        .or_else(|| cast_migration_hint(&err.message, body, sky))
                        .or_else(|| checked_combinator_hint(body, sky, err.span)),
                });
            }

            // ---- [E2008] unsupported `Dict` key -------------------------
            //
            // A `Dict k v` is a Go `map[string]v`; only String/Int/Float/Char/
            // Bool decode back out. A COMPOSITE key can NEVER work — `%v` is not
            // injective on composites, so two distinct keys collide and one
            // entry is silently lost — and it used to surface as the runtime
            // panic `rt.Dict: unsupported key type` from a program `sky check`
            // had passed. A panic out of well-typed Sky is exactly what this
            // language promises not to do, so it is a type error instead.
            //
            // Both faces are scanned: the DECLARED annotation (best caret, and
            // the case a user can read off their own source) and every INFERRED
            // expression type (the unannotated case an annotation-only check
            // would miss). `dictkey::classify` is SILENT on anything not pinned
            // to a concrete type, so a key-polymorphic `Dict k v` — ordinary,
            // valid Sky — never fires. See `dictkey.rs` for that rule.
            if let Some(scheme) = world.value_sigs().get(def) {
                // The test reference scans the owned rebuild.
                #[cfg(test)]
                let keys = if crate::infer::FORCE_OWNED_SCHEMES.with(|f| f.get()) {
                    std::rc::Rc::new(dictkey::unsupported_keys(&scheme.to_ty()))
                } else {
                    dictkey::unsupported_keys_sig(scheme.ty(), &mut sig_key_memo)
                };
                #[cfg(not(test))]
                let keys = dictkey::unsupported_keys_sig(scheme.ty(), &mut sig_key_memo);
                if !keys.is_empty() {
                    dict_keys.add_keys(&keys, &dname, anno_spans.get(&dname).copied(), true);
                }
            }
            // Read the solved per-expression types ONCE (the accessor `mem::take`s
            // its buffer, so a second call returns empty) into one hash-consed
            // table. The `[E2008]` scan iterates them in recording (push) order,
            // which its first-seen dedup depends on; each distinct type's key
            // list is computed once. The scans below look types up by `ExprId`
            // (last recording wins) and rebuild only what they read.
            let recorded = infer.recorded_expr_table_into(&mut recorded_target);
            let table = recorded_target.table();
            // The scans after inference read the body with this run's bind-line
            // choices in place (the check path's choice, the one every later
            // pass reads through `TyDb::elaborated_body_of`;
            // docs/design/let-bind-lines.md §5). The type errors above and the
            // exhaustiveness pass below read the bind lines themselves.
            let choices = crate::BindElaboration {
                choices: infer.take_bind_choices().into_iter().collect(),
            };
            let elaborated = crate::elaborate_with(body, || Arc::new(choices));
            let post: &Body = elaborated.as_deref().unwrap_or(body);
            // The solved snapshot owns its data. No scan below needs the UF,
            // inference environments or local/generalisation scratch.
            drop(infer);
            for (e, r) in &recorded {
                let keys = dictkey::unsupported_keys_ref(table, *r, &mut key_memo);
                if !keys.is_empty() {
                    dict_keys.add_keys(&keys, &dname, body.expr_span(*e), false);
                }
            }

            // ---- [E2009] un-derivable codec element ---------------------
            //
            // `Codec.auto` derives a codec by reflecting over a witness record
            // VALUE's Go type. A `List <Rec>` field whose witness list is EMPTY,
            // with no `: Codec T` annotation pinning the element, lowers to Go
            // `[]any` and PANICS at decode (`Codec.auto: cannot decode kind
            // interface`) from a program that passed `sky check`. Fire only when
            // the witness's collection element is a genuinely-free inference var
            // (concrete / rigid-quantifier elements are silent — see
            // `codec_elem.rs`).
            let expr_ty = crate::tytable::ExprTypes::new(&recorded, table);
            codec_elem::scan_body(post, &expr_ty, sky, &dname, &mut codec_elems);

            // ---- [E2010] form-submit handler ---------------------------
            crate::form_submit::scan_body(post, &expr_ty, sky, &dname, &mut form_submits);

            // ---- [E2013] a Sky value where a Go interface is required ---
            crate::ffi_iface::scan_body(post, &expr_ty, sky, &dname, &mut ffi_ifaces);

            // ---- [E2018] `==` / `/=` on a function or a secret ----------
            crate::eq_check::scan_body(post, &expr_ty, &world, db, &dname, &mut eq_scan);

            // ---- [E2022] a `Secret` as a SQL parameter -------------------
            crate::sql_param_check::scan_body(post, &expr_ty, &world, db, &dname, &mut sql_scan);

            // ---- [E2011] literal pub/sub topic (collected; compared below,
            // across every module under check) --------------------------
            crate::pubsub_topic::scan_body(
                post,
                &expr_ty,
                sky,
                &mname,
                &module_src,
                &dname,
                &mut topic_sites,
                &mut computed_topics,
            );

            // ---- [E2020] session state (collected; decided below) --------
            crate::session_state::scan_body(post, &expr_ty, sky, &mname, &dname, &mut session_scan);

            // exhaustiveness (warnings, not type errors)
            let mut warns = exhaustive::check_body(body, &world, &module_src);
            // A pattern span starts at the trivia before it: point at the
            // pattern itself, as the type errors above do.
            for w in &mut warns {
                for l in &mut w.labels {
                    l.span = trim_leading_ws(&module_src, l.span);
                }
            }
            out.exhaustiveness_warnings += warns.len();
            out.diagnostics.extend(warns);

            if report_types {
                // per-def type entry: declared annotation wins, else inferred body.
                let name = names.get(def).cloned().unwrap_or_default();
                if name.is_empty() {
                    continue;
                }
                let (ty, declared) = match world.value_sigs().get_scheme(def) {
                    Some(s) => (s.ty.clone(), true),
                    None => (inferred.unwrap_or(Ty::Error), false),
                };
                out.def_types.push(DefType {
                    module: mname.clone(),
                    name,
                    ty,
                    declared,
                });
            }
        }

        // One `[E2008]` per distinct offending key type in this module.
        for f in &dict_keys.found {
            out.type_errors += 1;
            out.diagnostics.push(Diagnostic {
                severity: Severity::Error,
                code: Code("E2008".to_string()),
                message: format!("[{}] {}", f.def_name, dictkey::message(&f.key)),
                labels: f
                    .span
                    .map(|s| {
                        vec![diagnostics::Label {
                            span: trim_leading_ws(&module_src, s),
                            message: "this dictionary's key type".into(),
                        }]
                    })
                    .unwrap_or_default(),
                suggestion: Some(dictkey::suggestion()),
            });
        }

        // One `[E2013]` per Sky value passed for a Go interface parameter. The
        // application scan names the call and the interface, so in a def it
        // covers it replaces the unifier's `GoValue`-bound refusal of the same
        // mistake (which remains the only report for a binding used as a
        // value: bound to a name or passed to a higher-order function).
        let scanned: std::collections::HashSet<&str> = ffi_ifaces
            .found
            .iter()
            .map(|f| f.def_name.as_str())
            .collect();
        let before = out.diagnostics.len();
        let mut idx = 0usize;
        out.diagnostics.retain(|d| {
            idx += 1;
            idx <= module_diag_start
                || !(d.code.0 == "E2013"
                    && d.message.contains("is given where a Go FFI binding needs")
                    && d.message
                        .strip_prefix('[')
                        .and_then(|m| m.split_once("] "))
                        .is_some_and(|(def, _)| scanned.contains(def)))
        });
        out.type_errors -= before - out.diagnostics.len();
        for f in &ffi_ifaces.found {
            out.type_errors += 1;
            out.diagnostics.push(Diagnostic {
                severity: Severity::Error,
                code: Code("E2013".to_string()),
                message: format!("[{}] {}", f.def_name, crate::ffi_iface::message(f)),
                labels: f
                    .span
                    .map(|s| {
                        vec![diagnostics::Label {
                            span: trim_leading_ws(&module_src, s),
                            message: "this argument".into(),
                        }]
                    })
                    .unwrap_or_default(),
                suggestion: Some(crate::ffi_iface::suggestion()),
            });
        }

        // One `[E2018]` per `==` / `/=` on a function or a secret.
        for f in &eq_scan.found {
            out.type_errors += 1;
            out.diagnostics.push(Diagnostic {
                severity: Severity::Error,
                code: Code("E2018".to_string()),
                message: format!("[{}] {}", f.def_name, crate::eq_check::message(f)),
                labels: f
                    .span
                    .map(|s| {
                        vec![diagnostics::Label {
                            span: trim_leading_ws(&module_src, s),
                            message: "this comparison".into(),
                        }]
                    })
                    .unwrap_or_default(),
                suggestion: Some(crate::eq_check::suggestion()),
            });
        }

        // One `[E2022]` per call that binds a secret as a SQL parameter.
        for f in &sql_scan.found {
            out.type_errors += 1;
            out.diagnostics.push(Diagnostic {
                severity: Severity::Error,
                code: Code("E2022".to_string()),
                message: format!("[{}] {}", f.def_name, crate::sql_param_check::message(f)),
                labels: f
                    .span
                    .map(|s| {
                        vec![diagnostics::Label {
                            span: trim_leading_ws(&module_src, s),
                            message: "this SQL parameter".into(),
                        }]
                    })
                    .unwrap_or_default(),
                suggestion: Some(crate::sql_param_check::suggestion()),
            });
        }

        // One `[E2010]` per offending `onSubmit` call in this module.
        for f in &form_submits.found {
            out.type_errors += 1;
            out.diagnostics.push(Diagnostic {
                severity: Severity::Error,
                code: Code("E2010".to_string()),
                message: format!(
                    "[{}] {}",
                    f.def_name,
                    crate::form_submit::message(&f.reason)
                ),
                labels: f
                    .span
                    .map(|s| {
                        vec![diagnostics::Label {
                            span: trim_leading_ws(&module_src, s),
                            message: "this onSubmit argument".into(),
                        }]
                    })
                    .unwrap_or_default(),
                suggestion: Some(crate::form_submit::suggestion()),
            });
        }
        topic_src.insert(mname.clone(), module_src.clone());

        // One `[E2019]` per string-API pub/sub call with a computed topic.
        for c in computed_topics.drain(..) {
            out.type_errors += 1;
            out.diagnostics.push(Diagnostic {
                severity: Severity::Error,
                code: Code("E2019".to_string()),
                message: format!(
                    "[{}] {}",
                    c.def_name,
                    crate::pubsub_topic::computed_message(&c)
                ),
                labels: c
                    .span
                    .map(|s| {
                        vec![diagnostics::Label {
                            span: trim_leading_ws(&module_src, s),
                            message: "this topic is computed at run time".into(),
                        }]
                    })
                    .unwrap_or_default(),
                suggestion: Some(crate::pubsub_topic::computed_suggestion()),
            });
        }

        // One `[E2009]` per offending `Codec.auto`-family call in this module.
        for f in &codec_elems.found {
            out.type_errors += 1;
            out.diagnostics.push(Diagnostic {
                severity: Severity::Error,
                code: Code("E2009".to_string()),
                message: format!("[{}] {}", f.def_name, codec_elem::message(f.container)),
                labels: f
                    .span
                    .map(|s| {
                        vec![diagnostics::Label {
                            span: trim_leading_ws(&module_src, s),
                            message: "this codec witness".into(),
                        }]
                    })
                    .unwrap_or_default(),
                suggestion: Some(codec_elem::suggestion(f.container)),
            });
        }
    }
    // `[E2011]`: every publisher and subscriber of one literal topic, across
    // all modules under check, must agree on the payload type.
    for (i, j) in crate::pubsub_topic::mismatches(&topic_sites) {
        let this = &topic_sites[i];
        let other = &topic_sites[j];
        let src = topic_src
            .get(&this.module)
            .map(String::as_str)
            .unwrap_or("");
        out.type_errors += 1;
        out.diagnostics.push(Diagnostic {
            severity: Severity::Error,
            code: Code("E2011".to_string()),
            message: format!(
                "[{}] {}",
                this.def_name,
                crate::pubsub_topic::message(this, other)
            ),
            labels: this
                .span
                .map(|s| {
                    vec![diagnostics::Label {
                        span: trim_leading_ws(src, s),
                        message: "this payload type disagrees with another site of the topic"
                            .into(),
                    }]
                })
                .unwrap_or_default(),
            suggestion: Some(crate::pubsub_topic::suggestion()),
        });
    }
    // `[E2020]`: the session state is declared once, used through its own
    // handle, and never in the model, a Msg payload or a topic payload.
    for f in crate::session_state::findings(&session_scan, &topic_sites, &world, sky) {
        let src = topic_src.get(&f.module).map(String::as_str).unwrap_or("");
        out.type_errors += 1;
        out.diagnostics.push(Diagnostic {
            severity: Severity::Error,
            code: Code("E2020".to_string()),
            message: f.message,
            labels: f
                .span
                .map(|s| {
                    vec![diagnostics::Label {
                        span: trim_leading_ws(src, s),
                        message: f.label.into(),
                    }]
                })
                .unwrap_or_default(),
            suggestion: None,
        });
    }
    // A served routed page mismatch that follows from a per-use one is not
    // reported twice (v0.30.0).
    out.type_errors -= crate::obligations::drop_served_page_cascades(&mut out.diagnostics);
    // stable order for the type table (L4)
    out.def_types.sort_by(|a, b| {
        (a.module.as_str(), a.name.as_str()).cmp(&(b.module.as_str(), b.name.as_str()))
    });
    out
}

#[cfg(test)]
mod migration_hint_tests {
    use super::{builder_cfg_migration_hint, secret_migration_hint};

    #[test]
    fn secret_hint_fires_on_secret_vs_string_mismatch() {
        // The exact message shape the checker renders for a raw-String secret
        // passed to Auth.signToken / Jwt.hs256 after the Secret migration.
        let h = secret_migration_hint("type mismatch: `Secret` vs `String`")
            .expect("Secret/String mismatch must produce a migration hint");
        assert!(h.contains("Secret.fromEnv"), "hint names the fix: {h}");
        assert!(
            h.contains("Secret.reveal"),
            "hint names the escape hatch: {h}"
        );
        // order-independent: String-vs-Secret must also fire.
        assert!(secret_migration_hint("type mismatch: `String` vs `Secret`").is_some());
    }

    #[test]
    fn secret_hint_silent_on_unrelated_mismatch() {
        assert!(secret_migration_hint("type mismatch: `Int` vs `Bool`").is_none());
        // A String-only mismatch (no Secret in play) must not misfire.
        assert!(secret_migration_hint("type mismatch: `String` vs `Char`").is_none());
    }

    #[test]
    fn builder_and_secret_hints_are_distinct_and_dont_cross_fire() {
        assert!(builder_cfg_migration_hint("type mismatch: AppConfig _ _ vs record").is_some());
        assert!(secret_migration_hint("type mismatch: AppConfig _ _ vs record").is_none());
        assert!(builder_cfg_migration_hint("type mismatch: `Secret` vs `String`").is_none());
    }
}

/// A value memoised per DISTINCT type of one [`BodyTypes`] (v0.35.8): a reader
/// outside the type layer (the `sky check --security` engine) pays for each
/// distinct type once, as the lowerer's `goty` does, without holding a table
/// reference itself (#350: no project driver names one). Use one memo with
/// one `BodyTypes` value only.
#[derive(Debug, Clone)]
pub struct TypeMemo<V> {
    seen: std::collections::HashMap<TyRef, V>,
}

impl<V> Default for TypeMemo<V> {
    fn default() -> Self {
        TypeMemo {
            seen: std::collections::HashMap::new(),
        }
    }
}

impl<V: Clone> TypeMemo<V> {
    fn get_or(
        &mut self,
        types: &BodyTypes,
        r: Option<TyRef>,
        f: impl FnOnce(&Ty) -> V,
    ) -> Option<V> {
        let r = r?;
        if let Some(v) = self.seen.get(&r) {
            return Some(v.clone());
        }
        let v = f(&types.get_ref(r));
        self.seen.insert(r, v.clone());
        Some(v)
    }

    /// `f` of the type of expression `e`, computed once per distinct type.
    pub fn expr(&mut self, types: &BodyTypes, e: ExprId, f: impl FnOnce(&Ty) -> V) -> Option<V> {
        self.get_or(types, types.expr_ref(e), f)
    }

    /// `f` of the type of local `l`, computed once per distinct type.
    pub fn local(&mut self, types: &BodyTypes, l: LocalId, f: impl FnOnce(&Ty) -> V) -> Option<V> {
        self.get_or(types, types.local_ref(l), f)
    }

    /// Whether the type of `e` was already seen (and record it). For a walk
    /// that visits each distinct type once.
    pub fn first_expr(&mut self, types: &BodyTypes, e: ExprId, v: V) -> bool {
        match types.expr_ref(e) {
            Some(r) if !self.seen.contains_key(&r) => {
                self.seen.insert(r, v);
                true
            }
            _ => false,
        }
    }
}
