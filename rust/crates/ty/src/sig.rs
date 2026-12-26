//! Signature extraction (doc 06 §"SIGNATURES SOURCE"). Stdlib + kernel function
//! types come from their `name : Type` annotations (and `Ffi.kernel "K"` aliased
//! sigs) declared in `sky-stdlib/**/*.sky`; constructor types come from union
//! declarations; the four built-in super-typed operators come from a static
//! table. All read straight off the **AST** (`syntax::ast::Type`) so the
//! DefId-keyed body collision in `hir` is irrelevant here, and type aliases are
//! expanded transparently (record aliases → records so field access unifies;
//! function aliases like `Handler` → `Fun`).

use crate::declstore::{channel_eq, Channel, DeclStore, EqMemo, SchemeRef, SigRef, Sigs};
use crate::tytable::TyNode;
use crate::{Scheme, Ty};
use base::{DefId, ModuleId, Name};
use hir::{DefKind, SkyDb, TypeRes, KERNEL_MODULES};
use std::collections::{HashMap, HashSet};
use syntax::ast::{self, AstNode};
use syntax::{SyntaxKind, SyntaxNode};

/// One alias definition: its type parameters and its (unexpanded) body.
#[derive(Clone, PartialEq, Eq)]
struct AliasDef {
    params: Vec<String>,
    body: Ty,
}

/// The typed world: everything inference needs to look a name's scheme up.
///
/// `PartialEq`/`Eq` back salsa **backdating** of the `type_world` tracked query
/// (Stage D-2): the world is a pure function of every module's declarations
/// (annotations, unions, aliases) plus pass-3 inference of the stdlib
/// combinators — none of which a body-only edit to app code changes. So an app
/// body edit re-executes `World::build` but yields a value-equal `World`; salsa
/// backdates it and dependent `infer(DefId)` queries validate from memo rather
/// than re-inferring. See `skydb::type_world_query`.
#[derive(Default, Clone, PartialEq, Eq)]
pub struct World {
    /// Declaration channels are immutable during body passes. Forks detach only
    /// when declaration construction explicitly mutates one of these fields.
    decls: std::sync::Arc<WorldDecls>,
    /// The body-derived scheme channels ([`ShellSigs`]), in their own store.
    shell: ShellSigs,
    pub(crate) app_group_errors: HashMap<DefId, Vec<crate::infer::TypeError>>,
    /// CHECK-only: the unannotated app defs whose inference for
    /// `app_check_sigs` reported an error. A bind line on a call of one
    /// whose head stays unknown gives no second `[E2015]` (`crate::bind`).
    pub(crate) app_failed_defs: std::collections::HashSet<DefId>,
    /// Weak variables (C-2, pass 6b), keyed by their opaque type name
    /// (`variance::WEAK_PREFIX`): what the `[E2012]` message at a use names.
    pub weak_vars: HashMap<String, crate::variance::WeakVar>,
    /// The CONCRETE record type each call site passes at each param position of
    /// an UNANNOTATED def — harvested from every caller's inferred arg types
    /// (`harvest_callsite_param_records`). The checker resolves this at the call
    /// site (a call unifies the callee's param with the arg's type), but the
    /// callee's own per-def inference never sees it, so an unannotated
    /// `{ model | … }` update inside the callee is compiled with a polymorphic
    /// (open) `model` and DROPS un-updated fields (#166 unannotated). The
    /// record-update close in `infer` consults this to pin the base param to the
    /// concrete record its callers pass — the same record the checker already
    /// knows. `None` at a slot = no concrete record OR conflicting call sites
    /// (genuinely polymorphic use) → left open, reflective path preserved.
    /// Lowering-path only (never read on the check path). Keyed by def; the
    /// `Vec` is indexed by top-level param position.
    pub callsite_param_records: HashMap<DefId, Vec<Option<Ty>>>,
    /// The `(def, param-index)` slots pass 8 saw with CONFLICTING concrete
    /// records across call sites. `callsite_param_records[def][i] == None` is
    /// ambiguous on its own — it means *either* "conflicting call sites" *or*
    /// "no concrete record here yet" — and the two must not be confused when a
    /// harvest is **merged** into a world that already carries one (the
    /// incremental / shared-world path, `World::extend_bodies`). A conflict is
    /// sticky: once two callers disagree the slot stays open forever, so a later
    /// merge must not promote it back to `Some`. Whole-program builds populate
    /// it identically, so the two paths stay value-comparable.
    pub callsite_param_conflicts: HashSet<(DefId, usize)>,
    // The routed page carriers live on the shell, not in `WorldDecls`: the
    // check world re-runs their fixpoint over the app bodies
    // (`World::extend_query_bodies`), and a write to a `WorldDecls` field
    // there would deep-copy the whole declaration core that the
    // `type_world_query` memo still shares (#350).
    /// The defs whose uses tie a routed page type to the model's `page`
    /// field (v0.30.0, [`crate::obligations`] `PageTie`): `Std.App.withRoutes`,
    /// `Std.App.withOnNavigate` and every user def that reaches one of them. At each use on the check path, every
    /// `App f s page model msg key` in the instance is tied, so a generic
    /// helper is checked at each caller.
    pub routed_page_carriers: HashSet<DefId>,
    /// A user def is in [`World::routed_page_carriers`]: the program sets
    /// routes or a navigation hook. The rule for a runner use with no def
    /// under inference ([`crate::obligations::ties_served_app`]).
    pub routed_page_user_carriers: bool,
    /// The user defs whose runner uses are tied (the served tie,
    /// [`crate::obligations::ties_served_app`]): every user carrier and
    /// every user def that a carrier reaches. A runner use in any other def
    /// serves an app with no routes and no navigation hook.
    pub routed_page_served_defs: HashSet<DefId>,
}

/// Equality and canonicalisation of a set of scheme channels sharing one
/// store. Equality is by value: two canonical stores compare their node arrays
/// and maps directly (the numbering is a function of the values), anything
/// else is compared entry by entry, structurally.
macro_rules! sig_set_eq {
    ($set:ident { $($ch:ident),* }) => {
        impl $set {
            /// Renumber the store canonically: the channels in this fixed
            /// order, each by sorted key ([`DeclStore::canonicalize`]).
            pub(crate) fn canonicalize(&mut self) {
                let $set { store, $($ch,)* } = self;
                store.canonicalize(|f| {
                    $($ch.remap(f);)*
                });
            }
        }

        impl PartialEq for $set {
            fn eq(&self, other: &Self) -> bool {
                if self.store.is_canonical() && other.store.is_canonical() {
                    self.store.same_nodes(&other.store)
                        $(&& self.$ch.raw() == other.$ch.raw())*
                } else {
                    let mut memo = EqMemo::default();
                    true $(&& channel_eq(&self.store, &self.$ch, &other.store, &other.$ch, &mut memo))*
                }
            }
        }

        impl Eq for $set {}
    };
}

/// The body-derived scheme channels of a [`World`], in their own store (#350,
/// Grill A B1). Written by pass 4 (`bound_check_sigs` seeds) and passes 5-7,
/// canonicalised at the end of [`World::extend_decls`] and
/// [`World::extend_query_bodies`]. Read through the accessors of the same
/// names on [`World`].
#[derive(Default, Clone)]
pub(crate) struct ShellSigs {
    pub(crate) store: DeclStore,
    /// CHECK-only inferred schemes for unannotated app-module definitions.
    /// Includes polymorphic and Unit-parameter functions. Callers and numeric
    /// elaboration must see the same scheme, including numeric quantifiers.
    /// The ordinary lowering type world does not consume this channel.
    pub(crate) app_check_sigs: Channel<DefId>,
    /// CHECK-ONLY override of an ANNOTATED def's scheme, as callers see it
    /// (v0.27.0). Two writers:
    /// * pass 6 (D-ANY): the signature with every `any` filled from the body
    ///   (`coerce : a -> any; coerce x = x` → `a -> a`), so `any` is no longer
    ///   a cast;
    /// * pass 6b (C-2): an annotated CAF whose variables the value restriction
    ///   does not generalise, with those variables made weak.
    ///
    /// Same isolation as `check_sigs`/`app_check_sigs`: consulted only at
    /// `!use_inferred`, never by the lowerer → Go emission byte-identical.
    /// Empty on the lowerer path.
    pub(crate) any_result_check_sigs: Channel<DefId>,
    /// CHECK-ONLY schemes that carry a BOUND the def's own signature does not
    /// spell (v0.27.0 qualified bounds, `crate::obligations`). Two writers:
    /// * pass 4: the stdlib APIs that encode a free type by reflection
    ///   (`Codec.auto : encodable -> Codec encodable`, `App.withDurable`,
    ///   `Table.table`/`insert`, `Jobs.define`/`enqueue`, `Auth.signToken`),
    ///   whose `.sky` signatures stay as they are;
    /// * pass 6c: an annotated def whose body forces `Encodable` on one of its
    ///   plain variables (`persist : a -> Codec a; persist b = Codec.auto b`).
    ///
    /// Consulted FIRST at a `Res::Def` on the check path; never by the
    /// lowerer, so Go emission is unchanged.
    pub(crate) bound_check_sigs: Channel<DefId>,
    /// LOWERING-PATH ONLY: full closed-record result types for zero-param,
    /// unannotated top-level defs (D2). Consulted ONLY in the `Expr::Update` arm
    /// on the `use_inferred` (codegen region-type) path, to close the row var when
    /// a record update's base is an unannotated sibling `Res::Def` (which
    /// otherwise resolves to a fresh flex → the update reads back as the SUBSET of
    /// updated fields, while the emitted value is the FULL record → `go build`
    /// mismatch). Never consulted on the check path, so accept/reject + LSP are
    /// byte-identical. Populated by the pass after `any_result_check_sigs`.
    pub(crate) record_result_sigs: Channel<DefId>,
}

sig_set_eq!(ShellSigs {
    app_check_sigs,
    any_result_check_sigs,
    bound_check_sigs,
    record_result_sigs
});

/// The declaration scheme channels of a [`WorldDecls`], in one store. Read
/// through the accessors of the same names.
#[derive(Default, Clone)]
pub(crate) struct DeclSigs {
    pub(crate) store: DeclStore,
    /// Top-level value schemes from EXPLICIT annotations, keyed by `DefId`
    /// (matches `Res::Def`). Only these are surfaced to the lowerer as a
    /// "declared signature" (`Typer::value_sig`).
    pub(crate) value_sigs: Channel<DefId>,
    /// Schemes INFERRED for unannotated stdlib combinators (pass 3). Consulted
    /// by inference at a `Res::Def` call site (to pin results from arg types)
    /// but NOT exposed as declared signatures — the lowerer keeps its lenient
    /// body-inference path for these defs, so their own emission is unchanged.
    pub(crate) inferred_sigs: Channel<DefId>,
    /// Kernel function schemes, keyed by `(pseudo-module, func)`
    /// (matches `Res::Kernel`).
    pub(crate) kernel_sigs: Channel<(String, String)>,
    /// Precise combinator schemes consulted by the accept/reject CHECKER ONLY
    /// (`use_inferred == false`). Deliberately invisible to the lowerer
    /// (`use_inferred == true`) and to pass-3 inference, so call-site element
    /// pinning cannot perturb Go emission (see the pass-3 `Result`-only
    /// exclusion rationale at sig.rs ~line 180-189). Closes audit #3.
    pub(crate) check_sigs: Channel<DefId>,
    pub(crate) check_kernel_sigs: Channel<(String, String)>,
    /// The `Res::Kernel` face of [`World::bound_check_sigs`], keyed
    /// `(pseudo-module, func)`.
    pub(crate) bound_kernel_sigs: Channel<(String, String)>,
    /// Constructor schemes, keyed by constructor name (matches `Res::Ctor`).
    pub(crate) ctors: Channel<String>,
    /// Constructor schemes keyed by the ctor's own `DefId` — disambiguates
    /// same-named constructors in different unions (e.g. `Center` in both
    /// `HAlign` and `TextAlign`). `Res::Ctor(cr)` carries `cr.def`.
    pub(crate) ctors_by_def: Channel<DefId>,
}

sig_set_eq!(DeclSigs {
    value_sigs,
    inferred_sigs,
    kernel_sigs,
    check_sigs,
    check_kernel_sigs,
    bound_kernel_sigs,
    ctors,
    ctors_by_def
});

/// Declaration-only channels completed by passes 1–4. Body-derived channels,
/// including the mixed static/body `bound_check_sigs`, stay on [`World`].
#[derive(Default, Clone, PartialEq, Eq)]
pub struct WorldDecls {
    /// The declaration scheme channels and their store ([`DeclSigs`]).
    pub(crate) sigs: DeclSigs,
    /// The declarations whose type expands past [`MAX_EXPANDED_NODES`]
    /// (stored as the error type), in declaration order: each is an
    /// `[E2001]` diagnostic of the check.
    pub(crate) oversized: Vec<OversizedType>,
    /// The raw route APIs that tie a page type to the model's `page` field at
    /// their own use (`Live.config`, `Spa.withRoutes`, `Spa.withNotFound`,
    /// `Live.withOnNavigate`, `Spa.withOnNavigate`).
    pub routed_page_apis: HashMap<DefId, crate::obligations::RoutedApi>,
    /// The `Std.App` runners that serve an app (`run`, `serve` and the
    /// target runners). Each use in a served def
    /// ([`World::routed_page_served_defs`]) ties the served app's page type
    /// to its model's `page` field ([`crate::obligations`] `PageTie`, `served`).
    /// This is the guarantee of the routed page check: every served app
    /// that can have routes or a navigation hook passes through a tied
    /// runner use, and the model type there must be known, so a helper of
    /// any shape that sets the routes is covered.
    pub routed_page_runners: HashSet<DefId>,
    /// Constructor name → the union type name it belongs to (exhaustiveness).
    pub ctor_union: HashMap<String, String>,
    /// Union type name → all its constructor names, in declaration order.
    pub union_ctors: HashMap<String, Vec<String>>,
    /// Union type `DefId` → its constructor names (disambiguates same-named
    /// unions across modules, e.g. a `Msg` in each of several modules).
    pub union_members_by_def: HashMap<DefId, Vec<String>>,
    /// BARE-name alias table (FIRST-writer-wins on same-named aliases across
    /// modules — the loader adds stdlib + deps before the project's own
    /// modules, so the stdlib definition of a colliding name is kept and an app
    /// module can never overwrite it). Kept for the emission path (`expand_ty`
    /// from `lower`, which carries no module context) and as the unique-name
    /// fallback in `expand`. For a name with a single definer (the overwhelming
    /// majority) first- and last-writer are identical, so corpus emission + apps
    /// that never collide alias names are unaffected; the change only fixes the
    /// collision case, where the previous last-writer-wins let an unrelated app
    /// module poison a stdlib signature's un-imported bare-name reference (the
    /// entry-passes / dependency-fails divergence — see `extend_decls` pass 1a).
    aliases: HashMap<String, AliasDef>,
    /// The module whose declaration each `aliases` entry holds (the first
    /// writer). A signature of module `m` may expand a bare name through
    /// `aliases` only when that module is not downstream of `m`
    /// ([`WorldDecls::protect_set`]).
    alias_definer: HashMap<String, ModuleId>,
    /// For each non-stdlib module in `alias_definer`: every module it
    /// imports, directly or through its imports ([`import_closure`]).
    alias_definer_imports: HashMap<ModuleId, HashSet<ModuleId>>,
    /// The kernel types: every bare type name a stdlib signature or type
    /// declaration uses that no stdlib module declares (`Set`, `Value`,
    /// `Cmd`), builtins excepted. Such a bare name is the kernel type in every
    /// module. No alias of a project module answers it
    /// ([`WorldDecls::protect_set`], [`WorldDecls::expand_ty`]), and the
    /// lowering never reads it as a project type (`World::is_kernel_type`).
    kernel_types: HashSet<String>,
    /// [`WorldDecls::protect_set`] of each module, by module name, for the
    /// lowering's [`WorldDecls::expand_ty_in_module`].
    protect_by_mod: HashMap<String, HashSet<String>>,
    /// MODULE-QUALIFIED alias table, keyed by `"<defining-module>.<name>"`.
    /// This is the #164 fix: same-named aliases in different modules are
    /// distinct keys. The type-checker's signature path resolves each type
    /// reference through HIR (`ResolveResult::type_refs` → `def_loc().module`)
    /// to the exact defining module, so it consults THIS table, never the bare
    /// one. Its bodies are likewise resolved, so nested references inside an
    /// alias body resolve against the alias's own module.
    alias_by_mod: HashMap<String, AliasDef>,
    /// The set of all `"<module>.<name>"` alias keys — used while resolving a
    /// type reference to decide whether a resolved `(module, name)` names an
    /// alias (→ qualified key) or a non-alias type (union / kernel / var — kept
    /// bare, exactly as `ast_type_to_ty` produced it pre-#164).
    alias_keys: HashSet<String>,
    /// The set of all `"<module>.<name>"` UNION keys — the union namespace's
    /// analogue of [`WorldDecls::alias_keys`], and the reason a union's DECLARATION
    /// and every REFERENCE to it agree on one identity.
    ///
    /// Both sides consult this ONE set: `record_union` qualifies the union's own
    /// result type with the key it finds here, and `rewrite_alias_refs`
    /// qualifies a reference only when the module it resolved to yields a key
    /// that is in here. A reference that resolves to something else — a builtin
    /// in the `BUILTIN_MOD` sentinel, a Go FFI type, an unchaseable re-export —
    /// stays BARE, and `nominal::same` then treats it as "module unknown" rather
    /// than manufacturing a rejection. See `crate::nominal`.
    ///
    /// Built in pass 1a alongside `alias_keys`, and for the same reason: the key
    /// set must be COMPLETE before any signature resolves, or a forward
    /// reference to a union declared later in the module order would be left
    /// bare while its declaration was qualified.
    union_keys: HashSet<String>,
}

/// Read accessors of scheme channels: `$name()` gives the channel read
/// through its store.
macro_rules! channel_readers {
    ($field:ident: $($ch:ident: $k:ty),*) => {
        $(
            #[doc = concat!("The `", stringify!($ch), "` channel, read through its store.")]
            pub fn $ch(&self) -> Sigs<'_, $k> {
                self.$field.$ch.view(&self.$field.store)
            }
        )*
    };
}

impl WorldDecls {
    /// Payload units ([`crate::counters::payload_units`]) of the declaration
    /// store: every scheme of the value, inferred, kernel, check, bound-kernel
    /// and constructor channels, a sub-tree they share counted once. Aliases
    /// are not schemes and are not counted. The census figure `decl_nodes`
    /// (#350, cause 3).
    pub fn payload_units(&self) -> u64 {
        self.sigs.store.payload_units()
    }

    channel_readers!(sigs:
        value_sigs: DefId,
        inferred_sigs: DefId,
        kernel_sigs: (String, String),
        check_sigs: DefId,
        check_kernel_sigs: (String, String),
        bound_kernel_sigs: (String, String),
        ctors: String,
        ctors_by_def: DefId
    );

    /// Do the two declaration stores hold the same nodes in the same order?
    /// (Two canonical stores of equal channel values do.)
    #[doc(hidden)]
    pub fn sig_store_nodes_equal(&self, other: &WorldDecls) -> bool {
        self.sigs.store.same_nodes(&other.sigs.store)
    }

    /// The declaration channels, for WRITING (with their store).
    pub(crate) fn sigs_mut(&mut self) -> &mut DeclSigs {
        &mut self.sigs
    }
}

impl std::ops::Deref for World {
    type Target = WorldDecls;
    fn deref(&self) -> &Self::Target {
        &self.decls
    }
}

impl World {
    /// The declaration core, for WRITING. Only the declaration passes (1-4,
    /// [`World::extend_decls`] and the helpers it calls) write it, on a world
    /// that owns its core. There is no `DerefMut` on purpose (#350): a write
    /// through one after `type_world_query` returned would `Arc::make_mut` the
    /// core while the salsa memo shares it, and deep-copy every declaration.
    /// A body-derived channel belongs on the `World` shell instead.
    pub(crate) fn decls_mut(&mut self) -> &mut WorldDecls {
        std::sync::Arc::make_mut(&mut self.decls)
    }

    channel_readers!(shell:
        app_check_sigs: DefId,
        any_result_check_sigs: DefId,
        bound_check_sigs: DefId,
        record_result_sigs: DefId
    );

    /// The body-derived scheme channels, for WRITING (with their store).
    pub(crate) fn shell_mut(&mut self) -> &mut ShellSigs {
        &mut self.shell
    }

    /// Record the D2 record-result scheme of `def` (pass 7's channel) on this
    /// world's shell.
    pub fn insert_record_result_sig(&mut self, def: DefId, scheme: &Scheme) {
        let s = &mut self.shell;
        s.record_result_sigs.insert(&mut s.store, def, scheme);
    }

    /// Test support: set a CHECK-only channel entry on this world's shell
    /// (`app_check_sigs` and `bound_check_sigs`), as passes 5 and 6c would.
    #[doc(hidden)]
    pub fn insert_check_sigs_for_test(&mut self, def: DefId, scheme: &Scheme) {
        let s = &mut self.shell;
        s.app_check_sigs.insert(&mut s.store, def, scheme);
        s.bound_check_sigs.insert(&mut s.store, def, scheme);
    }

    /// Are both scheme stores of this world canonical (see
    /// `DeclStore::canonicalize`)? A built world's are; a test proves a
    /// reorder-only edit keeps the equal value AND the equal numbering.
    #[doc(hidden)]
    pub fn sig_stores_canonical(&self) -> bool {
        self.decls.sigs.store.is_canonical() && self.shell.store.is_canonical()
    }

    /// A weak handle on the declaration core: lets a test prove that nothing
    /// but worlds keeps a core (and its store) alive.
    #[doc(hidden)]
    pub fn decls_weak(&self) -> std::sync::Weak<WorldDecls> {
        std::sync::Arc::downgrade(&self.decls)
    }

    /// The shared declaration core itself: a cache keyed by its store's
    /// address keeps a clone, so the address is not reused while the cache
    /// lives (`unify::ground_shape_scope`, #350 C2).
    pub(crate) fn decls_arc(&self) -> &std::sync::Arc<WorldDecls> {
        &self.decls
    }

    /// The declaration core, read-only (value comparisons in tests).
    pub fn as_decls(&self) -> &WorldDecls {
        &self.decls
    }

    /// Does this world share its declaration core with `other` (the same
    /// allocation, not an equal copy)? The check world is built on the
    /// declaration world and must not copy its core (#350).
    pub fn shares_decls_with(&self, other: &World) -> bool {
        std::sync::Arc::ptr_eq(&self.decls, &other.decls)
    }

    /// Exact resolved record-alias constructor declaration. Never consult the
    /// ambiguous bare alias table or grant by a printed/name-shape heuristic.
    pub(crate) fn is_record_constructor(&self, db: &dyn SkyDb, def: DefId) -> bool {
        let Some(loc) = db.def_loc(def) else {
            return false;
        };
        if loc.kind != DefKind::Value {
            return false;
        }
        let key = format!("{}.{}", db.module_name(loc.module), loc.name.as_str());
        matches!(
            self.alias_by_mod.get(&key),
            Some(AliasDef {
                body: Ty::Record(..),
                ..
            })
        )
    }

    /// The (field-name, field-type) pairs of a record alias in DECLARATION order,
    /// with every field-type reference resolved through HIR in the DECLARING
    /// module's scope (`m`). A reference to a declared alias or union becomes its
    /// module-qualified key (`Domain.Message`), so an `exposing`-imported project
    /// type can never be confused with a same-tailed type of another module (the
    /// stdlib `Std.Ai.Provider.Message`). The syntactic [`record_alias_fields`]
    /// yields BARE names, which the lowering could only resolve through a bare
    /// table. Used by the Go-emission type collection (`lower::collect_types`).
    pub fn record_alias_fields_resolved(
        &self,
        db: &dyn SkyDb,
        m: ModuleId,
        alias_syntax: &SyntaxNode,
    ) -> Vec<(String, Ty)> {
        let record = alias_syntax.descendants().find(|n| {
            n.children()
                .any(|c| c.kind() == SyntaxKind::TypeRecordField)
        });
        let mut out = Vec::new();
        if let Some(record) = record {
            for node in record
                .children()
                .filter(|c| c.kind() == SyntaxKind::TypeRecordField)
            {
                let fname = first_lower(&node).unwrap_or_default();
                let fty = child_types(&node)
                    .first()
                    .map(|t| resolve_type_names(db, m, t, self.type_keys()))
                    .unwrap_or(Ty::Error);
                out.push((fname, fty));
            }
        }
        out
    }

    /// The argument types of one union VARIANT, with every type reference
    /// resolved through HIR in the DECLARING module's scope (`m`), exactly as
    /// [`World::record_alias_fields_resolved`] resolves record fields. A
    /// reference to a declared alias or union becomes its module-qualified key
    /// (`Std.Crypto.Cpace.Pending`), so a `Msg` payload that names an imported
    /// type can never be confused with a same-named type of the program's own
    /// (`type alias Pending`). The syntactic [`variant_arg_types`] yields BARE
    /// names and must not be used to decide type identity.
    pub fn variant_arg_types_resolved(
        &self,
        db: &dyn SkyDb,
        m: ModuleId,
        variant_syntax: &SyntaxNode,
    ) -> Vec<Ty> {
        child_types(variant_syntax)
            .iter()
            .map(|t| resolve_type_names(db, m, t, self.type_keys()))
            .collect()
    }

    /// A union variant's payload type for the Go-emission path
    /// (`lower::collect_types`), with every alias that is not a closed record
    /// expanded, as a record alias's field types are expanded.
    ///
    /// `qualified` is the payload as written (`variant_arg_types_qualified`,
    /// requalified by the lowering), `resolved` the same payload resolved in
    /// the declaring module `cur_mod` ([`World::variant_arg_types_resolved`]).
    /// The two have one shape. Where `resolved` names a declared alias whose
    /// body is not a closed record (`type alias Count = Int`, `type alias Pair a
    /// = ( a, a )`, an alias of an alias, in this module or another), the
    /// alias is expanded through [`World::expand_ty_in_module`], so the payload
    /// lowers to the Go type of the body (`int`), never to the erased `any` an
    /// unknown nominal lowers to. A closed record alias stays named: it is a
    /// nominal (`Main_Item_R`). Every other node keeps `qualified`'s name, so a
    /// union reference resolves exactly as before.
    pub fn expand_variant_payload(&self, qualified: &Ty, resolved: &Ty, cur_mod: &str) -> Ty {
        // One level per level of the tree it walks: grow the stack on demand.
        base::ensure_stack(|| match (qualified, resolved) {
            (_, Ty::App(rn, _))
                if self
                    .alias_by_mod
                    .get(rn.as_str())
                    .is_some_and(|def| !matches!(def.body, Ty::Record(_, None))) =>
            {
                self.expand_ty_in_module(resolved, cur_mod)
            }
            (Ty::App(qn, qargs), Ty::App(_, rargs)) if qargs.len() == rargs.len() => Ty::App(
                qn.clone(),
                qargs
                    .iter()
                    .zip(rargs)
                    .map(|(q, r)| self.expand_variant_payload(q, r, cur_mod))
                    .collect(),
            ),
            (Ty::Fun(qa, qb), Ty::Fun(ra, rb)) => Ty::Fun(
                Box::new(self.expand_variant_payload(qa, ra, cur_mod)),
                Box::new(self.expand_variant_payload(qb, rb, cur_mod)),
            ),
            (Ty::Tuple(qs), Ty::Tuple(rs)) if qs.len() == rs.len() => Ty::Tuple(
                qs.iter()
                    .zip(rs)
                    .map(|(q, r)| self.expand_variant_payload(q, r, cur_mod))
                    .collect(),
            ),
            (Ty::Record(qfs, qext), Ty::Record(rfs, _)) if qfs.len() == rfs.len() => Ty::Record(
                qfs.iter()
                    .zip(rfs)
                    .map(|((qn, q), (_, r))| {
                        (qn.clone(), self.expand_variant_payload(q, r, cur_mod))
                    })
                    .collect(),
                qext.clone(),
            ),
            _ => qualified.clone(),
        })
    }

    /// The two module-qualified key sets, bundled for reference resolution.
    fn type_keys(&self) -> TypeKeys<'_> {
        TypeKeys {
            alias: &self.alias_keys,
            union: &self.union_keys,
        }
    }

    /// Build the FULL world from every loaded module (stdlib + deps + entry) —
    /// declarations (passes 1-4) PLUS the body-derived CHECK/LOWER channels
    /// (passes 5-7). This is what the accept/reject checker (`check_modules`) and
    /// the eager backend consume. The salsa backend splits it: `type_world` uses
    /// only [`World::build_decls`] (body-independent → backdates on app body
    /// edits), while the body-derived channels are demanded per-def
    /// (`record_result_scheme_for`) or rebuilt for the check path
    /// (`check_world`). See `skydb::type_world_query` / `check_world_query`.
    pub fn build(db: &dyn SkyDb) -> World {
        let mut world = World::build_decls(db);
        world.extend_bodies(db);
        world
    }

    /// The body-derived passes (5-8) over **`db`'s module set**.
    ///
    /// Factored out of [`World::build`] so the shared-world path
    /// (`crate::shared`) can run them over a *restricted* module set — a
    /// `ScopedDb` whose `module_ids()` is the case's modules only — on top of a
    /// world that already carries the stdlib's passes 1-8. Called with the full
    /// module set this is exactly the old inline body, so the whole-program path
    /// is unchanged.
    ///
    /// Every pass here is additive per module *except* pass 8, whose harvest is
    /// a whole-program fold; it merges rather than assigns (see
    /// [`World::harvest_callsite_param_records`]).
    pub fn extend_bodies(&mut self, db: &dyn SkyDb) {
        self.extend_query_bodies(db);
        // Eager/shared-world oracle retains the whole-program fold and sticky
        // conflicts. Query lowering instead demands its per-def harvest.
        self.harvest_callsite_param_records(db);
    }

    /// Query-world passes 5-7. Keep D2 for caller inference, but do not run the
    /// aggregate pass-8 harvest: no query-world consumer reads that channel.
    /// Intended for a declaration-world fork; existing aggregate maps are not
    /// cleared or otherwise changed by this additive extension.
    pub fn extend_query_bodies(&mut self, db: &dyn SkyDb) {
        // ---- the routed page carriers (v0.30.0): the user defs of `db`'s
        // module set that reach `App.withRoutes`. Pass 4 seeds them over the
        // whole program; a shared-world case adds its own here, because the
        // base world was seeded before the case's modules existed. ----
        crate::obligations::extend_routed_page_carriers(self, db);
        // ---- pass 5: precise CHECK-ONLY schemes for UNANNOTATED app defs ----
        // (F1c narrow subset — see `infer_app_check_sigs`.) Runs on top of the
        // decls world so it can consult every declaration channel + its own prior
        // topo-order admissions.
        self.infer_app_check_sigs(db);

        // ---- pass 6: wildcard-`any` RESULT pins (D1, check-only) ----
        self.infer_any_result_check_sigs(db);

        // ---- pass 6b: the value restriction for app CAFs (C-2, check-only) ----
        self.apply_value_restriction(db);

        // ---- pass 6c: qualified bounds carried through helpers (C-11/B-1,
        // check-only) — see `crate::obligations`. ----
        self.infer_bounds_fixpoint(db);

        // ---- pass 7: full record result types (D2, lowering-path only) ----
        self.infer_record_result_sigs(db);

        // Last step (#350): the body-derived channels' store, canonical.
        self.shell_mut().canonicalize();
    }

    /// Is `name` a BARE alias name already declared in this world?
    ///
    /// The shared-world runner conservatively rebuilds on a bare alias-name
    /// collision. Alias-key collection precedes signature expansion, and the
    /// first-writer-wins bare fallback depends on module load order. The guard
    /// avoids assuming that extending a prebuilt world reproduces every
    /// declaration-pass interaction.
    pub fn has_bare_alias(&self, name: &str) -> bool {
        self.aliases.contains_key(name)
    }

    /// Pass 8 (see `build`). For every UNANNOTATED def, record the CONCRETE
    /// record type its callers pass at each param position — by inferring each
    /// caller's body and reading the arg types at every `Call` whose callee is an
    /// unannotated def. This hands the record-update close in `infer` the same
    /// concrete record the checker already unifies at the call site, so an
    /// unannotated `handle model = ( { model | … }, Cmd )` compiles with the full
    /// `model` record instead of the polymorphic subset that drops fields (#166).
    ///
    /// Conservative on purpose (so it can never widen a genuine polymorphic use
    /// into a wrong concrete type):
    /// * only a CONCRETE (closed, all-fields-known) record arg is recorded;
    /// * a param seen with CONFLICTING records across call sites is dropped to
    ///   `None` (genuinely polymorphic → stays open → reflective path);
    /// * annotated callees are skipped (they use `value_sigs`).
    /// Lowering-path only — `infer` reads it under `use_inferred`, so accept/
    /// reject + LSP are byte-identical.
    ///
    /// **Merge, not assign.** The harvest folds over `db.module_ids()`; on the
    /// shared-world path that is the case's modules only, on top of a world that
    /// already carries the stdlib's harvest. So it seeds from what is already in
    /// the world (records *and* the sticky conflict set) and folds the new
    /// callers into it, rather than overwriting. With the full module set the
    /// seed is empty and this is byte-identical to the previous assignment.
    fn harvest_callsite_param_records(&mut self, db: &dyn SkyDb) {
        use crate::infer::Infer;
        let mut collected: HashMap<DefId, Vec<Option<Ty>>> =
            std::mem::take(&mut self.callsite_param_records);
        let mut conflict: std::collections::HashSet<(DefId, usize)> =
            std::mem::take(&mut self.callsite_param_conflicts);
        for m in db.module_ids() {
            let resolved = db.resolve(m);
            for body in resolved.bodies.values() {
                // Only the argument types of calls to UNANNOTATED defs are read
                // below, so only those are read back (see `infer_def_selected`).
                let (want_e, want_l) = call_arg_ids(body, |f| !self.value_sigs().contains_key(&f));
                if want_e.is_empty() {
                    continue;
                }
                let mut infer = Infer::new(self, db).with_inferred(true);
                let (exprs, locals) = infer.infer_def_selected(body, &want_e, &want_l);
                // Selected types own their readbacks; release solved UF scratch
                // before the harvest retains or compares record type trees.
                drop(infer);
                for (_eid, expr) in body.exprs.iter() {
                    let (callee, args) = match expr {
                        hir::Expr::Call(c, a) => (*c, a),
                        _ => continue,
                    };
                    let f = match &body.exprs[callee] {
                        hir::Expr::Var(hir::Res::Def(d)) => *d,
                        _ => continue,
                    };
                    // Annotated callees are pinned by their declared sig already.
                    if self.value_sigs().contains_key(&f) {
                        continue;
                    }
                    for (i, arg) in args.iter().enumerate() {
                        // Prefer the arg node's recorded type; fall back to the
                        // per-local table for a bare `Var(Local)` arg (which
                        // often carries no node-level type).
                        let aty = exprs.get(arg).cloned().or_else(|| {
                            if let hir::Expr::Var(hir::Res::Local(l)) = &body.exprs[*arg] {
                                locals.get(l).cloned()
                            } else {
                                None
                            }
                        });
                        // Only a CONCRETE closed record counts.
                        let t = match aty {
                            Some(t @ Ty::Record(_, None)) => t,
                            _ => continue,
                        };
                        let slot = collected.entry(f).or_default();
                        while slot.len() <= i {
                            slot.push(None);
                        }
                        match &slot[i] {
                            None if !conflict.contains(&(f, i)) => slot[i] = Some(t),
                            Some(prev) if *prev != t => {
                                slot[i] = None;
                                conflict.insert((f, i));
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        self.callsite_param_records = collected;
        self.callsite_param_conflicts = conflict;
    }
}

/// The expression ids of every argument of a direct call `f a b …` in `body`
/// whose callee `f` is a top-level def accepted by `want`, plus the local ids of
/// the arguments that are a bare local reference — exactly the entries the two
/// call-site harvests read from a caller's typed table.
fn call_arg_ids(
    body: &hir::Body,
    want: impl Fn(DefId) -> bool,
) -> (
    std::collections::HashSet<hir::ExprId>,
    std::collections::HashSet<hir::LocalId>,
) {
    let mut exprs = std::collections::HashSet::new();
    let mut locals = std::collections::HashSet::new();
    for (_, expr) in body.exprs.iter() {
        let hir::Expr::Call(c, args) = expr else {
            continue;
        };
        let hir::Expr::Var(hir::Res::Def(f)) = &body.exprs[*c] else {
            continue;
        };
        if !want(*f) {
            continue;
        }
        for arg in args {
            exprs.insert(*arg);
            if let hir::Expr::Var(hir::Res::Local(l)) = &body.exprs[*arg] {
                locals.insert(*l);
            }
        }
    }
    (exprs, locals)
}

/// Per-callee variant of the call-site harvest (see
/// [`World::harvest_callsite_param_records`]) — the CONCRETE record each caller
/// passes at each param position of a single `callee`. The salsa lowering path
/// uses the declaration-only `type_world` (for backdating) and demands per-def
/// facts through separate queries, so it can't read the whole-program harvest
/// baked into `World::build`.
///
/// This scans every body and infers each caller once PER CALLEE, so N helpers
/// called from one large body re-infer it N times. The lowering query folds
/// [`caller_param_records`] summaries instead (one inference per caller), which
/// gives the same value; this per-callee form stays as that query's answer for
/// a def the summaries do not cover and as the reference the differential tests
/// compare against.
/// `world` is the world used to infer each caller — the arg
/// types it needs don't depend on the harvest, so this is not circular.
pub fn callsite_param_records_for(db: &dyn SkyDb, world: &World, callee: DefId) -> Vec<Option<Ty>> {
    use crate::infer::Infer;
    let mut slot: Vec<Option<Ty>> = Vec::new();
    let mut conflict: std::collections::HashSet<usize> = std::collections::HashSet::new();
    for m in db.module_ids() {
        let resolved = db.resolve(m);
        for body in resolved.bodies.values() {
            // Cheap skip: only infer a body that actually calls `callee`.
            let calls_it = body.exprs.iter().any(|(_, e)| {
                matches!(e, hir::Expr::Call(c, _)
                    if matches!(&body.exprs[*c], hir::Expr::Var(hir::Res::Def(d)) if *d == callee))
            });
            if !calls_it {
                continue;
            }
            let (want_e, want_l) = call_arg_ids(body, |f| f == callee);
            let mut infer = Infer::new(world, db).with_inferred(true);
            let (exprs, locals) = infer.infer_def_selected(body, &want_e, &want_l);
            // Selected types own their readbacks; release solved UF scratch
            // before the harvest retains or compares record type trees.
            drop(infer);
            for (_eid, expr) in body.exprs.iter() {
                let (c, args) = match expr {
                    hir::Expr::Call(c, a) => (*c, a),
                    _ => continue,
                };
                if !matches!(&body.exprs[c], hir::Expr::Var(hir::Res::Def(d)) if *d == callee) {
                    continue;
                }
                for (i, arg) in args.iter().enumerate() {
                    let aty = exprs.get(arg).cloned().or_else(|| {
                        if let hir::Expr::Var(hir::Res::Local(l)) = &body.exprs[*arg] {
                            locals.get(l).cloned()
                        } else {
                            None
                        }
                    });
                    let t = match aty {
                        Some(t @ Ty::Record(_, None)) => t,
                        _ => continue,
                    };
                    while slot.len() <= i {
                        slot.push(None);
                    }
                    if conflict.contains(&i) {
                        continue;
                    }
                    match &slot[i] {
                        None => slot[i] = Some(t),
                        Some(prev) if *prev != t => {
                            slot[i] = None;
                            conflict.insert(i);
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    slot
}

/// What one caller passes at one param position of one callee, over every
/// direct call in that caller: one closed record, or two different ones.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParamRecordSeen {
    /// Every closed record seen at this position is this one.
    One(Ty),
    /// Two different closed records were seen at this position.
    Conflict,
}

impl ParamRecordSeen {
    /// Fold one more observation into a slot, as the per-callee harvest does:
    /// the first record fills it, an equal one keeps it, a different one makes
    /// it a conflict for good.
    fn merge(slot: &mut Option<ParamRecordSeen>, next: ParamRecordSeen) {
        *slot = match (slot.take(), next) {
            (None, n) => Some(n),
            (Some(ParamRecordSeen::Conflict), _) | (_, ParamRecordSeen::Conflict) => {
                Some(ParamRecordSeen::Conflict)
            }
            (Some(ParamRecordSeen::One(a)), ParamRecordSeen::One(b)) => {
                if a == b {
                    Some(ParamRecordSeen::One(a))
                } else {
                    Some(ParamRecordSeen::Conflict)
                }
            }
        };
    }
}

/// One caller's contribution to the call-site harvest: for each callee it
/// calls directly (first-call order), the per-param-position summary of the
/// closed records it passes. A position with no closed record is `None`; the
/// vector is as long as the last position that saw one.
pub type CallerParamRecords = Vec<(DefId, Vec<Option<ParamRecordSeen>>)>;

/// The linear form of [`callsite_param_records_for`]: infer ONE caller body
/// once and summarise the closed-record argument types of all its direct calls
/// to every callee accepted by `want`.
///
/// Folding these summaries over every caller with [`fold_param_records`] gives
/// exactly what [`callsite_param_records_for`] gives for that callee:
/// * the caller is inferred the same way (`Infer::new(world, db)
///   .with_inferred(true)`, nothing else set), and inference does not read the
///   selection, which only picks the entries that are read back;
/// * read-back is pure over the solved union-find (`infer_def_selected`), so
///   each argument's type is the same whichever other entries are read back
///   with it;
/// * the per-callee fold keeps, per position, the one record every call agrees
///   on, or `None` once two differ, and its length is the last position that
///   saw a record. That result does not depend on the order of the calls or of
///   the callers, so summarising per caller and then folding the summaries
///   (in any order) is the same function.
pub fn caller_param_records(
    db: &dyn SkyDb,
    world: &World,
    body: &hir::Body,
    want: impl Fn(DefId) -> bool,
) -> CallerParamRecords {
    use crate::infer::Infer;
    let (want_e, want_l) = call_arg_ids(body, &want);
    let mut out: CallerParamRecords = Vec::new();
    if want_e.is_empty() {
        // No direct call to a wanted callee has an argument: nothing to read.
        return out;
    }
    let mut infer = Infer::new(world, db).with_inferred(true);
    let (exprs, locals) = infer.infer_def_selected(body, &want_e, &want_l);
    // Selected types own their readbacks; release solved UF scratch
    // before the harvest retains or compares record type trees.
    drop(infer);
    let mut index: HashMap<DefId, usize> = HashMap::new();
    for (_eid, expr) in body.exprs.iter() {
        let (c, args) = match expr {
            hir::Expr::Call(c, a) => (*c, a),
            _ => continue,
        };
        let f = match &body.exprs[c] {
            hir::Expr::Var(hir::Res::Def(d)) => *d,
            _ => continue,
        };
        if !want(f) {
            continue;
        }
        for (i, arg) in args.iter().enumerate() {
            let aty = exprs.get(arg).cloned().or_else(|| {
                if let hir::Expr::Var(hir::Res::Local(l)) = &body.exprs[*arg] {
                    locals.get(l).cloned()
                } else {
                    None
                }
            });
            let t = match aty {
                Some(t @ Ty::Record(_, None)) => t,
                _ => continue,
            };
            let at = *index.entry(f).or_insert_with(|| {
                out.push((f, Vec::new()));
                out.len() - 1
            });
            let slot = &mut out[at].1;
            while slot.len() <= i {
                slot.push(None);
            }
            ParamRecordSeen::merge(&mut slot[i], ParamRecordSeen::One(t));
        }
    }
    out
}

/// Fold per-caller summaries ([`caller_param_records`]) for one callee into
/// the harvest result [`callsite_param_records_for`] returns: per position the
/// record every caller agrees on, else `None`.
pub fn fold_param_records<'a>(
    seen: impl IntoIterator<Item = &'a [Option<ParamRecordSeen>]>,
) -> Vec<Option<Ty>> {
    let mut acc: Vec<Option<ParamRecordSeen>> = Vec::new();
    for one in seen {
        for (i, s) in one.iter().enumerate() {
            let Some(s) = s else { continue };
            while acc.len() <= i {
                acc.push(None);
            }
            ParamRecordSeen::merge(&mut acc[i], s.clone());
        }
    }
    acc.into_iter()
        .map(|s| match s {
            Some(ParamRecordSeen::One(t)) => Some(t),
            _ => None,
        })
        .collect()
}

/// The top-level defs `body` calls directly (`f a …` with `f` a `Res::Def`),
/// each once, in first-call order — the syntactic edge the call-site harvest
/// follows. The callers of a def are exactly the bodies whose list holds it.
pub fn direct_callees(body: &hir::Body) -> Vec<DefId> {
    let mut out: Vec<DefId> = Vec::new();
    let mut seen: HashSet<DefId> = HashSet::new();
    for (_, expr) in body.exprs.iter() {
        let hir::Expr::Call(c, _) = expr else {
            continue;
        };
        if let hir::Expr::Var(hir::Res::Def(f)) = &body.exprs[*c] {
            if seen.insert(*f) {
                out.push(*f);
            }
        }
    }
    out
}

/// The positions of the top-level PARAMS (`Res::Local` bound by a param
/// pattern) that `body` record-updates (`{ p | … }`), sorted and deduplicated.
/// Empty when the body updates no param. The lowering `infer_query` uses it to
/// decide whether to demand this def's call-site param records (#166).
///
/// A position is the index of the param whose pattern binds the update's base,
/// exactly as the record-update close in `infer` computes it.
pub fn body_updates_a_param(body: &hir::Body) -> Vec<usize> {
    let mut out: Vec<usize> = Vec::new();
    for (_, expr) in body.exprs.iter() {
        let hir::Expr::Update { base, .. } = expr else {
            continue;
        };
        let hir::Expr::Var(hir::Res::Local(l)) = &body.exprs[*base] else {
            continue;
        };
        let idx = body
            .params
            .iter()
            .position(|p| matches!(&body.pats[*p], hir::Pattern::Var(pid) if pid == l));
        if let Some(idx) = idx {
            if !out.contains(&idx) {
                out.push(idx);
            }
        }
    }
    out.sort_unstable();
    out
}

/// The CLOSED record `def`'s declared signature gives its param `idx`, if any.
///
/// The one place that decides whether a record update of a param closes from
/// the def's own annotation (#166): the close in `infer` reads this first and
/// consults the call-site harvest only when it is `None`, and the lowering
/// `infer_query` demands the harvest only when it is `None` for some updated
/// param ([`wants_callsite_harvest`]). Only a closed record counts: an
/// unannotated def has no `value_sigs` entry, and a declared open row or type
/// variable adds nothing to the close.
pub fn declared_param_record(world: &World, def: DefId, idx: usize) -> Option<Ty> {
    use crate::tytable::TyNode;
    let scheme = world.value_sigs().get(&def)?;
    let mut cur = scheme.ty();
    for _ in 0..idx {
        match cur.node() {
            TyNode::Fun(_, b) => cur = cur.at(*b),
            _ => return None,
        }
    }
    match cur.node() {
        TyNode::Fun(a, _) if matches!(cur.at(*a).node(), TyNode::Record(_, None)) => {
            Some(cur.at(*a).to_ty())
        }
        _ => None,
    }
}

/// Does the record-update close in `def`'s own inference read its call-site
/// harvest? True iff `body` updates some param whose declared type is not a
/// closed record ([`declared_param_record`] is `None`). When false the harvest
/// cannot change `def`'s typed table, so the lowering path does not demand it.
pub fn wants_callsite_harvest(world: &World, def: DefId, body: &hir::Body) -> bool {
    body_updates_a_param(body)
        .into_iter()
        .any(|idx| declared_param_record(world, def, idx).is_none())
}

impl World {
    /// Build the DECLARATION-ONLY world (passes 1-4): aliases, unions,
    /// annotations, kernel/stdlib pass-3 inference of unannotated combinators, and
    /// the static CHECK-ONLY combinator seeds (pass 4). **Body-independent w.r.t.
    /// APP code** — none of these passes read an app def's body (pass 3 reads only
    /// `Result` pseudo-module bodies in the trusted stdlib), so an app body-only
    /// edit re-executes this to a *value-equal* `World`. That is the backdating
    /// mechanism `skydb::type_world_query` relies on: the body-derived channels
    /// (`app_check_sigs`/`any_result_check_sigs`/`record_result_sigs`, passes 5-7)
    /// are left EMPTY here and supplied lazily/per-def instead of baked into the
    /// aggregate world (which would couple every `infer` to every body).
    pub fn build_decls(db: &dyn SkyDb) -> World {
        let mut world = World::empty_seeded();
        world.extend_decls(db, true);
        world
    }

    /// The empty world with only the builtin constructors seeded — the base every
    /// declaration pass folds into. Split out of [`World::build_decls`] so the
    /// shared-world path can extend a *prebuilt* world instead of always starting
    /// from nothing.
    fn empty_seeded() -> World {
        let mut world = World::default();
        world.seed_builtin_ctors();
        world
    }

    /// The DECLARATION passes (1-4) over **`db`'s module set**, folded into
    /// `self`.
    ///
    /// `seed_static` runs pass 4 ([`World::seed_check_sigs`]), which seeds a
    /// fixed table of stdlib combinator schemes and is a property of the stdlib,
    /// not of any module set. The shared-world path passes `false` when
    /// extending a prebuilt world: the seeds are already there, and re-seeding
    /// would be redundant work, not a correctness change.
    ///
    /// Called with the full module set on a freshly seeded world, this is exactly
    /// the old `build_decls` body.
    ///
    /// **What this can and cannot represent incrementally.** Passes 1a/1b are
    /// order-sensitive by design — the alias key set must be complete before any
    /// alias body resolves, because an alias body may forward-reference an alias
    /// declared in a later module. Extending is sound for the *added* modules
    /// (their bodies resolve against a key set that now contains everything) and
    /// for the already-built ones **provided the added modules cannot change
    /// them**. A stdlib module never imports an app module, so the app→stdlib
    /// direction is empty; the one channel that does flow backwards is the BARE,
    /// load-order-sensitive `aliases` table read as a fallback during pass-2
    /// expansion. `crate::shared` detects that collision and rebuilds instead.
    pub fn extend_decls(&mut self, db: &dyn SkyDb, seed_static: bool) {
        let world = self;
        let path_to_pseudo: HashMap<&str, &str> = KERNEL_MODULES.iter().copied().collect();

        // ---- pass 1a: collect alias names — the bare table (unchanged) + the
        // module-qualified key set + a stash of each alias's (module, name,
        // params, body-syntax) for pass 1b — AND the module-qualified UNION key
        // set. The full key sets must be complete before ANY body is resolved,
        // because a body may reference an alias OR a union declared in a later
        // module (forward reference). A union left bare here while its
        // declaration was qualified would simply stop unifying with itself. ----
        let mut alias_stash: Vec<(ModuleId, String, Vec<String>, ast::Type)> = Vec::new();
        for m in db.module_ids() {
            let mname = db.module_name(m).to_string();
            let tree = db.module_parse(m).tree();
            for decl in tree.decls() {
                if let ast::Decl::Union(u) = &decl {
                    if let Some(name) = u.name().map(|t| t.text().to_string()) {
                        world
                            .decls_mut()
                            .union_keys
                            .insert(crate::nominal::qualify(&mname, &name));
                    }
                }
                if let ast::Decl::Alias(a) = &decl {
                    if let Some(name) = a.name().map(|t| t.text().to_string()) {
                        let params = decl_type_vars(a.syntax());
                        // BARE table (FIRST-writer-wins) — emission + unique
                        // fallback. `module_ids()` is load order, and the build
                        // loader adds stdlib (then Sky-package deps) BEFORE the
                        // project's own modules, so keeping the FIRST definition
                        // makes this table's answer independent of which
                        // *unrelated* app modules happen to be loaded: a stdlib
                        // signature that references an un-imported alias by bare
                        // name (e.g. `Std.Auth.setSlidingCookie : Request -> …`,
                        // where `Request` lives in `Sky.Http.Server` and Auth
                        // never imports it) resolves ONLY through this fallback,
                        // and last-writer-wins let an app module that declared a
                        // *different* same-named `type alias Request` silently
                        // overwrite the entry and poison that signature — so the
                        // module type-checked clean as a build entry but was
                        // rejected as a non-entry dependency of a project that
                        // also contained the collider. First-writer-wins closes
                        // that entry-vs-dependency divergence. (A module's
                        // reference to its OWN or an IMPORTED alias never reaches
                        // this table — it resolves through HIR `type_refs` to the
                        // module-qualified `alias_by_mod`, the #164 path — so this
                        // only governs the un-imported leniency fallback, where a
                        // *stable* choice is the only correct one. For a
                        // non-colliding name first- and last-writer are identical,
                        // so corpus emission is unaffected. The shared-world path
                        // detects a case/stdlib bare-alias collision up front
                        // (`fallback_reason` → `BareAliasCollision`) and rebuilds,
                        // so it never depends on the overwrite either.)
                        let body_bare = a.ty().map(|t| ast_type_to_ty(&t)).unwrap_or(Ty::Error);
                        if !world.aliases.contains_key(&name) {
                            world.decls_mut().alias_definer.insert(name.clone(), m);
                        }
                        world
                            .decls_mut()
                            .aliases
                            .entry(name.clone())
                            .or_insert(AliasDef {
                                params: params.clone(),
                                body: body_bare,
                            });
                        world
                            .decls_mut()
                            .alias_keys
                            .insert(format!("{mname}.{name}"));
                        if let Some(t) = a.ty() {
                            alias_stash.push((m, name, params, t));
                        }
                    }
                }
            }
        }
        world.decls_mut().kernel_types = kernel_type_names(db);
        // The import closure of each module that wrote a bare alias entry, for
        // `protect_set`: a module that imports `m` is downstream of `m`, and
        // its alias never answers a bare name in `m`'s signatures.
        let definers: Vec<ModuleId> = world.alias_definer.values().copied().collect();
        for d in definers {
            if !hir::is_stdlib_module_name(db.module_name(d))
                && !world.alias_definer_imports.contains_key(&d)
            {
                let closure = import_closure(db, d);
                world.decls_mut().alias_definer_imports.insert(d, closure);
            }
        }
        // ---- pass 1b: resolve each alias body against its OWN module and the
        // now-complete key set, keying the module-qualified table. A reference
        // inside the body to another alias becomes that alias's qualified key;
        // a reference to a non-alias type stays bare (== `ast_type_to_ty`). ----
        for (m, name, params, t) in &alias_stash {
            let mname = db.module_name(*m).to_string();
            let body = resolve_type_names(db, *m, t, world.type_keys());
            world.decls_mut().alias_by_mod.insert(
                format!("{mname}.{name}"),
                AliasDef {
                    params: params.clone(),
                    body,
                },
            );
        }

        // ---- pass 2: signatures, kernel sigs, union ctors ----
        for m in db.module_ids() {
            let mname = db.module_name(m).to_string();
            let pseudo = path_to_pseudo.get(mname.as_str()).map(|s| s.to_string());
            // Names this module sees as UNIONS (own decls + `exposing`-imported).
            // Passed to `expand` so the bare `aliases` fallback can't rewrite a
            // union `Model` into a foreign same-named alias (#164 follow-up).
            let protect = world.protect_set(db, m);
            world
                .decls_mut()
                .protect_by_mod
                .insert(mname.clone(), protect.clone());
            // Alias applications already expanded into the store for this
            // module (#350 C3): `protect` is per module, so is the memo.
            let mut expand_memo = ExpandMemo::default();
            let tree = db.module_parse(m).tree();
            for decl in tree.decls() {
                match &decl {
                    ast::Decl::TypeAnno(a) => {
                        let Some(name) = a.name().map(|t| t.text().to_string()) else {
                            continue;
                        };
                        let Some(t) = a.ty() else { continue };
                        let raw = resolve_type_names(db, m, &t, world.type_keys());
                        let at = (m, t.syntax().text_range());
                        let r = world.expand_in_store(&raw, &protect, &mut expand_memo, at);
                        let scheme = SchemeRef::generalize(&world.sigs.store, r);
                        let def = intern_value(db, m, &name);
                        let d = world.decls_mut().sigs_mut();
                        d.value_sigs.insert_ref(&mut d.store, def, scheme.clone());
                        if let Some(p) = &pseudo {
                            d.kernel_sigs.insert_ref_if_absent(
                                &mut d.store,
                                (p.clone(), name.clone()),
                                scheme,
                            );
                        }
                    }
                    ast::Decl::Union(u) => {
                        world.record_union(db, m, u, &protect, &mut expand_memo);
                    }
                    ast::Decl::Alias(a) => {
                        // a record alias' name doubles as a positional ctor value.
                        if let (Some(name), Some(ast::Type::Record(_))) =
                            (a.name().map(|t| t.text().to_string()), a.ty())
                        {
                            let raw = a
                                .ty()
                                .map(|t| resolve_type_names(db, m, &t, world.type_keys()))
                                .unwrap_or(Ty::Error);
                            let at = (
                                m,
                                a.ty()
                                    .map_or(a.syntax().text_range(), |t| t.syntax().text_range()),
                            );
                            let r = world.expand_in_store(&raw, &protect, &mut expand_memo, at);
                            let scheme = world.record_ctor_scheme_ref(r);
                            let def = intern_value(db, m, &name);
                            let d = world.decls_mut().sigs_mut();
                            d.value_sigs
                                .insert_ref_if_absent(&mut d.store, def, scheme.clone());
                            // record-alias ctor is also reachable as Res::Ctor
                            d.ctors.insert_ref_if_absent(&mut d.store, name, scheme);
                        }
                    }
                    _ => {}
                }
            }
        }

        // ---- pass 3: infer schemes for UNANNOTATED stdlib combinators ----
        // Unannotated kernel/stdlib defs (`Result.map3`, `List.foldl`,
        // `List.map`, `Result.andMap`, …) carry no `name : Type` line, so pass 2
        // never records a scheme and every call site resolves them to a fresh
        // flex var — the result then stays `any` (breaking `.field`/arithmetic on
        // it in emitted Go). Inferring their bodies against the annotated world
        // recovers the real polymorphic signature so application PINS the result
        // from the arg types. Scoped to pseudo (kernel/stdlib) modules only: app
        // code keeps its lenient fresh-flex behaviour, minimising blast radius.
        world.infer_unannotated_kernel(db);

        // ---- pass 4: seed precise CHECK-ONLY List combinator schemes ----
        // Seeded AFTER pass 3 (grill hardening): `check_sigs` must never leak
        // into the pass-3-inferred Result schemes the lowerer consumes. Both run
        // with `use_inferred=false`; today no Result combinator body calls a List
        // HOF, but seed-after makes the isolation structural, not incidental.
        if seed_static {
            world.seed_check_sigs(db);
        }
        // Last step (#350): renumber both stores canonically, so the world's
        // equality (salsa backdating) compares node arrays, and drop the nodes
        // an overwrite orphaned. A fork that extends a canonical world comes
        // here too, and leaves canonical again.
        world.decls_mut().sigs_mut().canonicalize();
        world.shell_mut().canonicalize();
        // The census (#350): what this world's declaration core now holds.
        crate::counters::DECL_NODES.add(world.decls.payload_units());
    }

    /// Pass 5: infer CHECK schemes for unannotated app definitions in
    /// dependency order. A Unit parameter is an ordinary parameter, and must
    /// not erase a numeric quantifier or a concrete return type from callers.
    /// Modules in an import cycle still require the existing SCC treatment.
    fn infer_app_check_sigs(&mut self, db: &dyn SkyDb) {
        use crate::infer::Infer;
        let path_to_pseudo: HashMap<&str, &str> = KERNEL_MODULES.iter().copied().collect();

        // App (non-kernel) modules only.
        let app_mods: Vec<ModuleId> = db
            .module_ids()
            .into_iter()
            .filter(|m| {
                let mname = db.module_name(*m).to_string();
                !path_to_pseudo.contains_key(mname.as_str())
            })
            .collect();
        let app_set: std::collections::HashSet<ModuleId> = app_mods.iter().copied().collect();

        // Import DAG among app modules: edge dep -> importer (dependency first).
        // Only Dep imports that target another APP module contribute an edge.
        let mut deps_of: HashMap<ModuleId, Vec<ModuleId>> = HashMap::new();
        for &m in &app_mods {
            let mut ds: Vec<ModuleId> = Vec::new();
            let tree = db.module_parse(m).tree();
            for imp in tree.imports() {
                let Some(path) = imp.name().map(|n| n.text()) else {
                    continue;
                };
                if let hir::ImportSource::Dep(dep) = db.classify_import(&path) {
                    if app_set.contains(&dep) && dep != m && !ds.contains(&dep) {
                        ds.push(dep);
                    }
                }
            }
            push_default_import_edges(db, m, &app_set, &mut ds);
            deps_of.insert(m, ds);
        }

        // Detect modules in an import cycle (SCC of size > 1) — defer those.
        let in_cycle = modules_in_cycle(&app_mods, &deps_of);

        // Topo order (dependencies before dependents) over the acyclic remainder.
        let order = topo_order(&app_mods, &deps_of, &in_cycle);

        // Infer each unannotated app def in topo order; admit if cleanly usable.
        for m in order {
            let resolved = db.resolve(m);
            let names: HashMap<DefId, String> = resolved
                .top_defs
                .iter()
                .map(|td| (td.def, td.name.as_str().to_string()))
                .collect();
            let defs: Vec<DefId> = resolved
                .bodies
                .keys()
                .copied()
                .filter(|d| names.contains_key(d) && !self.value_sigs().contains_key(d))
                .collect();
            let indices: HashMap<_, _> = defs.iter().enumerate().map(|(i, d)| (*d, i)).collect();
            let edges: Vec<Vec<usize>> = defs
                .iter()
                .map(|d| {
                    let mut deps: Vec<_> = resolved.bodies[d]
                        .exprs
                        .iter()
                        .filter_map(|(_, e)| {
                            if let hir::Expr::Var(hir::Res::Def(callee)) = e {
                                indices.get(callee).copied()
                            } else {
                                None
                            }
                        })
                        .collect();
                    // A bind line chooses its `andThen` from a type, not a
                    // name, so it has no `Res::Def` edge. Order every
                    // candidate first, conservatively
                    // (docs/design/let-bind-lines.md §4).
                    if crate::bind::body_has_bind(&resolved.bodies[d]) {
                        deps.extend(
                            crate::bind::candidate_and_thens(db, m)
                                .iter()
                                .filter_map(|c| indices.get(c).copied()),
                        );
                    }
                    deps.sort_unstable();
                    deps.dedup();
                    deps
                })
                .collect();
            for group in crate::infer::dependency_groups(&edges) {
                if group.len() == 1 {
                    let def = defs[group[0]];
                    let mut infer = Infer::new(self, db).with_self_def(Some(def));
                    let scheme = infer.infer_def_scheme(&resolved.bodies[&def], true);
                    let failed = !infer.errors.is_empty();
                    if let Some(scheme) = scheme {
                        let s = self.shell_mut();
                        s.app_check_sigs.insert(&mut s.store, def, &scheme);
                    }
                    if failed {
                        self.app_failed_defs.insert(def);
                    }
                } else {
                    let members: Vec<_> = group
                        .iter()
                        .map(|&i| (defs[i], &resolved.bodies[&defs[i]]))
                        .collect();
                    let inferred = Infer::infer_definition_group(self, db, &members);
                    for (def, scheme, errors) in inferred {
                        let s = self.shell_mut();
                        s.app_check_sigs.insert(&mut s.store, def, &scheme);
                        if !errors.is_empty() {
                            self.app_failed_defs.insert(def);
                            self.app_group_errors.insert(def, errors);
                        }
                    }
                }
            }
        }
    }

    /// Pass 6 (see `build`). D-ANY (v0.27.0) — fill every `any` in a USER
    /// annotation from the body (check-only). For every ANNOTATED app def whose
    /// signature contains `any` anywhere, `Infer::infer_any_fill` infers the
    /// body against the signature and records the signature with each `any`
    /// replaced by the type the body gives it, into `any_result_check_sigs`.
    /// Callers on the check path instantiate that filled scheme, so `any` is no
    /// longer an unchecked cast: `coerce : a -> any; coerce x = x` exports
    /// `a -> a`, and `f : Int -> any; f x = x` exports `Int -> Int` (the old D1
    /// pin, which only covered a monomorphic result, is the special case).
    ///
    /// Stdlib modules are skipped (the files of `sky-stdlib/`, by origin, not by
    /// name: a project module `Std.Coerce` is filled like any app module):
    /// stdlib signatures keep per-occurrence `any`, and the CAST gate audits
    /// them.
    ///
    /// A fill can depend on another def's fill (a body calling a sibling whose
    /// annotation has `any`), so the pass repeats until no fill changes. It
    /// only ever narrows a scheme, so it converges; the bound is a backstop.
    fn infer_any_result_check_sigs(&mut self, db: &dyn SkyDb) {
        use crate::infer::Infer;
        let mut targets: Vec<(DefId, Scheme, crate::retained_body::RetainedBody)> = Vec::new();
        for m in db.module_ids() {
            let mname = db.module_name(m).to_string();
            if crate::variance::is_stdlib_module(&mname) {
                continue;
            }
            let resolved = db.resolve(m);
            for (def, _) in &resolved.bodies {
                let Some(anno) = self.value_sigs().get(def) else {
                    continue;
                };
                // Read in the store; rebuilt only when it holds `any` (#350 C5).
                if !anno.ty().contains_any() {
                    continue;
                }
                targets.push((
                    *def,
                    anno.to_scheme(),
                    crate::retained_body::RetainedBody::new(&resolved, *def)
                        .expect("iterated wildcard target belongs to its resolved owner"),
                ));
            }
        }
        for _round in 0..4 {
            let mut changed = false;
            for (def, anno, body) in &targets {
                let mut infer = Infer::new(self, db).with_self_def(Some(*def));
                let filled = infer.infer_any_fill(body, anno);
                if let Some(scheme) = filled {
                    if !self
                        .any_result_check_sigs()
                        .get(def)
                        .is_some_and(|s| s.eq_scheme(&scheme))
                    {
                        let s = self.shell_mut();
                        s.any_result_check_sigs.insert(&mut s.store, *def, &scheme);
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
    }

    /// Pass 6b (see `build`). C-2 — the relaxed value restriction for the
    /// top-level CAFs of APP and dependency modules (check-only).
    ///
    /// For every zero-parameter def whose body is expansive, run the checker's
    /// own inference (`infer_def_against` for an annotated def, `infer_def`
    /// otherwise), which leaves the value-restriction verdict in
    /// `Infer::last_vr`. Each variable it may not generalise becomes WEAK: the
    /// scheme callers see (`any_result_check_sigs` for an annotated def,
    /// `app_check_sigs` otherwise) carries an opaque type of its own there, so
    /// a use that needs a specific type is rejected `[E2012]` at that use and a
    /// use that does not care stays legal (`main = App.run appDef`, whose `key`
    /// no builder set). Stdlib CAFs are rejected at the definition instead
    /// (see `Infer::check_value_restriction`).
    fn apply_value_restriction(&mut self, db: &dyn SkyDb) {
        use crate::infer::Infer;
        for m in db.module_ids() {
            let mname = db.module_name(m).to_string();
            if crate::variance::is_stdlib_module(&mname) {
                continue;
            }
            let resolved = db.resolve(m);
            let names: HashMap<DefId, String> = resolved
                .top_defs
                .iter()
                .map(|td| (td.def, td.name.as_str().to_string()))
                .collect();
            for (def, body) in &resolved.bodies {
                let Some(name) = names.get(def) else {
                    continue;
                };
                let Some(root) = body.root else {
                    continue;
                };
                if !body.params.is_empty() || crate::infer::is_syntactic_value(body, root) {
                    continue;
                }
                let annotated = self.value_sigs().get(def);
                let is_annotated = annotated.is_some();
                let verdict = {
                    let mut infer = Infer::new(self, db)
                        .with_self_def(Some(*def))
                        .with_record_exprs(true);
                    match annotated {
                        Some(s) => infer.infer_def_against_sig(body, s),
                        None => {
                            infer.infer_def(body);
                        }
                    }
                    infer.last_vr.take()
                };
                let Some((ty, viols, info)) = verdict else {
                    continue;
                };
                let key = format!("{}_{}", mname.replace('.', "_"), name);
                let (weak_ty, recs) = crate::variance::weaken(&ty, &key, name, &viols, &info);
                let scheme = Scheme::generalize(weak_ty);
                let s = self.shell_mut();
                if is_annotated {
                    s.any_result_check_sigs.insert(&mut s.store, *def, &scheme);
                } else {
                    s.app_check_sigs.insert(&mut s.store, *def, &scheme);
                }
                for (k, w) in recs {
                    self.weak_vars.insert(k, w);
                }
            }
        }
    }

    /// Pass 7 (see `build`). D2 — record the FULL CLOSED-record result type of
    /// every zero-param, unannotated top-level def. The `Expr::Update` arm
    /// consults this ON THE LOWERING PATH ONLY to close the row when an update's
    /// base is such a def (`bumped = { r | age = 2 }` where `r = {name, age}`):
    /// without it the base resolves to a fresh flex and the update reads back as
    /// the SUBSET `{age}`, while the emitted value is the FULL record → `go build`
    /// mismatch. Uses the byte-faithful lowerer channel (`infer_def_scheme(_,
    /// false)`); admits only a CLOSED record result so nothing else is affected.
    fn infer_record_result_sigs(&mut self, db: &dyn SkyDb) {
        for m in db.module_ids() {
            let resolved = db.resolve(m);
            for (def, body) in &resolved.bodies {
                if let Some(scheme) = self.admit_record_result(db, *def, body) {
                    let s = self.shell_mut();
                    s.record_result_sigs.insert(&mut s.store, *def, &scheme);
                }
            }
        }
    }

    /// Pass-7 admission logic for ONE def, using `self` as the inference context
    /// (which MUST be a full check-world — passes 1-6 — so the inferred field
    /// types are byte-identical to what the bulk [`World::infer_record_result_sigs`]
    /// pass computed). A zero-param, unannotated def whose body infers a CLOSED
    /// record is admitted; everything else yields `None`. Shared by the bulk pass
    /// (eager full build) and the per-def salsa query (`record_result_scheme_for`).
    fn admit_record_result(&self, db: &dyn SkyDb, def: DefId, body: &hir::Body) -> Option<Scheme> {
        use crate::infer::Infer;
        // Zero-param + unannotated (an annotated def already resolves to its full
        // record via `value_sigs`).
        if !body.params.is_empty() || self.value_sigs().contains_key(&def) {
            return None;
        }
        let mut infer = Infer::new(self, db).with_self_def(Some(def));
        let scheme = infer.infer_def_scheme(body, false)?;
        matches!(&scheme.ty, Ty::Record(_, None)).then_some(scheme)
    }

    /// The type a `let` annotation spells (`n : Int` inside a `let` of a body
    /// in module `m`), resolved and alias-expanded exactly as a top-level
    /// signature in that module is (pass 2). `span` is the annotation type's
    /// source span ([`hir::LetAnno::span`]). `None` when the span names no type
    /// in the module's tree.
    pub(crate) fn let_annotation_ty(
        &self,
        db: &dyn SkyDb,
        m: ModuleId,
        span: base::Span,
    ) -> Option<Result<Ty, TypeTooLarge>> {
        let tree = db.module_parse(m).tree();
        let range = syntax::TextRange::new(span.range.0.into(), span.range.1.into());
        let t = tree
            .syntax()
            .descendants()
            .filter(|n| n.text_range() == range)
            .find_map(ast::Type::cast)?;
        let protect = self.protect_set(db, m);
        let raw = resolve_type_names(db, m, &t, self.type_keys());
        Some(self.expand_bounded(&raw, &protect, None))
    }

    /// Per-def entry point for the D2 record-result scheme (pass 7), demanded
    /// LAZILY on the lowering path (`skydb::record_result_sig_query`) instead of
    /// baked into the aggregate world. `self` MUST be the full check-world
    /// (passes 1-6, e.g. `World::build`) so the value matches the bulk pass
    /// exactly. Fetches the def's own body via `def_loc` + `resolve` (revision-safe
    /// inside a salsa query — every live `DefId` names an interned `DefKey`).
    /// `body_in` gives the def's body in its module as the passes after
    /// inference read it ([`crate::ElaboratedBody`]): this runs on the check
    /// world, so a bind line reads the check path's choice.
    pub fn record_result_scheme_for(
        &self,
        db: &dyn SkyDb,
        def: DefId,
        body_in: impl FnOnce(ModuleId) -> Option<crate::ElaboratedBody>,
    ) -> Option<Scheme> {
        let loc = db.def_loc(def)?;
        let body = body_in(loc.module)?;
        self.admit_record_result(db, def, &body)
    }

    /// Pass 4 (see `build`). Register precise stdlib combinator schemes into the
    /// CHECK-ONLY channels (`check_sigs` / `check_kernel_sigs`). These pin a
    /// combinator's result element/type from its argument types at accept/reject-
    /// check time (`use_inferred == false`) so an unannotated `List.map` /
    /// `List.reverse` / `fst` / `Maybe.withDefault` no longer falls to a wildcard
    /// flex that silently absorbs a downstream param clash (audit #3:
    /// `String.join "," (List.map String.length xs)`; F8: `String.join ","
    /// (List.reverse [1,2,3])`, `Maybe.withDefault 0 (Dict.get "k" strDict)`,
    /// `String.fromInt (fst ("a", 1))`). The lowerer (`use_inferred == true`)
    /// never reads these channels — emission is byte-identical to the pre-fix
    /// wildcard path.
    ///
    /// SCOPE. Only UNANNOTATED, lenient stdlib combinators are seeded here. The
    /// already-annotated modules (`Dict`, `Set`, `String` — each `.sky` def
    /// carries a `name : Type` line) land in `value_sigs`/`kernel_sigs` at pass 2
    /// and are precise already; the `!value_sigs.contains_key` guard below keeps
    /// this pass from ever shadowing such an annotation. `Result` combinators are
    /// seeded by pass 3 into `inferred_sigs`/`kernel_sigs`, so they are omitted
    /// here too. F8 (this extension) adds the `Sky.Core.List` core ops
    /// (`reverse`/`take`/`drop`/`append`/`concat`/`member`/`range`/`zip`/`length`/
    /// `isEmpty`/`head`/`tail`/`cons`), `Sky.Core.Basics` tuple projections
    /// (`fst`/`snd`), and `Sky.Core.Maybe` core combinators
    /// (`withDefault`/`map`/`andThen`) to the audit-#3 List-HOF set.
    fn seed_check_sigs(&mut self, db: &dyn SkyDb) {
        let a = || Ty::var("a");
        let b = || Ty::var("b");
        let c = || Ty::var("c");
        let d = || Ty::var("d");
        let e = || Ty::var("e");
        let g = || Ty::var("g");
        let x = || Ty::var("x"); // Result error type param
        let bool_ = || Ty::app("Bool", vec![]);
        let int_ = || Ty::app("Int", vec![]);
        let list = |t: Ty| Ty::app("List", vec![t]);
        let maybe = |t: Ty| Ty::app("Maybe", vec![t]);
        let result = |xe: Ty, t: Ty| Ty::app("Result", vec![xe, t]);
        let tup2 = |x: Ty, y: Ty| Ty::Tuple(vec![x, y]);
        let fun = |from: Ty, to: Ty| Ty::Fun(Box::new(from), Box::new(to));

        // Schemes are order-correct against the actual `sky-stdlib/Sky/Core/
        // *.sky` bodies (element-first `foldl`, `Int`-first `take`/`drop`/`range`,
        // predicate-first `filter`/`find`, `def`-first `Maybe.withDefault`,
        // matching the Sky source + the oracle).
        let list_specs: Vec<(&str, Ty)> = vec![
            // audit #3 — List HOFs (unchanged).
            ("map", fun(fun(a(), b()), fun(list(a()), list(b())))),
            ("filter", fun(fun(a(), bool_()), fun(list(a()), list(a())))),
            (
                "foldl",
                fun(fun(a(), fun(b(), b())), fun(b(), fun(list(a()), b()))),
            ),
            (
                "foldr",
                fun(fun(a(), fun(b(), b())), fun(b(), fun(list(a()), b()))),
            ),
            (
                "concatMap",
                fun(fun(a(), list(b())), fun(list(a()), list(b()))),
            ),
            (
                "filterMap",
                fun(fun(a(), maybe(b())), fun(list(a()), list(b()))),
            ),
            ("find", fun(fun(a(), bool_()), fun(list(a()), maybe(a())))),
            ("any", fun(fun(a(), bool_()), fun(list(a()), bool_()))),
            ("all", fun(fun(a(), bool_()), fun(list(a()), bool_()))),
            (
                "indexedMap",
                fun(fun(int_(), fun(a(), b())), fun(list(a()), list(b()))),
            ),
            // F8 — List core ops (element/type-precise, verified against List.sky).
            ("reverse", fun(list(a()), list(a()))),
            ("take", fun(int_(), fun(list(a()), list(a())))),
            ("drop", fun(int_(), fun(list(a()), list(a())))),
            ("append", fun(list(a()), fun(list(a()), list(a())))),
            ("concat", fun(list(list(a())), list(a()))),
            ("member", fun(a(), fun(list(a()), bool_()))),
            ("range", fun(int_(), fun(int_(), list(int_())))),
            ("repeat", fun(int_(), fun(a(), list(a())))),
            ("zip", fun(list(a()), fun(list(b()), list(tup2(a(), b()))))),
            // v0.29.0: the pairwise maps and `unique`. Seeded like `map`, so a
            // call site's callback params take the list element types and the
            // typed lowering (`rt.List_map2T`) can prove them.
            (
                "map2",
                fun(
                    fun(a(), fun(b(), c())),
                    fun(list(a()), fun(list(b()), list(c()))),
                ),
            ),
            (
                "map3",
                fun(
                    fun(a(), fun(b(), fun(c(), d()))),
                    fun(list(a()), fun(list(b()), fun(list(c()), list(d())))),
                ),
            ),
            (
                "unique",
                fun(list(Ty::var("comparable")), list(Ty::var("comparable"))),
            ),
            ("length", fun(list(a()), int_())),
            ("isEmpty", fun(list(a()), bool_())),
            ("head", fun(list(a()), maybe(a()))),
            ("tail", fun(list(a()), maybe(list(a())))),
            ("cons", fun(a(), fun(list(a()), list(a())))),
        ];

        // F8 — Basics tuple projections (`fst : (a, b) -> a`, `snd : (a, b) -> b`).
        // F9 — Basics kernel-anchored Int arithmetic. `modBy` / `clamp` are the two
        // Basics kernels the oracle pins as strictly `Int`-monomorphic
        // (Constrain/Expression.hs: `modBy : Int -> Int -> Int`,
        // `clamp : Int -> Int -> Int -> Int`), so unannotated Rust call sites that
        // otherwise fall to a wildcard flex now reject a non-Int arg at CHECK-time
        // with oracle parity (`modBy "x" 5`, `clamp "a" 1 2`, and `clamp`-on-Float,
        // which the oracle also rejects). Deliberately NOT extended to the sibling
        // arithmetic kernels (`min`/`max`/`abs`/`negate`/`sqrt`/`compare`): the
        // oracle is genuinely LENIENT on those (`abs "x"` / `min "a" 2` accept), so
        // pinning them would make Rust stricter than the oracle — a divergence, not
        // a fix. Verified against the absolute-path differential, 2026-07-20.
        // v0.27.0 (C-11): the ordering kernels need a comparable type. They
        // have no `.sky` definition (`compare` dispatches by reflection), so
        // the bound lives here, in the check-only channel: the lowerer's view
        // of them is unchanged. The oracle's leniency on `min "a" 2` is
        // superseded by the qualified-bounds decision (FINAL-PLAN §3).
        let cmp = || Ty::var("comparable");
        let basics_specs: Vec<(&str, Ty)> = vec![
            ("fst", fun(tup2(a(), b()), a())),
            ("snd", fun(tup2(a(), b()), b())),
            ("modBy", fun(int_(), fun(int_(), int_()))),
            ("clamp", fun(int_(), fun(int_(), fun(int_(), int_())))),
            // v0.35.0: `compare` is Sky source in `Sky.Core.Basics`
            // (`comparable -> comparable -> Order`), no kernel scheme.
            // v0.29.2: the arithmetic kernels need a number, as in Elm. With
            // no scheme `negate "s"` and `abs "s"` checked and then panicked
            // in `rt.AsInt`. (The oracle-leniency note above predates the
            // qualified bounds and no longer applies.)
            ("negate", fun(Ty::var("number"), Ty::var("number"))),
            ("abs", fun(Ty::var("number"), Ty::var("number"))),
            ("sqrt", fun(Ty::var("number"), Ty::app("Float", vec![]))),
            ("min", fun(cmp(), fun(cmp(), cmp()))),
            ("max", fun(cmp(), fun(cmp(), cmp()))),
            // v0.27.0: the unannotated `Sky.Core.Basics` bodies. With no scheme
            // a call site fell to a wildcard flex (`not "s"` checked).
            ("identity", fun(a(), a())),
            ("always", fun(a(), fun(b(), a()))),
            ("not", fun(bool_(), bool_())),
        ];

        // F8 — Maybe core combinators (`withDefault : a -> Maybe a -> a`, etc.).
        // map2..5 / andMap / combine are seeded so a cross-module ill-typed
        // payload (`Maybe.map2 f (Just 1) (Just "s")`) is rejected instead of
        // absorbed by a wildcard flex — the oracle rejects it, and these are
        // unannotated in the stdlib so no annotation supplies the sig. Arg order
        // matches the `sky-stdlib/Sky/Core/Maybe.sky` bodies (`andMap ma mfn`).
        let maybe_specs: Vec<(&str, Ty)> = vec![
            ("withDefault", fun(a(), fun(maybe(a()), a()))),
            ("isJust", fun(maybe(a()), bool_())),
            ("isNothing", fun(maybe(a()), bool_())),
            ("map", fun(fun(a(), b()), fun(maybe(a()), maybe(b())))),
            (
                "andThen",
                fun(fun(a(), maybe(b())), fun(maybe(a()), maybe(b()))),
            ),
            (
                "map2",
                fun(
                    fun(a(), fun(b(), c())),
                    fun(maybe(a()), fun(maybe(b()), maybe(c()))),
                ),
            ),
            (
                "map3",
                fun(
                    fun(a(), fun(b(), fun(c(), d()))),
                    fun(maybe(a()), fun(maybe(b()), fun(maybe(c()), maybe(d())))),
                ),
            ),
            (
                "map4",
                fun(
                    fun(a(), fun(b(), fun(c(), fun(d(), e())))),
                    fun(
                        maybe(a()),
                        fun(maybe(b()), fun(maybe(c()), fun(maybe(d()), maybe(e())))),
                    ),
                ),
            ),
            (
                "map5",
                fun(
                    fun(a(), fun(b(), fun(c(), fun(d(), fun(e(), g()))))),
                    fun(
                        maybe(a()),
                        fun(
                            maybe(b()),
                            fun(maybe(c()), fun(maybe(d()), fun(maybe(e()), maybe(g())))),
                        ),
                    ),
                ),
            ),
            // andMap ma mfn : Maybe a -> Maybe (a -> b) -> Maybe b
            (
                "andMap",
                fun(maybe(a()), fun(maybe(fun(a(), b())), maybe(b()))),
            ),
            // combine : List (Maybe a) -> Maybe (List a)
            ("combine", fun(list(maybe(a())), maybe(list(a())))),
        ];

        // Result combinators — same shape as Maybe but carry the error type `x`
        // through every arg + the result. Unannotated in the stdlib, so seed the
        // check-sigs here for cross-module payload checking (`Result.map2 f (Ok 1)
        // (Ok "s")` must reject). Arg order matches `Sky.Core.Result.sky`
        // (`andMap ra rfn`, `map2 fn ra rb`).
        // v0.27.0: withDefault / map / andThen / mapError are seeded too. They
        // were left lenient for oracle parity (`Result.withDefault ""` over a
        // `()` payload, once in 17-skymon, since removed), which let
        // `Ok "s" |> Result.map k` check with `k : Int -> Int` (S3c). "If it
        // compiles it works" outranks parity with the retired oracle.
        let result_specs: Vec<(&str, Ty)> = vec![
            ("withDefault", fun(a(), fun(result(x(), a()), a()))),
            (
                "map",
                fun(fun(a(), b()), fun(result(x(), a()), result(x(), b()))),
            ),
            (
                "andThen",
                fun(
                    fun(a(), result(x(), b())),
                    fun(result(x(), a()), result(x(), b())),
                ),
            ),
            (
                "mapError",
                fun(fun(x(), e()), fun(result(x(), a()), result(e(), a()))),
            ),
            (
                "map2",
                fun(
                    fun(a(), fun(b(), c())),
                    fun(result(x(), a()), fun(result(x(), b()), result(x(), c()))),
                ),
            ),
            (
                "map3",
                fun(
                    fun(a(), fun(b(), fun(c(), d()))),
                    fun(
                        result(x(), a()),
                        fun(result(x(), b()), fun(result(x(), c()), result(x(), d()))),
                    ),
                ),
            ),
            (
                "map4",
                fun(
                    fun(a(), fun(b(), fun(c(), fun(d(), e())))),
                    fun(
                        result(x(), a()),
                        fun(
                            result(x(), b()),
                            fun(result(x(), c()), fun(result(x(), d()), result(x(), e()))),
                        ),
                    ),
                ),
            ),
            (
                "map5",
                fun(
                    fun(a(), fun(b(), fun(c(), fun(d(), fun(e(), g()))))),
                    fun(
                        result(x(), a()),
                        fun(
                            result(x(), b()),
                            fun(
                                result(x(), c()),
                                fun(result(x(), d()), fun(result(x(), e()), result(x(), g()))),
                            ),
                        ),
                    ),
                ),
            ),
            // andMap ra rfn : Result x a -> Result x (a -> b) -> Result x b
            (
                "andMap",
                fun(
                    result(x(), a()),
                    fun(result(x(), fun(a(), b())), result(x(), b())),
                ),
            ),
            // combine : List (Result x a) -> Result x (List a)
            (
                "combine",
                fun(list(result(x(), a())), result(x(), list(a()))),
            ),
        ];

        // `Sky.Test.runMain` ends in `System.exit`, so its result is free
        // (`main : Task Error ()` calls it). A
        // check-only seed, so the emitted Go is unchanged.
        let test_specs: Vec<(&str, Ty)> =
            vec![("runMain", fun(list(Ty::app("Sky.Test.Test", vec![])), a()))];

        crate::obligations::seed_bound_overrides(self, db);
        for (pseudo, path, specs) in [
            ("List", "Sky.Core.List", list_specs),
            ("Basics", "Sky.Core.Basics", basics_specs),
            ("Maybe", "Sky.Core.Maybe", maybe_specs),
            ("Result", "Sky.Core.Result", result_specs),
            ("Test", "Sky.Test", test_specs),
        ] {
            let module = db.module_by_name(path);
            for (name, ty) in specs {
                let scheme = Scheme::generalize(ty);
                // The `Res::Kernel` key (pseudo-module, func): a bare
                // prelude-qualified `List.reverse` / `fst` / `Maybe.withDefault`
                // resolves here.
                let d = self.decls_mut().sigs_mut();
                d.check_kernel_sigs.insert_if_absent(
                    &mut d.store,
                    (pseudo.to_string(), name.to_string()),
                    || scheme.clone(),
                );
                // The `Res::Def` key: mirror pass-2's `intern_value` interning so
                // an `import Sky.Core.List as List` call site (resolving to
                // `Res::Def`) finds the same DefId. GUARD: respect an explicit
                // annotation (never shadow `value_sigs`). A kernel-only name with
                // no Sky-source public def leaves an inert DefId key; harmless.
                if let Some(m) = module {
                    let def = intern_value(db, m, name);
                    if !self.value_sigs().contains_key(&def) {
                        let d = self.decls_mut().sigs_mut();
                        d.check_sigs.insert_if_absent(&mut d.store, def, || scheme);
                    }
                }
            }
        }
    }

    /// Pass 3 (see `build`). Infer + register schemes for unannotated top-level
    /// defs living in kernel/stdlib pseudo-modules. One pass against the
    /// annotated world: a combinator's body only references builtins (`Ok`/`Err`),
    /// its own params, or (leniently) itself — sufficient for `map*`/`fold*`/etc.
    fn infer_unannotated_kernel(&mut self, db: &dyn SkyDb) {
        use crate::infer::Infer;
        let path_to_pseudo: HashMap<&str, &str> = KERNEL_MODULES.iter().copied().collect();

        // Collect (def, pseudo, name, body) for unannotated pseudo-module defs.
        struct Target {
            def: DefId,
            pseudo: String,
            name: String,
            body: hir::Body,
        }
        let mut targets: Vec<Target> = Vec::new();
        for m in db.module_ids() {
            let mname = db.module_name(m).to_string();
            let Some(pseudo) = path_to_pseudo.get(mname.as_str()).map(|s| s.to_string()) else {
                continue; // app / non-kernel module — leave lenient
            };
            // Scope to `Result` combinators (`map2`/`map3`/`map4`/`map5`/
            // `andMap`/…) whose result type is a struct pinned from the ARGUMENT
            // types (a constructor / Result-returning call), correctly typed at
            // the call site. `List a` combinators are deliberately excluded: their
            // list arg is frequently a record FIELD access that the lowerer labels
            // with the erased `[]any` slot, so pinning a concrete element makes a
            // `[]Job` field flow into a `[]any` param without a coercion
            // (`go build` rejects it) — closing that needs broader boundary
            // coercion than is safe to land here (it regressed the stdlib smoke
            // test with a runtime CoerceFailure). Result-only is the safe subset.
            if pseudo != "Result" {
                continue;
            }
            let resolved = db.resolve(m);
            let names: HashMap<DefId, String> = resolved
                .top_defs
                .iter()
                .map(|td| (td.def, td.name.as_str().to_string()))
                .collect();
            for (def, body) in &resolved.bodies {
                if self.value_sigs().contains_key(def) {
                    continue; // already annotated
                }
                let Some(name) = names.get(def).cloned() else {
                    continue;
                };
                targets.push(Target {
                    def: *def,
                    pseudo: pseudo.clone(),
                    name,
                    body: body.clone(),
                });
            }
        }

        // Infer each against the (immutable) annotated world; collect schemes.
        let mut inferred: Vec<(DefId, String, String, Scheme)> = Vec::new();
        for t in &targets {
            let mut infer = Infer::new(self, db).with_self_def(Some(t.def));
            // Lowerer channel (`inferred_sigs`): DO NOT concretize — the emitted
            // Go reads these via `use_inferred` and MUST stay byte-identical.
            if let Some(scheme) = infer.infer_def_scheme(&t.body, false) {
                inferred.push((t.def, t.pseudo.clone(), t.name.clone(), scheme));
            }
        }

        // Register into the INFERENCE-only channels. Both keyings: `Res::Def`
        // (inferred_sigs) and `Res::Kernel` (kernel_sigs) may target these
        // depending on how the name resolved. Deliberately NOT value_sigs — the
        // lowerer must not treat an inferred scheme as a user annotation.
        for (def, pseudo, name, scheme) in inferred {
            let d = self.decls_mut().sigs_mut();
            d.inferred_sigs
                .insert_if_absent(&mut d.store, def, || scheme.clone());
            d.kernel_sigs
                .insert_if_absent(&mut d.store, (pseudo, name), || scheme);
        }
    }

    fn record_union(
        &mut self,
        db: &dyn SkyDb,
        m: ModuleId,
        u: &ast::UnionDecl,
        protect: &HashSet<String>,
        expand_memo: &mut ExpandMemo,
    ) {
        let Some(tname) = u.name().map(|t| t.text().to_string()) else {
            return;
        };
        let params = decl_type_vars(u.syntax());
        // The union's own identity, module-qualified — the DECLARATION half of
        // the contract `rewrite_alias_refs` completes at every reference. Both
        // sides read `union_keys`, so they cannot disagree: the key is in the set
        // precisely because pass 1a walked this same `Decl::Union`. Every
        // constructor's result type carries it, which is what stops
        // `Conflate.Alpha.Circle` from satisfying a `Conflate.Beta.Shape` slot.
        let key = crate::nominal::qualify(db.module_name(m), &tname);
        let result = Ty::App(
            Name::new(if self.union_keys.contains(&key) {
                &key
            } else {
                &tname
            }),
            params.iter().map(|p| Ty::var(p)).collect(),
        );
        let mut names = Vec::new();
        for var in u.variants() {
            let Some(cn) = var.name().map(|t| t.text().to_string()) else {
                continue;
            };
            let arg_tys: Vec<SigRef> = child_types(var.syntax())
                .iter()
                .map(|t| {
                    let raw = resolve_type_names(db, m, t, self.type_keys());
                    self.expand_in_store(&raw, protect, expand_memo, (m, t.syntax().text_range()))
                })
                .collect();
            let d = self.decls_mut().sigs_mut();
            let result = d.store.intern(&result);
            let ty = arg_tys
                .into_iter()
                .rev()
                .fold(result, |acc, a| d.store.intern_node(TyNode::Fun(a, acc)));
            let scheme = SchemeRef::generalize(&d.store, ty);
            let cdef = db.intern_def(m, &Name::new(&cn), hir::DefKind::Ctor);
            d.ctors_by_def
                .insert_ref(&mut d.store, cdef, scheme.clone());
            d.ctors.insert_ref(&mut d.store, cn.clone(), scheme);
            self.decls_mut()
                .ctor_union
                .insert(cn.clone(), tname.clone());
            names.push(cn.clone());
        }
        let type_def = db.intern_def(m, &Name::new(&tname), hir::DefKind::TypeCon);
        self.decls_mut()
            .union_members_by_def
            .insert(type_def, names.clone());
        self.decls_mut().union_ctors.insert(tname, names);
    }

    fn seed_builtin_ctors(&mut self) {
        let a = Ty::var("a");
        let e = Ty::var("e");
        let maybe_a = Ty::app("Maybe", vec![a.clone()]);
        let result_ea = Ty::app("Result", vec![e.clone(), a.clone()]);
        let builtins = [
            (
                "Just",
                Scheme::generalize(Ty::Fun(Box::new(a.clone()), Box::new(maybe_a.clone()))),
            ),
            ("Nothing", Scheme::generalize(maybe_a)),
            (
                "Ok",
                Scheme::generalize(Ty::Fun(Box::new(a.clone()), Box::new(result_ea.clone()))),
            ),
            (
                "Err",
                Scheme::generalize(Ty::Fun(Box::new(e), Box::new(result_ea))),
            ),
            ("True", Scheme::mono(Ty::app("Bool", vec![]))),
            ("False", Scheme::mono(Ty::app("Bool", vec![]))),
        ];
        let d = self.decls_mut().sigs_mut();
        for (name, scheme) in builtins {
            d.ctors.insert(&mut d.store, name.into(), &scheme);
        }
        for (u, cs) in [
            ("Bool", vec!["True", "False"]),
            ("Maybe", vec!["Just", "Nothing"]),
            ("Result", vec!["Ok", "Err"]),
        ] {
            self.decls_mut()
                .union_ctors
                .insert(u.into(), cs.iter().map(|s| s.to_string()).collect());
            for c in cs {
                self.decls_mut().ctor_union.insert(c.into(), u.into());
            }
        }
    }

    /// Public entry to transparent alias expansion (doc 07 §3). Used by the
    /// lowerer to expand a record field's declared type — a field annotated
    /// `List Point` where `type alias Point = (Float, Float)` must render the
    /// tuple, not erase the un-expanded `Point` nominal to `any` (26-ui-showcase /
    /// 37-composite-live-shop: the struct-field decl must agree with the function
    /// signatures, which come pre-expanded from the sig world).
    pub fn expand_ty(&self, ty: &Ty) -> Ty {
        // Lowering path: field types arrive as BARE names (`collect_types` uses
        // `ast_type_to_ty_qualified`, not `resolve_type_names`), so the bare
        // first-writer-wins `aliases` fallback IS needed to expand e.g. a bare
        // `Point` field to its tuple. A bare KERNEL type (`Set`) is never
        // expanded through it: no project alias of that name answers it.
        // A type too large to expand was refused by the check.
        self.expand_bounded(ty, &self.kernel_types, None)
            .unwrap_or(Ty::Error)
    }

    /// True when the bare type name `name` is a kernel type
    /// ([`WorldDecls::kernel_types`]): in every module it is the kernel type,
    /// never a project type of that name.
    pub fn is_kernel_type(&self, name: &str) -> bool {
        self.kernel_types.contains(name)
    }

    /// Every kernel type name ([`WorldDecls::kernel_types`]).
    pub fn kernel_types(&self) -> &HashSet<String> {
        &self.kernel_types
    }

    /// The bare names a type written in module `m` must not expand through
    /// the program-wide bare `aliases` table: the names `m` sees as unions or
    /// as qualified kernel types ([`union_names_in_module`]), and every bare
    /// alias whose module is downstream of `m`. A bare name in a signature is
    /// resolved where the signature is written: `int : Int -> Value` in
    /// `Sky.Core.Json.Encode` is the kernel JSON `Value`, never the
    /// `type alias Value = { n : Int }` of a module that imports it. A stdlib
    /// signature takes a bare alias of the stdlib only. A signature of another
    /// module takes any alias except one of a module that imports it, directly
    /// or through its imports: the un-imported alias of an unrelated module
    /// (`Store.insightsSummary : () -> InsightsSummary`) still resolves.
    fn protect_set(&self, db: &dyn SkyDb, m: ModuleId) -> HashSet<String> {
        let mut out = union_names_in_module(db, m);
        out.extend(self.kernel_types.iter().cloned());
        let m_std = hir::is_stdlib_module_name(db.module_name(m));
        for (name, definer) in &self.alias_definer {
            if *definer == m {
                continue;
            }
            let Some(imports) = self.alias_definer_imports.get(definer) else {
                // a stdlib module: in every module's scope
                continue;
            };
            if m_std || imports.contains(&m) {
                out.insert(name.clone());
            }
        }
        out
    }

    /// Module-aware `expand_ty` for the lowering DECL path. A bare field-type
    /// name is first resolved against the DECLARING module's own alias
    /// (`alias_by_mod["{cur_mod}.{name}"]`) before the bare first-writer-wins
    /// `aliases` fallback. Without this a record-alias field annotated with a
    /// bare `Message` expands through the bare table — where the stdlib
    /// `Std.Ai.Provider.Message` (loaded first) sits under the same key — so a
    /// project's OWN `Message` field silently lowers to the stdlib record's shape
    /// (`{role,content}` → `Std_Ai_Provider_Message_R`) whenever that stdlib type
    /// is in the compile set. A module's own type shadows any same-named import,
    /// so `{cur_mod}.{name}` first is the correct resolution; the bare fallback
    /// still covers an imported-unqualified alias (`Store.x : () -> InsightsSummary`).
    pub fn expand_ty_in_module(&self, ty: &Ty, cur_mod: &str) -> Ty {
        let protect = self
            .protect_by_mod
            .get(cur_mod)
            .unwrap_or(&self.kernel_types);
        // A type too large to expand was refused by the check.
        self.expand_bounded(ty, protect, Some(cur_mod))
            .unwrap_or(Ty::Error)
    }

    /// Expand a type transparently through the alias table (record/function
    /// aliases). Guarded against runaway recursion (aliases are non-recursive in
    /// Sky, but a malformed corpus must not hang — L7): an alias met again
    /// inside its own expansion is left unexpanded (`active`), and every
    /// caller measures the expanded size first ([`World::expand_bounded`]),
    /// so no expansion past [`MAX_EXPANDED_NODES`] nodes is built.
    /// `protect`: bare type names that must NOT be alias-expanded via the
    /// first-writer-wins bare `aliases` fallback, because in the CURRENT module's
    /// view they name a UNION (their `type_refs` entry resolves to a `TypeCon`).
    /// Without this, a local union `Model` would be hijacked by a DIFFERENT
    /// module's same-named alias `Model` sitting in the global `aliases` table
    /// (#164 follow-up: importing module also defines the name). The fallback is
    /// still consulted for every non-protected bare name — that leniency is
    /// load-bearing (e.g. control-plane's `Store.insightsSummary : () ->
    /// InsightsSummary`, where `InsightsSummary` is used without an explicit
    /// import and resolves only through this global table). A module-qualified
    /// `alias_by_mod` key (from `resolve_type_names`) is never affected. On the
    /// lowering path (`expand_ty`) `protect` is empty — behaviour is unchanged.
    /// [`World::expand`] of a pass-2 declaration (`cur_mod` `None`), written
    /// straight into the declaration store (#350 C3). Each alias application
    /// (the alias and its expanded arguments) is expanded once per module
    /// (`memo`), so a signature that names `Model` costs its own nodes, not
    /// the size of `Model`, and N signatures over one record are linear. The
    /// stored type is the one `expand` builds: arguments are expanded before
    /// they are substituted (expanding them again changes nothing), and a
    /// record's row variable bound to a record takes that record's missing
    /// fields, as `Ty::subst_vars` does.
    ///
    /// A type that expands to more than [`MAX_EXPANDED_NODES`] nodes (an
    /// alias chain in which each alias uses the one before it more than
    /// once) is the error type here, and an `[E2001]` diagnostic at `at`
    /// ([`WorldDecls::oversized`], reported by the check): the store holds
    /// such a type in a few nodes, but every owned rebuild of it would build
    /// the whole tree.
    fn expand_in_store(
        &mut self,
        ty: &Ty,
        protect: &HashSet<String>,
        memo: &mut ExpandMemo,
        at: (ModuleId, syntax::TextRange),
    ) -> SigRef {
        #[cfg(test)]
        if FORCE_OWNED_EXPANSION.with(|f| f.get()) {
            // The reference form: the owned expansion, interned.
            let owned = self.expand_bounded(ty, protect, None);
            let d = self.decls_mut().sigs_mut();
            return match owned {
                Ok(owned) => d.store.intern(&owned),
                Err(_) => d.store.intern_node(TyNode::Error),
            };
        }
        let mut store = std::mem::take(&mut self.decls_mut().sigs_mut().store);
        let r = StoreExpander {
            world: self,
            protect,
            memo,
            cur_mod: None,
            active: Vec::new(),
        }
        .expand(&mut store, ty, &HashMap::new());
        let nodes = tree_nodes(&store, r, &mut memo.sizes);
        let r = if nodes > MAX_EXPANDED_NODES {
            store.intern_node(TyNode::Error)
        } else {
            r
        };
        self.decls_mut().sigs_mut().store = store;
        if nodes > MAX_EXPANDED_NODES {
            let (m, range) = at;
            self.decls_mut().oversized.push(OversizedType {
                module: m,
                range: (u32::from(range.start()), u32::from(range.end())),
            });
        }
        r
    }

    /// [`World::expand`] of a whole type, or `Err` when the expanded type
    /// has more than [`MAX_EXPANDED_NODES`] nodes. The size is measured
    /// first, by expanding into a scratch store, where equal sub-trees are
    /// one node, so the oversized tree is never built.
    pub(crate) fn expand_bounded(
        &self,
        ty: &Ty,
        protect: &HashSet<String>,
        cur_mod: Option<&str>,
    ) -> Result<Ty, TypeTooLarge> {
        let mut scratch = DeclStore::default();
        let mut memo = ExpandMemo::default();
        let r = StoreExpander {
            world: self,
            protect,
            memo: &mut memo,
            cur_mod,
            active: Vec::new(),
        }
        .expand(&mut scratch, ty, &HashMap::new());
        if tree_nodes(&scratch, r, &mut memo.sizes) > MAX_EXPANDED_NODES {
            return Err(TypeTooLarge);
        }
        Ok(self.expand(ty, &mut Vec::new(), protect, cur_mod))
    }

    /// [`record_ctor_scheme`] of a record already in the store.
    fn record_ctor_scheme_ref(&mut self, record: SigRef) -> SchemeRef {
        let d = self.decls_mut().sigs_mut();
        #[cfg(test)]
        if FORCE_OWNED_EXPANSION.with(|f| f.get()) {
            // The reference: the owned constructor scheme, interned.
            let owned = record_ctor_scheme(&d.store.get(record));
            let ty = d.store.intern(&owned.ty);
            return SchemeRef::generalize(&d.store, ty);
        }
        let ty = match d.store.node(record).clone() {
            TyNode::Record(fields, _) => fields.iter().rev().fold(record, |acc, (_, ft)| {
                d.store.intern_node(TyNode::Fun(*ft, acc))
            }),
            _ => record,
        };
        SchemeRef::generalize(&d.store, ty)
    }

    fn expand(
        &self,
        ty: &Ty,
        active: &mut Vec<String>,
        protect: &HashSet<String>,
        cur_mod: Option<&str>,
    ) -> Ty {
        // One level per level of the tree it walks: grow the stack on demand.
        base::ensure_stack(|| {
            match ty {
                Ty::App(name, args) => {
                    let args: Vec<Ty> = args
                        .iter()
                        .map(|a| self.expand(a, active, protect, cur_mod))
                        .collect();
                    // When a declaring module is known (the lowering DECL path via
                    // `expand_ty_in_module`), a BARE name resolves against THAT
                    // module's own alias first (`"{cur_mod}.{name}"`), so a project's
                    // own `Message` field is not hijacked by a same-named stdlib alias
                    // in the bare table. A qualified name (already carrying a `.`) is
                    // left for the `alias_by_mod` lookup below.
                    let own_module_hit = match cur_mod {
                        Some(cm) if !name.as_str().contains('.') => {
                            self.alias_by_mod.get(&format!("{cm}.{}", name.as_str()))
                        }
                        _ => None,
                    };
                    // A module-qualified key (`"<module>.<name>"`, produced only by
                    // `resolve_type_names` for a reference HIR resolved to an alias)
                    // always hits `alias_by_mod` — the #164-correct table. The bare
                    // `aliases` fallback is consulted for every other name EXCEPT one
                    // that this module sees as a union (`protect`), so a bare union
                    // name can't be hijacked by a foreign alias of the same name.
                    let hit = own_module_hit
                        .or_else(|| self.alias_by_mod.get(name.as_str()))
                        .or_else(|| {
                            if protect.contains(name.as_str()) {
                                None
                            } else {
                                self.aliases.get(name.as_str())
                            }
                        });
                    // An alias met again inside its own expansion is a cycle
                    // (`[E1016]`, reported by name resolution): left as is.
                    if let Some(def) = hit.filter(|_| !active.iter().any(|a| a == name.as_str())) {
                        let mut sub: HashMap<String, Ty> = HashMap::new();
                        for (p, arg) in def.params.iter().zip(args.iter()) {
                            sub.insert(p.clone(), arg.clone());
                        }
                        let substituted = substitute(&def.body, &sub);
                        // The alias body was resolved through `resolve_type_names` at
                        // registration, so its inner names are already module-qualified
                        // (or intentionally bare) — do not re-apply `cur_mod` to it.
                        active.push(name.as_str().to_string());
                        let out = self.expand(&substituted, active, protect, None);
                        active.pop();
                        return out;
                    }
                    Ty::App(name.clone(), args)
                }
                Ty::Fun(a, b) => Ty::Fun(
                    Box::new(self.expand(a, active, protect, cur_mod)),
                    Box::new(self.expand(b, active, protect, cur_mod)),
                ),
                Ty::Tuple(xs) => Ty::Tuple(
                    xs.iter()
                        .map(|x| self.expand(x, active, protect, cur_mod))
                        .collect(),
                ),
                Ty::Record(fs, ext) => Ty::Record(
                    fs.iter()
                        .map(|(n, t)| (n.clone(), self.expand(t, active, protect, cur_mod)))
                        .collect(),
                    ext.clone(),
                ),
                other => other.clone(),
            }
        })
    }
}

/// Collect the `DefId`s that appear as the DIRECT base of a record-update
/// expression (`{ base | ... }` where `base` is `Res::Def`). These are exactly
/// the defs whose D2 `record_result_scheme_for` the lowering path's `Expr::Update`
/// arm consults (`infer.rs`); the salsa `infer_query` demands `record_result_sig`
/// only for these, so a body with no such update creates no dependency on any
/// other def's body (the incremental-backdating property). Mirrors the arm's own
/// guard exactly: only a base that is literally `Expr::Var(Res::Def(d))`.
pub fn update_base_defs(body: &hir::Body) -> Vec<DefId> {
    let mut out = Vec::new();
    for (_, expr) in body.exprs.iter() {
        if let hir::Expr::Update { base, .. } = expr {
            if let hir::Expr::Var(hir::Res::Def(d)) = &body.exprs[*base] {
                if !out.contains(d) {
                    out.push(*d);
                }
            }
        }
    }
    out
}

#[cfg(test)]
thread_local! {
    /// Test toggle: pass 2 expands through the owned [`World::expand`] and
    /// interns the result, the reference [`World::expand_in_store`] is
    /// compared with (`world_is_the_same_with_and_without_fast_paths`).
    pub(crate) static FORCE_OWNED_EXPANSION: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// The alias applications pass 2 has expanded into the store for one
/// module ([`World::expand_in_store`]): the alias name as written, its
/// expanded arguments and the declaring module a bare name resolves in, to
/// the expanded type.
#[derive(Default)]
struct ExpandMemo {
    done: HashMap<(String, Box<[SigRef]>, Option<String>), SigRef>,
    /// The tree node count of each stored node measured ([`tree_nodes`]).
    sizes: HashMap<SigRef, u64>,
}

/// The most nodes a type may have once its aliases are expanded. A legal
/// program's largest signatures (a model of a few thousand fields, each a
/// nested record) stay far below it; an alias chain in which each alias uses
/// the one before it more than once passes it after a few steps (three uses
/// per step pass it at the thirteenth step). Such a type is an `[E2001]`
/// diagnostic, never an expansion that runs the machine out of memory.
pub(crate) const MAX_EXPANDED_NODES: u64 = 1 << 20;

/// A type whose expansion has more than [`MAX_EXPANDED_NODES`] nodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TypeTooLarge;

/// A declaration whose type expands past [`MAX_EXPANDED_NODES`]
/// ([`World::expand_in_store`]): the module and the byte range of the type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OversizedType {
    pub(crate) module: ModuleId,
    pub(crate) range: (u32, u32),
}

/// The message of a type too large to expand (`[E2001]`).
pub(crate) fn type_too_large_message() -> String {
    format!(
        "This type is too large to check: with its type aliases expanded, it has more than \
         {MAX_EXPANDED_NODES} nodes. A chain of type aliases in which each alias uses the one \
         before it more than once grows the type at each step. Shorten the chain, or make a \
         step a custom type (`type Pair = Pair T T`), which is not expanded. See \
         docs/errors/E2001-type-too-large.md"
    )
}

/// The tree node count of the stored type at `r`, saturating, each stored
/// node measured once (`sizes`).
fn tree_nodes(store: &DeclStore, r: SigRef, sizes: &mut HashMap<SigRef, u64>) -> u64 {
    if let Some(&n) = sizes.get(&r) {
        return n;
    }
    let n = base::ensure_stack(|| {
        let kids: Vec<SigRef> = match store.node(r) {
            TyNode::Var(_) | TyNode::Unit | TyNode::Error => Vec::new(),
            TyNode::Fun(a, b) => vec![*a, *b],
            TyNode::App(_, xs) | TyNode::Tuple(xs) => xs.to_vec(),
            TyNode::Record(fs, _) => fs.iter().map(|(_, x)| *x).collect(),
        };
        kids.into_iter().fold(1u64, |acc, k| {
            acc.saturating_add(tree_nodes(store, k, sizes))
        })
    });
    sizes.insert(r, n);
    n
}

/// One expansion into the store ([`World::expand_in_store`]).
struct StoreExpander<'a> {
    world: &'a World,
    protect: &'a HashSet<String>,
    memo: &'a mut ExpandMemo,
    /// The declaring module, as [`World::expand`]'s `cur_mod`: a bare name
    /// resolves against its own alias first. `None` inside an alias body.
    cur_mod: Option<&'a str>,
    /// The aliases being expanded on the current path (the cycle guard).
    active: Vec<String>,
}

impl StoreExpander<'_> {
    /// [`World::expand`] of `ty` with its variables named in `env` replaced
    /// by stored (already expanded) arguments.
    fn expand(&mut self, store: &mut DeclStore, ty: &Ty, env: &HashMap<String, SigRef>) -> SigRef {
        base::ensure_stack(|| {
            match ty {
                Ty::App(name, args) => {
                    let args: Box<[SigRef]> =
                        args.iter().map(|a| self.expand(store, a, env)).collect();
                    let world = self.world;
                    let own_module_hit = match self.cur_mod {
                        Some(cm) if !name.as_str().contains('.') => {
                            world.alias_by_mod.get(&format!("{cm}.{}", name.as_str()))
                        }
                        _ => None,
                    };
                    let hit = own_module_hit
                        .or_else(|| world.alias_by_mod.get(name.as_str()))
                        .or_else(|| {
                            if self.protect.contains(name.as_str()) {
                                None
                            } else {
                                world.aliases.get(name.as_str())
                            }
                        });
                    // An alias met again inside its own expansion is a cycle
                    // (`[E1016]`, reported by name resolution): left as is.
                    let Some(def) = hit.filter(|_| !self.active.iter().any(|a| a == name.as_str()))
                    else {
                        return store.intern_node(TyNode::App(name.clone(), args));
                    };
                    let key = (
                        name.as_str().to_string(),
                        args,
                        self.cur_mod.map(str::to_string),
                    );
                    if let Some(r) = self.memo.done.get(&key) {
                        return *r;
                    }
                    // The substituted body (the arguments are already
                    // expanded: expanding them again changes nothing).
                    let inner: HashMap<String, SigRef> = def
                        .params
                        .iter()
                        .cloned()
                        .zip(key.1.iter().copied())
                        .collect();
                    // The body is resolved where the alias is declared.
                    let outer = self.cur_mod.take();
                    self.active.push(key.0.clone());
                    let r = self.expand(store, &def.body, &inner);
                    self.active.pop();
                    self.cur_mod = outer;
                    self.memo.done.insert(key, r);
                    r
                }
                Ty::Fun(a, b) => {
                    let a = self.expand(store, a, env);
                    let b = self.expand(store, b, env);
                    store.intern_node(TyNode::Fun(a, b))
                }
                Ty::Tuple(xs) => {
                    let xs = xs.iter().map(|x| self.expand(store, x, env)).collect();
                    store.intern_node(TyNode::Tuple(xs))
                }
                Ty::Record(fs, ext) => {
                    let fields = fs
                        .iter()
                        .map(|(n, t)| (n.clone(), self.expand(store, t, env)))
                        .collect();
                    record_in_store(store, fields, ext.as_ref(), env)
                }
                Ty::Var(_) | Ty::Unit | Ty::Error => subst_in_store(store, ty, env),
            }
        })
    }
}

/// `ty` with its variables named in `env` replaced, written into `store`
/// with no alias expanded (`Ty::subst_vars` into the store).
fn subst_in_store(store: &mut DeclStore, ty: &Ty, env: &HashMap<String, SigRef>) -> SigRef {
    base::ensure_stack(|| match ty {
        Ty::Var(n) => match env.get(n.as_str()) {
            Some(r) => *r,
            None => store.intern_node(TyNode::Var(n.clone())),
        },
        Ty::App(name, args) => {
            let args = args.iter().map(|a| subst_in_store(store, a, env)).collect();
            store.intern_node(TyNode::App(name.clone(), args))
        }
        Ty::Fun(a, b) => {
            let a = subst_in_store(store, a, env);
            let b = subst_in_store(store, b, env);
            store.intern_node(TyNode::Fun(a, b))
        }
        Ty::Tuple(xs) => {
            let xs = xs.iter().map(|x| subst_in_store(store, x, env)).collect();
            store.intern_node(TyNode::Tuple(xs))
        }
        Ty::Record(fs, ext) => {
            let fields = fs
                .iter()
                .map(|(n, t)| (n.clone(), subst_in_store(store, t, env)))
                .collect();
            record_in_store(store, fields, ext.as_ref(), env)
        }
        Ty::Unit => store.intern_node(TyNode::Unit),
        Ty::Error => store.intern_node(TyNode::Error),
    })
}

/// A record node whose row variable `ext` may be bound in `env`: to a
/// variable (the row is renamed) or to a record (its missing fields are
/// added and its row is taken), as `Ty::subst_vars` does.
fn record_in_store(
    store: &mut DeclStore,
    mut fields: Vec<(Name, SigRef)>,
    ext: Option<&Name>,
    env: &HashMap<String, SigRef>,
) -> SigRef {
    let ext = match ext {
        None => None,
        Some(e) => match env.get(e.as_str()) {
            None => Some(e.clone()),
            Some(bound) => match store.node(*bound).clone() {
                TyNode::Var(v) => Some(v),
                TyNode::Record(more, more_ext) => {
                    for (n, t) in more.iter() {
                        if !fields.iter().any(|(m, _)| m == n) {
                            fields.push((n.clone(), *t));
                        }
                    }
                    more_ext
                }
                _ => Some(e.clone()),
            },
        },
    };
    store.intern_node(TyNode::Record(fields.into_boxed_slice(), ext))
}

#[cfg(test)]
fn record_ctor_scheme(record: &Ty) -> Scheme {
    // A record alias `type alias R a = { f : ft, ... }` gets a positional ctor
    // `ft -> ... -> { f : ft, ... }` in _fieldIndex (declaration) order. The
    // RESULT is the record itself (aliases are transparent — everything else
    // expands `R` to the record too), so a constructed value unifies with any
    // `R`-typed slot.
    if let Ty::Record(fields, _) = record {
        let ty = fields.iter().rev().fold(record.clone(), |acc, (_, ft)| {
            Ty::Fun(Box::new(ft.clone()), Box::new(acc))
        });
        Scheme::generalize(ty)
    } else {
        Scheme::generalize(record.clone())
    }
}

fn substitute(ty: &Ty, sub: &HashMap<String, Ty>) -> Ty {
    // The shared substitution: it binds a record's row variable too
    // (`Named { count : Int }` keeps `count`).
    ty.subst_vars(&|n: &str| sub.get(n).cloned())
}

fn intern_value(db: &dyn SkyDb, m: ModuleId, name: &str) -> DefId {
    db.intern_def(m, &Name::new(name), DefKind::Value)
}

// ---- App-check-sig support: dependency cycles and order ----

/// The set of app modules that sit in an import cycle (a strongly-connected
/// component of size > 1 in the dependency graph `deps_of`). These are skipped
/// by the F1c pass — inferring cyclic-module defs needs a fixpoint this narrow
/// subset deliberately defers. Tarjan's SCC over the app-module subgraph.
/// The APP-module import cycles: every strongly-connected component of size > 1
/// (plus self-loops) in the dependency graph `deps_of`, each returned as a group
/// so a diagnostic can name its members. Iterative Tarjan (L7 stack safety).
pub(crate) fn scc_cycle_groups(
    nodes: &[ModuleId],
    deps_of: &HashMap<ModuleId, Vec<ModuleId>>,
) -> Vec<Vec<ModuleId>> {
    #[derive(Default, Clone)]
    struct NodeState {
        index: Option<u32>,
        lowlink: u32,
        on_stack: bool,
    }
    let mut state: HashMap<ModuleId, NodeState> = HashMap::new();
    let mut index_counter: u32 = 0;
    let mut stack: Vec<ModuleId> = Vec::new();
    let mut groups: Vec<Vec<ModuleId>> = Vec::new();

    // Iterative Tarjan (avoids deep recursion on large corpora — L7 safety).
    // Frame carries the node and the index of the next successor to visit.
    for &start in nodes {
        if state.get(&start).and_then(|s| s.index).is_some() {
            continue;
        }
        let mut frames: Vec<(ModuleId, usize)> = vec![(start, 0)];
        while let Some(&(v, succ_i)) = frames.last() {
            if succ_i == 0 {
                let s = state.entry(v).or_default();
                s.index = Some(index_counter);
                s.lowlink = index_counter;
                s.on_stack = true;
                index_counter += 1;
                stack.push(v);
            }
            let succs = deps_of.get(&v).cloned().unwrap_or_default();
            if succ_i < succs.len() {
                // advance this frame's cursor before descending
                frames.last_mut().unwrap().1 += 1;
                let w = succs[succ_i];
                let w_index = state.get(&w).and_then(|s| s.index);
                match w_index {
                    None => frames.push((w, 0)),
                    Some(wi) => {
                        if state.get(&w).map(|s| s.on_stack).unwrap_or(false) {
                            let v_low = state.get(&v).unwrap().lowlink;
                            state.get_mut(&v).unwrap().lowlink = v_low.min(wi);
                        }
                    }
                }
            } else {
                // done with v: pop the frame, form an SCC if v is a root.
                frames.pop();
                let v_state = state.get(&v).unwrap().clone();
                if let Some((parent, _)) = frames.last().copied() {
                    let p_low = state.get(&parent).unwrap().lowlink;
                    state.get_mut(&parent).unwrap().lowlink = p_low.min(v_state.lowlink);
                }
                if Some(v_state.lowlink) == v_state.index {
                    let mut comp: Vec<ModuleId> = Vec::new();
                    while let Some(w) = stack.pop() {
                        state.get_mut(&w).unwrap().on_stack = false;
                        comp.push(w);
                        if w == v {
                            break;
                        }
                    }
                    // size > 1 → cycle; also treat a self-loop as cyclic.
                    let self_loop = deps_of.get(&v).map(|ds| ds.contains(&v)).unwrap_or(false);
                    if comp.len() > 1 || self_loop {
                        groups.push(comp);
                    }
                }
            }
        }
    }
    groups
}

/// Flat set of app modules that sit in an import cycle (the deferral logic reads
/// this; the Elm-like rejection reads the groups). Wrapper over `scc_cycle_groups`.
fn modules_in_cycle(
    nodes: &[ModuleId],
    deps_of: &HashMap<ModuleId, Vec<ModuleId>>,
) -> std::collections::HashSet<ModuleId> {
    scc_cycle_groups(nodes, deps_of)
        .into_iter()
        .flatten()
        .collect()
}

/// The import edges `hir::DEFAULT_QUALIFIED_IMPORTS` adds with no `import`
/// line: `Tuple.first` reads `Sky.Core.Tuple` in every module, so the module
/// order puts `Sky.Core.Tuple` first, as an explicit import would. The edge is
/// added even when an import binds the `Tuple` qualifier to another module: an
/// extra dependency only orders, and the target imports nothing, so it can
/// never close a cycle.
fn push_default_import_edges(
    db: &dyn SkyDb,
    m: ModuleId,
    app_set: &std::collections::HashSet<ModuleId>,
    ds: &mut Vec<ModuleId>,
) {
    for (_, path) in hir::DEFAULT_QUALIFIED_IMPORTS {
        if let hir::ImportSource::Dep(dep) = db.classify_import(path) {
            if app_set.contains(&dep) && dep != m && !ds.contains(&dep) {
                ds.push(dep);
            }
        }
    }
}

/// Build the APP-module import graph and return its cycles as groups. Same graph
/// + Tarjan the deferral logic in `infer_app_check_sigs` uses, exposed so the
/// checker (`check_modules`) can REJECT cycles (Elm-like posture) rather than
/// silently defer them to wildcard-flex inference.
pub(crate) fn app_import_cycle_groups(db: &dyn SkyDb) -> Vec<Vec<ModuleId>> {
    let path_to_pseudo: HashMap<&str, &str> = KERNEL_MODULES.iter().copied().collect();
    let app_mods: Vec<ModuleId> = db
        .module_ids()
        .into_iter()
        .filter(|m| !path_to_pseudo.contains_key(db.module_name(*m).to_string().as_str()))
        .collect();
    let app_set: std::collections::HashSet<ModuleId> = app_mods.iter().copied().collect();
    let mut deps_of: HashMap<ModuleId, Vec<ModuleId>> = HashMap::new();
    for &m in &app_mods {
        let mut ds: Vec<ModuleId> = Vec::new();
        let tree = db.module_parse(m).tree();
        for imp in tree.imports() {
            let Some(path) = imp.name().map(|n| n.text()) else {
                continue;
            };
            if let hir::ImportSource::Dep(dep) = db.classify_import(&path) {
                if app_set.contains(&dep) && dep != m && !ds.contains(&dep) {
                    ds.push(dep);
                }
            }
        }
        push_default_import_edges(db, m, &app_set, &mut ds);
        deps_of.insert(m, ds);
    }
    scc_cycle_groups(&app_mods, &deps_of)
}

/// Kahn topo-sort of the app modules (dependencies before dependents), EXCLUDING
/// any node in `skip`. Deterministic: ties broken by module-id order (insertion
/// order, L4). Nodes whose deps are all outside the working set become available
/// immediately. Any residual (should not occur once `skip` removes every cycle)
/// is appended in id order so no def is silently dropped.
fn topo_order(
    nodes: &[ModuleId],
    deps_of: &HashMap<ModuleId, Vec<ModuleId>>,
    skip: &std::collections::HashSet<ModuleId>,
) -> Vec<ModuleId> {
    let working: Vec<ModuleId> = nodes
        .iter()
        .copied()
        .filter(|m| !skip.contains(m))
        .collect();
    let working_set: std::collections::HashSet<ModuleId> = working.iter().copied().collect();

    // remaining in-degree = number of deps still inside the working set.
    let mut indeg: HashMap<ModuleId, usize> = HashMap::new();
    for &m in &working {
        let d = deps_of
            .get(&m)
            .map(|ds| ds.iter().filter(|x| working_set.contains(x)).count())
            .unwrap_or(0);
        indeg.insert(m, d);
    }
    // reverse edges: dep -> [importers] (within working set).
    let mut dependents: HashMap<ModuleId, Vec<ModuleId>> = HashMap::new();
    for &m in &working {
        if let Some(ds) = deps_of.get(&m) {
            for &dep in ds {
                if working_set.contains(&dep) {
                    dependents.entry(dep).or_default().push(m);
                }
            }
        }
    }

    let mut out: Vec<ModuleId> = Vec::new();
    let mut done: std::collections::HashSet<ModuleId> = std::collections::HashSet::new();
    loop {
        // pick all currently-ready nodes in id order for determinism.
        let mut ready: Vec<ModuleId> = working
            .iter()
            .copied()
            .filter(|m| !done.contains(m) && indeg.get(m).copied().unwrap_or(0) == 0)
            .collect();
        ready.sort_by_key(|m| m.0);
        if ready.is_empty() {
            break;
        }
        for m in ready {
            done.insert(m);
            out.push(m);
            if let Some(deps) = dependents.get(&m).cloned() {
                for d in deps {
                    if let Some(e) = indeg.get_mut(&d) {
                        *e = e.saturating_sub(1);
                    }
                }
            }
        }
    }
    // append any residual (defensive; skip should have broken all cycles).
    let mut rest: Vec<ModuleId> = working.into_iter().filter(|m| !done.contains(m)).collect();
    rest.sort_by_key(|m| m.0);
    out.extend(rest);
    out
}

// ---- AST → Ty ------------------------------------------------------------

/// Convert a `syntax::ast::Type` into a `Ty`. Qualified names collapse to their
/// final segment (name-based nominal equality — accept-parity honesty note).
pub fn ast_type_to_ty(t: &ast::Type) -> Ty {
    ast_type_to_ty_impl(t, false)
}

/// The kernel types ([`WorldDecls::kernel_types`]): the bare type names of
/// stdlib signatures and type declarations that no stdlib module declares.
fn kernel_type_names(db: &dyn SkyDb) -> HashSet<String> {
    fn walk(t: &Ty, out: &mut HashSet<String>) {
        match t {
            Ty::App(n, args) => {
                if !n.as_str().contains('.') {
                    out.insert(n.as_str().to_string());
                }
                for a in args {
                    walk(a, out);
                }
            }
            Ty::Fun(a, b) => {
                walk(a, out);
                walk(b, out);
            }
            Ty::Tuple(xs) => xs.iter().for_each(|x| walk(x, out)),
            Ty::Record(fs, _) => fs.iter().for_each(|(_, x)| walk(x, out)),
            _ => {}
        }
    }
    let mut used = HashSet::new();
    let mut declared = HashSet::new();
    for m in db.module_ids() {
        let mname = db.module_name(m);
        if !hir::is_stdlib_module_name(mname) {
            continue;
        }
        let tree = db.module_parse(m).tree();
        for decl in tree.decls() {
            match &decl {
                ast::Decl::TypeAnno(a) => {
                    if let Some(t) = a.ty() {
                        walk(&ast_type_to_ty(&t), &mut used);
                    }
                }
                ast::Decl::Alias(a) => {
                    if let Some(n) = a.name() {
                        declared.insert(n.text().to_string());
                    }
                    if let Some(t) = a.ty() {
                        walk(&ast_type_to_ty(&t), &mut used);
                    }
                }
                ast::Decl::Union(u) => {
                    if let Some(n) = u.name() {
                        declared.insert(n.text().to_string());
                    }
                    for v in u.variants() {
                        for t in variant_arg_types_qualified(v.syntax()) {
                            walk(&t, &mut used);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    used.retain(|n| {
        !declared.contains(n)
            && !hir::BUILTIN_TYPES.iter().any(|(b, _)| b == n)
            && n.starts_with(|c: char| c.is_ascii_uppercase())
    });
    used
}

/// Every module `m` imports, directly or through the imports of the modules
/// it imports (Sky-source modules only; kernel and Go imports have no alias).
fn import_closure(db: &dyn SkyDb, m: ModuleId) -> HashSet<ModuleId> {
    let mut seen: HashSet<ModuleId> = HashSet::new();
    let mut work = vec![m];
    while let Some(cur) = work.pop() {
        let tree = db.module_parse(cur).tree();
        for imp in tree.imports() {
            let Some(path) = imp.name().map(|n| n.text()) else {
                continue;
            };
            if let hir::ImportSource::Dep(dep) = db.classify_import(&path) {
                if seen.insert(dep) {
                    work.push(dep);
                }
            }
        }
    }
    seen
}

/// Convert an annotation to a `Ty`, resolving every type reference that names an
/// ALIAS to its module-qualified key (`"<defining-module>.<name>"`) via HIR.
/// Non-alias references (unions, kernel types, type variables) and references
/// HIR cannot resolve are left bare — byte-identical to [`ast_type_to_ty`]. This
/// is the load-bearing half of the #164 fix: a type's identity comes from HIR's
/// resolver (which already models `exposing`-imports, import aliases,
/// auto-qualifiers, and local-shadows-import), never from a syntactic heuristic
/// on the reference's qualifier. `m` is the module the annotation lives in;
/// The set of bare type names module `m` sees as UNIONS — every name in its
/// `type_refs` (own decls + `exposing`-imported types) whose def is a
/// `DefKind::TypeCon`. Used as the `protect` set for `expand`: a name here must
/// not be alias-expanded through the first-writer-wins bare `aliases` table, so a
/// local union `Model` can't be hijacked by a different module's same-named alias
/// (#164 follow-up). Aliases stay OUT of the set, so genuine bare-alias leniency
/// (an un-imported alias resolving only through the global table) is preserved.
fn union_names_in_module(db: &dyn SkyDb, m: ModuleId) -> HashSet<String> {
    let resolved = db.resolve(m);
    let mut out = HashSet::new();
    for (name, tr) in &resolved.type_refs {
        if let Some(loc) = db.def_loc(tr.con) {
            if loc.kind == DefKind::TypeCon {
                // key on the bare final segment — `expand` sees bare `App` names
                // (qualified alias refs already went through `alias_by_mod`).
                let base = name.rsplit('.').next().unwrap_or(name);
                out.insert(base.to_string());
            }
        }
    }
    // A qualified kernel type (`JsonEnc.Value`) reaches `expand` as its bare
    // name. It is the kernel type, never a same-named alias of this or another
    // module (`type alias Value = { n : Int }` captured `JsonEnc.Value`, and
    // reading `.n` from a JSON value checked clean). This module's own aliases
    // are written under their module-qualified key, so they still expand.
    for name in &resolved.kernel_type_refs {
        out.insert(crate::nominal::base(name).to_string());
    }
    out
}

/// The program-wide module-qualified key sets a type reference is resolved
/// against. Bundled so the two namespaces travel together and cannot drift.
#[derive(Clone, Copy)]
struct TypeKeys<'a> {
    /// `"<module>.<name>"` for every declared type ALIAS (the #164 fix).
    alias: &'a HashSet<String>,
    /// `"<module>.<name>"` for every declared UNION. See [`WorldDecls::union_keys`].
    union: &'a HashSet<String>,
}

fn resolve_type_names(db: &dyn SkyDb, m: ModuleId, t: &ast::Type, keys: TypeKeys<'_>) -> Ty {
    let resolved = db.resolve(m);
    let qualified = ast_type_to_ty_qualified(t);
    rewrite_alias_refs(
        db,
        &resolved.type_refs,
        &resolved.unresolved_type_refs,
        &resolved.qualifiers,
        keys,
        &qualified,
    )
}

/// The qualified key of a kernel-implicit type's HOME declaration
/// (`hir::KERNEL_IMPLICIT_HOMES`), when the home module declares it. `None`
/// keeps the bare "module unknown" name.
fn kernel_home_key(keys: TypeKeys<'_>, base: &str) -> Option<String> {
    let home = hir::kernel_implicit_home(base)?;
    let key = crate::nominal::qualify(home, base);
    keys.union.contains(&key).then_some(key)
}

/// Walk a `Ty` (whose `App` names may be qualified — `"Q.Name"`) and rewrite any
/// name HIR resolves to a declared alias OR union into its module-qualified key;
/// every other name collapses to its bare final segment (the pre-#164 form). See
/// [`resolve_type_names`] and [`crate::nominal`].
fn rewrite_alias_refs(
    db: &dyn SkyDb,
    type_refs: &HashMap<String, TypeRes>,
    unresolved: &HashSet<String>,
    qualifiers: &HashMap<String, hir::ImportSource>,
    keys: TypeKeys<'_>,
    ty: &Ty,
) -> Ty {
    // One level per level of the tree it walks: grow the stack on demand.
    base::ensure_stack(|| {
        match ty {
            Ty::App(name, args) => {
                let args: Vec<Ty> = args
                    .iter()
                    .map(|a| rewrite_alias_refs(db, type_refs, unresolved, qualifiers, keys, a))
                    .collect();
                let full = name.as_str();
                // A qualified name HIR reported as naming no type (`[E1001]`,
                // `ResolveResult::unresolved_type_refs`) is an error type that
                // unifies silently. The bare-name fallback below used to find a
                // same-named declaration of ANOTHER module (`Time.Parts` with no
                // import read as `Std.Time.Parts`) and add a second, wrong error.
                if unresolved.contains(full) {
                    return Ty::Error;
                }
                // The bare final segment: what `ast_type_to_ty` produces, and the
                // `<name>` half of any alias / union key.
                let base = crate::nominal::base(full);
                // A type named through a Go FFI package (`GoHttp.Client` under
                // `import Net.Http as GoHttp`) is a Go type: it gets its own
                // identity, and never falls back to the bare base below, where a
                // same-named type of the app (`type alias Client = { … }`) would
                // capture it. v0.27.0: it did, so a record passed where a Go
                // `*http.Client` was expected checked clean, and the Go value
                // then panicked at the app type's narrowing (`CoerceFailure`).
                if let Some((q, _)) = full.rsplit_once('.') {
                    if let Some(hir::ImportSource::Foreign(package)) = qualifiers.get(q) {
                        return Ty::App(Name::new(&crate::nominal::go_type(package, base)), args);
                    }
                }
                // A QUALIFIED reference (`App.Route`, `JsonEnc.Value`) names
                // the declaration HIR resolved for it, and nothing else. When
                // HIR published no declaration (a kernel-backed type such as
                // `Dict.Dict`, a type a module lists without declaring, or a
                // kernel-implicit name), it is the kernel type the bare name
                // denotes. It never falls back to a lookup of the bare name in
                // this module's scope: that found a same-named type of ANOTHER
                // module (a local `type Route` captured `App.Route`, D7; a local
                // `type alias Value` captured `JsonEnc.Value`).
                if full != base && !type_refs.contains_key(full) {
                    // The qualifier's own module declares the type without
                    // exporting it (`type Route page` in `Std.App`, reached as
                    // `App.Route`): it is that declaration. The kernel-implicit
                    // home of the bare name is another module's type
                    // (`Std.Live.Route`), and taking it lowered `App.withRoutes`
                    // with the wrong route type (GET / answered 500).
                    let own = full
                        .rsplit_once('.')
                        .and_then(|(q, _)| match qualifiers.get(q) {
                            Some(hir::ImportSource::Dep(dep)) => {
                                let key = crate::nominal::qualify(db.module_name(*dep), base);
                                (keys.union.contains(&key) || keys.alias.contains(&key))
                                    .then_some(key)
                            }
                            _ => None,
                        });
                    if let Some(key) = own {
                        return Ty::App(Name::new(&key), args);
                    }
                    if let Some(key) = kernel_home_key(keys, base) {
                        return Ty::App(Name::new(&key), args);
                    }
                    return Ty::App(Name::new(base), args);
                }
                // An unqualified name resolves through HIR's scope (own
                // declarations and `exposing`-imports are registered bare). A
                // hit that lands on a DECLARED alias or union is rewritten to
                // that declaration's defining-module key; anything else stays
                // bare.
                if let Some(tr) = type_refs.get(full) {
                    if let Some(loc) = db.def_loc(tr.con) {
                        // Check the SENTINEL before touching `module_name`: builtins
                        // and kernel-implicit types are interned into
                        // `BUILTIN_MOD == ModuleId(u32::MAX)`, which is not a real
                        // module and would index out of bounds. They stay bare —
                        // which is also what keeps `dictkey`'s `"Dict"`, `unify`'s
                        // `"List"` super-types and `lower`'s `"Task"`/`"Cmd"`
                        // dispatch matching, since all of those compare bare strings.
                        // (`lower::pinned_union_go` and `sky_lsp::def_kind` guard the
                        // same sentinel the same way.)
                        if loc.module.index() != u32::MAX {
                            let key = crate::nominal::qualify(db.module_name(loc.module), base);
                            // An alias resolves to `alias_by_mod`; a union resolves
                            // to the identity `record_union` stamped on its own
                            // declaration. Both sides read the SAME key set, so a
                            // declaration and every reference to it agree by
                            // construction. A miss (Go FFI type, unchaseable
                            // re-export) falls through to bare, and `nominal::same`
                            // then reads that as "module unknown" rather than
                            // manufacturing a rejection.
                            let known = match loc.kind {
                                DefKind::TypeAlias => keys.alias.contains(&key),
                                DefKind::TypeCon => keys.union.contains(&key),
                                _ => false,
                            };
                            if known {
                                return Ty::App(Name::new(&key), args);
                            }
                        } else if loc.kind == DefKind::TypeCon {
                            // A kernel-implicit type with a HOME
                            // (`hir::KERNEL_IMPLICIT_HOMES`) is the home's own
                            // declaration, not a "module unknown" wildcard: the
                            // bare `Decoder` is the JSON decoder, and it must not
                            // unify with `Std.Db.Decode.Decoder` (v0.32.0).
                            if let Some(key) = kernel_home_key(keys, base) {
                                return Ty::App(Name::new(&key), args);
                            }
                        }
                    }
                } else if full == base {
                    // The same name written bare with no import: HIR leaves a
                    // kernel-implicit type unbound (`type_con_at`), and it means
                    // the same home declaration.
                    if let Some(key) = kernel_home_key(keys, base) {
                        return Ty::App(Name::new(&key), args);
                    }
                }
                Ty::App(Name::new(base), args)
            }
            Ty::Fun(a, b) => Ty::Fun(
                Box::new(rewrite_alias_refs(
                    db, type_refs, unresolved, qualifiers, keys, a,
                )),
                Box::new(rewrite_alias_refs(
                    db, type_refs, unresolved, qualifiers, keys, b,
                )),
            ),
            Ty::Tuple(xs) => Ty::Tuple(
                xs.iter()
                    .map(|x| rewrite_alias_refs(db, type_refs, unresolved, qualifiers, keys, x))
                    .collect(),
            ),
            Ty::Record(fs, ext) => Ty::Record(
                fs.iter()
                    .map(|(n, ft)| {
                        (
                            n.clone(),
                            rewrite_alias_refs(db, type_refs, unresolved, qualifiers, keys, ft),
                        )
                    })
                    .collect(),
                ext.clone(),
            ),
            other => other.clone(),
        }
    })
}

/// Like [`ast_type_to_ty`] but PRESERVES a qualified reference's qualifier in the
/// `Ty::App` name (`Counter.Msg` → `App("Counter.Msg")`) instead of collapsing to
/// the bare final segment. Used ONLY by the Go-emission type collection
/// (`lower::collect_types`) so a cross-module field type resolves to the correct
/// module-prefixed Go type (`Counter_Msg` vs a same-module `Main_Msg`). The
/// inference / sig world keeps calling [`ast_type_to_ty`] (bare) so unification
/// and the read-back oracle stay byte-identical.
pub fn ast_type_to_ty_qualified(t: &ast::Type) -> Ty {
    ast_type_to_ty_impl(t, true)
}

/// Format a qualified reference's name: `"Qual.Name"` when preserving (and a
/// qualifier is present), else the bare `"Name"` (historical collapse).
fn qual_name(preserve_qual: bool, qual: &str, name: &str) -> String {
    if preserve_qual && !qual.is_empty() {
        format!("{qual}.{name}")
    } else {
        name.to_string()
    }
}

fn ast_type_to_ty_impl(t: &ast::Type, preserve_qual: bool) -> Ty {
    match t {
        ast::Type::Var(v) => Ty::var(&first_lower(v.syntax()).unwrap_or_default()),
        ast::Type::Con(c) => Ty::App(
            Name::new(&first_upper(c.syntax()).unwrap_or_default()),
            Vec::new(),
        ),
        ast::Type::Qual(q) => {
            let (qual, name) = dotted_parts(q.syntax());
            Ty::App(
                Name::new(&qual_name(preserve_qual, &qual, &name)),
                Vec::new(),
            )
        }
        ast::Type::App(app) => {
            let parts = child_types(app.syntax());
            let Some((head, rest)) = parts.split_first() else {
                return Ty::Error;
            };
            let args: Vec<Ty> = rest
                .iter()
                .map(|x| ast_type_to_ty_impl(x, preserve_qual))
                .collect();
            match head {
                ast::Type::Con(c) => Ty::App(
                    Name::new(&first_upper(c.syntax()).unwrap_or_default()),
                    args,
                ),
                ast::Type::Qual(q) => {
                    let (qual, name) = dotted_parts(q.syntax());
                    Ty::App(Name::new(&qual_name(preserve_qual, &qual, &name)), args)
                }
                ast::Type::Var(v) => {
                    // higher-kinded var application (`f a`) — no HKT in Sky; keep
                    // the var, drop args (won't matter for accept-parity).
                    let _ = args;
                    Ty::var(&first_lower(v.syntax()).unwrap_or_default())
                }
                other => ast_type_to_ty_impl(other, preserve_qual),
            }
        }
        ast::Type::Fun(f) => {
            let kids = child_types(f.syntax());
            let from = kids
                .first()
                .map(|x| ast_type_to_ty_impl(x, preserve_qual))
                .unwrap_or(Ty::Error);
            let to = kids
                .get(1)
                .map(|x| ast_type_to_ty_impl(x, preserve_qual))
                .unwrap_or(Ty::Error);
            Ty::Fun(Box::new(from), Box::new(to))
        }
        ast::Type::Tuple(t) => Ty::Tuple(
            child_types(t.syntax())
                .iter()
                .map(|x| ast_type_to_ty_impl(x, preserve_qual))
                .collect(),
        ),
        ast::Type::Unit(_) => Ty::Unit,
        ast::Type::Paren(p) => child_types(p.syntax())
            .first()
            .map(|x| ast_type_to_ty_impl(x, preserve_qual))
            .unwrap_or(Ty::Unit),
        ast::Type::Record(r) => {
            let mut fields = Vec::new();
            for field in r
                .syntax()
                .children()
                .filter(|c| c.kind() == SyntaxKind::TypeRecordField)
            {
                let fname = first_lower(&field).unwrap_or_default();
                let fty = child_types(&field)
                    .first()
                    .map(|x| ast_type_to_ty_impl(x, preserve_qual))
                    .unwrap_or(Ty::Error);
                fields.push((Name::new(&fname), fty));
            }
            // Keep DECLARATION order — the positional record-alias constructor
            // binds args by `_fieldIndex`, not alphabetically. Unification sorts
            // independently (FlatTy::Record is a BTreeMap).
            let ext = r
                .syntax()
                .children()
                .find(|c| c.kind() == SyntaxKind::RowVar)
                .and_then(|rv| first_lower(&rv))
                .map(|n| Name::new(&n));
            Ty::Record(fields, ext)
        }
    }
}

/// The argument types of a union variant (for the lowerer's ADT emission).
pub fn variant_arg_types(variant_syntax: &SyntaxNode) -> Vec<Ty> {
    child_types(variant_syntax)
        .iter()
        .map(ast_type_to_ty)
        .collect()
}

/// Like [`variant_arg_types`] but preserves qualifiers on cross-module type
/// references (`Counter.Msg` → `App("Counter.Msg")`) so the Go-emission path can
/// resolve them to the declaring module's Go type. See [`ast_type_to_ty_qualified`].
pub fn variant_arg_types_qualified(variant_syntax: &SyntaxNode) -> Vec<Ty> {
    child_types(variant_syntax)
        .iter()
        .map(ast_type_to_ty_qualified)
        .collect()
}

/// The (field-name, field-type) pairs of a record alias in DECLARATION order
/// (`_fieldIndex` order — the positional ctor's calling convention).
pub fn record_alias_fields(alias_syntax: &SyntaxNode) -> Vec<(String, Ty)> {
    // find the outermost record node (first node carrying TypeRecordField
    // children) and take ITS direct fields — avoids picking up nested records.
    let record = alias_syntax.descendants().find(|n| {
        n.children()
            .any(|c| c.kind() == SyntaxKind::TypeRecordField)
    });
    let mut out = Vec::new();
    if let Some(record) = record {
        for node in record
            .children()
            .filter(|c| c.kind() == SyntaxKind::TypeRecordField)
        {
            let fname = first_lower(&node).unwrap_or_default();
            let fty = child_types(&node)
                .first()
                .map(ast_type_to_ty)
                .unwrap_or(Ty::Error);
            out.push((fname, fty));
        }
    }
    out
}

// ---- CST navigation (mirrors hir::cst; kept local so `ty` is self-contained) --

fn child_types(n: &SyntaxNode) -> Vec<ast::Type> {
    n.children().filter_map(ast::Type::cast).collect()
}

fn first_lower(n: &SyntaxNode) -> Option<String> {
    sig_token(n, SyntaxKind::LowerIdent)
}

fn first_upper(n: &SyntaxNode) -> Option<String> {
    sig_token(n, SyntaxKind::UpperIdent)
}

fn sig_token(n: &SyntaxNode, kind: SyntaxKind) -> Option<String> {
    n.children_with_tokens()
        .filter_map(|e| e.into_token())
        .filter(|t| !t.kind().is_trivia())
        .find(|t| t.kind() == kind)
        .map(|t| t.text().to_string())
}

fn dotted_parts(n: &SyntaxNode) -> (String, String) {
    let idents: Vec<String> = n
        .children_with_tokens()
        .filter_map(|e| e.into_token())
        .filter(|t| matches!(t.kind(), SyntaxKind::UpperIdent | SyntaxKind::LowerIdent))
        .map(|t| t.text().to_string())
        .collect();
    match idents.split_last() {
        Some((last, rest)) if !rest.is_empty() => (rest.join("."), last.clone()),
        Some((last, _)) => (String::new(), last.clone()),
        None => (String::new(), String::new()),
    }
}

fn decl_type_vars(n: &SyntaxNode) -> Vec<String> {
    n.children()
        .find(|c| c.kind() == SyntaxKind::TypeVarList)
        .map(|tvl| {
            tvl.children_with_tokens()
                .filter_map(|e| e.into_token())
                .filter(|t| t.kind() == SyntaxKind::LowerIdent)
                .map(|t| t.text().to_string())
                .collect()
        })
        .unwrap_or_default()
}
