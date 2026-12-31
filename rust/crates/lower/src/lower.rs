//! Type-directed lowering (doc 07 §2): resolved HIR + the `ty` per-expression
//! type table → the typed Go-IR. Whole-program: DCE from `main`, kernel
//! dispatch, ADT/record type-decl emission. Scoped to the M4 CLI-family subset;
//! server/TUI/webview backends are reported as out of scope.

#[cfg(test)]
use crate::goty::sky_ty_to_go;
use crate::goty::{sky_ty_to_go_in, sky_ty_to_go_params, Nominal, NominalKind, TypeEnv};
use crate::ir::*;
use crate::kernel::{alias_go_name, kernel_go_name};
use base::{DefId, ModuleId, Name};
use hir::{Body, CaseBranch, Expr, ExprId, ImportSource, LocalId, PatId, Pattern, Res, SkyDb};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use ty::{BodyTypes, Ty, TyDb, Typer};

/// A lowering warning or error: its text and the source span of the node being
/// lowered when it was raised (the expression, else the top-level definition's
/// name). `span` is `None` only for a whole-program condition with no source
/// node (no `main` in the entry module).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct LowerDiag {
    pub message: String,
    pub span: Option<base::Span>,
}

impl LowerDiag {
    pub fn new(message: impl Into<String>, span: Option<base::Span>) -> Self {
        LowerDiag {
            message: message.into(),
            span,
        }
    }
}

impl std::fmt::Display for LowerDiag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

pub struct LowerOutput {
    pub items: Vec<GoItem>,
    pub warnings: Vec<LowerDiag>,
    /// Hard lowering errors — conditions that would emit Go the toolchain
    /// rejects (e.g. a call to a Go-FFI function that has no callable wrapper).
    /// The build driver aborts before `go build` when this is non-empty, so a
    /// program that would break `go build` is rejected at check time instead
    /// (upholds the `sky check ≡ sky build` invariant).
    pub errors: Vec<LowerDiag>,
    /// True when `main` was found + lowered; false → nothing to build.
    pub entry_ok: bool,
    /// Sky module paths of the Go-FFI packages actually *called* by the emitted
    /// program (doc 09) — the build driver materialises only these bindings into
    /// `sky-out/rt/`, so an added-but-unused package never inflates the build.
    pub ffi_used: BTreeSet<String>,
    /// True when ANY module in the program (entry + deps) imports `Std.Live.*`
    /// or `Sky.Http.Server.*` — i.e. the app is a Sky.Live or Sky.Http.Server
    /// app whose runtime auto-mounts `/_sky/console`. Drives BOTH the blank
    /// `_ "sky-app/rt/console_app"` import in codegen AND the `rt/console_app`
    /// materialisation in the build driver, so the inline dev console links
    /// (mirrors the Haskell oracle's `consoleNeededFromImports`, Compile.hs).
    pub console_needed: bool,
    /// The coverage points of a coverage build (`LowerConfig::coverage`): one
    /// per top-level definition and one per `case` arm. Empty otherwise.
    pub coverage_points: Vec<crate::coverage::CovPoint>,
}

/// The pinned FFI surface, projected to exactly what lowering needs: for each
/// imported Go package (keyed by its Sky module path) the kernel prefix + the
/// set of wrapper symbols defined for it. Built by `project` from the loaded
/// `ffi::FfiRegistry`; kept free of `serde`/`ffi` so `lower` stays decoupled.
#[derive(Default, Clone)]
pub struct FfiTable {
    pub mods: BTreeMap<String, FfiModInfo>,
}

#[derive(Clone)]
pub struct FfiModInfo {
    /// The Go symbol prefix (`Go_Uuid`).
    pub kernel_name: String,
    /// The wrapper's defined `Go_*` symbols (`Go_Uuid_newStringT`, …).
    pub go_symbols: BTreeSet<String>,
    /// The wrapper's declared `FfiT_<sym>_P<i>` typed-slot aliases (only
    /// non-primitive params get one). A call-site coercion to a slot alias is
    /// emitted only when the target name is present here.
    pub ffi_slots: BTreeSet<String>,
    /// Per-wrapper-symbol ordered Go param type strings (`Go_Stripe_…T →
    /// ["int64", "*pkg.X"]`), parsed from the wrapper signatures — the
    /// authoritative REAL Go param types (`int64` where the skyType only says
    /// `Int`). Used to coerce/convert a primitive arg to the wrapper's exact Go
    /// type. Non-primitive params still route through their `FfiT_…_P<i>` slot.
    pub wrapper_params: BTreeMap<String, Vec<String>>,
}

impl FfiTable {
    /// The Go call symbol for `module.func`, preferring the typed `T` wrapper
    /// (`Go_Uuid_newStringT`) over the untyped fallback (`Go_Uuid_future`).
    /// `None` when the package isn't in the surface or defines no such symbol.
    /// Returns `(symbol, typed)`. `typed` is `true` for the `…T` wrapper (typed
    /// params, unit params elided from its Go signature) and `false` for the
    /// untyped fallback `Go_<Pkg>_<fn>(_ any)` (all params `any`, INCLUDING the
    /// unit — so unit call-args must NOT be elided for it).
    pub fn call_symbol(&self, module: &str, func: &str) -> Option<(String, bool)> {
        let m = self.mods.get(module)?;
        let base = format!("{}_{}", m.kernel_name, func);
        let typed = format!("{base}T");
        if m.go_symbols.contains(&typed) {
            Some((typed, true))
        } else if m.go_symbols.contains(&base) {
            Some((base, false))
        } else {
            None
        }
    }

    /// Whether any imported package declares the typed-slot alias `name`
    /// (`FfiT_Go_Mux_routerHandleFunc_P0`). Slot names embed the full Go symbol,
    /// so they are globally unique — a flat scan is unambiguous.
    pub fn has_ffi_slot(&self, name: &str) -> bool {
        self.mods.values().any(|m| m.ffi_slots.contains(name))
    }

    /// Whether a generated FFI surface for `module` is loaded at all (i.e. the
    /// package was `sky install`ed). Distinguishes "no surface present → run
    /// `sky install`" from "surface present but this specific symbol is missing
    /// / inexpressible" — two failures that need different developer actions.
    pub fn has_package(&self, module: &str) -> bool {
        self.mods.contains_key(module)
    }

    /// The ordered Go param type strings for a wrapper `symbol` (`Go_…T`).
    /// Empty when the surface carries no parsed wrapper-param info.
    pub fn wrapper_params(&self, symbol: &str) -> Vec<String> {
        self.mods
            .values()
            .find_map(|m| m.wrapper_params.get(symbol))
            .cloned()
            .unwrap_or_default()
    }
}

mod auto_codec;
pub use auto_codec::sample_generated_text as auto_codec_sample_text;
mod closure;
mod generic_sig;
mod numeric;
mod rec_depth;
mod record_catalog;
mod retained_types;
use record_catalog::RecordFields;
use retained_types::{GoMemo, ParamTypes, ResultTypes, TySrc};
mod spa_capability_domain;
mod spa_model;
mod tail_group;
mod task_discard;
mod view_memo;

/// One immutable body in its memoised resolved-module owner. Keeping the
/// owner alive preserves arena storage and ExprIds without deep-copying HIR.
/// Construction stays private and follows a successful bodies.get(def).
struct DefBody {
    owner: std::sync::Arc<hir::ResolveResult>,
    def: DefId,
    /// The body with each bind line's placeholder replaced by the `andThen`
    /// the type checker chose (`ty::elaborate_body`), for a def with a bind
    /// line. ExprIds are those of the shared body.
    elaborated: Option<std::sync::Arc<Body>>,
}

impl From<ty::ElaboratedBody> for DefBody {
    fn from(b: ty::ElaboratedBody) -> Self {
        let (owner, def, elaborated) = b.into_parts();
        DefBody {
            owner,
            def,
            elaborated,
        }
    }
}

impl std::ops::Deref for DefBody {
    type Target = Body;
    fn deref(&self) -> &Body {
        match &self.elaborated {
            Some(b) => b,
            None => &self.owner.bodies[&self.def],
        }
    }
}

// Only adversarial unit fixtures mutate HIR. Copy-on-write leaves the source
// database and other entries untouched; production has no mutable body access.
#[cfg(test)]
impl std::ops::DerefMut for DefBody {
    fn deref_mut(&mut self) -> &mut Body {
        if let Some(b) = &mut self.elaborated {
            return std::sync::Arc::make_mut(b);
        }
        std::sync::Arc::make_mut(&mut self.owner)
            .bodies
            .get_mut(&self.def)
            .expect("DefBody retains its validated definition")
    }
}

struct DefEntry {
    module_name: String,
    name: String,
    body: DefBody,
    types: std::sync::Arc<BodyTypes>,
    task_discards: BTreeSet<ExprId>,
    numeric: std::sync::Arc<ty::numeric::NumericElaboration>,
    /// The declared/derived signature as a spine (its parameters and the
    /// type after them), if any. Shared sub-trees are one allocation for the
    /// whole lowering (`ty::SigSpines`, #350 P2d).
    sig: Option<ty::SigSpine>,
}

/// A collected type declaration (union or record alias) awaiting emission.
struct TypeDecl {
    module_id: ModuleId,
    name: String,
    /// The Sky module that DECLARED this type. Its field / constructor-payload
    /// types must resolve through `nominal_by_module` with this as `cur_mod` (as
    /// function bodies already do), so a bare type name that ALSO exists in
    /// another module resolves to the declaring module's own type — not to
    /// whichever registered last in the flat `nominal` map. Without it, a project
    /// `type Turn` shadowed `Std.Ai.Provider`'s `Turn` in the emitted struct
    /// field, so `sky check` passed but `go build` rejected the struct literal.
    module: String,
    go_name: String,
    kind: TypeDeclKind,
}

enum TypeDeclKind {
    /// iota enum: nullary variants in declaration order.
    Iota(Vec<String>),
    /// sealed ADT: variants with their arg Sky types (declaration order).
    Adt(Vec<(String, Vec<Ty>)>),
    /// record alias: (field name, field Sky type) in declaration order.
    Record(Vec<(String, Ty)>),
}

/// Build-time configuration (from `sky.toml`) that drives the emitted `init()`
/// defaults — the runtime reads these via `rt.SkyDefault` (`SKY_*` fallbacks).
#[derive(Default, Clone)]
pub struct LowerConfig {
    /// One type table for every def of this lowering (#350 cause 5). Set
    /// only by a build that drops its database when the lowering is done
    /// (the CLI build, `project::build`); never by the LSP or by a caller
    /// that reads the same database's `infer` memo afterwards (the Sky.Spa
    /// split). Each reachable def is then inferred once without the memo
    /// (`TyDb::body_types_one_shot`), its table taken into one shared table
    /// (`ty::BodyTableIntake`) and dropped, so the defs hold each distinct
    /// type once between them. The emitted Go is the same either way. Fixed
    /// when the config is made: the lowering reads it inside the tracked
    /// `go_program` through this config, never from the database.
    pub one_shot: bool,
    /// Tests only (#350 C3, F9): a one-shot lowering reads its defs into the
    /// shared table in an order shuffled by this seed instead of DefId
    /// order, so a test can prove the emitted Go does not depend on how the
    /// table numbers its nodes. Never set by a build.
    #[doc(hidden)]
    pub intake_shuffle: Option<u64>,
    /// Resolved Std.Codec (toJson, auto) definitions granted by the build
    /// driver only while the canonical stdlib source namespace is intact.
    /// No sky.toml key can grant this. Missing means reference-only encoders.
    pub trusted_auto_codec: Option<(DefId, DefId)>,
    /// Resolved canonical `Std.Codec.auto` and `Std.Codec.autoCamel`, granted by
    /// the build driver on every target while the canonical stdlib source
    /// namespace is intact. Their call sites are the roots of the generated
    /// typed codecs (`lower/auto_codec.rs`). No sky.toml key can grant this.
    pub auto_codec_roots: Option<(DefId, DefId)>,
    /// Actual canonical modules granted by the project source-identity check.
    /// Namespace spelling alone never grants private reuse capabilities.
    pub trusted_private_modules: BTreeSet<ModuleId>,
    /// Compiler driver-only canonical source identity grant. No user setting.
    pub trusted_view_memo: Vec<(String, String, DefId)>,
    /// Original canonical stdlib SourceFile identities verified by the build
    /// driver. Default empty: a matching module/type spelling grants nothing.
    /// No user configuration key can populate this capability.
    pub trusted_builtin_adt_modules: HashSet<ModuleId>,
    /// `port` (default 8000 when `None`).
    pub port: Option<String>,
    /// The `[env] prefix` from sky.toml — re-namespaces every runtime `SKY_*`
    /// read. Emitted as a leading `rt.SetEnvPrefix(...)` in `init()` (before the
    /// defaults, so they seed under the custom prefix). `None` keeps `SKY`.
    pub env_prefix: Option<String>,
    /// Extra `rt.SetSkyDefault(suffix, value)` pairs — e.g. `[("DB_PATH",
    /// "todos.db")]` from `[database]`. Emitted after the fixed defaults so a
    /// config value wins. Every suffix here must be one the runtime actually
    /// READS; a default nothing reads is a documented contract that does not
    /// exist (see `db_driver` below).
    pub extra_defaults: Vec<(String, String)>,
    /// The `[database] driver` value as DECLARED in sky.toml, if any.
    ///
    /// Deliberately NOT an entry in `extra_defaults`. It used to be emitted as
    /// `DB_DRIVER` → `SKY_DB_DRIVER`, and **nothing in `runtime-go` has ever
    /// read it**: the driver comes from the DSN's shape (`rt.detectDriver`,
    /// `runtime-go/rt/db_auth.go`), which is what all ~15 downstream dialect
    /// branches key off. So `driver = "postgres"` beside a `./app.db` path
    /// silently opened SQLite while two docs advertised the key as the selector.
    ///
    /// It is kept here as a declared EXPECTATION, checked against the DSN at
    /// build time (`db_driver_conflict`) so a contradiction is reported instead
    /// of silently ignored. The DSN stays the single source of truth.
    pub db_driver: Option<String>,
    /// The `[database] path` / `url` DSN as declared in sky.toml, for the
    /// consistency check above.
    pub db_dsn: Option<String>,
    /// `(section, key)` for every sky.toml key that sits in a RUNTIME CONFIG
    /// section and is honoured by nothing.
    ///
    /// Same rationale as `db_driver` directly above: a declared expectation the
    /// build reports rather than drops. The parser's fallthrough arm used to be
    /// a bare `_ => {}`, which is how `examples/08-notes-app` and
    /// `examples/12-skyvote` came to set `[auth] session_ttl` (the real key is
    /// `tokenTtl`) and get the default TTL with no indication, and how `[jobs]`
    /// stayed a section that the runtime's error messages told operators to set
    /// while the compiler ignored it.
    pub unknown_config_keys: Vec<(String, String)>,
    /// `(section, key, value)` for every RECOGNISED runtime-config key the
    /// parser saw — the raw material for the legacy→`withX` migration LIST
    /// (`project::config_migration`). Distinct from `unknown_config_keys`: these
    /// are keys the runtime DOES honour today, some of which have moved into
    /// typed app config (`Sky.Config.withX` / `Live.withX`). The migration hint
    /// maps each through the ONE migration table; a fully-migrated project has
    /// none of the *migratable* ones and the hint is silent (design §8.2). Read
    /// only for the warning — never reaches emitted bytes — so it does not
    /// affect the golden/repro prologue.
    pub present_runtime_config_keys: Vec<(String, String, String)>,
    /// The pinned Go-FFI surface (doc 09) for this project — empty when the
    /// project imports no Go packages.
    pub ffi: FfiTable,
    /// Runtime kernel arities: `rt.<Name>` (keyed WITHOUT the `rt.` prefix) → the
    /// number of `any` parameters that Go symbol takes. Populated by the build
    /// driver from `abi_guard::runtime_arities`. This is the authoritative arity
    /// for deciding whether a kernel application is partial (eta-expand into a
    /// closure) or full (direct call) — the curried HM type over-counts for
    /// function-returning kernels (`Handler`-returning middleware). Empty in the
    /// default config (e.g. unit tests / the eager `lower_program`), which
    /// disables the partial-kernel path — safe, since a full application still
    /// lowers to the correct direct call.
    pub kernel_arity: BTreeMap<String, usize>,
    /// Runtime kernel symbols (keyed WITHOUT the `rt.` prefix) whose Go func is
    /// declared VARIADIC (`func Http_request(arg any, rest ...any)`). Populated
    /// from `abi_guard::runtime_variadic_kernels`. For these — and ONLY these —
    /// the Go-source param scan in `kernel_arity` is NOT the true currying arity
    /// (a variadic tail is zero-or-more; a fully-variadic `func(args ...any)`
    /// scans as 1 regardless of the Sky arg count). A kernel ALIAS backed by a
    /// variadic symbol takes its arity from the declared Sky signature instead.
    /// Non-variadic symbols keep the Go scan, which is authoritative and — for a
    /// `Handler`-returning alias like `withCors` — the ONLY correct source (the
    /// curried sig over-counts because its result type is itself a function).
    pub variadic_kernels: std::collections::BTreeSet<String>,
    /// The Std.Ai device slots of the program: `(module, binding, slot)` for
    /// every top-level zero-parameter binding whose value is an
    /// `Std.Ai.Endpoint` given `Endpoint.withDevice` (found by
    /// `project::ai_slots::device_slots`). Each binding is rooted in the DCE
    /// work-list and registered by `main` (`rt.AiDeviceRegister`), so the
    /// server answers `/_sky/ai/device/<slot>` and `Device.provider "<slot>"`
    /// finds its server slot, even when nothing else references the binding.
    /// Empty for every program without one, which is then byte-identical.
    pub device_slots: Vec<(String, String, String)>,
    /// Every `Origin.fromEnv "<literal>"` / `fromEnvOr` of the program:
    /// `(module, top-level definition, variable, required)`
    /// (`project::origin_env::startup_names`). `main` checks the variables of
    /// the definitions that dead-code removal keeps, before it serves
    /// anything (`rt.OriginCheckEnv`). Empty for every program without one,
    /// which is then byte-identical.
    pub origin_envs: Vec<(String, String, String, bool)>,
    /// `sky test --coverage`: record a coverage point per top-level definition
    /// and per `case` arm, each with a marker in the Go-IR that codegen renders
    /// as nothing (`crate::coverage`). False for every other build, whose
    /// Go-IR then holds no marker and whose output is byte-identical.
    pub coverage: bool,
    /// `sky fuzz`'s guided harness: codegen renders each coverage marker as
    /// `rt.CovHit(<id>)`, an in-process counter the fuzz loop reads
    /// (`codegen::emit_program_instrumented`). Only with `coverage`.
    pub coverage_hits: bool,
}

pub fn lower_program(db: &dyn TyDb, entry: ModuleId) -> LowerOutput {
    lower_program_cfg(db, entry, &LowerConfig::default())
}

pub fn lower_program_cfg(db: &dyn TyDb, entry: ModuleId, cfg: &LowerConfig) -> LowerOutput {
    #[cfg(test)]
    {
        lower_program_impl(db, entry, cfg, None, None, false)
    }
    #[cfg(not(test))]
    {
        lower_program_impl(db, entry, cfg)
    }
}

fn lower_program_impl(
    db: &dyn TyDb,
    entry: ModuleId,
    cfg: &LowerConfig,
    #[cfg(test)] observer: Option<&mut dyn FnMut(Vec<retained_types::Snapshot>)>,
    #[cfg(test)] catalog_observer: Option<&mut dyn FnMut(record_catalog::Snapshot)>,
    #[cfg(test)] reference_catalog: bool,
) -> LowerOutput {
    crate::LOWERINGS[usize::from(!cfg.one_shot)].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let typer = Typer::new(db);
    let signature_world = typer.declaration_world_owner();
    let mut warnings: Vec<LowerDiag> = Vec::new();
    let mut errors: Vec<LowerDiag> = Vec::new();
    // Each top-level definition's name span: where a lowering diagnostic points
    // when no expression span is at hand.
    let mut def_spans: HashMap<DefId, base::Span> = HashMap::new();
    // Whole-program console detection: does any module REACHABLE from the entry
    // import `Std.Live.*` or `Sky.Http.Server.*`? Those are the only surfaces
    // whose runtime reaches `MountEmbeddedConsole`, so their binaries link the
    // inline console via the `_ "sky-app/rt/console_app"` blank import codegen
    // emits + the driver materialises. Computed once here; flows through
    // `LowerOutput.console_needed` to codegen + `materialise_rt`. Mirrors the
    // oracle's `consoleNeededFromImports` OR-fold over `moduleOrder` (the
    // dep-reachable graph) — NOT over every interned module, which would falsely
    // fire for every program (the stdlib's own `Std.Live` source imports
    // `Sky.Http.Server`, and the whole stdlib is interned regardless of use).
    let console_needed = program_needs_console(db.as_sky_db(), entry);

    // ---- collect all value defs (bodies) across modules ----
    // Name-resolution (class-a) errors are surfaced as hard errors so `sky check`
    // rejects a program with an undefined bare/qualified name BEFORE `go build`,
    // upholding `sky check ≡ sky build` (CLAUDE.md §8). Without this the resolver
    // degrades the reference to `Res::Error`, lowering silently drops it, and the
    // defect only surfaces as a `go build` failure (or, worse, passes). Deduped by
    // (qualifier, name) so a name used N times reports once (oracle: dedupeByNameTop,
    // Module.hs:1599). Class-b (Go-FFI) refs are NOT surfaced here — they resolve
    // once the FFI surface lands (doc 09).
    let mut seen_name_errors: HashSet<(Option<String>, String)> = HashSet::new();
    let mut defs: BTreeMap<DefId, DefEntry> = BTreeMap::new();
    let entry_prefix = module_prefix(db.module_name(entry));
    let mut roots: Vec<DefId> = Vec::new();
    let mut candidates: BTreeMap<DefId, (ModuleId, Vec<DefId>)> = BTreeMap::new();
    let mut resolved_by_module = HashMap::new();
    // Every body as the passes after inference read it
    // (`TyDb::elaborated_body_of`): a bind line (`p <- e`) has the type
    // checker's chosen `andThen` in place of the placeholder
    // (docs/design/let-bind-lines.md §5). The reference closure below
    // follows the chosen def, and every pass reads this body.
    let mut elaborated: HashMap<DefId, ty::ElaboratedBody> = HashMap::new();

    // Every top-level definition with a body, for a coverage build: the ones
    // the program never lowers are reported as functions that never ran.
    let mut cov_all_tops: Vec<(DefId, String, String)> = Vec::new();
    for m in db.module_ids() {
        let mname = db.module_name(m).to_string();
        let resolved = db.resolve(m);
        for ca in &resolved.class_a {
            if seen_name_errors.insert((ca.qualifier.clone(), ca.name.clone())) {
                let full = match &ca.qualifier {
                    Some(q) => format!("{q}.{}", ca.name),
                    None => ca.name.clone(),
                };
                errors.push(LowerDiag::new(
                    format!(
                        "[E1001] Undefined name: {full} (in module {mname}) — {}",
                        ca.reason
                    ),
                    ca.span,
                ));
            }
        }
        for (d, sp) in &resolved.def_spans {
            def_spans.entry(*d).or_insert(*sp);
        }
        for td in &resolved.top_defs {
            if let Some(body) = db.elaborated_body_of(m, td.def) {
                if cfg.coverage {
                    cov_all_tops.push((td.def, mname.clone(), td.name.as_str().to_string()));
                }
                let name = td.name.as_str();
                let is_root = ((name == "main" || name == "config")
                    && module_prefix(&mname) == entry_prefix)
                    || cfg
                        .device_slots
                        .iter()
                        .any(|(sm, sn, _)| sm == &mname && sn == name);
                if is_root {
                    roots.push(td.def);
                }
                candidates.insert(td.def, (m, body_def_refs(&body)));
                elaborated.insert(td.def, body);
            }
        }
        resolved_by_module.insert(m, resolved);
    }
    // A name error is a cause: stop here. The build driver halts on the
    // `[E1xxx]` of the app's own modules before lowering, but a module outside
    // `check_ids` (the stdlib, a trusted package) reaches this point with its
    // name errors. Lowering its bodies would meet each `Res::Error` again and
    // add an "internal compiler error … unresolved name reached lowering" line
    // under the `[E1001]` that already explains it. `entry_ok` stays true so
    // the driver reports these errors, not a missing `main`; nothing is
    // emitted while `errors` is non-empty (`skydb::compute_go_program`).
    if !errors.is_empty() {
        return LowerOutput {
            items: Vec::new(),
            warnings,
            errors,
            entry_ok: true,
            ffi_used: BTreeSet::new(),
            console_needed,
            coverage_points: Vec::new(),
        };
    }
    // Only the defs the program can reach are typed and lowered. Every interned
    // module is resolved above (its name errors must still be reported), but the
    // per-def body inference (`Typer::body_types`, the dominant cost) runs only
    // over the reference closure of the roots `main`, `config` and the device
    // slots. The whole stdlib is interned whether a program uses it or not, so
    // typing every stdlib body made each build's memory grow with the size of
    // the stdlib rather than with the program: the Std.Db.Store additions alone
    // raised the warm-build peak RSS by about 15% (the build-perf budget). The
    // closure follows every `Res::Def` in a body, lambdas and let-bodies
    // included, so it is a superset of what the DCE work-list below lowers, and
    // every whole-program pass that reads `defs` (the parameter/result types,
    // the effect fixpoint) only ever looks a reachable def up.
    let reachable = def_reference_closure(&roots, &candidates);
    // Declared signatures, each distinct stored type materialised once for
    // the whole lowering (#350 P2d). Dropped after intake; the spines keep
    // what they share.
    let mut spines = ty::SigSpines::new(std::sync::Arc::clone(&signature_world));
    // A one-shot lowering (`LowerConfig::one_shot`) takes each def's table
    // into ONE builder, in `candidates` (DefId) order, and drops it; the
    // builder is frozen after the loop and every def then points into that
    // one table. Until then a def carries an empty placeholder, so nothing
    // can read a reference of a per-def table after it was taken in.
    let mut intake = cfg.one_shot.then(ty::BodyTableIntake::new);
    // One ground descriptor cache for every def this one-shot lowering
    // infers (#350 C2), dropped when the lowering returns. The memo mode's
    // inference runs inside the `infer` query and keeps a cache per run.
    let _shapes = cfg
        .one_shot
        .then(|| ty::ground_shape_scope(&signature_world));
    let mut intake_order: Vec<DefId> = Vec::new();
    let mut order: Vec<(&DefId, &ModuleId)> = candidates.iter().map(|(d, (m, _))| (d, m)).collect();
    if let Some(mut seed) = cfg.intake_shuffle.filter(|_| cfg.one_shot) {
        for i in (1..order.len()).rev() {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            order.swap(i, (seed >> 33) as usize % (i + 1));
        }
    }
    for (d, m) in order {
        if !reachable.contains(d) {
            continue;
        }
        let resolved = &resolved_by_module[m];
        let (Some(body), Some(td)) = (
            elaborated.get(d),
            resolved.top_defs.iter().find(|td| td.def == *d),
        ) else {
            continue;
        };
        crate::BODIES_TYPED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (types, task_discards) = match intake.as_mut() {
            Some(intake) => {
                // Read straight into the lowering's one table (#350 C3). The
                // def's task discards read its types, so they are found after
                // the table is frozen, below.
                let pos = db.body_types_into(*m, *d, intake);
                debug_assert_eq!(pos, intake_order.len(), "one position per def");
                intake_order.push(*d);
                (std::sync::Arc::new(BodyTypes::default()), BTreeSet::new())
            }
            None => {
                let types = db.body_types_of(*m, *d);
                let discards = task_discard::logical_task_discards(&typer, *d, body, &types);
                (types, discards)
            }
        };
        let numeric = db.numeric_elaboration_of(*m, *d);
        let body = DefBody::from(body.clone());
        let sig = spines.value_spine(*d, body.params.len(), &numeric.signature);
        defs.insert(
            *d,
            DefEntry {
                module_name: db.module_name(*m).to_string(),
                name: td.name.as_str().to_string(),
                body,
                types,
                task_discards,
                numeric,
                sig,
            },
        );
    }
    drop(resolved_by_module);
    if let Some(intake) = intake {
        let shared = intake.freeze();
        assert_eq!(
            shared.len(),
            intake_order.len(),
            "one table per def taken in"
        );
        for (d, types) in intake_order.iter().zip(shared) {
            let body = elaborated.get(d).expect("a def taken in has a body");
            let discards = task_discard::logical_task_discards(&typer, *d, body, &types);
            let entry = defs.get_mut(d).expect("a def taken in has an entry");
            entry.types = std::sync::Arc::new(types);
            entry.task_discards = discards;
        }
        let mut all = defs.values();
        if let Some(first) = all.next() {
            assert!(
                all.all(|e| e.types.shares_table(&first.types)),
                "a one-shot lowering's defs share one type table"
            );
        }
    }

    // ---- collect type declarations + the nominal name map ----
    let (nominal, nominal_by_module, type_decls) = collect_types(db);

    // record field-set → `_R` alias index (structural → nominal resolution).
    let mut record_fieldsets: HashMap<Vec<String>, Vec<String>> = HashMap::new();
    // `_R` go-name → ordered type-param vars + field templates (for
    // instantiating a parametric alias resolved via the structural path).
    let mut record_params: HashMap<String, Vec<Name>> = HashMap::new();
    let mut record_templates: HashMap<String, Vec<(String, Ty)>> = HashMap::new();
    for d in &type_decls {
        if let TypeDeclKind::Record(fields) = &d.kind {
            let mut names: Vec<String> = fields.iter().map(|(n, _)| n.clone()).collect();
            names.sort();
            // Keep EVERY alias sharing this field-name set (not just the first) so
            // the structural resolver can disambiguate by field TYPE. Two records
            // with identical field names but different field types collide here.
            let cands = record_fieldsets.entry(names).or_default();
            if !cands.contains(&d.go_name) {
                cands.push(d.go_name.clone());
            }
            record_params.insert(d.go_name.clone(), record_type_params(fields));
            record_templates.insert(d.go_name.clone(), fields.clone());
        }
    }
    // ---- detect the app's single TEA Model ----
    // A TEA `init` returns `( Model, Cmd msg )` and CONSTRUCTS the Model as a full
    // record literal → inference gives a closed record that EXACTLY matches a
    // declared record alias. That alias is the Model; unannotated view/update/
    // helpers infer subsets of it, resolved to the nominal `_R` in `sky_ty_to_go`.
    //
    // `defs` is a `BTreeMap<DefId, _>` whose iteration order is DefId-valued;
    // since `DefId`s became content-keyed salsa-interned ids (resolve-stage port),
    // that order is no longer the insertion order. Scan candidates in a STABLE
    // `(module, name)` order so which def is picked — hence emitted Go — never
    // depends on the raw `DefId` value (the `repro` byte-stability guarantee). In
    // a well-formed single-`init` app exactly one def matches, so the order only
    // hardens the pathological multi-match case.
    let model: Option<(Vec<String>, String)> = {
        let mut candidates: Vec<&DefEntry> = defs.values().collect();
        candidates.sort_by(|a, b| {
            (a.module_name.as_str(), a.name.as_str())
                .cmp(&(b.module_name.as_str(), b.name.as_str()))
        });
        candidates.into_iter().find_map(|e| {
            // Read the result node by node: only its shape and field names
            // matter, so no def's result is rebuilt here.
            use ty::tytable::View;
            let table = e.types.table();
            let View::Tuple(xs) = table.view(e.types.result_ref()?) else {
                return None;
            };
            if xs.len() != 2 {
                return None;
            }
            let View::Record(fields, _) = table.view(xs[0]) else {
                return None;
            };
            if !matches!(table.view(xs[1]), View::App(cn, _) if ty::nominal::base(cn.as_str()) == "Cmd")
            {
                return None;
            }
            let mut names: Vec<String> =
                fields.iter().map(|(n, _)| n.as_str().to_string()).collect();
            names.sort();
            record_fieldsets
                .get(&names)
                .and_then(|cands| cands.first())
                .map(|go| (names.clone(), go.clone()))
        })
    };
    // The record aliases a value of which this program can hold: those
    // declared in a module the program loads. Scopes the wider-nominal check on
    // an open row (`goty::wider_nominal_could_carry`, doc 14 §9.8).
    let loaded = program_type_closure(db.as_sky_db(), entry, &type_decls);
    let carrier_scope: HashSet<String> = type_decls
        .iter()
        .filter(|d| matches!(d.kind, TypeDeclKind::Record(_)) && loaded.contains(&d.module))
        .map(|d| d.go_name.clone())
        .collect();
    let env = TypeEnv {
        nominal,
        nominal_by_module,
        record_fieldsets,
        record_params,
        record_templates,
        carrier_scope: Some(carrier_scope),
        model,
        goty_cache: Default::default(),
        kernel_types: signature_world.kernel_types().clone(),
    };

    // Type names declared in MORE THAN ONE module (`Msg`/`Model`/`Page` in a
    // multi-module app). A qualified type reference (`Counter.Msg`) drops its
    // qualifier at `ast_type_to_ty`, so an ambiguous name can't be resolved to
    // the right Go union — its `sky_ty_to_go` result is unreliable.
    // determinism (L4): the ONLY HashMap iteration in the lowering pipeline, and
    // it is order-INDEPENDENT — it counts, per type name, how many modules declare
    // it, then keeps names with count > 1. Both the `per_name` build and the
    // `filter/map/collect` produce set-valued results whose CONTENTS don't depend
    // on `nominal_by_module`'s (randomized) key order. `ambiguous_names` is then
    // used lookup-only (`ty_refs_ambiguous` → `.contains`), so no order reaches
    // emitted Go / diagnostics.
    let ambiguous_names: HashSet<String> = {
        let mut per_name: HashMap<String, HashSet<String>> = HashMap::new();
        for (module, name) in env.nominal_by_module.keys() {
            per_name
                .entry(name.clone())
                .or_default()
                .insert(module.clone());
        }
        per_name
            .into_iter()
            .filter(|(_, mods)| mods.len() > 1)
            .map(|(n, _)| n)
            .collect()
    };
    // ADT unions emitted as sealed interfaces: an app-module ADT (see
    // `should_seal_prefix`) whose every variant field type resolves
    // UNAMBIGUOUSLY (so the typed variant struct fields + ctor params are the
    // real Go types). Ambiguous-cross-module-field unions stay on the `rt.SkyADT`
    // bag — a correctness floor, not a soundness one (both paths co-live).
    let sealed_unions: HashSet<String> = type_decls
        .iter()
        .filter_map(|d| match &d.kind {
            TypeDeclKind::Adt(variants)
                if should_seal_prefix(&d.go_name)
                    && variants.iter().all(|(_, args)| {
                        let declares = |name: &str| {
                            env.nominal_by_module
                                .contains_key(&(d.module.clone(), name.to_string()))
                        };
                        args.iter()
                            .all(|t| !ty_refs_ambiguous(t, &ambiguous_names, &declares))
                    }) =>
            {
                Some(d.go_name.clone())
            }
            _ => None,
        })
        .collect();

    // record `_R` go-name → declared field (Go-name, Sky type) list, for typing
    // record-literal field values to the struct's declared field types.
    let record_fields = record_catalog::build(&type_decls);
    #[cfg(test)]
    let record_fields = if reference_catalog {
        record_catalog::owned_reference(&type_decls)
    } else {
        record_fields
    };
    #[cfg(test)]
    if let Some(observer) = catalog_observer {
        observer(record_catalog::inspect(&type_decls, &env, &record_fields));
    }

    // ctor name → (owning Go type name, kind) reverse index + declaration-order tag.
    let mut ctor_owner: HashMap<String, (String, NominalKind)> = HashMap::new();
    let mut ctor_tag: HashMap<String, usize> = HashMap::new();
    // ctor name → value-argument count (for eta-expanding a bare constructor
    // reference used as a function value — `onInput UpdateDraft` where
    // `UpdateDraft : String -> Msg`).
    let mut ctor_arity: HashMap<String, usize> = HashMap::new();
    // (owning Go type, ctor name) → (kind, declaration tag). Keyed by the OWNING
    // union so a ctor name shared across two unions (`AlignLeft` lives in both
    // `Std.Ui.HAlign` and `Std.Css.TextAlign`) resolves correctly when the
    // subject/expected type pins the union — the bare-name `ctor_owner` map
    // collides and picks whichever union interned last.
    let mut ctor_in_union: HashMap<(String, String), (NominalKind, usize)> = HashMap::new();
    // (owning Go type, ctor name) → value-argument count. Parallel to
    // `ctor_in_union`. The bare-name `ctor_arity` map collides when a ctor name
    // is shared across two nominals — most sharply when a record alias's
    // positional-ctor name equals a nullary ADT ctor (`type Tab = Overview | …`
    // + `type alias Overview = { …12 fields… }`, example 25): whichever interns
    // last overwrites, so a value-position `Overview` (the Tab ctor, arity 0)
    // wrongly reads the record's arity 12 and eta-expands into a 12-param
    // closure that then fails `rt.Coerce[Tab]` at runtime. Pin resolves the
    // arity against the SAME nominal the owner is pinned to.
    let mut ctor_arity_in_union: HashMap<(String, String), usize> = HashMap::new();
    // (owning Go type, ctor name) → the variant struct's payload Go-types (V0..Vn),
    // for sealed-ADT emission: typed constructors, typed `.V{i}` pattern reads, and
    // the wire JSON factory. Computed with the SAME mapping `emit_type_decl` uses
    // for the struct fields (`sky_ty_to_go_in` with the DECLARING module as
    // `cur_mod`), so the read type matches the declared field type exactly (no
    // coercion at the read site).
    let mut ctor_field_gotys: HashMap<(String, String), Vec<GoTy>> = HashMap::new();
    for d in &type_decls {
        match &d.kind {
            TypeDeclKind::Iota(vs) => {
                for (i, v) in vs.iter().enumerate() {
                    ctor_owner.insert(v.clone(), (d.go_name.clone(), NominalKind::Iota));
                    ctor_arity.insert(v.clone(), 0);
                    ctor_in_union.insert((d.go_name.clone(), v.clone()), (NominalKind::Iota, i));
                    ctor_arity_in_union.insert((d.go_name.clone(), v.clone()), 0);
                }
            }
            TypeDeclKind::Adt(vs) => {
                for (i, (cn, args)) in vs.iter().enumerate() {
                    ctor_owner.insert(cn.clone(), (d.go_name.clone(), NominalKind::Adt));
                    ctor_tag.insert(cn.clone(), i);
                    ctor_arity.insert(cn.clone(), args.len());
                    ctor_in_union.insert((d.go_name.clone(), cn.clone()), (NominalKind::Adt, i));
                    ctor_arity_in_union.insert((d.go_name.clone(), cn.clone()), args.len());
                    ctor_field_gotys.insert(
                        (d.go_name.clone(), cn.clone()),
                        args.iter()
                            .map(|t| sky_ty_to_go_in(t, &env, Some(d.module.as_str())))
                            .collect(),
                    );
                }
            }
            TypeDeclKind::Record(fields) => {
                ctor_owner.insert(d.name.clone(), (d.go_name.clone(), NominalKind::Record));
                ctor_arity.insert(d.name.clone(), fields.len());
                ctor_in_union.insert(
                    (d.go_name.clone(), d.name.clone()),
                    (NominalKind::Record, 0),
                );
                ctor_arity_in_union.insert((d.go_name.clone(), d.name.clone()), fields.len());
            }
        }
    }

    // ---- per-def inferred parameter types (for arg→param coercion) ----
    // Independent per-def inference gives a callee's params a precise type
    // (e.g. `Result Error String`) that a caller's argument (`Result any String`)
    // must be coerced to at the call site (the cross-def unification the global
    // solver would do — recovered here as an explicit boundary coercion).
    // The Go types of the lowering, memoised for every def (#350 C4).
    let go_memo = GoMemo::default();
    let (def_param_tys, def_result_tys) =
        retained_types::build_caches(&defs, &env, &record_fields, &go_memo);
    #[cfg(test)]
    if let Some(observer) = observer {
        observer(retained_types::inspect(
            &typer,
            &defs,
            &def_param_tys,
            &def_result_tys,
            &env,
            &record_fields,
        ));
    }

    // ---- kernel-alias map (defs whose body is `Ffi.kernel "X"`) ----
    let mut kernel_alias: HashMap<DefId, String> = HashMap::new();
    for (d, e) in &defs {
        if let Some(raw) = detect_kernel_alias(&e.body) {
            kernel_alias.insert(*d, raw);
        }
    }
    // ---- freeze-unsafe effect reachability (memoised-CAF stale-read lint) ----
    let def_effect = compute_def_effect(&defs, &kernel_alias, &def_result_tys);
    // ---- kernel-alias arity override for VARIADIC runtime symbols ----
    // A bare kernel alias (`request = Ffi.kernel "Http_request"`) carries its
    // arity entirely in the declared signature — the body has no value params.
    // For MOST aliases the Go-source param scan (`LowerConfig.kernel_arity`) is
    // the authoritative currying arity AND the only correct one: a middleware
    // alias like `withCors : List String -> Handler -> Handler` returns a
    // `Handler` (itself `Request -> Task …`), so its curried sig arrow-count (3,
    // after the result alias unfolds) OVER-counts the runtime symbol's real 2
    // params — the Go scan reads 2 and is right.
    //
    // The scan is wrong ONLY for VARIADIC Go funcs, which don't encode a fixed
    // arity: `func Http_request(arg any, rest ...any)` scans as 2 (so a full
    // 1-arg call under-counts and mis-eta-expands into a partial closure the
    // Task machinery mishandles), and a fully-variadic `func(args ...any)`
    // scans as 1 regardless of how many Sky args it takes (JsonEnc.list / a
    // partial Db.open never eta-expand). For those — and only those — the
    // declared Sky signature's arrow-count is the true arity (every variadic
    // kernel has a non-function result, so the sig doesn't over-count). The call
    // arm falls back to the Go scan for every non-variadic alias.
    let mut kernel_alias_arity: HashMap<DefId, usize> = HashMap::new();
    for (d, e) in &defs {
        if let Some(raw) = kernel_alias.get(d) {
            let sym = alias_go_name(raw);
            let sym = sym.strip_prefix("rt.").unwrap_or(&sym);
            if cfg.variadic_kernels.contains(sym) {
                if let Some(sig) = &e.sig {
                    kernel_alias_arity.insert(*d, sig.arrows());
                }
            }
        }
    }

    // ---- find `main` in the entry module ----
    let main_def = defs.iter().find_map(|(d, e)| {
        if e.name == "main" && module_prefix(&e.module_name) == module_prefix(db.module_name(entry))
        {
            Some(*d)
        } else {
            None
        }
    });
    let Some(main_def) = main_def else {
        return LowerOutput {
            items: Vec::new(),
            // Whole-program: there is no source node for a missing `main`.
            warnings: vec![LowerDiag::new("no `main` in entry module", None)],
            errors: Vec::new(),
            entry_ok: false,
            ffi_used: BTreeSet::new(),
            console_needed,
            coverage_points: Vec::new(),
        };
    };

    // ---- find the `Sky.Config` entry point in the entry module ----
    //
    // A top-level `config` VALUE of type `Sky.Config.Config` is the app's
    // cross-cutting config; the compiler applies it via the emitted
    // `rt.ApplyConfig(Main_config())` (see `lower_main`). It is discovered like
    // `main`, but recognised by TYPE, not name alone: `config` is a common user
    // identifier (a helper function, a record), and only a binding whose type is
    // the opaque `Sky.Config.Config` can be one — you cannot produce that type
    // without `Sky.Config`. Any other `config` binding is left entirely alone
    // (no reservation, no error), so this cannot break existing code — the same
    // false-negative-over-false-rejection discipline `ty::nominal` applies.
    //
    // Recognising it here closes the SILENT-NO-OP the design's grill flagged
    // (G2): a well-typed `config` not referenced by `main` would be pruned by
    // the DCE work-list below (which roots at `main` alone), so
    // `rt.ApplyConfig(Main_config())` would call a function that does not exist.
    // Rooting `config` in the work-list fixes it. An annotated
    // `config : Sky.Config.Config` whose body does NOT produce one is still a
    // loud error — from the type checker (identically in build/run/test/LSP) —
    // rather than a value silently applied against.
    let config_def = defs.iter().find_map(|(d, e)| {
        if e.name != "config"
            || module_prefix(&e.module_name) != module_prefix(db.module_name(entry))
        {
            return None;
        }
        // Zero value params (a config is a VALUE, not a function) and a type of
        // `Sky.Config.Config`. `e.sig` (declared, else the derived scheme) is
        // the whole type of a zero-param binding; fall back to the inferred
        // result. A function-typed `config` (`Fun(..)`) or a differently-typed
        // one never matches.
        if !e.body.params.is_empty() {
            return None;
        }
        // No value parameter, so the spine's result is the whole signature.
        // Only the head name is read, so neither type is rebuilt: a function
        // signature has no head.
        let head = match &e.sig {
            Some(s) => s.result_app_name(),
            None => e.types.result_app_name(),
        };
        // Recognise ONLY the stdlib `Sky.Config.Config`, by CONFIDENT nominal
        // identity — never by the bare base `"Config"`. `ty::nominal` qualifies a
        // user-declared type with its DECLARING module (`ty::sig`), so the genuine
        // type — whether annotated `config : Config.Config`, import-aliased
        // `config : C.Config`, or inferred from an unannotated
        // `config = Config.default |> …` — always arrives fully qualified as
        // `Sky.Config.Config` (the declaring module wins over any alias). A user's
        // own `type Config` in module `Main` arrives as the equally-confident
        // `Main.Config`, and keying on the bare base — or on `ty::nominal::same`,
        // which treats a bare name as a WILDCARD (`nominal.rs`) — would let it
        // hijack this entry point. Requiring the full qualified key is the only
        // discipline that separates the two. A bare `"Config"` (module unknown)
        // deliberately does NOT match: a resolution gap must yield a false
        // NEGATIVE (config silently not this app's), never a false hijack of an
        // unrelated binding.
        let is_config = matches!(head, Some(n)
            if ty::nominal::is_qualified(n.as_str())
                && n.as_str() == ty::nominal::qualify("Sky.Config", "Config"));
        is_config.then_some(*d)
    });
    let config_go_name: Option<String> = config_def.map(|cd| {
        let e = &defs[&cd];
        top_go_name(&e.module_name, &e.name)
    });

    // The device slots (`LowerConfig.device_slots`): rooted below, registered
    // by `main`. A listed binding that is missing or takes parameters is
    // skipped here; `ai_slots` reports it at build time.
    let mut device_defs: Vec<DefId> = Vec::new();
    let mut device_regs: Vec<(String, String)> = Vec::new();
    for (m, n, slot) in &cfg.device_slots {
        let found = defs
            .iter()
            .filter(|(_, e)| &e.module_name == m && &e.name == n && e.body.params.is_empty())
            .map(|(d, e)| (*d, top_go_name(&e.module_name, &e.name)))
            .min_by(|a, b| a.1.cmp(&b.1));
        if let Some((d, go)) = found {
            device_defs.push(d);
            device_regs.push((slot.clone(), go));
        }
    }
    device_regs.sort();
    device_regs.dedup();

    // Canonical Codec source alone does not certify ownership of values a raw
    // Go FFI producer can return/reuse. Gate ALL private capabilities together.
    let private_caps = (!cfg.trusted_view_memo.is_empty() || cfg.trusted_auto_codec.is_some())
        && spa_capability_domain::permitted(
            db.as_sky_db(),
            &defs,
            &kernel_alias,
            &cfg.trusted_private_modules,
        );
    let trusted_auto_codec = cfg.trusted_auto_codec.filter(|_| private_caps);
    let view_grant = if private_caps {
        cfg.trusted_view_memo.as_slice()
    } else {
        &[]
    };
    let view_memo_plan = view_memo::plan(main_def, &defs, &kernel_alias, view_grant);
    let mut view_memo_funcs = Vec::new();
    let mut view_memo_regions = 0usize;
    // ---- the generic signature table (#229, doc 14 R12, lever §5.5) ----
    let generic_sigs = generic_sig::build(
        &defs,
        &env,
        &def_param_tys,
        &def_result_tys,
        &go_memo,
        main_def,
        &kernel_alias,
    );
    let generic_verdicts = std::cell::RefCell::new(HashMap::new());
    // ---- DCE: lower reachable defs, discovering refs as we go ----
    let mut seen: HashSet<DefId> = HashSet::new();
    // Root the work-list at `main` AND (when present) the `config` entry point,
    // so a `config` not referenced by `main` is still lowered — otherwise
    // `rt.ApplyConfig(Main_config())` would call a function DCE pruned.
    let mut work: Vec<DefId> = vec![main_def];
    if let Some(cd) = config_def {
        work.push(cd);
    }
    work.extend(device_defs.iter().copied());
    let mut funcs: Vec<GoItem> = Vec::new();
    let mut used_go_types: HashSet<String> = HashSet::new();
    let mut ffi_used: BTreeSet<String> = BTreeSet::new();
    let mut auto_codec_sites: BTreeMap<(String, bool), GoTy> = BTreeMap::new();
    let mut coverage_points: Vec<crate::coverage::CovPoint> = Vec::new();
    let mut cov_lowered: HashSet<DefId> = HashSet::new();

    while let Some(d) = work.pop() {
        if !seen.insert(d) {
            continue;
        }
        let Some(e) = defs.get(&d) else {
            continue; // an aliased/foreign def with no body — skip
        };
        if kernel_alias.contains_key(&d) && d != main_def {
            // kernel-alias def called directly is inlined at the call site; only
            // a value-reference would need a wrapper (tracked when it happens).
            continue;
        }
        for view_memo_copy in [false, true] {
            if view_memo_copy
                && !view_memo_plan
                    .as_ref()
                    .is_some_and(|p| p.route.contains(&d))
            {
                continue;
            }
            let mut cx = Ctx {
                view_memo_sites: if view_memo_copy {
                    view_memo_plan.as_ref().and_then(|p| p.sites.get(&d))
                } else {
                    None
                },
                view_memo_regions: 0,
                trusted_auto_codec,
                auto_codec_roots: cfg.auto_codec_roots,
                auto_codec_sites: Vec::new(),
                db: db.as_sky_db(),
                defs: &defs,
                kernel_alias: &kernel_alias,
                kernel_alias_arity: &kernel_alias_arity,
                env: &env,
                record_fields: &record_fields,
                ctor_owner: &ctor_owner,
                ctor_tag: &ctor_tag,
                ctor_arity: &ctor_arity,
                ctor_in_union: &ctor_in_union,
                ctor_arity_in_union: &ctor_arity_in_union,
                ctor_field_gotys: &ctor_field_gotys,
                sealed_unions: &sealed_unions,
                def_param_tys: &def_param_tys,
                def_result_tys: &def_result_tys,
                def_effect: &def_effect,
                body: &e.body,
                types: &e.types,
                task_discards: &e.task_discards,
                numeric: &e.numeric,
                numeric_scope: vec![ty::numeric::NumericBinder::Top],
                local_names: HashMap::new(),
                local_tys: HashMap::new(),
                local_counter: 0,
                container_record_slot: false,
                record_at_slot: false,
                discovered: Vec::new(),
                used_types: HashSet::new(),
                warnings: Vec::new(),
                errors: Vec::new(),
                closure_elem: None,
                closure_elem_at: None,
                caf_lambda_ty: None,
                ffi: &cfg.ffi,
                ffi_used: BTreeSet::new(),
                kernel_arity: &cfg.kernel_arity,
                variadic_kernels: &cfg.variadic_kernels,
                cur_module: e.module_name.clone(),
                cur_def: d,
                goty_memo: HashMap::new(),
                goty_ref_memo: HashMap::new(),
                go_memo: &go_memo,
                def_span: def_spans.get(&d).copied(),
                cur_span: None,
                tco: None,
                // Only `lower_main` reads this; harmless to carry on every Ctx.
                apply_config: config_go_name.clone(),
                device_regs: device_regs.clone(),
                coverage: cfg.coverage,
                cov_points: Vec::new(),
                cov_base: coverage_points.len(),
                generic_sigs: &generic_sigs,
                generic_verdicts: &generic_verdicts,
                generic: None,
                generic_refused: false,
                generic_cycle: false,
            };
            if let Some(sig) = generic_sigs.get(&d) {
                if cx.generic_verdict(d) {
                    cx.generic = Some(sig);
                }
            }
            let mut def_items =
                cx.lower_def(&e.name, &e.module_name, e.sig.as_ref(), d == main_def);
            if cx.generic.is_some() && cx.generic_refused {
                // The verdict was decided on the same lowering; a refusal now
                // means the two disagree, and the callers already name it as
                // a generic. Never emit that.
                cx.error(format!(
                    "internal: the generic emit of `{}.{}` was accepted when its callers \
                     were lowered and refused now (#229)",
                    e.module_name, e.name
                ));
            }
            if cfg.coverage {
                cx.mark_function(&mut def_items, &e.name, &e.module_name);
                cov_lowered.insert(d);
                coverage_points.append(&mut cx.cov_points);
            }
            // determinism (L4): `discovered` is a Vec (ordered), and the two set
            // drains below are order-INDEPENDENT — they only union into another
            // set/BTreeSet, so the resulting membership is identical regardless of the
            // (randomized) HashSet iteration order. `used_go_types` is sorted before it
            // drives emission (see `tqueue.sort()`); `ffi_used` is a BTreeSet.
            for r in cx.discovered {
                if !seen.contains(&r) {
                    work.push(r);
                }
            }
            for t in cx.used_types {
                used_go_types.insert(t);
            }
            for m in cx.ffi_used {
                ffi_used.insert(m);
            }
            if !view_memo_copy {
                for (t, snake) in cx.auto_codec_sites {
                    auto_codec_sites
                        .entry((render_goty(&t), snake))
                        .or_insert(t);
                }
            }
            if view_memo_copy {
                view_memo_regions += cx.view_memo_regions;
                for item in def_items {
                    if let GoItem::Func(f) = item {
                        view_memo_funcs.push(f);
                    }
                }
            } else {
                warnings.extend(cx.warnings);
                errors.extend(cx.errors);
                funcs.extend(def_items);
            }
        }
    }

    // A coverage build reports a top-level definition the program never lowers
    // as a function that never ran (no code path reaches it).
    for (d, module, name) in cov_all_tops {
        if !cov_lowered.contains(&d) && !kernel_alias.contains_key(&d) {
            coverage_points.push(crate::coverage::CovPoint {
                mark: None,
                kind: crate::coverage::CovKind::Function,
                module,
                function: name,
                span: def_spans.get(&d).copied(),
            });
        }
    }

    // ---- the start-up check of `Origin.fromEnv` (LowerConfig.origin_envs) ----
    // The variables of the definitions dead-code removal kept, so a module
    // shared by several programs asks each program only for what it calls.
    // `main` checks them after the run-once modes and before its own work.
    if !cfg.origin_envs.is_empty() {
        let kept: HashSet<(&str, &str)> = seen
            .iter()
            .filter_map(|d| defs.get(d))
            .map(|e| (e.module_name.as_str(), e.name.as_str()))
            .collect();
        let mut required: BTreeSet<&str> = BTreeSet::new();
        let mut optional: BTreeSet<&str> = BTreeSet::new();
        for (m, n, var, req) in &cfg.origin_envs {
            if kept.contains(&(m.as_str(), n.as_str())) {
                if *req {
                    required.insert(var);
                } else {
                    optional.insert(var);
                }
            }
        }
        let optional: Vec<&str> = optional.difference(&required).copied().collect();
        if !required.is_empty() || !optional.is_empty() {
            let list = |names: &[&str]| {
                if names.is_empty() {
                    "nil".to_string()
                } else {
                    let items: Vec<String> =
                        names.iter().map(|n| base::go_string_literal(n)).collect();
                    format!("[]string{{{}}}", items.join(", "))
                }
            };
            let required: Vec<&str> = required.into_iter().collect();
            let call = format!(
                "rt.OriginCheckEnv({}, {})",
                list(&required),
                list(&optional)
            );
            for item in funcs.iter_mut() {
                if let GoItem::Func(f) = item {
                    if f.name != "main" {
                        continue;
                    }
                    let at = f
                        .body
                        .iter()
                        .position(|st| {
                            matches!(st, GoStmt::Expr(GoExpr { kind: GoExprKind::Ident(t), .. })
                                if t == "rt.MaybeApplyEmbeddedMigrationsAndExit()")
                        })
                        .map(|i| i + 1)
                        .unwrap_or(0);
                    f.body.insert(
                        at,
                        GoStmt::Expr(GoExpr::new(GoExprKind::Ident(call.clone()), GoTy::Unit)),
                    );
                }
            }
        }
    }

    // ---- #229: no type parameter outside the generic def that declares it ----
    if generic_verdicts
        .borrow()
        .values()
        .any(|v| *v == generic_sig::Verdict::Generic)
    {
        for item in &funcs {
            if let GoItem::Func(f) = item {
                if let Some(v) = generic_sig::escaped_tyvar(f) {
                    errors.push(LowerDiag::new(
                        format!(
                            "internal: the type parameter `{v}` is used in `{}`, which does not \
                             declare it (#229)",
                            f.name
                        ),
                        None,
                    ));
                }
            }
        }
    }

    // ---- type-decl reachability: BFS over Go type names used in emitted code ----
    // determinism (L4): `type_by_go` and `seen_types` are lookup-only (iteration
    // order never reaches output). `used_go_types` (a HashSet) IS drained into a
    // Vec here, but `tqueue.sort()` immediately makes the drive order
    // deterministic; `type_items` is likewise sorted below before emission.
    let type_by_go: HashMap<String, &TypeDecl> =
        type_decls.iter().map(|t| (t.go_name.clone(), t)).collect();
    let mut type_items: Vec<(String, Vec<GoItem>)> = Vec::new();
    let mut seen_types: HashSet<String> = HashSet::new();
    let mut tqueue: Vec<String> = used_go_types.into_iter().collect();
    tqueue.sort();
    while let Some(gn) = tqueue.pop() {
        if !seen_types.insert(gn.clone()) {
            continue;
        }
        // record type names carry the `_R` suffix in Go usage.
        let decl = type_by_go
            .get(&gn)
            .or_else(|| type_by_go.get(gn.trim_end_matches("_R")));
        if let Some(decl) = decl {
            let (items, more) =
                emit_type_decl(decl, &env, &sealed_unions, &cfg.trusted_builtin_adt_modules);
            for m in more {
                if !seen_types.contains(&m) {
                    tqueue.push(m);
                }
            }
            type_items.push((decl.go_name.clone(), items));
        }
    }
    // deterministic: sort type groups by module then name (declaration proxy).
    type_items.sort_by(|a, b| a.0.cmp(&b.0));

    if let Some(plan) = &view_memo_plan {
        view_memo::finish(
            plan,
            &defs,
            view_memo_funcs,
            &mut funcs,
            &type_items,
            view_memo_regions,
        );
    }
    // ---- generated typed Codec.auto codecs (lower/auto_codec.rs) ----
    let auto_codec_item = if auto_codec_sites.is_empty() {
        None
    } else {
        let mut records = auto_codec::Records::new();
        let mut enums = BTreeSet::new();
        for (_, group) in &type_items {
            for item in group {
                match item {
                    GoItem::Type(name, GoTypeDef::Struct(fields)) => {
                        records.insert(name.clone(), fields.clone());
                    }
                    GoItem::Type(name, GoTypeDef::IotaEnum(_)) => {
                        enums.insert(name.clone());
                    }
                    _ => {}
                }
            }
        }
        let roots: BTreeSet<(String, bool)> = auto_codec_sites.keys().cloned().collect();
        auto_codec::generate(&roots, &auto_codec_sites, &records, &enums).map(GoItem::Raw)
    };
    // ---- assemble the module ----
    let mut items = Vec::new();
    items.push(prologue_init(cfg));
    for (_, group) in type_items {
        items.extend(group);
    }
    // The recursion depth guard (`rec_depth.rs`): every function of a
    // recursive call group gets a twin with a hidden depth argument, so a
    // too-deep non-tail recursion is the classified RecursionLimit panic,
    // not a fatal Go stack overflow. After the view-memo clones, so they are
    // guarded like any other function.
    rec_depth::guard_recursion(&mut funcs);
    // The stack byte guard (`rec_depth::guard_stack`): `rt.StackGuard()` at
    // the entry of every function and closure that may take part in a
    // recursion the depth twins cannot count (a call through a function
    // value, a callback into the runtime, a recursive group of generics).
    rec_depth::guard_stack(&mut funcs);
    items.extend(funcs);
    items.extend(auto_codec_item);
    // Last: a shape-only rewrite, after every pass that reads the IIFE
    // boundaries (tail-return coercion, TCO). See `shape.rs`.
    crate::shape::flatten_tail_blocks(&mut items);
    // Then a closure that reads only fields of a captured record captures
    // those fields, so it does not keep the whole record alive (`capture.rs`).
    crate::capture::hoist_captured_fields(&mut items);
    // Then bound each function's size, so no Go function's stack frame and
    // stack maps grow with the square of a large `case` (issue #547).
    crate::shape::outline_large_branches(&mut items);

    LowerOutput {
        items,
        warnings,
        errors,
        entry_ok: true,
        ffi_used,
        console_needed,
        coverage_points,
    }
}

/// True when any module REACHABLE from `entry` (entry + its transitive
/// Sky-source `Dep` imports) imports `Std.Live.*` or `Sky.Http.Server.*` — the
/// two surfaces whose runtime auto-mounts `/_sky/console`.
///
/// Walks the import graph from `entry`, descending only through `Dep` edges
/// (real Sky-source modules — exactly the oracle's `moduleOrder` set), and
/// short-circuits the moment a triggering import path is seen. Scanning the
/// whole interned module set instead would falsely fire for EVERY program: the
/// entire Layer-3 stdlib is interned regardless of use, and `Std.Live`'s own
/// source imports `Sky.Http.Server`.
///
/// Segment-prefix match on the dotted import path mirrors the oracle's
/// `importTriggersConsole` (`("Std":"Live":_)` / `("Sky":"Http":"Server":_)`,
/// Compile.hs): `Std.Live`, `Std.Live.Head`, `Sky.Http.Server`,
/// `Sky.Http.Server.WebSocket` all match; `Std.LiveX` / `Sky.Http.ServerX`
/// (a different final segment) do not.
fn program_needs_console(db: &dyn SkyDb, entry: base::ModuleId) -> bool {
    // Building the bundled inline console itself: suppress the blank
    // `_ "sky-app/rt/console_app"` self-import. The emitted package is
    // transformed to `package console_app` (see
    // scripts/regenerate-console.sh), so a console_app that imported
    // `sky-app/rt/console_app` would import itself — `go build` rejects
    // the cycle. Mirrors the oracle's `globalIsInlineConsoleBuild` gate
    // (Compile.hs). The console still needs Std.Live, so the import
    // scan below WOULD return true; this env override is what lets the
    // console be a Live app without self-importing.
    if std::env::var("SKY_BUILD_IS_INLINE_CONSOLE").as_deref() == Ok("1") {
        return false;
    }
    let mut seen: HashSet<base::ModuleId> = HashSet::new();
    let mut stack: Vec<base::ModuleId> = vec![entry];
    while let Some(m) = stack.pop() {
        if !seen.insert(m) {
            continue;
        }
        for imp in db.module_parse(m).tree().imports() {
            let Some(path) = imp.name().map(|n| n.text()) else {
                continue;
            };
            if path == "Std.Live"
                || path.starts_with("Std.Live.")
                || path == "Sky.Http.Server"
                || path.starts_with("Sky.Http.Server.")
            {
                return true;
            }
            if let ImportSource::Dep(dep) = db.classify_import(&path) {
                stack.push(dep);
            }
        }
    }
    false
}

/// The names of the modules whose record values this program can hold: the
/// entry's transitive import closure, seeded also with every module a program
/// reaches WITHOUT an `import` line:
///
/// * each source module behind a kernel pseudo-module (`hir::KERNEL_MODULES`).
///   A bare qualifier (`Db.query`, `String.length`) resolves to `Res::Kernel`
///   with no import, and its scheme comes from that module's `.sky`
///   signatures (`ty::sig`, pass 2), so its record aliases can reach the
///   program through a kernel return;
/// * `Sky.Core.Error`, the home of the builtin `Error` type (C19);
/// * each module declaring a record alias named like a kernel-implicit type
///   (`Request`, `Handler`, …). Such a name written bare stays unresolved, and
///   `ty::sig::World::expand` then expands it through the last-writer bare
///   alias table, which can name an alias in any interned module.
///
/// The seeds over-approximate on purpose. A module left OUT would let a value
/// of its alias reach an open row unseen and lose fields at the Go boundary
/// (doc 14 §9.8); a module kept IN only costs a reflective field read.
fn program_type_closure(
    db: &dyn SkyDb,
    entry: base::ModuleId,
    type_decls: &[TypeDecl],
) -> HashSet<String> {
    let mut stack: Vec<base::ModuleId> = vec![entry];
    let dep = |path: &str| match db.classify_import(path) {
        ImportSource::Dep(id) => Some(id),
        _ => None,
    };
    for (path, _) in hir::KERNEL_MODULES {
        stack.extend(dep(path));
    }
    stack.extend(dep("Sky.Core.Error"));
    for d in type_decls {
        if matches!(d.kind, TypeDeclKind::Record(_))
            && hir::KERNEL_IMPLICIT_TYPES.contains(&d.name.as_str())
        {
            stack.extend(dep(&d.module));
        }
    }
    let mut seen: HashSet<base::ModuleId> = HashSet::new();
    while let Some(m) = stack.pop() {
        if !seen.insert(m) {
            continue;
        }
        for imp in db.module_parse(m).tree().imports() {
            if let Some(id) = imp.name().and_then(|n| dep(&n.text())) {
                stack.push(id);
            }
        }
    }
    seen.into_iter()
        .map(|m| db.module_name(m).to_string())
        .collect()
}

/// The bootstrap `init()` every emitted program opens with (doc 08 §3).
/// Config-driven defaults from `sky.toml` (`[database]` path/driver, `port`) are
/// appended so `Db.connect ()` etc. resolve the same `SKY_*` fallbacks the
/// oracle sets.
fn prologue_init(cfg: &LowerConfig) -> GoItem {
    let call = |name: &str, args: &[&str]| {
        GoStmt::Expr(GoExpr::new(
            GoExprKind::Call(
                Box::new(GoExpr::new(GoExprKind::Ident(name.into()), GoTy::Any)),
                args.iter()
                    .map(|a| GoExpr::new(GoExprKind::StrLit((*a).into()), GoTy::Bare(Prim::Str)))
                    .collect(),
            ),
            GoTy::Unit,
        ))
    };
    let port = cfg.port.clone().unwrap_or_else(|| "8000".to_string());
    let mut stmts = Vec::new();
    // `[env] prefix` FIRST — it changes what env name every subsequent default
    // seeds under, so it must run before SetPortDefault / SetSkyDefault.
    if let Some(prefix) = &cfg.env_prefix {
        stmts.push(call("rt.SetEnvPrefix", &[prefix]));
    }
    stmts.push(call("rt.SetPortDefault", &[&port]));
    // sky.toml-derived values FIRST so they win: `SetSkyDefault` is set-if-unset,
    // so the first call for a suffix wins and the fixed fallback below becomes a
    // no-op when sky.toml already provided the key. (Emitting the fixed default
    // first silently clobbered `[live] ttl` from sky.toml.)
    for (suffix, value) in &cfg.extra_defaults {
        stmts.push(call("rt.SetSkyDefault", &[suffix, value]));
    }
    stmts.push(call("rt.SetSkyDefault", &["LIVE_TTL", "1800"]));
    // The AUTH_TOKEN_TTL / AUTH_COOKIE / AUTH_DRIVER seeds were REMOVED: nothing
    // in runtime-go/ ever read an AUTH_* suffix (config-architecture §1.11), so
    // seeding them into every program was write-only. Std.Auth takes its TTL and
    // cookie name as Sky arguments; there is no runtime auth layer to feed.
    GoItem::Init(stmts)
}

// ---- module / name mangling (doc 08 §5) --------------------------------

/// Every top-level def a body names: a `Res::Def` in a variable or as an
/// operator's resolved callee, anywhere in the body's expression arena (lambda
/// and let-bound bodies live in the same arena).
fn body_def_refs(body: &Body) -> Vec<DefId> {
    let mut out = Vec::new();
    for (_, expr) in body.exprs.iter() {
        match expr {
            Expr::Var(Res::Def(d)) => out.push(*d),
            Expr::Binop {
                res: Res::Def(d), ..
            } => out.push(*d),
            _ => {}
        }
    }
    out
}

/// The defs reachable from `roots` along [`body_def_refs`] edges. A reference
/// to a def with no body (not in `edges`) is kept: lowering looks it up and
/// skips it, as before.
fn def_reference_closure(
    roots: &[DefId],
    edges: &BTreeMap<DefId, (ModuleId, Vec<DefId>)>,
) -> HashSet<DefId> {
    let mut seen: HashSet<DefId> = HashSet::new();
    let mut work: Vec<DefId> = roots.to_vec();
    while let Some(d) = work.pop() {
        if !seen.insert(d) {
            continue;
        }
        if let Some((_, refs)) = edges.get(&d) {
            work.extend(refs.iter().copied().filter(|r| !seen.contains(r)));
        }
    }
    seen
}

fn module_prefix(module: &str) -> String {
    module.replace('.', "_")
}

fn top_go_name(module: &str, name: &str) -> String {
    format!("{}_{}", module_prefix(module), reserved_rewrite(name))
}

/// A kernel that returns a DIFFERENT value on each run (entropy / clock). If a
/// memoised top-level CAF FORCES one of these to a plain value it freezes to a
/// single result — the post-CAF-memoisation footgun (colliding UUIDs, frozen
/// clock). `module` is the canonical kernel alias (`Uuid` / `Random` / `Time`
/// / `Crypto`). Deterministic seeded variants (`seededInt`, …) are excluded —
/// they are pure given their seed, so memoising them is sound.
fn is_fresh_value_kernel(module: &str, func: &str) -> bool {
    // Match on the last path segment so both the canonical alias (`Uuid`) and a
    // fully-qualified form (`Sky.Core.Uuid`) resolve identically.
    let m = module.rsplit('.').next().unwrap_or(module);
    matches!(
        (m, func),
        ("Uuid", "v4")
            | ("Uuid", "v7")
            | ("Random", "int")
            | ("Random", "float")
            | ("Random", "range")
            | ("Random", "choice")
            | ("Random", "shuffle")
            | ("Random", "weighted")
            | ("Time", "now")
            | ("Time", "unixMillis")
            // The time left before a deadline differs on every run.
            | ("Task", "remaining")
            | ("Crypto", "randomBytes")
            | ("Crypto", "randomToken")
    )
}

/// Parse a kernel-alias symbol (`"Uuid_v4"`, `"Time_unixMillis"`) into
/// `(module, func)` iff it names a fresh-value kernel. `split_once('_')` keeps
/// multi-word funcs intact (`"Crypto_randomToken"` → `("Crypto",
/// "randomToken")`).
fn fresh_value_symbol_parts(sym: &str) -> Option<(String, String)> {
    let (m, f) = sym.split_once('_')?;
    is_fresh_value_kernel(m, f).then(|| (m.to_string(), f.to_string()))
}

/// Freeze-unsafe effect kinds a memoised CAF can force. Both go stale/frozen
/// when cached: `Fresh` = clock/entropy (Uuid / Random / Time / Crypto),
/// `StoreRead` = a mutable-DB read whose result changes as rows are written.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum EffectKind {
    Fresh,
    StoreRead,
}

/// A DB READ kernel. Freezing its result in a memoised CAF makes the value go
/// STALE after later writes (the production incident: a product created after
/// the first render never appeared — the read was cached forever). Deliberately
/// EXCLUDED:
///   * `Db.connect` / `Db.open` — HANDLE kernels; memoising a pool handle is the
///     blessed "one shared connection" contract.
///   * `Db.exec` / `Db.execRaw` — WRITES / DDL, not reads. A memoised write CAF
///     runs ONCE, which is exactly what a boot-time `initDb`/schema-create wants
///     — flagging it would be a false positive (skyvote's `initDb`, darragh's
///     `ensureSchema`). The stale-value footgun is specifically about READS.
fn is_store_read_kernel(module: &str, func: &str) -> bool {
    let m = module.rsplit('.').next().unwrap_or(module);
    m == "Db"
        && matches!(
            func,
            "query"
                | "queryObjects"
                // v0.29.0: the Std.Db.Store read kernel (every `toList` /
                // `all` / `findBy` / `count` / `toPairs` / `selectRaw`).
                // Without it a memoised `Store.all` read stopped warning.
                | "queryObjectGroups"
                | "queryDecode"
                | "getById"
                | "getByIdDecode"
                | "findOneByField"
                | "findManyByField"
                | "findByConditions"
                | "unsafeFindWhere"
        )
}

/// Classify a kernel `(module, func)` into a freeze-unsafe `EffectKind`.
fn kernel_effect(module: &str, func: &str) -> Option<EffectKind> {
    if is_fresh_value_kernel(module, func) {
        Some(EffectKind::Fresh)
    } else if is_store_read_kernel(module, func) {
        Some(EffectKind::StoreRead)
    } else {
        None
    }
}

/// Classify a kernel-alias symbol (`"Time_now"`, `"Db_query"`).
fn effect_symbol_parts(sym: &str) -> Option<EffectKind> {
    let (m, f) = sym.split_once('_')?;
    kernel_effect(m, f)
}

/// True when a memoised CAF's frozen RESULT is ordinary DATA that can go STALE
/// after later writes (a `List`, record, scalar, ADT, tuple, …) — the ONLY case
/// the stale-read lint should fire on. False for results whose "freezing" is the
/// intended contract or that hold nothing stale-able:
///   * `Fun` — a returned lambda is forced by the CALLER, not at memo time.
///   * `Unit` and `Result _ () / Maybe _ () / Task _ ()` — completion SIGNALS
///     (a run-once boot action / migration), no value to go stale.
///   * resource HANDLES (`Db` / `Pool` / `Conn` / `Connection` / `Client` /
///     `Cache`) and table/config DESCRIPTORS (`Store`) — memoising one shared
///     handle/config is the blessed contract. Crucially, any effectful lambda
///     such a value CARRIES (e.g. `Store.defaultWith (\_ -> nowMs ())`, a
///     per-insert default the runtime calls LATER) is STORED, not forced now —
///     so the reachable clock/DB kernel is not a memo-time read.
/// `Result`/`Maybe`/`Task` are TRANSPARENT: stale-ability follows their payload
/// (`Result Error (List Post)` is stale data; `Result Error ()` is not).
fn is_stale_data_result(ty: &Ty) -> bool {
    match ty {
        Ty::Unit | Ty::Fun(_, _) => false,
        Ty::App(n, args) => {
            if is_config_or_handle_result(ty) {
                return false;
            }
            let base = n.as_str().rsplit('.').next().unwrap_or(n.as_str());
            match base {
                // Transparent wrappers: the payload (last type arg) decides.
                "Result" | "Maybe" | "Task" => args.last().is_some_and(is_stale_data_result),
                _ => true,
            }
        }
        // Var / Record / Tuple / Error → treat as data (may be stale).
        _ => true,
    }
}

/// A long-lived config/handle DESCRIPTOR result — a resource handle (`Db` /
/// `Pool` / `Conn` / `Connection` / `Client` / `Cache`), a table/config value
/// (`Store`), or a Std.Ai slot, provider, registry or pipeline. Its carried lambdas (a `Store.defaultWith (\_ -> nowMs ())`
/// per-insert default) are STORED for later, NOT forced at memo time, so its
/// effect must not propagate to a caller. NARROWER than `is_stale_data_result`'s
/// suppression set: it deliberately does NOT include `Unit` / `Result _ ()` /
/// functions, which are legitimate propagation CONDUITS in a read chain
/// (`loadPosts → Store.toList → Db_queryObjectGroups`) and must stay transparent.
fn is_config_or_handle_result(ty: &Ty) -> bool {
    let name = match ty {
        Ty::App(n, _) => n.as_str(),
        _ => return false,
    };
    let base = name.rsplit('.').next().unwrap_or(name);
    // The Std.Ai descriptors: a model slot (`Endpoint`, which can STORE a
    // registry resolver's Task), the `Provider` made from it, an opened
    // `Registry` handle and a `Pipeline`. Building one runs nothing, and a
    // top-level `chatSlot = Endpoint.endpoint "chat" |> …` is the documented
    // idiom (caf_stale_read_lint.rs). Matched qualified, so a user's own type
    // of the same name is still judged as data.
    let ai_descriptor = name.starts_with("Std.Ai.")
        && matches!(base, "Endpoint" | "Provider" | "Registry" | "Pipeline");
    ai_descriptor
        || matches!(
            base,
            "Db" | "Pool" | "Conn" | "Connection" | "Client" | "Cache" | "Store"
        )
}

/// Merge two effect candidates. Either suffices to fire the lint; StoreRead is
/// preferred deterministically so the message names the DB read when both a
/// read and a fresh-value effect are reachable.
fn merge_effect(a: Option<EffectKind>, b: Option<EffectKind>) -> Option<EffectKind> {
    match (a, b) {
        (Some(EffectKind::StoreRead), _) | (_, Some(EffectKind::StoreRead)) => {
            Some(EffectKind::StoreRead)
        }
        (Some(EffectKind::Fresh), _) | (_, Some(EffectKind::Fresh)) => Some(EffectKind::Fresh),
        _ => None,
    }
}

/// Does referencing `d` HERE force `d`'s effect during the referencing body's
/// own evaluation? Only a forced reference may propagate a freeze-unsafe effect
/// (see [`compute_def_effect`]).
///
/// * `applied_here` — the reference sits in an APPLICATION position (callee of a
///   `Call`, the function side of `|>` / `<|`, an operand of `>>` / `<<`).
///   Applying a def runs its body, so the effect fires. Deliberately includes
///   PARTIAL application (`Db.query conn`), which does not actually run the
///   read: over-approximating here only preserves warnings.
/// * a bare reference to a def WITH parameters is a first-class FUNCTION VALUE.
///   Handing `handleLogin` to `Live.api` stores a computation for the callee to
///   run later (per request, per element, never) — nothing is read now. This is
///   the false positive this predicate exists to kill: a top-level route table
///   `apiRoutes = [ Live.api "GET /admin/login" GhAuth.handleLogin, … ]` is a
///   registration list, yet every handler's per-request `Db.query` used to
///   propagate into it and warn about a "frozen" read that never happens.
/// * a bare reference to a zero-parameter def (a CAF) IS forced — mentioning it
///   evaluates it (`posts` in `count = List.length posts` really does read) —
///   UNLESS its value is a FUNCTION (`handleLogin = withSession handler`,
///   point-free). Forcing that CAF only builds a closure; its body's effect
///   still waits for a caller, exactly like the parameterised case above.
///
/// Under-approximation, accepted deliberately: a bare function reference handed
/// to a higher-order helper that DOES apply it while the CAF evaluates
/// (`rows = List.map fetchOne ids`, where `fetchOne` internally `Task.run`s a
/// read) no longer warns. Distinguishing "stored for later" from "applied by the
/// callee" needs higher-order flow analysis through kernels (`List.map` is
/// `Ffi.kernel "List_map"` — no Sky body to inspect). A lint that fires on the
/// documented `Live.api` idiom teaches users to ignore it, which costs more than
/// this residual miss; the shapes the lint exists for (a read run directly, or
/// one hop behind a helper) are all APPLICATIONS and still warn.
fn def_reference_is_forced(
    d: DefId,
    applied_here: bool,
    defs: &BTreeMap<DefId, DefEntry>,
    def_result_tys: &ResultTypes<'_>,
) -> bool {
    if applied_here {
        return true;
    }
    let Some(e) = defs.get(&d) else {
        // No body (foreign / aliased): it carries no effect of its own, so the
        // answer only matters for edge bookkeeping. Not forced.
        return false;
    };
    if !e.body.params.is_empty() {
        return false;
    }
    // Zero-arity: forced, unless the memoised value is itself a function.
    !def_result_tys.get(&d).is_some_and(|t| t.is_fun())
}

/// Whole-program pre-pass: per def, the freeze-unsafe effect kernel (fresh-value
/// clock/entropy OR mutable-store read) that evaluating its body FORCES —
/// transitively through applied defs AND into lambda bodies (the expr arena
/// holds every sub-expression, so a single `.iter()` sees inside lambdas). This
/// is how the memoised-CAF lint catches a LAUNDERED effect the direct-kernel
/// scan misses: `listActive = withConnList (\c -> Store.query …)` (read hidden
/// in the lambda arg) and `errRef = … (Data.nowMs ())` (clock hidden one hop
/// through the user wrapper `nowMs`). Over-approximates "forced when evaluated";
/// the lint gates on a DATA (non-handle, non-function) result type, so a lambda
/// merely CONSUMED to produce that data is exactly the intended frozen reading.
///
/// A reference only propagates when it is FORCED — see
/// [`def_reference_is_forced`]. Passing a handler as a VALUE (`Live.api "GET /x"
/// handleLogin`) is a registration, not a read, and must not make the enclosing
/// table look like a frozen snapshot.
fn compute_def_effect(
    defs: &BTreeMap<DefId, DefEntry>,
    kernel_alias: &HashMap<DefId, String>,
    def_result_tys: &ResultTypes<'_>,
) -> HashMap<DefId, EffectKind> {
    // Per-def direct kernel effect + outgoing def references (call-graph edges,
    // including references that appear inside lambda bodies).
    let mut direct: HashMap<DefId, Option<EffectKind>> = HashMap::new();
    let mut edges: HashMap<DefId, Vec<DefId>> = HashMap::new();
    for (d, e) in defs {
        let mut eff: Option<EffectKind> = None;
        let mut es: Vec<DefId> = Vec::new();
        // Expr ids in APPLICATION position. `Call` keeps its callee here even
        // when the spine is nested (`Call(Call(f,[x]),[y])` — the inner `Call`
        // is the outer callee, and `f`'s `Var` is the inner one). The pipes and
        // the composition operators stay `Binop`s all the way to emission
        // (`lower_pipe`), so their function side would otherwise read as a bare
        // value: `Store.all db todos |> Task.run` must keep warning.
        let mut applied: HashSet<ExprId> = HashSet::new();
        for (_id, expr) in e.body.exprs.iter() {
            match expr {
                Expr::Call(callee, _) => {
                    applied.insert(*callee);
                }
                Expr::Binop { op, lhs, rhs, .. } => match op.as_str() {
                    "|>" => {
                        applied.insert(*rhs);
                    }
                    "<|" => {
                        applied.insert(*lhs);
                    }
                    ">>" | "<<" => {
                        applied.insert(*lhs);
                        applied.insert(*rhs);
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        let note_def = |d2: &DefId, eff: &mut Option<EffectKind>, es: &mut Vec<DefId>| {
            if let Some(sym) = kernel_alias.get(d2) {
                *eff = merge_effect(*eff, effect_symbol_parts(sym));
            }
            es.push(*d2);
        };
        for (id, expr) in e.body.exprs.iter() {
            match expr {
                Expr::Var(Res::Kernel { module, func }) => {
                    eff = merge_effect(eff, kernel_effect(module.as_str(), func.as_str()));
                }
                Expr::Var(Res::Def(d2)) => {
                    if def_reference_is_forced(*d2, applied.contains(&id), defs, def_result_tys) {
                        note_def(d2, &mut eff, &mut es);
                    }
                }
                // An operator's resolved callee is applied by construction.
                Expr::Binop { res, .. } => match res {
                    Res::Kernel { module, func } => {
                        eff = merge_effect(eff, kernel_effect(module.as_str(), func.as_str()));
                    }
                    Res::Def(d2) => note_def(d2, &mut eff, &mut es),
                    _ => {}
                },
                // Lowering reads the elaborated body: a bind line names its
                // chosen `andThen` as an ordinary `Res::Def` above.
                Expr::Var(Res::BindAndThen) => ty::unchosen_bind("the effect scan"),
                _ => {}
            }
        }
        direct.insert(*d, eff);
        edges.insert(*d, es);
    }

    // Fixpoint: effect[d] = merge(direct[d], effect[d'] over edges d → d').
    let mut effect: HashMap<DefId, EffectKind> = HashMap::new();
    for (d, e) in &direct {
        if let Some(k) = e {
            effect.insert(*d, *k);
        }
    }
    let mut changed = true;
    while changed {
        changed = false;
        for (d, es) in &edges {
            let mut cur = effect
                .get(d)
                .copied()
                .or_else(|| direct.get(d).copied().flatten());
            for d2 in es {
                if let Some(k2) = effect.get(d2).copied() {
                    cur = merge_effect(cur, Some(k2));
                }
            }
            if let Some(k) = cur {
                if effect.get(d) != Some(&k) {
                    effect.insert(*d, k);
                    changed = true;
                }
            }
        }
    }
    effect
}

/// From this arity up, a curried boxed function value is one flat
/// `rt.CurryN` closure instead of a nest of one closure per parameter (see
/// `Ctx::curried_any`). Arity 1 and 2 keep the nest: it is as cheap there and
/// reads as plain Go.
pub(crate) const FLAT_CURRY_MIN_ARITY: usize = 3;

const RESERVED: &[&str] = &[
    "init",
    "string",
    "error",
    "any",
    "bool",
    "byte",
    "rune",
    "int",
    "int8",
    "int16",
    "int32",
    "int64",
    "uint",
    "uint8",
    "uint16",
    "uint32",
    "uint64",
    "float32",
    "float64",
    "true",
    "false",
    "nil",
    "iota",
    "len",
    "cap",
    "make",
    "new",
    "append",
    "copy",
    "delete",
    "panic",
    "recover",
    "print",
    "println",
    "close",
    "min",
    "max",
    "complex",
    "real",
    "imag",
    "clear",
    "for",
    "func",
    "type",
    "range",
    "return",
    "if",
    "else",
    "switch",
    "case",
    "default",
    "var",
    "const",
    "map",
    "struct",
    "interface",
    "chan",
    "go",
    "select",
    "package",
    "import",
    "goto",
    "break",
    "continue",
    "fallthrough",
    "defer",
];

fn reserved_rewrite(name: &str) -> String {
    if RESERVED.contains(&name) {
        format!("{name}_")
    } else {
        name.to_string()
    }
}

// ---- kernel-alias detection --------------------------------------------

/// Detect a `name = Ffi.kernel "Raw"` body — the resolved shape is
/// `Call(Var(Res::Kernel{module:"Ffi", func:"kernel"}), [Str raw])`.
///
/// Only the `Ffi` pseudo-module binds a kernel by name. This used to match
/// `func == "kernel"` from ANY module, so `Webview.kernel "Crypto_sha256"` was
/// bound like `Ffi.kernel` while the checker's `[E1011]` scan looked only at
/// `Ffi` (see `hir::FFI_PLUMBING`; the resolver now refuses that spelling).
fn detect_kernel_alias(body: &Body) -> Option<String> {
    let root = body.root?;
    if let Expr::Call(callee, args) = &body.exprs[root] {
        if args.len() == 1 {
            if let Expr::Var(Res::Kernel { module, func }) = &body.exprs[*callee] {
                if module.as_str() == "Ffi" && func.as_str() == "kernel" {
                    if let Expr::Str(raw) = &body.exprs[args[0]] {
                        return Some(raw.to_string());
                    }
                }
            }
        }
    }
    None
}

// ---- type declaration collection ---------------------------------------

/// Build a `qualifier → declaring-module-name` map for module `m`'s imports.
/// The qualifier is the explicit `as`-alias if present, else the import path's
/// final segment (the default qualifier). Only parsed-module (`Dep`) imports are
/// mapped — kernel / FFI qualifiers are resolved elsewhere in `sky_ty_to_go`.
fn import_module_map(db: &dyn SkyDb, m: base::ModuleId) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let tree = db.module_parse(m).tree();
    for imp in tree.imports() {
        let Some(path) = imp.name().map(|n| n.text()) else {
            continue;
        };
        if let ImportSource::Dep(dep) = db.classify_import(&path) {
            let modname = db.module_name(dep).to_string();
            let qual = imp
                .alias()
                .map(|t| t.text().to_string())
                .unwrap_or_else(|| path.rsplit('.').next().unwrap_or(&path).to_string());
            map.insert(qual, modname);
        }
    }
    map
}

/// Rewrite a qualified `Ty::App` name's qualifier (`Counter.Msg`, or an alias
/// `C.Msg`) to the full declaring module name (`Counter.Msg`) via `map`, keyed
/// by the type's final segment. Bare names and unmapped qualifiers pass through
/// unchanged.
fn requalify_ty(t: &Ty, map: &HashMap<String, String>) -> Ty {
    // One level per level of the tree it walks: grow the stack on demand.
    base::ensure_stack(|| match t {
        Ty::App(name, args) => {
            let args: Vec<Ty> = args.iter().map(|a| requalify_ty(a, map)).collect();
            let n = name.as_str();
            let new_name = match n.rsplit_once('.') {
                Some((qual, tail)) => match map.get(qual) {
                    Some(modname) => format!("{modname}.{tail}"),
                    None => n.to_string(),
                },
                None => n.to_string(),
            };
            Ty::App(base::Name::new(&new_name), args)
        }
        Ty::Fun(a, b) => Ty::Fun(
            Box::new(requalify_ty(a, map)),
            Box::new(requalify_ty(b, map)),
        ),
        Ty::Tuple(xs) => Ty::Tuple(xs.iter().map(|x| requalify_ty(x, map)).collect()),
        Ty::Record(fs, ext) => Ty::Record(
            fs.iter()
                .map(|(n, x)| (n.clone(), requalify_ty(x, map)))
                .collect(),
            ext.clone(),
        ),
        other => other.clone(),
    })
}

#[allow(clippy::type_complexity)]
fn collect_types(
    db: &dyn TyDb,
) -> (
    HashMap<String, Nominal>,
    HashMap<(String, String), Nominal>,
    Vec<TypeDecl>,
) {
    use syntax::ast::{self, AstNode};
    let mut nominal: HashMap<String, Nominal> = HashMap::new();
    let mut nominal_by_module: HashMap<(String, String), Nominal> = HashMap::new();
    let mut decls: Vec<TypeDecl> = Vec::new();
    // Transparent-alias expander: a record field annotated `List Point` (where
    // `type alias Point = (Float, Float)`) must expand `Point` to the tuple so the
    // struct-field decl agrees with the pre-expanded function signatures. Without
    // this the field erases to `[]any` while the param renders `[]rt.T2[…]` — the
    // same Sky type, two incompatible Go types (26/37). Routed through the
    // memoised `type_world` query so it shares the build's single world assembly.
    let world = db.type_world();
    for m in db.module_ids() {
        let mname = db.module_name(m).to_string();
        let prefix = module_prefix(&mname);
        // Per-module qualifier → declaring-module-name map, so a variant field
        // written `Counter.Msg` (or an aliased `import X as C` → `C.Msg`) can be
        // requalified to the FULL declaring module name that `nominal_by_module`
        // is keyed by. Bare (unqualified) references are untouched.
        let requal = import_module_map(db.as_sky_db(), m);
        // register a nominal under both the flat map (last-writer) and the
        // module-scoped map (never collides across modules).
        macro_rules! reg {
            ($tname:expr, $nom:expr) => {{
                let nom: Nominal = $nom;
                nominal_by_module.insert((mname.clone(), $tname.clone()), nom.clone());
                nominal.insert($tname.clone(), nom);
            }};
        }
        let tree = db.module_parse(m).tree();
        for decl in tree.decls() {
            match &decl {
                ast::Decl::Union(u) => {
                    let Some(tname) = u.name().map(|t| t.text().to_string()) else {
                        continue;
                    };
                    let mut variants: Vec<(String, Vec<Ty>)> = Vec::new();
                    let mut all_nullary = true;
                    for var in u.variants() {
                        let Some(cn) = var.name().map(|t| t.text().to_string()) else {
                            continue;
                        };
                        // Qualifier-preserving extraction + requalify to the full
                        // declaring module name, so a cross-module variant field
                        // (`CounterMsg Counter.Msg`) resolves to `Counter_Msg` in
                        // `sky_ty_to_go`, distinct from a same-module `Msg`.
                        //
                        // Then expand each alias that is not a closed record
                        // (`type alias Count = Int`), as a record alias's field
                        // types are expanded below: `Rect Count` lowers to an
                        // `int` payload, never to the `any` an unknown nominal
                        // erases to (which `Codec.auto` could not read back).
                        let resolved =
                            world.variant_arg_types_resolved(db.as_sky_db(), m, var.syntax());
                        let arg_tys: Vec<Ty> = ty::variant_arg_types_qualified(var.syntax())
                            .iter()
                            .map(|t| requalify_ty(t, &requal))
                            .enumerate()
                            .map(|(i, t)| match resolved.get(i) {
                                Some(r) => world.expand_variant_payload(&t, r, &mname),
                                None => t,
                            })
                            .collect();
                        if !arg_tys.is_empty() {
                            all_nullary = false;
                        }
                        variants.push((cn, arg_tys));
                    }
                    let go_name = format!("{prefix}_{tname}");
                    let kind = if all_nullary {
                        // Phantom opaque-handle detection: a single-variant
                        // iota enum whose sole constructor is `<Name>_OPAQUE`
                        // (stdlib convention for `Route`/`Server`/`Cookie`).
                        // Its runtime value is a kernel struct handle, so it
                        // resolves to `any` in `sky_ty_to_go` — never the `int`
                        // the placeholder decl aliases.
                        let opaque = variants.len() == 1 && variants[0].0.ends_with("_OPAQUE");
                        reg!(
                            tname,
                            Nominal {
                                go_name: go_name.clone(),
                                kind: NominalKind::Iota,
                                opaque,
                                type_arity: 0,
                            }
                        );
                        TypeDeclKind::Iota(variants.into_iter().map(|(n, _)| n).collect())
                    } else {
                        reg!(
                            tname,
                            Nominal {
                                go_name: go_name.clone(),
                                kind: NominalKind::Adt,
                                opaque: false,
                                type_arity: 0,
                            }
                        );
                        TypeDeclKind::Adt(variants)
                    };
                    decls.push(TypeDecl {
                        module_id: m,
                        name: tname,
                        module: mname.clone(),
                        go_name,
                        kind,
                    });
                }
                ast::Decl::Alias(a) => {
                    if let (Some(tname), Some(ast::Type::Record(rec))) =
                        (a.name().map(|t| t.text().to_string()), a.ty())
                    {
                        // An OPEN-ROW alias (`type alias Named a = { a | name :
                        // String }`) has NO sound closed Go representation: its row
                        // variable stands for "and any other fields". Registering it
                        // as a one-field `_R` struct makes every use coerce the
                        // caller's WIDER record DOWN to that struct, silently
                        // dropping the row-carried fields (`{name,age,city}` → only
                        // `name` survives; `age`/`city` re-widen to zero values — a
                        // compiles-but-lies soundness break). Skip registration: a
                        // named open-row alias then falls to `app_to_go`'s
                        // unknown-nominal → `GoTy::Any` branch and reflects over its
                        // fields, exactly like the INLINE `{ ρ | … }` open row that
                        // is already handled correctly. A CLOSED record alias
                        // (`type alias Person = { name, age }`, no RowVar) keeps its
                        // concrete struct — its uses are byte-identical to before.
                        let is_open_row = rec
                            .syntax()
                            .children()
                            .any(|c| c.kind() == syntax::SyntaxKind::RowVar);
                        if is_open_row {
                            continue;
                        }
                        // Expand field types in the DECLARING module's view, so a
                        // bare field-type name (`messages : List Message`) resolves
                        // to THIS module's own `Message` alias, not a same-named
                        // stdlib alias sitting in the bare first-writer-wins table
                        // (e.g. `Std.Ai.Provider.Message` when Std.Ai is in the
                        // compile set) — the silent `{author,body}` → `{role,content}`
                        // substitution that mislabels the emitted Go struct field.
                        //
                        // The field types are first resolved through HIR in this
                        // module's scope, so an `exposing`-imported project type
                        // (`import Domain exposing (..)` → `Message`) arrives as
                        // its module-qualified key (`Domain.Message`). The own-
                        // module lookup alone covered only a type declared HERE;
                        // an imported one still fell to the bare table and took
                        // the stdlib record, and the alias's constructor then
                        // converted every value to it, zeroing each field (a
                        // Sky.Spa `LoadResp { messages : List Message }` history
                        // decoded to rows with no author and no text).
                        let fields: Vec<(String, Ty)> = world
                            .record_alias_fields_resolved(db.as_sky_db(), m, a.syntax())
                            .into_iter()
                            .map(|(n, t)| (n, world.expand_ty_in_module(&t, &mname)))
                            .collect();
                        let go_name = format!("{prefix}_{tname}_R");
                        // The alias's DISTINCT non-`"any"` type-param vars, in
                        // first-appearance order across the field types → the Go
                        // generic arity (`Cfg_R[T1, …]`). `"any"` is the
                        // per-occurrence wildcard floor, never a real param.
                        let type_arity = record_type_params(&fields).len();
                        reg!(
                            tname,
                            Nominal {
                                go_name: go_name.clone(),
                                kind: NominalKind::Record,
                                opaque: false,
                                type_arity,
                            }
                        );
                        decls.push(TypeDecl {
                            module_id: m,
                            name: tname,
                            module: mname.clone(),
                            go_name,
                            kind: TypeDeclKind::Record(fields),
                        });
                    }
                }
                _ => {}
            }
        }
    }
    (nominal, nominal_by_module, decls)
}

/// Arity of a BUILTIN constructor (`Just`, `Ok`, `Err`, `Nothing`, …). These are
/// interned under the synthetic `BUILTIN_MOD`, not the per-module `ctor_arity`
/// map, so a bare VALUE reference to one (`JsonDec.map Just dec` — the ctor as a
/// first-class function) fell through `ctor_arity_pinned`'s map lookup to the old
/// `unwrap_or(0)` default and emitted a zero-arg call `rt.Just()` → "not enough
/// arguments in call to rt.Just". The arity-1 builtins must eta-expand into a
/// closure of the right arity instead. `Nothing` / `True` / `False` are genuinely
/// nullary and correctly stay 0 (their value path emits `rt.Nothing[T]()`).
fn builtin_ctor_arity(cname: &str) -> usize {
    match cname {
        "Just" | "Ok" | "Err" => 1,
        _ => 0,
    }
}

/// The DISTINCT non-`"any"` type-param vars of a record alias's field types, in
/// first-appearance order (the Go generic param order `T1, T2, …`). `"any"` is
/// the per-occurrence wildcard floor (`ty::is_polymorphic`), never a real
/// generic parameter — a `{ onPress : msg, blob : any }` alias has arity 1.
/// Stdlib records whose canonical representation IS a runtime struct with
/// byte-identical fields, keyed by emitted Go name → the `rt` type to alias.
/// Emitting `type <go_name> = <rt.Type>` (a transparent Go alias) lets a value
/// the runtime kernel already produces as the `rt` type narrow to the emitted
/// type by a reflection-free `v.(rt.Type)` assertion, avoiding the reflect
/// `ConvertibleTo` the distinct-struct form forces (unimplemented under
/// TinyGo). Extend only when the runtime struct's fields match the record's
/// exactly (name + Go type); a mismatch would make the alias unsound.
fn runtime_backed_record(go_name: &str) -> Option<&'static str> {
    match go_name {
        // rt.HttpResponse { Status int; Body string; Headers map[string]string }
        "Sky_Core_Http_HttpResponse_R" => Some("rt.HttpResponse"),
        // rt.NativeCoords { Lat float64; Lng float64; Accuracy float64 }
        "Std_Native_Coords_R" => Some("rt.NativeCoords"),
        // rt.ShareContent { Title string; Text string; Url string }
        "Std_Native_ShareContent_R" => Some("rt.ShareContent"),
        // rt.BatteryStatus { Charging bool; Level float64 }
        "Std_Native_BatteryStatus_R" => Some("rt.BatteryStatus"),
        // rt.PickedFile { Name string; Mime string; DataUrl string }
        "Std_Native_PickedFile_R" => Some("rt.PickedFile"),
        _ => None,
    }
}

fn record_type_params(fields: &[(String, Ty)]) -> Vec<Name> {
    let mut out: Vec<Name> = Vec::new();
    for (_, t) in fields {
        for v in t.free_vars() {
            if v.as_str() != "any" && !out.contains(&v) {
                out.push(v);
            }
        }
    }
    out
}

/// Emit a type declaration's Go items; return the further Go type names its
/// fields/variants reference (for BFS reachability).
fn emit_type_decl(
    decl: &TypeDecl,
    env: &TypeEnv,
    sealed_unions: &HashSet<String>,
    trusted_builtin_modules: &HashSet<ModuleId>,
) -> (Vec<GoItem>, Vec<String>) {
    let mut more: Vec<String> = Vec::new();
    // Resolve declared field / constructor-payload types AS THE DECLARING MODULE,
    // so a bare name that also exists in another module prefers this module's own
    // declaration (via `nominal_by_module`) — matching how function bodies lower.
    let mut collect = |t: &Ty| {
        let gt = sky_ty_to_go_in(t, env, Some(decl.module.as_str()));
        collect_named(&gt, &mut more);
        gt
    };
    let parent = format!("{}.{}", decl.module, decl.name);
    let builtin = trusted_builtin_modules.contains(&decl.module_id)
        && matches!(
            parent.as_str(),
            "Std.Decimal.Decimal"
                | "Std.Money.Money"
                | "Std.Money.Currency"
                // Std.I18n's stored values: Codec.auto, the Sky.Spa wire and a
                // saved model read them by this owner (rt/codec_i18n.go).
                | "Std.I18n.Text"
                | "Std.I18n.Locale"
        );
    let owner = base::go_string_literal(&format!(
        "{}:{parent}",
        if builtin { "builtin" } else { "sky" }
    ));
    match &decl.kind {
        TypeDeclKind::Iota(variants) => (
            vec![GoItem::Type(
                decl.go_name.clone(),
                GoTypeDef::IotaEnum(variants.clone()),
            )],
            more,
        ),
        TypeDeclKind::Record(fields) => {
            // Type-param vars → generic Go params `T1, T2, …` (Phase 2 typed-Go
            // ceiling). arity 0 keeps the exact non-generic emission (byte-
            // identical to the M4 baseline for every concrete record).
            let param_vars = record_type_params(fields);
            let param_map: HashMap<Name, GoTy> = param_vars
                .iter()
                .enumerate()
                .map(|(i, v)| (v.clone(), GoTy::TyVar(format!("T{}", i + 1))))
                .collect();
            // Field Go types: a type-param field renders as its `Ti`; every
            // other field renders normally (and drives reachability via
            // `collect`). Sharing `sky_ty_to_go_params` with the use sites keeps
            // the decl and every instantiation in exact agreement.
            let go_fields: Vec<(String, GoTy)> = fields
                .iter()
                .map(|(n, t)| {
                    let gt = sky_ty_to_go_params(t, env, Some(decl.module.as_str()), &param_map);
                    collect_named(&gt, &mut more);
                    (capitalize(n), gt)
                })
                .collect();

            if param_vars.is_empty() {
                // ---- non-generic (baseline, byte-identical) ----
                let ctor_name = decl.go_name.trim_end_matches("_R").to_string();
                let params: Vec<String> = go_fields
                    .iter()
                    .enumerate()
                    .map(|(i, (_, t))| format!("p{i} {}", render_goty(t)))
                    .collect();
                let assigns: Vec<String> = go_fields
                    .iter()
                    .enumerate()
                    .map(|(i, (f, _))| format!("{f}: p{i}"))
                    .collect();
                // A record whose canonical representation IS a runtime struct
                // with identical fields (e.g. Sky.Core.Http.HttpResponse →
                // rt.HttpResponse): emit a transparent Go alias so a value the
                // runtime kernel produces as the `rt` type (Http_get returns
                // `rt.HttpResponse`) narrows to the emitted type by a
                // reflection-free `v.(rt.HttpResponse)` assertion. The distinct-
                // struct form forces reflect `ConvertibleTo`, which TinyGo
                // cannot run (the Sky.Spa/wasm client panics). The ctor + gob
                // registration stay identical — the alias is transparent, so
                // building/registering by field name is unchanged.
                if let Some(rt_ty) = runtime_backed_record(&decl.go_name) {
                    let items = vec![
                        GoItem::Type(
                            decl.go_name.clone(),
                            GoTypeDef::RuntimeAlias(rt_ty.to_string()),
                        ),
                        GoItem::Raw(format!(
                            "func init() {{ rt.RegisterGobType({}{{}}) }}",
                            decl.go_name
                        )),
                        GoItem::Raw(format!(
                            "func {ctor_name}({}) {} {{ return {}{{{}}} }}",
                            params.join(", "),
                            decl.go_name,
                            decl.go_name,
                            assigns.join(", ")
                        )),
                    ];
                    return (items, more);
                }
                // The struct's field types keep each Dict's key type for the
                // declared `sky:` tag (`ir::declared_ty`); the Go types render
                // the same (`rt.SkyDict[V]`).
                let declared_fields: Vec<(String, GoTy)> = fields
                    .iter()
                    .map(|(n, t)| {
                        let gt = crate::goty::with_dict_keys(|| {
                            sky_ty_to_go_params(t, env, Some(decl.module.as_str()), &param_map)
                        });
                        (capitalize(n), gt)
                    })
                    .collect();
                let mut items = vec![GoItem::Type(
                    decl.go_name.clone(),
                    GoTypeDef::Struct(declared_fields),
                )];
                items.push(GoItem::Raw(format!(
                    "func init() {{ rt.RegisterGobType({}{{}}) }}",
                    decl.go_name
                )));
                items.push(GoItem::Raw(format!(
                    "func {ctor_name}({}) {} {{ return {}{{{}}} }}",
                    params.join(", "),
                    decl.go_name,
                    decl.go_name,
                    assigns.join(", ")
                )));
                return (items, more);
            }

            // ---- generic (`Cfg_R[T1 any, …]`) ----
            // `<T1 any, T2 any, …>` clause + `[T1, T2, …]` arg list + the
            // gob-registrable `[any, …]` concrete instantiation (gob can't
            // register a generic type; the wire boundary re-enters as `any` and
            // is `rt.Coerce`d — the established §8.2 pattern).
            let clause: String = (0..param_vars.len())
                .map(|i| format!("T{} any", i + 1))
                .collect::<Vec<_>>()
                .join(", ");
            let arglist: String = (0..param_vars.len())
                .map(|i| format!("T{}", i + 1))
                .collect::<Vec<_>>()
                .join(", ");
            let anylist: String = std::iter::repeat("any")
                .take(param_vars.len())
                .collect::<Vec<_>>()
                .join(", ");
            let struct_fields: String = go_fields
                .iter()
                .map(|(f, t)| format!("{f} {}", render_goty(t)))
                .collect::<Vec<_>>()
                .join("; ");
            let mut items = vec![GoItem::Raw(format!(
                "type {}[{clause}] struct {{ {struct_fields} }}",
                decl.go_name
            ))];
            items.push(GoItem::Raw(format!(
                "func init() {{ rt.RegisterGobType({}[{anylist}]{{}}) }}",
                decl.go_name
            )));
            let ctor_name = decl.go_name.trim_end_matches("_R").to_string();
            let params: Vec<String> = go_fields
                .iter()
                .enumerate()
                .map(|(i, (_, t))| format!("p{i} {}", render_goty(t)))
                .collect();
            let assigns: Vec<String> = go_fields
                .iter()
                .enumerate()
                .map(|(i, (f, _))| format!("{f}: p{i}"))
                .collect();
            items.push(GoItem::Raw(format!(
                "func {ctor_name}[{clause}]({}) {}[{arglist}] {{ return {}[{arglist}]{{{}}} }}",
                params.join(", "),
                decl.go_name,
                decl.go_name,
                assigns.join(", ")
            )));
            (items, more)
        }
        TypeDeclKind::Adt(variants) if sealed_unions.contains(&decl.go_name) => {
            // Sealed-interface emission: `type Name interface {…}` + one typed
            // `Name_<Ctor>_V` struct per variant, typed constructors returning the
            // interface, and an init() block registering the tag, the gob type
            // (unconditionally — the session-store value-walker misses absent
            // variants), and the wire JSON factory.
            let mut variant_defs: Vec<(String, usize, Vec<GoTy>)> = Vec::new();
            let mut items: Vec<GoItem> = Vec::new();
            let mut reg = format!(
                "func init() {{ rt.RegisterAdtOwner(\"main.{}\", \"{}\", {owner}); ",
                decl.go_name, decl.go_name
            );
            for (i, (cn, args)) in variants.iter().enumerate() {
                let ftys: Vec<GoTy> = args.iter().map(&mut collect).collect();
                let vstruct = format!("{}_{}_V", decl.go_name, cn);
                // The payload types keep each Dict's key type for the declared
                // `sky:` tag, as a record's fields do.
                let declared_ftys: Vec<GoTy> = args
                    .iter()
                    .map(|t| {
                        crate::goty::with_dict_keys(|| {
                            sky_ty_to_go_in(t, env, Some(decl.module.as_str()))
                        })
                    })
                    .collect();
                variant_defs.push((cn.clone(), i, declared_ftys));
                // typed constructor → returns the sealed interface (struct auto-boxes).
                let params: Vec<String> = ftys
                    .iter()
                    .enumerate()
                    .map(|(j, t)| format!("v{j} {}", render_goty(t)))
                    .collect();
                let assigns: Vec<String> = (0..args.len()).map(|j| format!("V{j}: v{j}")).collect();
                items.push(GoItem::Raw(format!(
                    "func {}_{}({}) {} {{ return {}{{{}}} }}",
                    decl.go_name,
                    cn,
                    params.join(", "),
                    decl.go_name,
                    vstruct,
                    assigns.join(", ")
                )));
                // Both registries are keyed by (OWNING ADT, ctor), never by the
                // bare ctor name: constructor names are not unique across a
                // program (`AlignLeft` is in both `Std.Ui.HAlign` and
                // `Std.Css.TextAlign`, see the `ctor_in_union` note above), and
                // the wire-dispatch path resolves a CLIENT-SUPPLIED string
                // against them (runtime-go/rt/adt_variant_factory.go).
                //
                // The ADT is named PACKAGE-QUALIFIED — `main.State_Msg`, not
                // `State_Msg` — because the Go type name alone is not unique
                // either. `rt/console_app` is a second Go package in every
                // binary, compiled from `sky-bundled/console/src/State.sky`,
                // so its Msg is also `State_Msg`; a user app whose own module
                // is `State.sky` collides with it (examples 12/13/16 do).
                // `main.` mirrors the single hardcoded package clause in
                // codegen/src/lib.rs, and the qualified form is exactly Go's
                // own `reflect.Type.String()`, which is what the runtime
                // compares it against (live.go, msgAdtFromUpdate).
                reg.push_str(&format!(
                    "rt.RegisterAdtTag(\"main.{}\", \"{cn}\", {i}); ",
                    decl.go_name
                ));
                reg.push_str(&format!(
                    "rt.RegisterMsgVariant(\"{}\", \"{cn}\", {i}, {}); ",
                    decl.go_name,
                    args.len()
                ));
                reg.push_str(&format!("rt.GobRegister({vstruct}{{}}); "));
                // wire JSON factory: decode each raw arg into its typed field.
                let mut fbody = String::new();
                for (j, t) in ftys.iter().enumerate() {
                    fbody.push_str(&format!(
                        "var v{j} {}; if len(raw) >= {} {{ _ = rt.JsonUnmarshal(raw[{j}], &v{j}) }}; ",
                        render_goty(t),
                        j + 1
                    ));
                }
                let fassigns: Vec<String> =
                    (0..args.len()).map(|j| format!("V{j}: v{j}")).collect();
                reg.push_str(&format!(
                    "rt.RegisterAdtVariant(\"main.{}\", \"{cn}\", func(raw []rt.JsonRawMessage) any {{ {fbody}return {vstruct}{{{}}} }}); ",
                    decl.go_name,
                    fassigns.join(", ")
                ));
            }
            reg.push('}');
            items.insert(
                0,
                GoItem::Type(decl.go_name.clone(), GoTypeDef::SealedIface(variant_defs)),
            );
            items.push(GoItem::Raw(reg));
            (items, more)
        }
        TypeDeclKind::Adt(variants) => {
            let mut payload_tys: Vec<GoTy> = Vec::new();
            let mut items: Vec<GoItem> = Vec::new();
            let mut reg = format!(
                "func init() {{ rt.RegisterAdtOwner(\"main.{}\", \"{}\", {owner}); ",
                decl.go_name, decl.go_name
            );
            for (i, (cn, args)) in variants.iter().enumerate() {
                // ADT payloads are stored in the untyped `Fields []any` bag, so
                // the constructor params are `any` — call sites pass already-
                // widened args (a typed param would force each caller to narrow
                // to the exact variant arg type, e.g. `Claims []T2` fed a
                // `rt.Concat` result of type `any`). `collect(t)` still runs for
                // its reachability side effect on the arg types.
                // The payload's Go type is also kept for the boot gob list:
                // the value sits in `Fields []any`, behind an interface.
                let params: Vec<String> = args
                    .iter()
                    .enumerate()
                    .map(|(j, t)| {
                        payload_tys.push(collect(t));
                        format!("v{j} any")
                    })
                    .collect();
                let fields: Vec<String> = (0..args.len()).map(|j| format!("v{j}")).collect();
                // constructor
                items.push(GoItem::Raw(format!(
                    "func {}_{}({}) {} {{ return {}{{SkyOwner: {owner}, Tag: {i}, SkyName: \"{cn}\", Fields: []any{{{}}}}} }}",
                    decl.go_name,
                    cn,
                    params.join(", "),
                    decl.go_name,
                    decl.go_name,
                    fields.join(", ")
                )));
                // Keyed by (package-qualified OWNING ADT, ctor) — see the
                // sealed-union branch above for why the package matters.
                reg.push_str(&format!(
                    "rt.RegisterAdtTag(\"main.{}\", \"{cn}\", {i}); ",
                    decl.go_name
                ));
                reg.push_str(&format!(
                    "rt.RegisterMsgVariant(\"{}\", \"{cn}\", {i}, {}); ",
                    decl.go_name,
                    args.len()
                ));
            }
            reg.push('}');
            items.push(GoItem::Raw(reg));
            items.insert(
                0,
                GoItem::Type(decl.go_name.clone(), GoTypeDef::AdtAlias(payload_tys)),
            );
            (items, more)
        }
    }
}

fn collect_named(t: &GoTy, out: &mut Vec<String>) {
    // One level per level of the tree it walks: grow the stack on demand.
    base::ensure_stack(|| match t {
        GoTy::Named(n, args) => {
            if !n.starts_with("rt.") {
                out.push(n.clone());
            }
            for a in args {
                collect_named(a, out);
            }
        }
        GoTy::Slice(e) => collect_named(e, out),
        GoTy::Map(k, v) => {
            collect_named(k, out);
            collect_named(v, out);
        }
        GoTy::Func(ps, r) => {
            for p in ps {
                collect_named(p, out);
            }
            collect_named(r, out);
        }
        GoTy::Tuple(xs) => {
            for x in xs {
                collect_named(x, out);
            }
        }
        GoTy::Struct(fs) => {
            for (_, ft) in fs {
                collect_named(ft, out);
            }
        }
        _ => {}
    })
}

fn capitalize(s: &str) -> String {
    let mut cs = s.chars();
    match cs.next() {
        Some(c) => c.to_uppercase().collect::<String>() + cs.as_str(),
        None => String::new(),
    }
}

/// Whether an ADT union (by its Go name) is a candidate for sealed-interface
/// emission — an app-module (non-stdlib) ADT.
///
/// STDLIB ADTs are kept on the bag: the runtime itself constructs many of them
/// directly as `rt.SkyADT` values (`Sky.Core.Error`, `Std.Money`, `Std.Ui`
/// attributes, `Std.Db` SqlField, retry policies, …) and `rt.SkyADT` does NOT
/// implement the `SkyVariant` interface — flipping those to interfaces would make
/// rt-produced values fail the user-side variant type-assert. USER (app-module)
/// ADTs are only ever constructed by the emitted typed constructor and consumed
/// by emitted pattern matches + the sealed-aware runtime paths (session-store gob
/// via `GobRegister`, wire dispatch via `RegisterAdtVariant`, `HtmlToVNode` /
/// msg-logging via `unwrapADTShape`/`SkyVariant`), so they migrate cleanly.
///
/// The final sealing decision (see `sealed_unions`) further requires every
/// variant field type to resolve unambiguously — a qualified cross-module type
/// reference (`Counter.Msg`) drops its qualifier at `ast_type_to_ty`, so an
/// ambiguous name can't be pinned to the right Go type.
fn should_seal_prefix(go_name: &str) -> bool {
    !(go_name.starts_with("Sky_Core_")
        || go_name.starts_with("Std_")
        || go_name.starts_with("Sky_Http_"))
}

/// Lower a Sky `Char` literal / pattern (`'a'`) to a Go rune value `rune(<cp>)`.
/// `Char` maps to Go `rune` (`Prim::Rune`), so a char must NOT lower to a string
/// literal — a case subject `c : Char` is a `rune`, and `rune == "a"` fails
/// `go build` (mismatched types). Emitting `rune(<codepoint>)` also boxes as
/// `int32` in an `any` slot, matching the runtime's `firstRune` / `String_toList`
/// rune representation. `s` is the DECODED char (escapes already resolved), so
/// the first `char`'s Unicode scalar is the codepoint.
fn rune_lit(s: &str) -> GoExpr {
    let cp = s.chars().next().map(|c| c as i64).unwrap_or(0);
    GoExpr::new(
        GoExprKind::Call(
            Box::new(GoExpr::new(
                GoExprKind::Ident("rune".into()),
                GoTy::Bare(Prim::Rune),
            )),
            vec![GoExpr::new(GoExprKind::IntLit(cp), GoTy::Bare(Prim::Int))],
        ),
        GoTy::Bare(Prim::Rune),
    )
}

/// Whether a Sky type references any nominal name that is declared in more than
/// one module (`ambiguous`) — structurally, at any depth. Such a reference can't
/// be resolved to a single Go type after the qualifier is dropped, so a union
/// carrying it as a variant field is NOT sealed.
fn ty_refs_ambiguous(t: &Ty, ambiguous: &HashSet<String>, declares: &dyn Fn(&str) -> bool) -> bool {
    // One level per level of the tree it walks: grow the stack on demand.
    base::ensure_stack(|| {
        let rec = |x: &Ty| ty_refs_ambiguous(x, ambiguous, declares);
        match t {
            Ty::App(n, args) => {
                // Compare the BARE head. `ambiguous` holds bare names, while a
                // reference can arrive module-qualified — from
                // `ast_type_to_ty_qualified` (always could) and now from the checker
                // for unions too. Comparing the full name would silently make this
                // set inert and seal the very unions the floor exists to protect.
                //
                // A BARE reference to a type the DECLARING module itself declares is
                // not ambiguous: the variant field is resolved with that module as
                // `cur_mod` (`emit_type_decl`, `ctor_field_gotys`), which prefers the
                // module's own declaration, exactly as its function bodies do. Without
                // this, any same-named type ANYWHERE in the program unsealed the union:
                // `Std.Ai.Train`'s `Snapshot` put `examples/18-job-queue`'s `Msg`
                // (`HistoryLoaded (Result Error (List Snapshot))`, its own `Snapshot`)
                // back on the `rt.SkyADT` bag, three new narrowings in `update`.
                let base = ty::nominal::base(n.as_str());
                let bare_local = n.as_str() == base && declares(base);
                (ambiguous.contains(base) && !bare_local) || args.iter().any(rec)
            }
            Ty::Fun(a, b) => rec(a) || rec(b),
            Ty::Tuple(xs) => xs.iter().any(rec),
            Ty::Record(fs, _) => fs.iter().any(|(_, x)| rec(x)),
            _ => false,
        }
    })
}

// ---- per-def lowering context ------------------------------------------

// determinism (L4): every `HashMap`/`HashSet` field below (both the shared `&'a`
// lookup tables and the per-def scratch maps `local_names` / `local_tys` /
// `used_types`) is consulted lookup-only — `.get()` / `.contains` / `.insert`.
// None is ITERATED into emitted Go, GoIR order, or diagnostics: emission order is
// driven by `defs` (a `BTreeMap`), the `discovered` Vec, and the sorted
// `tqueue` / `type_items`. `used_types` is drained only via a set-union that a
// later `.sort()` re-orders. So `HashMap` is sound here despite randomized order.
struct Ctx<'a> {
    view_memo_sites: Option<&'a Vec<view_memo::Site>>,
    view_memo_regions: usize,
    trusted_auto_codec: Option<(DefId, DefId)>,
    /// `(auto, autoCamel)` roots of the generated codecs (see LowerConfig).
    auto_codec_roots: Option<(DefId, DefId)>,
    /// Witness Go types seen at root call sites: `(type, snake)`.
    auto_codec_sites: Vec<(GoTy, bool)>,
    db: &'a dyn SkyDb,
    defs: &'a BTreeMap<DefId, DefEntry>,
    kernel_alias: &'a HashMap<DefId, String>,
    /// kernel-alias def → its DECLARED Sky signature arrow-count, present ONLY
    /// for aliases backed by a VARIADIC runtime symbol (see
    /// `LowerConfig.variadic_kernels`). For those the Go-source param scan
    /// mis-counts the currying arity; the sig is the authority. Non-variadic
    /// aliases are absent here and fall back to the Go scan in the call arm —
    /// which is authoritative and, for a `Handler`-returning alias like
    /// `withCors`, the only correct source (the curried sig over-counts).
    kernel_alias_arity: &'a HashMap<DefId, usize>,
    env: &'a TypeEnv,
    record_fields: &'a RecordFields<'a>,
    ctor_owner: &'a HashMap<String, (String, NominalKind)>,
    ctor_tag: &'a HashMap<String, usize>,
    ctor_arity: &'a HashMap<String, usize>,
    ctor_in_union: &'a HashMap<(String, String), (NominalKind, usize)>,
    ctor_arity_in_union: &'a HashMap<(String, String), usize>,
    /// (owning Go type, ctor) → variant payload Go-types. Present for ADT ctors.
    ctor_field_gotys: &'a HashMap<(String, String), Vec<GoTy>>,
    /// Go names of ADT unions emitted as sealed interfaces (typed variant dispatch).
    sealed_unions: &'a HashSet<String>,
    def_param_tys: &'a ParamTypes<'a>,
    def_result_tys: &'a ResultTypes<'a>,
    /// Whole-program: the freeze-unsafe effect (fresh-value / mutable-store read)
    /// reachable from each def's body. The memoised-CAF lint uses it to catch a
    /// LAUNDERED effect the direct-kernel scan misses.
    def_effect: &'a HashMap<DefId, EffectKind>,
    body: &'a Body,
    types: &'a BodyTypes,
    /// Logical effect classification only; never used to choose a Go representation.
    task_discards: &'a BTreeSet<ExprId>,
    numeric: &'a ty::numeric::NumericElaboration,
    numeric_scope: Vec<ty::numeric::NumericBinder>,
    local_names: HashMap<LocalId, String>,
    /// The *declared* Go type of each bound local (params from the sig,
    /// let-bindings from the RHS). A local reference uses this rather than the
    /// caller's "expected" slot type, so e.g. a `RetryPolicy_R` param stays
    /// nominal instead of collapsing to a body-inferred subset record.
    local_tys: HashMap<LocalId, GoTy>,
    local_counter: u32,
    /// Set by `ctor_call` for exactly the argument of a builtin container ctor
    /// (`Just`/`Ok`/`Err`) whose element slot is an anonymous struct; taken by
    /// the next `lower_expr_at` (that argument). C-8: only there does a
    /// func-field record literal need to be BUILT at the slot's struct — the
    /// container is monomorphised to the struct, so the all-`any` literal can
    /// not be bridged. Everywhere else the literal keeps its all-`any` form and
    /// the ordinary `coerce_if_needed` bridge, byte-identical (coerce-floor).
    container_record_slot: bool,
    /// Set by `lower_expr_at` when it adopted the container slot for a record
    /// literal; taken by the `lower_record` of that same node.
    record_at_slot: bool,
    discovered: Vec<DefId>,
    used_types: HashSet<String>,
    warnings: Vec<LowerDiag>,
    /// Hard lowering errors (see [`LowerOutput::errors`]).
    errors: Vec<LowerDiag>,
    /// The name span of the top-level def being lowered (the fallback location
    /// of a diagnostic raised outside any expression).
    def_span: Option<base::Span>,
    /// The span of the innermost expression `lower_expr` is lowering, so a
    /// diagnostic raised while lowering it points at it.
    cur_span: Option<base::Span>,
    /// The pinned FFI surface (read-only) + the modules actually called here.
    ffi: &'a FfiTable,
    ffi_used: BTreeSet<String>,
    /// Runtime kernel arities (`rt.<Name>` sans prefix → param count) — the
    /// authoritative arity for the partial-kernel eta-expansion decision.
    kernel_arity: &'a BTreeMap<String, usize>,
    /// Runtime kernel symbols whose Go func is VARIADIC (`func F(a any, rest
    /// ...any)`), keyed sans `rt.` prefix. A variadic symbol has no fixed arity,
    /// so the over-application reject below must not fire on one.
    variadic_kernels: &'a std::collections::BTreeSet<String>,
    /// The module the def currently being lowered belongs to — disambiguates a
    /// nominal type name (`Msg`/`Model`) declared in more than one module.
    cur_module: String,
    /// The Go element type of the list a HIGHER-ORDER combinator closure is being
    /// applied to (`List.map (\x -> …) xs` → element type of `xs`), set while the
    /// closure arg is lowered. A closure param whose body-inferred type collapsed to
    /// an anonymous subset `struct{…}` is pinned to this instead — the honest
    /// runtime element (a nominal `_R`, or `any` for an erased list). `None`
    /// outside a combinator-closure arg. See `lower_lambda` + `lower_call`.
    closure_elem: Option<GoTy>,
    /// Which params of that combinator closure stand at the list ELEMENT, read
    /// from the solved Sky types (`closure_elem_positions`). `closure_elem` pins
    /// only these. `None` when the types cannot tell, and then the pin falls back
    /// to the first anonymous-struct param.
    ///
    /// Without it the pin went to the first anonymous-struct param whatever its
    /// position. In `List.foldl (\it acc -> …) { entries = [], … } items` over a
    /// list of NAMED records, `it` is the named record (not a `struct{…}`), so the
    /// pin skipped it and narrowed the accumulator `acc` to the element's record:
    /// `sky check` passed and `go build` failed (`v.Entries undefined (type
    /// Main_Item_R …)`).
    closure_elem_at: Option<Vec<bool>>,
    /// The erased Go function type of the CURRENT def when it is a
    /// row-polymorphic lambda CAF (`caf_lambda_row_poly_ty`). The root lambda is
    /// lowered against it instead of its own (colliding-nominal) inferred type,
    /// so its record params take the reflective `any` path. `None` otherwise.
    caf_lambda_ty: Option<GoTy>,
    /// The `DefId` of the def currently being lowered — identifies self-calls
    /// for the tail-call optimiser.
    cur_def: DefId,
    /// `goty` of a recorded type, by its reference into `types`, with the
    /// nominal names it registered in `used_types`. `types`, `env` and
    /// `cur_module` are fixed for a `Ctx`'s life, and `goty` at the top level is
    /// a pure function of the type, the env and the module (its context-tainted
    /// record-guard results are never produced at the top level, where no record
    /// is mid-resolution), so a hit is exactly what a fresh call returns.
    /// Expressions of one def share few distinct types: this turns "goty per
    /// expression" (an owned rebuild plus a walk of the whole type each time)
    /// into "goty per distinct type".
    goty_memo: HashMap<ty::tytable::TyRef, (GoTy, Vec<String>)>,
    /// The per-node memo `sky_ty_ref_to_go_with` fills while serving
    /// `goty_memo` misses (children of the types asked for, shared across
    /// them). Record nodes are in `go_memo`, for the whole lowering.
    goty_ref_memo: HashMap<ty::tytable::TyRef, GoTy>,
    /// The Go types of the lowering, memoised for every def: the record
    /// nodes of a body table, the spine leaves, and each def slot, against a
    /// module (#350 C4). A hit is exactly what a fresh `goty` returns: at the
    /// top level no record is mid-resolution, so the Go type is a pure
    /// function of the type, the env and the module.
    go_memo: &'a GoMemo,
    /// Set while lowering a tail-recursive def body in the TCO statement path.
    /// `Some` iff the enclosing def qualified for TCO (see `is_tail_recursive`);
    /// a saturated self-call reached in tail position under this context becomes
    /// a param-reassignment + `continue` instead of a recursive Go call.
    tco: Option<TcoCtx>,
    /// The Go accessor name of the entry module's `config` binding (e.g.
    /// `Main_config`), when one exists. Read ONLY by `lower_main`, which emits
    /// `rt.ApplyConfig(<name>())` as the first statement of `main` so the
    /// `Sky.Config` value is applied — seed-aware — before the runtime reads
    /// anything. `None` for a program with no `config` binding, which keeps its
    /// emitted `main` byte-identical to before this feature.
    apply_config: Option<String>,
    /// `(slot, Go name)` of each Std.Ai device slot `main` registers.
    device_regs: Vec<(String, String)>,
    /// A coverage build (`LowerConfig::coverage`): record points + markers.
    coverage: bool,
    /// The coverage points this def recorded (`crate::coverage`).
    cov_points: Vec<crate::coverage::CovPoint>,
    /// The program-wide id of this def's first point: ids stay unique across
    /// the defs, which are lowered one `Ctx` at a time.
    cov_base: usize,
    /// The generic signature table (#229, `generic_sig`): the defs that may
    /// be emitted as a Go generic.
    generic_sigs: &'a generic_sig::GenericSigs,
    /// Each asked def's verdict, decided once for the whole lowering
    /// (`Ctx::generic_verdict`).
    generic_verdicts: &'a std::cell::RefCell<HashMap<DefId, generic_sig::Verdict>>,
    /// The generic signature of THIS def when it is lowered as a Go generic:
    /// its own body variables then map to its type parameters.
    generic: Option<&'a generic_sig::GenericSig>,
    /// Set by the B3 check: the generic body narrows or widens a
    /// type-parameter value, so the def is lowered erased.
    generic_refused: bool,
    /// Set when deciding this def asked another def still being decided (a
    /// mutual recursion): the def is then lowered erased.
    generic_cycle: bool,
}

/// The tail-call-optimisation context for one def. Present only while the def's
/// body is lowered through the statement-path tail-walk (`lower_tail_stmts`).
#[derive(Clone)]
struct TcoCtx {
    /// The function whose saturated tail self-calls become `continue` jumps:
    /// a top-level def, or a `let`-bound local function.
    def: TcoTarget,
    /// The numeric evidence parameters the function takes before its value
    /// params (`ty::numeric`): a tail jump reassigns them from the call's
    /// evidence. `Top` for a top-level def, `Local(binder)` for a local one.
    numeric: (ty::numeric::NumericBinder, usize),
    /// Value-param count — a call must be saturated (`args.len() == arity`) to
    /// be a tail jump; anything else is a value capture / partial application
    /// and stays a normal call.
    arity: usize,
    /// The emitted Go signature params `(name, go-type)`, in order. The jump
    /// reassigns each from the corresponding call arg (coerced to the param's
    /// Go type via the same path `lower_call` uses). A `_` name is an unused
    /// param — its arg is dropped (Go forbids assigning to `_`). For a group
    /// loop (`group` non-empty) every member's params, in member order: the
    /// loop's variables, which a closure made inside it must freeze.
    params: Vec<(String, GoTy)>,
    /// The members of a group of mutually tail-calling `let` functions that
    /// share this loop (#467, `lower/tail_group.rs`). Empty for a loop of one
    /// function. A tail call to any member reassigns that member's params,
    /// sets `tag` to its index and continues.
    group: Vec<TcoMember>,
    /// The loop variable naming the group member that runs next.
    tag: Option<String>,
}

/// One member of a group loop (see [`TcoCtx::group`]).
#[derive(Clone)]
struct TcoMember {
    lid: LocalId,
    numeric: (ty::numeric::NumericBinder, usize),
    params: Vec<(String, GoTy)>,
}

/// The function a tail-call loop is built for. A `let`-bound function is a
/// `Res::Local` reference in its own body, a top-level def a `Res::Def` one;
/// both become the same `for {}` loop (Elm compiles both to a loop).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TcoTarget {
    Def(DefId),
    Local(LocalId),
}

impl<'a> Ctx<'a> {
    fn goty(&mut self, t: &Ty) -> GoTy {
        let m = self.cur_module.clone();
        self.goty_in(t, &m)
    }

    /// `goty` of a type from THIS def's own body table. In a generic def its
    /// own variables map to its type parameters (`T1`, …). The mapping has
    /// type parameters, so it bypasses every shared memo (`go_memo`, the
    /// env's `goty_cache`): a `T1` never reaches another def (B2).
    fn goty_own(&mut self, t: &Ty) -> GoTy {
        match self.generic {
            None => self.goty(t),
            Some(g) => {
                let m = self.cur_module.clone();
                let gt = sky_ty_to_go_params(t, self.env, Some(&m), &g.body_map);
                self.register_used(std::slice::from_ref(&gt));
                gt
            }
        }
    }

    /// The Go type of a value parameter of this def from its declared
    /// signature part; in a generic def, the generic signature's own.
    fn own_param_goty(&mut self, index: Option<usize>, t: &ty::SigPart, module: &str) -> GoTy {
        match (self.generic, index) {
            (Some(g), Some(i)) if i < g.params.len() => g.params[i].clone(),
            _ => self.part_goty_in(t, module),
        }
    }

    /// Whether def `d` is emitted as a Go generic (#229). Decided once for
    /// the whole lowering: the def's body is lowered generically in a
    /// throwaway context and checked (B3, [`Self::generic_body_refused`]);
    /// the context and everything it recorded are dropped, and the def is
    /// lowered again, in its decided form, when the work-list reaches it.
    ///
    /// A def asked while it is itself being decided answers `true` to its
    /// own body (a self-call instantiates at its own type parameters) and
    /// marks any OTHER asker erased (a mutual recursion), so a decided
    /// verdict never rests on an undecided one.
    fn generic_verdict(&mut self, d: DefId) -> bool {
        if !self.generic_sigs.contains_key(&d) {
            return false;
        }
        let known = self.generic_verdicts.borrow().get(&d).copied();
        match known {
            Some(generic_sig::Verdict::Generic) => true,
            Some(generic_sig::Verdict::Erased) => false,
            Some(generic_sig::Verdict::Deciding) => {
                if d == self.cur_def && self.generic.is_some() {
                    true
                } else {
                    self.generic_cycle = true;
                    false
                }
            }
            None => {
                self.generic_verdicts
                    .borrow_mut()
                    .insert(d, generic_sig::Verdict::Deciding);
                let ok = match self.defs.get(&d) {
                    Some(e) => {
                        let mut cx = self.fork_generic(d, e);
                        let _ = cx.lower_def(&e.name, &e.module_name, e.sig.as_ref(), false);
                        !cx.generic_refused && !cx.generic_cycle && cx.errors.is_empty()
                    }
                    None => false,
                };
                self.generic_verdicts.borrow_mut().insert(
                    d,
                    if ok {
                        generic_sig::Verdict::Generic
                    } else {
                        generic_sig::Verdict::Erased
                    },
                );
                ok
            }
        }
    }

    /// A fresh context lowering def `d` as a Go generic, sharing this
    /// context's program-wide tables. Its own records are dropped by the
    /// caller ([`Self::generic_verdict`]).
    fn fork_generic(&self, d: DefId, e: &'a DefEntry) -> Ctx<'a> {
        Ctx {
            view_memo_sites: None,
            view_memo_regions: 0,
            trusted_auto_codec: self.trusted_auto_codec,
            auto_codec_roots: self.auto_codec_roots,
            auto_codec_sites: Vec::new(),
            db: self.db,
            defs: self.defs,
            kernel_alias: self.kernel_alias,
            kernel_alias_arity: self.kernel_alias_arity,
            env: self.env,
            record_fields: self.record_fields,
            ctor_owner: self.ctor_owner,
            ctor_tag: self.ctor_tag,
            ctor_arity: self.ctor_arity,
            ctor_in_union: self.ctor_in_union,
            ctor_arity_in_union: self.ctor_arity_in_union,
            ctor_field_gotys: self.ctor_field_gotys,
            sealed_unions: self.sealed_unions,
            def_param_tys: self.def_param_tys,
            def_result_tys: self.def_result_tys,
            def_effect: self.def_effect,
            body: &e.body,
            types: &e.types,
            task_discards: &e.task_discards,
            numeric: &e.numeric,
            numeric_scope: vec![ty::numeric::NumericBinder::Top],
            local_names: HashMap::new(),
            local_tys: HashMap::new(),
            local_counter: 0,
            container_record_slot: false,
            record_at_slot: false,
            discovered: Vec::new(),
            used_types: HashSet::new(),
            warnings: Vec::new(),
            errors: Vec::new(),
            closure_elem: None,
            closure_elem_at: None,
            caf_lambda_ty: None,
            ffi: self.ffi,
            ffi_used: BTreeSet::new(),
            kernel_arity: self.kernel_arity,
            variadic_kernels: self.variadic_kernels,
            cur_module: e.module_name.clone(),
            cur_def: d,
            goty_memo: HashMap::new(),
            goty_ref_memo: HashMap::new(),
            go_memo: self.go_memo,
            def_span: None,
            cur_span: None,
            tco: None,
            apply_config: self.apply_config.clone(),
            device_regs: self.device_regs.clone(),
            coverage: self.coverage,
            cov_points: Vec::new(),
            cov_base: self.cov_base,
            generic_sigs: self.generic_sigs,
            generic_verdicts: self.generic_verdicts,
            generic: self.generic_sigs.get(&d),
            generic_refused: false,
            generic_cycle: false,
        }
    }

    /// A Go type argument a call may name (B4): a proven type, or a type
    /// parameter of the generic def being lowered. Never `any`, an
    /// anonymous struct (#166 D2), a foreign type parameter, or a type that
    /// holds a FUNCTION: a value of a bare type parameter can only be passed
    /// on, and where it reaches an `any` slot (`OnRaw`'s payload,
    /// `Ui.onSubmit`) the runtime calls it by reflection against the erased
    /// `func(any) any` shape (doc 14 §4.3). A typed function there skipped
    /// the strict form decode in that adapter and was zero-filled by
    /// `sky_call` (the Sky.Spa typed onSubmit). The function's Go shape at
    /// that boundary is the runtime's, so it is not proven at the call.
    fn generic_arg_ok(&self, t: &GoTy) -> bool {
        base::ensure_stack(|| match t {
            GoTy::Any | GoTy::Struct(_) | GoTy::Func(..) => false,
            GoTy::TyVar(n) => self.generic.is_some_and(|g| g.tparams.contains(n)),
            GoTy::Bare(_) | GoTy::Unit => true,
            GoTy::Slice(e) => self.generic_arg_ok(e),
            GoTy::Map(k, v) => self.generic_arg_ok(k) && self.generic_arg_ok(v),
            GoTy::Tuple(es) => es.iter().all(|e| self.generic_arg_ok(e)),
            GoTy::Named(_, args) => args.iter().all(|a| self.generic_arg_ok(a)),
        })
    }

    /// The type parameters in scope: those of the generic def being lowered.
    fn own_tparams(&self) -> &[String] {
        self.generic.map_or(&[], |g| g.tparams.as_slice())
    }

    /// [`provable`] in this def (its own type parameters in scope).
    fn proven(&self, t: &GoTy) -> bool {
        provable(t, self.own_tparams())
    }

    /// [`provable_or_any`] in this def.
    fn proven_or_any(&self, t: &GoTy) -> bool {
        provable_or_any(t, self.own_tparams())
    }

    /// [`slice_elem_exact`] in this def.
    fn slice_elem_ok(&self, e: &GoTy) -> bool {
        slice_elem_exact(e, self.own_tparams())
    }

    /// The type arguments of a direct call of generic def `d` with `args`,
    /// from each argument's own Go type before it is lowered (a local's
    /// recorded Go type, else its expression type). A parameter no argument
    /// proves takes `any` (B4); two arguments that disagree give `any`
    /// throughout.
    fn generic_call_targs(&mut self, d: DefId, args: &[ExprId]) -> Vec<GoTy> {
        let Some(sig) = self.generic_sigs.get(&d) else {
            return Vec::new();
        };
        let mut out: Vec<Option<GoTy>> = vec![None; sig.tparams.len()];
        let mut agree = true;
        for (i, a) in args.iter().enumerate().take(sig.params.len()) {
            let natural = match &self.body.exprs[*a] {
                Expr::Var(Res::Local(id)) => match self.local_tys.get(id).cloned() {
                    Some(t) => t,
                    None => self.expr_ty(*a),
                },
                _ => self.expr_ty(*a),
            };
            let ok = |t: &GoTy| self.generic_arg_ok(t);
            if !generic_sig::bind(&sig.params[i], &natural, &sig.tparams, &mut out, &ok) {
                agree = false;
            }
        }
        if !agree {
            return vec![GoTy::Any; sig.tparams.len()];
        }
        out.into_iter().map(|t| t.unwrap_or(GoTy::Any)).collect()
    }

    /// The B3 check on a generic def's lowered body: refuse it when it
    /// narrows (`Coerce`) or widens (`Widen`) a value whose Go type holds a
    /// type parameter, compares or asserts one, or types a `nil` as one.
    /// Each of those is a runtime conversion or a `go build` error at a type
    /// parameter; the erased form is always sound.
    fn generic_body_refused(body: &[GoStmt]) -> bool {
        use generic_sig::has_tyvar;
        fn expr(e: &GoExpr) -> bool {
            base::ensure_stack(|| {
                let own = match &e.kind {
                    GoExprKind::Coerce { from, to, .. } => has_tyvar(from) || has_tyvar(to),
                    GoExprKind::Widen(inner) => has_tyvar(&inner.ty),
                    GoExprKind::Binary(_, a, b) => has_tyvar(&a.ty) || has_tyvar(&b.ty),
                    GoExprKind::TypeAssert(x, _) => has_tyvar(&x.ty),
                    GoExprKind::Nil => has_tyvar(&e.ty),
                    _ => false,
                };
                own || match &e.kind {
                    GoExprKind::Call(f, args) => expr(f) || args.iter().any(expr),
                    GoExprKind::GenericCall(_, _, args) | GoExprKind::SliceLit(_, args) => {
                        args.iter().any(expr)
                    }
                    GoExprKind::Selector(x, _)
                    | GoExprKind::TypeAssert(x, _)
                    | GoExprKind::Widen(x) => expr(x),
                    GoExprKind::Coerce { inner, .. } => expr(inner),
                    GoExprKind::Index(a, b) | GoExprKind::Binary(_, a, b) => expr(a) || expr(b),
                    GoExprKind::StructLit(_, fs) => fs.iter().any(|(_, v)| expr(v)),
                    GoExprKind::FuncLit(_, _, body) | GoExprKind::Block(body) => stmts(body),
                    _ => false,
                }
            })
        }
        fn stmts(body: &[GoStmt]) -> bool {
            body.iter().any(|s| match s {
                GoStmt::Expr(e)
                | GoStmt::Short(_, e)
                | GoStmt::Discard(e)
                | GoStmt::Assign(_, e)
                | GoStmt::Return(Some(e)) => expr(e),
                GoStmt::AssignField(a, _, b) => expr(a) || expr(b),
                GoStmt::Loop(b) | GoStmt::Scope(b) => stmts(b),
                GoStmt::If(c, t, f) => expr(c) || stmts(t) || stmts(f),
                GoStmt::IfTypeAssert { subj, then, .. } => {
                    has_tyvar(&subj.ty) || expr(subj) || stmts(then)
                }
                GoStmt::VarDecl(..)
                | GoStmt::Continue
                | GoStmt::Return(None)
                | GoStmt::Comment(_) => false,
            })
        }
        stmts(body)
    }

    /// Like `goty`, but resolves nominal names in `module`'s scope. Used to lower
    /// a CALLEE's declared param/result types (which live in the callee's module,
    /// not the caller's) so a cross-module `Msg`/`Model` resolves to the callee's
    /// own type, and the arg coercion targets the right nominal.
    fn goty_in(&mut self, t: &Ty, module: &str) -> GoTy {
        let gt = sky_ty_to_go_in(t, self.env, Some(module));
        let mut names = Vec::new();
        collect_named(&gt, &mut names);
        for n in names {
            self.used_types.insert(n);
        }
        gt
    }

    fn expr_ty(&mut self, e: ExprId) -> GoTy {
        if let Some(shape) = self.numeric.expressions.get(&e) {
            if let Some(ty) = self.types.expr(e) {
                return self.goty_own(&shape.apply(&ty));
            }
        }
        match self.types.expr_ref(e) {
            Some(r) => self.goty_ref(r),
            None => GoTy::Any,
        }
    }

    /// `goty` of the recorded type at `r` in `self.types`, memoised per
    /// reference (see `goty_memo`); a record node through the lowering's
    /// memo (`go_memo`).
    fn goty_ref(&mut self, r: ty::tytable::TyRef) -> GoTy {
        if let Some((gt, names)) = self.goty_memo.get(&r) {
            for n in names {
                if !self.used_types.contains(n) {
                    self.used_types.insert(n.clone());
                }
            }
            return gt.clone();
        }
        if self.generic.is_some() {
            // A generic def's own variables are its type parameters: map the
            // type with them, past the shared memos (B2).
            let t = self.types.get_ref(r);
            let gt = self.goty_own(&t);
            let mut names = Vec::new();
            collect_named(&gt, &mut names);
            self.goty_memo.insert(r, (gt.clone(), names));
            return gt;
        }
        let m = self.cur_module.clone();
        let gt = self
            .go_memo
            .body_with(self.env, self.types, r, Some(&m), &mut self.goty_ref_memo);
        let mut names = Vec::new();
        collect_named(&gt, &mut names);
        for n in &names {
            self.used_types.insert(n.clone());
        }
        self.goty_memo.insert(r, (gt.clone(), names));
        gt
    }

    /// Add the nominal names of a memoised Go type to `used_types`.
    fn use_named(&mut self, (g, names): retained_types::Named) -> GoTy {
        for n in names.iter() {
            if !self.used_types.contains(n) {
                self.used_types.insert(n.clone());
            }
        }
        g
    }

    /// `goty_in` of a declared signature part, from the memo.
    fn part_goty_in(&mut self, p: &ty::SigPart, module: &str) -> GoTy {
        let v = self.go_memo.part(self.env, p, Some(module));
        self.use_named(v)
    }

    /// The Go types of def `d`'s parameters as a caller sees them
    /// (`def_param_tys`), resolved in `module`.
    fn def_param_gotys(&mut self, d: DefId, module: &str) -> Option<Vec<GoTy>> {
        let srcs = self.def_param_tys.get(&d)?;
        let mut out = Vec::with_capacity(srcs.len());
        for (i, src) in srcs.iter().enumerate() {
            let v = self
                .go_memo
                .def_slot(self.env, d, Some(i), src, Some(module));
            out.push(self.use_named(v));
        }
        Some(out)
    }

    /// The Go type of def `d`'s result as a caller sees it
    /// (`def_result_tys`), resolved in `module`.
    fn def_result_goty(&mut self, d: DefId, module: &str) -> Option<GoTy> {
        let src = self.def_result_tys.get(&d)?;
        let v = self.go_memo.def_slot(self.env, d, None, src, Some(module));
        Some(self.use_named(v))
    }

    /// The recorded Sky type of an expression node, resolving a `Var(Local)`
    /// through the per-local type table when the expr node itself carries no
    /// recorded type (a bare local reference often does not).
    fn sky_ty_of(&self, e: ExprId) -> Option<Ty> {
        if let Some(t) = self.types.expr(e) {
            return Some(
                self.numeric
                    .expressions
                    .get(&e)
                    .map_or_else(|| t.clone(), |shape| shape.apply(&t)),
            );
        }
        if let Expr::Var(Res::Local(l)) = &self.body.exprs[e] {
            return self.types.local(*l);
        }
        None
    }

    /// The reference of `sky_ty_of(e)` in the def's table, for an expression
    /// with no numeric shape (a caller checks).
    fn sky_ref_of(&self, e: ExprId) -> Option<ty::tytable::TyRef> {
        if let Some(r) = self.types.expr_ref(e) {
            return Some(r);
        }
        if let Expr::Var(Res::Local(l)) = &self.body.exprs[e] {
            return self.types.local_ref(*l);
        }
        None
    }

    /// For a combinator closure `lam` applied over the list `list`, which of
    /// the closure's params (along its flat arrow spine, the same order
    /// `lower_lambda` binds them in) have the list's ELEMENT type. These, and
    /// only these, take the `closure_elem` pin.
    ///
    /// Read from the solved Sky types: HM unified the element param with the
    /// list's element, so the two are equal, and an accumulator of another type
    /// is not. `None` when either type is missing, or when no param matches (the
    /// types cannot tell; `lower_lambda` keeps the first-struct fallback).
    fn closure_elem_positions(&self, lam: ExprId, list: ExprId) -> Option<Vec<bool>> {
        // By reference when neither type carries a numeric shape (#350 C4):
        // equal types are one reference of the table, so `p == elem` reads
        // the same as on the rebuilt types, and the closure's type (often
        // over the whole `Model`, a fold's accumulator) is not rebuilt.
        let numeric = |e: ExprId| self.numeric.expressions.contains_key(&e);
        if !numeric(lam) && !numeric(list) {
            use ty::tytable::View;
            let table = self.types.table();
            let elem = match table.view(self.sky_ref_of(list)?) {
                View::App(n, a) if a.len() == 1 && ty::nominal::base(n.as_str()) == "List" => a[0],
                _ => return None,
            };
            let mut fun = self.sky_ref_of(lam)?;
            let mut at = Vec::new();
            while let View::Fun(p, r) = table.view(fun) {
                at.push(p == elem);
                fun = r;
            }
            return at.iter().any(|b| *b).then_some(at);
        }
        let elem = match &self.sky_ty_of(list)? {
            Ty::App(n, a) if a.len() == 1 && ty::nominal::base(n.as_str()) == "List" => {
                a[0].clone()
            }
            _ => return None,
        };
        let mut fun = self.sky_ty_of(lam)?;
        let mut at = Vec::new();
        while let Ok((p, r)) = fun.into_fun() {
            at.push(p == elem);
            fun = r;
        }
        at.iter().any(|b| *b).then_some(at)
    }

    /// The payload kind a `Sub.subscribeTopic` decoder expects, when its
    /// parameter is a primitive the runtime can check: `"String"`, `"Int"`,
    /// `"Float"` or `"Bool"`. The payload arrives as `any` (a topic is a
    /// string, so HM cannot link publisher and subscriber); the decoder's
    /// parameter shape IS known here (doc 14 §1: the slot's shape is static,
    /// the value's is not), so the kind travels to the runtime as a tag — the
    /// typed-kernel-entry lever (doc 14 §5.3). A record / ADT / variable
    /// parameter returns `None` and keeps the untagged call: its narrowing
    /// (`rt.Coerce`) already fails loudly on a wrong shape.
    fn topic_payload_kind(&self, decoder: ExprId) -> Option<&'static str> {
        let Ok((param, _)) = self.sky_ty_of(decoder)?.into_fun() else {
            return None;
        };
        match &param {
            Ty::App(n, a) if a.is_empty() => match ty::nominal::base(n.as_str()) {
                "String" => Some("String"),
                "Int" => Some("Int"),
                "Float" => Some("Float"),
                "Bool" => Some("Bool"),
                _ => None,
            },
            _ => None,
        }
    }

    /// Route a Dict operation that lets the KEY out to the typed-key kernel
    /// entry point for the key's Sky type (`rt.Dict_toListIntKey`,
    /// `rt.Dict_foldlCharKey`, …).
    ///
    /// The runtime map is `map[string]V` (see the `("Dict", 2)` arm in
    /// `goty.rs`), so every key is stringified on the way in. Lookup-shaped
    /// operations stringify the probe too and therefore agree; the five
    /// operations below are the ones that let the key back OUT, and the string
    /// does not say what to decode it to — 97 is a `Dict Int v` key and 'a' is
    /// a `Dict Char v` key with the same stringification. So the key type comes
    /// from the argument's HM-inferred `Dict k v` shape at the call site:
    ///
    /// * `toList` / `keys` hand the key to the caller — undecoded, the caller's
    ///   `rt.AsListT[rune]` turned "97" into char code 0 (issue #174).
    /// * `foldl` / `map` / `filter` hand the key to a user function whose first parameter
    ///   the lowering already typed `int` / `rune` — undecoded, that is a
    ///   `skyCallDirect` panic from well-typed Sky (issue #174).
    /// * `values` returns no key, but its ORDER is the key order, and "10"
    ///   sorts before "9".
    ///
    /// `Dict_foldl` / `Dict_map` have a second line of defence in the runtime
    /// (they read the key type off the callback), so a call site this cannot
    /// type still behaves. `toList` / `keys` / `values` have no such channel:
    /// unrouted, they stay on the string key exactly as before.
    fn dict_typed_key_specialised(&self, base: &str, args: &[ExprId]) -> Option<String> {
        // (kernel arity, position of the Dict argument). The arity check keeps
        // a partial application — where the Dict argument is not present and
        // some other argument sits at that index — off this path.
        let (arity, dict_arg) = match base {
            "rt.Dict_toList" | "rt.Dict_keys" | "rt.Dict_values" => (1, 0),
            "rt.Dict_map" | "rt.Dict_filter" => (2, 1),
            "rt.Dict_foldl" => (3, 2),
            _ => return None,
        };
        if args.len() != arity {
            return None;
        }
        let key_ty = match &self.sky_ty_of(args[dict_arg])? {
            Ty::App(dict, dargs)
                if ty::nominal::base(dict.as_str()) == "Dict" && dargs.len() == 2 =>
            {
                dargs[0].clone()
            }
            _ => return None,
        };
        let suffix = match &key_ty {
            Ty::App(k, ka) if ka.is_empty() => match ty::nominal::base(k.as_str()) {
                "Int" => "Int",
                "Float" => "Float",
                "Char" => "Char",
                "Bool" => "Bool",
                // `String` needs no decode, and a key type this does not know
                // how to invert (a tuple, a record, an ADT, a type variable)
                // must stay on the default kernel.
                _ => return None,
            },
            _ => return None,
        };
        Some(format!("{base}{suffix}Key"))
    }

    /// Is `e` a Task-typed expression? Checks the recorded type first, then —
    /// for a call to an unannotated def whose result the caller inferred as a
    /// flex var — the callee's own inferred result type.
    fn expr_is_task(&self, e: ExprId) -> bool {
        if self.task_discards.contains(&e) {
            return true;
        }
        if let Some(n) = self.types.expr_app_name(e) {
            if ty::nominal::base(n.as_str()) == "Task" {
                return true;
            }
        }
        if let Expr::Call(callee, _) = &self.body.exprs[e] {
            if let Expr::Var(Res::Def(d)) = &self.body.exprs[*callee] {
                if let Some(n) = self.def_result_tys.get(d).and_then(|t| t.app_name()) {
                    return ty::nominal::base(n.as_str()) == "Task";
                }
            }
        }
        false
    }

    fn local_ty(&mut self, l: LocalId) -> GoTy {
        if let Some(shape) = self.numeric.locals.get(&l) {
            if let Some(ty) = self.types.local(l) {
                return self.goty_own(&shape.apply(&ty));
            }
        }
        match self.types.local_ref(l) {
            Some(r) => self.goty_ref(r),
            None => GoTy::Any,
        }
    }

    /// Record a coverage point and return its marker statement.
    fn cov_mark(
        &mut self,
        kind: crate::coverage::CovKind,
        function: &str,
        module: &str,
        span: Option<base::Span>,
    ) -> GoStmt {
        let id = self.cov_base + self.cov_points.len();
        self.cov_points.push(crate::coverage::CovPoint {
            mark: Some(id),
            kind,
            module: module.to_string(),
            function: function.to_string(),
            span,
        });
        GoStmt::Comment(crate::coverage::mark_text(id))
    }

    /// The function point of a lowered top-level definition: a marker at the
    /// top of the Go function that holds its body (`X__cafInit` for a
    /// memoised value, else the one function the def lowered to).
    fn mark_function(&mut self, items: &mut [GoItem], name: &str, module: &str) {
        let span = self.def_span;
        let target = items
            .iter()
            .position(|it| matches!(it, GoItem::Func(f) if f.name.ends_with("__cafInit")))
            .or_else(|| items.iter().position(|it| matches!(it, GoItem::Func(_))));
        let Some(i) = target else { return };
        let mark = self.cov_mark(crate::coverage::CovKind::Function, name, module, span);
        if let GoItem::Func(f) = &mut items[i] {
            f.body.insert(0, mark);
        }
    }

    /// The marker of a `case` arm, in a coverage build.
    fn cov_arm_mark(&mut self, pat: PatId) -> Option<GoStmt> {
        if !self.coverage {
            return None;
        }
        let span = self.body.pat_span(pat);
        let function = self.cov_def_name();
        let module = self.cur_module.clone();
        Some(self.cov_mark(crate::coverage::CovKind::Arm, &function, &module, span))
    }

    /// The Sky name of the definition being lowered.
    fn cov_def_name(&self) -> String {
        self.defs
            .get(&self.cur_def)
            .map(|e| e.name.clone())
            .unwrap_or_default()
    }

    fn lower_def(
        &mut self,
        name: &str,
        module: &str,
        sig: Option<&ty::SigSpine>,
        is_main: bool,
    ) -> Vec<GoItem> {
        for error in &self.numeric.errors.clone() {
            self.error(format!("numeric elaboration: {error}"));
        }
        let hidden = self.number_params(ty::numeric::NumericBinder::Top, self.numeric.top_params);
        // bind params
        let param_pats: Vec<PatId> = self.body.params.clone();
        let mut params = Vec::new();
        let mut param_destructure: Vec<GoStmt> = Vec::new();
        // The spine holds one parameter per value parameter of the def (fewer
        // when the signature has fewer arrows), and the type after them.
        debug_assert!(sig.is_none_or(|s| s.params().len() <= self.body.params.len()));
        let sig_params: Vec<&ty::SigPart> =
            sig.map(|s| s.params().iter().collect()).unwrap_or_default();

        // Row-polymorphism detection (row-poly RESULT access class) — see
        // `row_poly_flags`. A row var shared between a param record and the
        // result record marks BOTH positions for `any` erasure so the emitted Go
        // signature (`bump(r any) any`) + reflective `rt.Field`/`rt.RecordUpdate`
        // body preserve every row-carried field. The SAME flags drive the
        // caller-facing `def_param_tys`/`def_result_tys` tables, so both sides of
        // every call agree.
        //
        // Read by reference from the def's table (#350 C4): `collides` maps a
        // position's type to Go in this def's module through the memo, and no
        // parameter or result type is rebuilt. A position the rule asks about
        // is one of the params or a direct element of a tuple result, the set
        // the owned form mapped up front; an equal type is one reference of
        // the table, so asking per reference gives the same answer.
        let (rp_params, rp_result) = {
            let (body, types) = (self.body, self.types);
            // Every position the owned form mapped up front is mapped here
            // too, so the nominal names it adds to `used_types` are the same.
            for p in &body.params {
                if let Pattern::Var(id) = &body.pats[*p] {
                    if let Some(r) = types.local_ref(*id) {
                        self.goty_ref(r);
                    }
                }
            }
            if let Some(ty::tytable::View::Tuple(xs)) =
                types.result_ref().map(|r| types.table().view(r))
            {
                for x in xs {
                    self.goty_ref(*x);
                }
            }
            retained_types::row_poly_flags_ref(body, types, &mut |r| {
                let g = self.goty_ref(r);
                self.goty_collides(&g)
            })
        };

        for (i, p) in param_pats.iter().enumerate() {
            let (pname, mut pty, binds) = self.bind_param(*p, sig_params.get(i).copied(), Some(i));
            // Erase a genuinely row-polymorphic param to `any`, and re-register
            // the local so the body's reads (`r.age` → `rt.Field`) and updates
            // (`{ r | … }` → `rt.RecordUpdate`) take the reflective any-typed
            // path. Skipped when the slot has a concrete DECLARED sig type (an
            // explicit annotation is authoritative).
            if sig_params.get(i).is_none() && *rp_params.get(i).unwrap_or(&false) {
                pty = GoTy::Any;
                if let Pattern::Var(id) = &self.body.pats[*p] {
                    self.local_tys.insert(*id, GoTy::Any);
                }
            }
            params.push(GoParam {
                name: pname,
                ty: pty,
            });
            param_destructure.extend(binds);
        }
        // Whether the RESULT is row-polymorphic (erase the return type to `any`).
        let result_row_poly = sig.is_none() && rp_result;

        if is_main {
            // `main` is lowered on its own path; it gets the same source lints
            // as every other definition (v0.33.0: a deprecated hash or SQL text
            // built at run time written straight in `main` passed unwarned).
            self.lint_header_dict_lookups();
            self.lint_store_builder_columns();
            let mut item = self.lower_main(name, module);
            if !hidden.is_empty() {
                if let GoItem::Func(function) = &mut item {
                    let mut prefix = Vec::new();
                    for parameter in &hidden {
                        prefix.push(GoStmt::Short(
                            parameter.name.clone(),
                            self.number_expr(ty::numeric::NumberEvidence::Int),
                        ));
                        prefix.push(GoStmt::Discard(GoExpr::new(
                            GoExprKind::Ident(parameter.name.clone()),
                            parameter.ty.clone(),
                        )));
                    }
                    prefix.append(&mut function.body);
                    function.body = prefix;
                }
            }
            return vec![item];
        }

        let go_name = top_go_name(module, name);
        // Prefer the DECLARED signature's return type over the body-inferred
        // result. `debugShow : a -> String` whose body is `errorToString v`
        // infers `any` under independent per-def inference (errorToString's
        // cross-module sig isn't threaded), so the Go func would return `any`
        // and a caller's `"…" + debugShow x` would fail `go build`. The sig
        // says `String`; the body is coerced to it. Peel exactly as many arrows
        // as the def has value params so a partially-applied sig
        // (`f : A -> B -> C` with `f x = \y -> …`) still returns the right
        // (function) type. Only used when concrete (a bare type variable adds
        // nothing over the inferred type and erases to `any` anyway).
        // A function type is rebuilt from the spine's parts for this def
        // only, and dropped with `sig_ret` (#350).
        // Only its shape is read here; its Go type comes from the spine's
        // parts through the memo, never from a rebuilt type (#350 C4).
        // A CONCRETE declared/inferred return type — used both as the body's
        // expected slot and the emitted Go return type. `None` when neither the
        // sig nor per-def inference pinned it to something better than `any`.
        let caf_lambda_rp = if sig.is_none() {
            caf_lambda_row_poly_ty(&self.body, &self.types)
        } else {
            None
        };
        let declared_ret: Option<GoTy> = if let Some(g) = self.generic {
            // A generic def returns its generic signature's result.
            Some(g.ret.clone())
        } else if result_row_poly {
            // Row-polymorphic result: emit `any`, matching the reflective
            // `rt.RecordUpdate`/`rt.Field` body path (see the param loop above).
            Some(GoTy::Any)
        } else if let Some(t) = &caf_lambda_rp {
            // A row-polymorphic lambda CAF: its erased function type. The root
            // lambda is lowered against the SAME type (`caf_lambda_ty`), so the
            // emitted literal is `func(any, …) any`.
            let gt = self.goty(t);
            self.caf_lambda_ty = Some(gt.clone());
            Some(gt)
        } else {
            let sig_ret: Option<TySrc<'_>> = sig.map(|s| {
                if s.result_is_fun() {
                    TySrc::Spine(s)
                } else {
                    TySrc::Part(s.last())
                }
            });
            match sig_ret {
                Some(t) if !t.is_var(false) => {
                    let m = self.cur_module.clone();
                    let v = self.go_memo.src(self.env, &t, Some(&m));
                    Some(self.use_named(v))
                }
                _ => match self.types.result_ref() {
                    Some(r) => {
                        let gt = match self.numeric.signature.result_after(param_pats.len()) {
                            None => self.goty_ref(r),
                            Some(shape) => {
                                let t = self.types.get_ref(r);
                                self.goty_own(&shape.apply(&t))
                            }
                        };
                        (gt != GoTy::Any).then_some(gt)
                    }
                    None => Some(GoTy::Unit),
                },
            }
        };
        let root = self.body.root;
        self.lint_header_dict_lookups();
        self.lint_store_builder_columns();
        let mut body = param_destructure;
        // When the return type is otherwise `any`, recover it from the body's own
        // lowered actual type. An unannotated def whose body is e.g. a `case`
        // yielding `rt.SkyResult[…]` must emit that concrete return type — a bare
        // `any` breaks a caller that case-analyses the result (`_subj.Tag` on
        // `any`, doc 07 §2). A concrete return is strictly more precise: it stays
        // assignable to any caller slot that expected `any`.
        let ret_ty = match root {
            Some(r) => {
                let expected = declared_ret.clone().unwrap_or(GoTy::Any);
                // Tail-call optimisation (Limitation #8 in the oracle): a def
                // whose ONLY self-references are saturated calls in tail
                // position lowers to a `for {}` loop where each tail self-call
                // becomes param-reassignment + `continue` — constant Go stack
                // regardless of recursion depth. Gated on simple params
                // (`body.is_empty()` ⇒ no destructure to re-run per iteration).
                let arity = param_pats.len();
                if body.is_empty() && self.is_tail_recursive(r, TcoTarget::Def(self.cur_def), arity)
                {
                    let ret = declared_ret.clone().unwrap_or_else(|| self.expr_ty(r));
                    self.tco = Some(TcoCtx {
                        def: TcoTarget::Def(self.cur_def),
                        numeric: (ty::numeric::NumericBinder::Top, self.numeric.top_params),
                        arity,
                        params: params
                            .iter()
                            .map(|p| (p.name.clone(), p.ty.clone()))
                            .collect(),
                        group: Vec::new(),
                        tag: None,
                    });
                    let mut loop_body: Vec<GoStmt> = Vec::new();
                    self.lower_tail_stmts(r, &ret, &mut loop_body);
                    self.tco = None;
                    body.push(GoStmt::Loop(loop_body));
                    ret
                } else {
                    let e = self.lower_expr(r, &expected);
                    let bt = e.ty.clone();
                    body.push(GoStmt::Return(Some(e)));
                    declared_ret.unwrap_or(bt)
                }
            }
            None => declared_ret.unwrap_or(GoTy::Unit),
        };
        // ── CAF memoisation ────────────────────────────────────────────────
        // A zero-parameter top-level binding is a VALUE, not a function — a
        // single thing evaluated once and shared (Elm/Haskell CAF semantics,
        // the "memoised handle" contract). Emit it through a lazy once-cell so
        // every `Foo_bar()` call returns the SAME value instead of re-running
        // the body (which reopened a DB pool / re-read env / recomputed per
        // reference). Gate:
        //   * no value params (it's a CAF, not a function);
        //   * not `main` (handled above);
        //   * has a body (`root`);
        //   * NOT self-referential — a self-ref compute would re-enter the
        //     cell's sync.Once and deadlock, so those stay plain functions
        //     (also the right behaviour for a `Err _ -> conn` retry loop).
        // type_params is always empty here (top-level defs erase polymorphism
        // to `any`), so a memoised cell holds one representation safely.
        let self_referential = root.is_some_and(|r| self.body_references_def(r, self.cur_def));
        if params.is_empty() && root.is_some() && !self_referential {
            // Footgun lint: a memoised CAF that FORCES a fresh-value effect
            // (Uuid.v4 / Random.* / Time.now / Crypto.random*) freezes it to a
            // single value. `expr_is_task` skips a bare `x = Uuid.v4` (a
            // re-runnable Task value — not forced, no footgun); it fires only
            // when the effect was run to a plain value (`Task.run Uuid.v4 |>
            // …`). Warn, don't error — a single shared value is occasionally
            // intended.
            if let Some(r) = root {
                if !self.expr_is_task(r) {
                    if let Some((m, f)) = self.find_fresh_value_kernel(r) {
                        let short = m.rsplit('.').next().unwrap_or(&m).to_string();
                        self.warn(format!(
                            "top-level `{name}` runs `{short}.{f}` and is memoised to a SINGLE \
                             value (evaluated once, then cached). If you want a fresh value per \
                             use, make it a function: `{name} () = …` and call `{name} ()`. \
                             Ignore this if one shared value is intended."
                        ));
                    } else if let Some(kind) = self.def_effect.get(&self.cur_def).copied() {
                        // Laundered effect: the fresh-value / DB read is hidden
                        // behind a helper (`listActive = withConnList (\c ->
                        // Store.query …)`, `errRef = … (nowMs ())`), so the
                        // direct-kernel scan above (no lambda descent, only a
                        // DIRECT `Ffi.kernel` alias) misses it. Suppress the
                        // blessed memoised-HANDLE contract (`db = Task.run
                        // (Db.connect ())` → result type `Db`) and a function-
                        // typed result (a returned lambda isn't forced at memo
                        // time — the effect only fires when the caller runs it).
                        // Fire only when the frozen RESULT is stale-able data.
                        // A handle/`Store`/config, a `Result _ ()` completion
                        // signal, a `Unit`, or a function result is never a
                        // stale-read footgun (its effectful lambdas, if any, are
                        // stored deferred config, not forced at memo time).
                        // Unknown result type → suppress (conservative).
                        let is_data = self.def_result_tys.get(&self.cur_def).is_some_and(|t| {
                            !matches!(t, TySrc::Spine(_)) && is_stale_data_result(&t.ty())
                        });
                        if is_data {
                            let what = match kind {
                                EffectKind::Fresh => "a clock/entropy read",
                                EffectKind::StoreRead => "a database read",
                            };
                            self.warn(format!(
                                "top-level `{name}` is memoised to a SINGLE value (evaluated \
                                 once, then cached) but forcing it performs {what} through a \
                                 helper — so the result is frozen for the whole process and \
                                 won't reflect later writes. For a fresh read per use make it a \
                                 function: `{name} () = …` and call `{name} ()`. Ignore this if \
                                 one shared snapshot is intended."
                            ));
                        }
                    }
                }
            }
            // The initialiser is its OWN named function, and the accessor
            // passes it by name:
            //
            //   var X__caf rt.LazyCaf[T]
            //   func X__cafInit() T { <original body> }
            //   func X() T { return X__caf.Get(X__cafInit) }
            //
            // Never `X__caf.Get(func() T { <body> })`. The accessor is a
            // one-line function, so the Go inliner copies it into every
            // caller; a closure literal inside it was copied with it, and so
            // was every closure nested in the body. A codec CAF referenced
            // from ~200 places was compiled ~200 times (a generated Sky.Spa
            // backend at 200 Model fields: 100,681 compiled functions,
            // 82,216 of them copies of one initialiser). Go inlines only
            // direct calls, so a function passed by name is compiled once.
            // Laziness, once-only evaluation and the session-stamp clearing
            // are LazyCaf.Get's, unchanged.
            let caf_var = format!("{go_name}__caf");
            let init_name = format!("{go_name}__cafInit");
            let cell_ty = GoTy::Named(
                if hidden.is_empty() {
                    "rt.LazyCaf"
                } else {
                    "rt.NumberCaf"
                }
                .to_string(),
                vec![ret_ty.clone()],
            );
            let init = GoFuncDecl {
                name: init_name.clone(),
                type_params: Vec::new(),
                params: hidden.clone(),
                ret: ret_ty.clone(),
                body,
                doc: None,
            };
            // {caf_var}.Get({init_name})
            let init_ref = GoExpr::new(
                GoExprKind::Ident(init_name),
                GoTy::Func(
                    hidden.iter().map(|p| p.ty.clone()).collect(),
                    Box::new(ret_ty.clone()),
                ),
            );
            let get_args = if hidden.is_empty() {
                vec![init_ref]
            } else {
                let kinds: Vec<_> = hidden
                    .iter()
                    .map(|p| GoExpr::new(GoExprKind::Ident(p.name.clone()), p.ty.clone()))
                    .collect();
                let compute = GoExpr::new(
                    GoExprKind::Call(Box::new(init_ref), kinds.clone()),
                    ret_ty.clone(),
                );
                let thunk = GoExpr::new(
                    GoExprKind::FuncLit(
                        vec![],
                        ret_ty.clone(),
                        vec![GoStmt::Return(Some(compute))],
                    ),
                    GoTy::Func(vec![], Box::new(ret_ty.clone())),
                );
                let slice = GoExpr::new(
                    GoExprKind::SliceLit(numeric::number_ty(), kinds),
                    GoTy::Slice(Box::new(numeric::number_ty())),
                );
                vec![slice, thunk]
            };
            let cell_ident = GoExpr::new(GoExprKind::Ident(caf_var.clone()), cell_ty.clone());
            let get_sel = GoExpr::new(
                GoExprKind::Selector(Box::new(cell_ident), "Get".to_string()),
                GoTy::Any,
            );
            let get_call = GoExpr::new(
                GoExprKind::Call(Box::new(get_sel), get_args),
                ret_ty.clone(),
            );
            let accessor = GoFuncDecl {
                name: go_name.clone(),
                type_params: Vec::new(),
                params: hidden,
                ret: ret_ty,
                body: vec![GoStmt::Return(Some(get_call))],
                doc: None,
            };
            return vec![
                GoItem::Var(caf_var, cell_ty, None),
                GoItem::Func(init),
                GoItem::Func(accessor),
            ];
        }

        let mut all_params = hidden;
        all_params.extend(params);
        // A generic def (#229): its type parameters, and the B3 check on the
        // body it lowered to. A refused body is lowered erased instead (the
        // verdict, `generic_verdict`).
        let type_params = match self.generic {
            Some(g) => {
                if Self::generic_body_refused(&body) {
                    self.generic_refused = true;
                }
                g.tparams.iter().map(|t| (t.clone(), GoTy::Any)).collect()
            }
            None => Vec::new(),
        };
        vec![GoItem::Func(GoFuncDecl {
            name: go_name,
            type_params,
            params: all_params,
            ret: ret_ty,
            body,
            doc: None,
        })]
    }

    /// Bind a function parameter. Returns the Go param name, its Go type, and
    /// any destructuring statements to prepend to the body (for constructor /
    /// tuple / record patterns like `amount (Money d _) = d`).
    fn bind_param(
        &mut self,
        p: PatId,
        sig_ty: Option<&ty::SigPart>,
        index: Option<usize>,
    ) -> (String, GoTy, Vec<GoStmt>) {
        let m = self.cur_module.clone();
        match &self.body.pats[p] {
            Pattern::Var(id) => {
                let id = *id;
                let name = self.fresh_local_named(id, None);
                let ty = match sig_ty {
                    Some(t) => self.own_param_goty(index, t, &m),
                    None => self.local_ty(id),
                };
                self.local_tys.insert(id, ty.clone());
                (name, ty, vec![])
            }
            Pattern::Anything | Pattern::Unit => {
                let ty = sig_ty
                    .map(|t| self.own_param_goty(index, t, &m))
                    .unwrap_or(GoTy::Any);
                ("_".to_string(), ty, vec![])
            }
            _ => {
                // Destructured param (`amount (Money d _) = …`): bind the value
                // to a temp, then reuse the pattern-match binder to emit the
                // inner variable bindings at the top of the body. The test
                // condition is discarded — a function param is an irrefutable
                // (single-constructor / tuple / record) binding.
                let n = self.fresh_temp();
                // An unannotated destructured param (a tuple pattern on a
                // `let`-bound local fn) arrives with Go type `any` when the fn is
                // passed through a HOF that erases the callback to
                // `func(any,any)any` (foldl/foldr). `pattern_test` self-heals an
                // `any` tuple subject reflectively (via `rt.TupleField`, see the
                // `Pattern::Tuple` arm) — #170 — so no subject coercion is needed
                // there; passing the raw `any` subject is correct for tuples.
                //
                // A CTOR-destructured param has no such self-heal: `lower_local_fn`
                // calls `bind_param(_, None)` for a `let`-bound helper, so an
                // unannotated `one (Tool t) = …` erases the param to `any`, and
                // `pattern_test` then reads `.Fields` off `any` for a
                // non-sealed-prefix ADT (`Std_`/`Sky_Core_`/`Sky_Http_`) — which
                // type-checks but fails `go build` (`_t0.Fields undefined`). When
                // the signature gives no concrete type, reconstruct the ctor's
                // nominal Go type (`rt.SkyADT`, `pattern_nominal_ty`) so the param
                // carries it. Restricted to a *Named* (ADT) result: tuples keep
                // `any` (the #170 reflective path), records stay as-is.
                let ty = match sig_ty.map(|t| self.own_param_goty(index, t, &m)) {
                    Some(t) if t != GoTy::Any => t,
                    _ => match self.pattern_nominal_ty(&self.body.pats[p].clone()) {
                        Some(named @ GoTy::Named(..)) => named,
                        _ => GoTy::Any,
                    },
                };
                let subj = GoExpr::new(GoExprKind::Ident(n.clone()), ty.clone());
                let (_cond, mut binds) = self.pattern_test(&subj, &ty, p);
                // Discard every inner binder (`_ = v`) so a destructured param
                // whose names the body ignores (`pairFirst ( a, b ) = a`) does
                // not trip Go's "declared and not used" — the same per-binding
                // discard a case arm and a `let` destructure emit.
                let discards = discard_binds(&binds);
                binds.extend(discards);
                (n, ty, binds)
            }
        }
    }

    /// Reconstruct a destructured param pattern's concrete Go type from its
    /// binder locals' inferred types — so an `any`-typed tuple param can be
    /// coerced to `rt.T{n}[…]` before `pattern_test` reads its `.V{i}` fields
    /// (#170). A tuple's element types come from each sub-pattern's binder local
    /// (`( trues, falses )` where both binders infer `List a` → `rt.T2[[]any,
    /// []any]`). Returns `None` for shapes this can't reconstruct (records,
    /// nested ADTs — their `any` subject is left as-is), so the caller keeps the
    /// pre-#170 behaviour there.
    fn pattern_binder_goty(&mut self, p: PatId) -> Option<GoTy> {
        match self.body.pats[p].clone() {
            Pattern::Var(lid) => Some(self.local_ty(lid)),
            Pattern::Tuple(pats) => {
                let elems: Vec<GoTy> = pats
                    .iter()
                    .map(|sp| self.pattern_binder_goty(*sp).unwrap_or(GoTy::Any))
                    .collect();
                Some(GoTy::Tuple(elems))
            }
            _ => None,
        }
    }

    fn fresh_temp(&mut self) -> String {
        let n = format!("_t{}", self.local_counter);
        self.local_counter += 1;
        n
    }

    fn fresh_local_named(&mut self, id: LocalId, hint: Option<&str>) -> String {
        let base = hint.unwrap_or("v");
        // Uniquify by the (body-unique) LocalId so shadowing / same-named binders
        // across arms don't collide in a single Go block (Go forbids redeclare).
        let name = if base == "_" {
            "_".to_string()
        } else {
            format!("{}_{}", reserved_rewrite(base), id.0)
        };
        self.local_names.insert(id, name.clone());
        name
    }

    /// `func main()`.
    ///
    /// The three fixed statements at the top are ordered, and the order is the
    /// content:
    ///
    /// - `defer rt.LogPanicAndExit()` is deferred FIRST, so it runs LAST. It is
    ///   the panic recovery for everything below it.
    /// - `rt.MaybeStartEmbeddedPostgres()` runs in `main`, never from an
    ///   `init()`. `[database] path` / `url` reach the runtime as
    ///   `rt.SetSkyDefault("DB_PATH", …)` in the prologue `init()` above, and Go
    ///   runs every `init()` before `main` — so calling from `main` is exactly
    ///   what makes those two config sources visible to `--embed`'s ambiguity
    ///   check. From a second `init()` the two run in filename order, and an app
    ///   with `[database] path` plus `--embed` could start a cluster anyway.
    ///   `runtime-go/rt/pg_embed_test.go`'s
    ///   `TestASkyTomlDatabasePathIsSeenAsAConflict` is the gate.
    /// - `defer rt.StopEmbeddedPostgres()` is deferred SECOND, so it runs
    ///   BEFORE the panic handler: a panicking app still stops its database
    ///   before the process reports and exits.
    /// - `rt.MaybeApplyEmbeddedMigrationsAndExit()` runs LAST of the four, and
    ///   in `main` rather than in the generated `embedded_migrations.go`
    ///   `init()` that used to carry it (`write_embedded_migrations` in
    ///   `rust/crates/project/src/build.rs`). Go runs every `init()` before
    ///   `main`, so from there a self-migrating `SKY_DB_OP=migrate ./app
    ///   --embed` tried to migrate BEFORE its database existed — it could not
    ///   work at all. The migration needs a started cluster, so it has to
    ///   follow the start call; and the start call cannot move into an `init()`
    ///   to meet it, because `[database] path`/`url` arrive as
    ///   `rt.SetSkyDefault` in the prologue `init()` and the `--embed`
    ///   ambiguity check would stop seeing them (filename order would decide).
    ///   `main`, after the start, is the only placement that satisfies both.
    ///   The generated file still sets `rt.SkyEmbeddedMigrations` from its
    ///   `init()` — a variable assignment has no such ordering requirement, and
    ///   the value must be in place before `main` reads it.
    ///
    /// All four are emitted for every program, embedded bundle or not. A build
    /// without `--embed` links no bundle, `MaybeStartEmbeddedPostgres` returns
    /// on the first line unless `--embed` was actually passed,
    /// `StopEmbeddedPostgres` is a nil check on a supervisor that was never
    /// created, and `MaybeApplyEmbeddedMigrationsAndExit` returns immediately
    /// unless `SKY_DB_OP` is set AND the project baked migrations in. Emitting
    /// them conditionally would buy nothing and would make `./app --embed` on
    /// an ordinary build ignore the flag in silence, which is the failure mode
    /// this whole feature exists to refuse.
    fn lower_main(&mut self, _name: &str, _module: &str) -> GoItem {
        let mut stmts = vec![GoStmt::Expr(GoExpr::new(
            GoExprKind::Ident("defer rt.LogPanicAndExit()".into()),
            GoTy::Unit,
        ))];
        // Apply the app's `Sky.Config` value FIRST (after the panic guard is
        // deferred), before `MaybeStartEmbeddedPostgres` reads the DSN and
        // before any handler runs. `ApplyConfig` is seed-aware, so a `withX`
        // value beats a legacy `sky.toml` seed emitted by the prologue `init()`
        // while still deferring to an operator's environment override. Emitted
        // ONLY when the entry module declares `config`, so a program without one
        // is byte-identical (repro / golden / coerce-floor baselines unmoved).
        if let Some(cfg) = &self.apply_config {
            stmts.push(GoStmt::Expr(GoExpr::new(
                GoExprKind::Ident(format!("rt.ApplyConfig({cfg}())")),
                GoTy::Unit,
            )));
        }
        // Register the Std.Ai device slots (`LowerConfig.device_slots`) before
        // any handler runs. Each is a thunk: the endpoint value is built on
        // first use, like any CAF. Emitted only for a program with a device
        // slot, so every other program is byte-identical.
        for (slot, go) in &self.device_regs {
            stmts.push(GoStmt::Expr(GoExpr::new(
                GoExprKind::Ident(format!(
                    "rt.AiDeviceRegister({}, func() any {{ return {go}() }})",
                    base::go_string_literal(slot)
                )),
                GoTy::Unit,
            )));
        }
        // `sky build --ai-embed <slot>` runs the built server once with
        // `--sky-ai-export <slot> <dir>`: it resolves the slot's offer as it
        // would serve it, writes the files and exits.
        if !self.device_regs.is_empty() {
            stmts.push(GoStmt::Expr(GoExpr::new(
                GoExprKind::Ident("rt.AiDeviceExportIfAsked()".into()),
                GoTy::Unit,
            )));
        }
        // Bring up telemetry console-DB persistence AFTER ApplyConfig — so a
        // `Sky.Config.withTelemetry*` value is in the environment before the
        // flusher latches the aggregation windows / synchronous-commit at enable
        // time — and BEFORE MaybeStartEmbeddedPostgres. UNCONDITIONAL and OUTSIDE
        // the `config` block on purpose: it replaces an rt init() enable that
        // always ran, an operator may point SKY_CONSOLE_DB_PATH at any app shape,
        // and a program with no `config` binding must keep persistence. It is a
        // no-op when no console DB is configured (repro / golden / coerce-floor
        // baselines are output-based and unmoved by this silent side effect).
        stmts.push(GoStmt::Expr(GoExpr::new(
            GoExprKind::Ident("rt.EnableConsolePersistence()".into()),
            GoTy::Unit,
        )));
        stmts.extend([
            GoStmt::Expr(GoExpr::new(
                GoExprKind::Ident("rt.MaybeStartEmbeddedPostgres()".into()),
                GoTy::Unit,
            )),
            GoStmt::Expr(GoExpr::new(
                GoExprKind::Ident("defer rt.StopEmbeddedPostgres()".into()),
                GoTy::Unit,
            )),
            GoStmt::Expr(GoExpr::new(
                GoExprKind::Ident("rt.MaybeApplyEmbeddedMigrationsAndExit()".into()),
                GoTy::Unit,
            )),
        ]);
        let root = self.body.root;
        if let Some(r) = root {
            self.lower_main_body(r, &mut stmts);
        }
        GoItem::Func(GoFuncDecl {
            name: "main".into(),
            type_params: Vec::new(),
            params: Vec::new(),
            ret: GoTy::Unit,
            body: stmts,
            doc: Some("SKY-ORIGIN: entry".into()),
        })
    }

    /// Lower `main`'s body: a `let … in e` becomes stmts + a forced final; a bare
    /// expr is force-run (the runtime auto-forces a Task-typed entry, doc 08 §3).
    fn lower_main_body(&mut self, e: ExprId, out: &mut Vec<GoStmt>) {
        if let Expr::Let { defs, body } = &self.body.exprs[e] {
            let defs = defs.clone();
            let body = *body;
            // Pre-register every binder's Go name so a forward reference resolves
            // to the name its binding will emit (matches `lower_let_expr`).
            for d in &defs {
                for (bn, lid) in &d.binders {
                    let _ = self.fresh_local_named(*lid, Some(bn.as_str()));
                }
            }
            // Dependency-order the defs (Go declare-before-use vs Sky's out-of-order
            // forward references — `let a = b + 1; b = 5`).
            self.lower_let_defs(&defs, out);
            self.lower_main_body(body, out);
        } else {
            let ty = self.types.expr(e);
            let is_task = self.expr_is_task(e);
            // A Unit `in ()` has already run its effects via the let-discards; a
            // non-Unit entry is force-run (runtime auto-forces a Task-typed main).
            let is_unit_only = matches!(&ty, Some(Ty::Unit)) && !is_task;
            let lowered = self.lower_expr(e, &GoTy::Any);
            if is_unit_only {
                out.push(GoStmt::Discard(lowered));
            } else {
                entry_task_run(lowered, out);
            }
        }
    }

    fn lower_let_def(&mut self, d: &hir::LocalDef, out: &mut Vec<GoStmt>) {
        let is_task = self.expr_is_task(d.body);
        // A destructuring let (`(gMin, gMax) = heatmapRange grid`,
        // `{ x, y } = …`, `(Money d _) = …`): bind the RHS to a temp, then reuse
        // `pattern_test` to emit each inner binder assignment. Without this the
        // whole def collapsed to a `_ = rhs` discard and every destructured
        // binder referenced later stayed an undefined `v_N` (examples 26/37).
        if d.params.is_empty() {
            if let Some(pat) = d.pat {
                // Only genuine destructuring patterns route here. A `Var` is an
                // ordinary `name = expr` (handled below); `Anything`/`Unit` are
                // `let _ = TaskExpr` discards that MUST keep the auto-force
                // (`AnyTaskRun`) path so their side effects fire (doc 08 §3).
                if matches!(
                    &self.body.pats[pat],
                    Pattern::Tuple(_)
                        | Pattern::Record(_)
                        | Pattern::Ctor { .. }
                        | Pattern::List(_)
                        | Pattern::Cons(_, _)
                        | Pattern::Alias(_, _)
                ) {
                    let ty = self.expr_ty(d.body);
                    let lowered = self.lower_expr(d.body, &ty);
                    let tmp = self.fresh_temp();
                    let subj = GoExpr::new(GoExprKind::Ident(tmp.clone()), lowered.ty.clone());
                    out.push(GoStmt::Short(tmp.clone(), lowered));
                    let (_cond, binds) = self.pattern_test(&subj, &subj.ty, pat);
                    out.push(GoStmt::Expr(GoExpr::new(
                        GoExprKind::Ident(format!("_ = {tmp}")),
                        GoTy::Unit,
                    )));
                    // Discard EVERY binder `pattern_test` introduced, not just the
                    // let-def's top-level `d.binders`. A tuple / nested destructure
                    // binds intermediate `v_N` temps (`(a, b, c, d) = quad` →
                    // `v_0..v_3`) that are ABSENT from `d.binders`; when the body
                    // ignores one (`… use a, b …`), the unused `v_N` tripped Go's
                    // "declared and not used" and `go build` failed (the oracle
                    // compiles it). Walk the emitted `Short` binds directly so the
                    // discard set matches exactly what was bound. `_ = x` is legal
                    // Go even when `x` is later used (matches the oracle's
                    // per-binding discard).
                    let discard_names: Vec<String> = binds
                        .iter()
                        .filter_map(|s| match s {
                            GoStmt::Short(n, _) if n != "_" => Some(n.clone()),
                            _ => None,
                        })
                        .collect();
                    out.extend(binds);
                    for name in discard_names {
                        out.push(GoStmt::Expr(GoExpr::new(
                            GoExprKind::Ident(format!("_ = {name}")),
                            GoTy::Unit,
                        )));
                    }
                    return;
                }
            }
        }
        if d.binders.is_empty() {
            // discard `_ = expr` — auto-force a task side effect.
            let lowered = self.lower_expr(d.body, &GoTy::Any);
            if is_task {
                out.push(GoStmt::Discard(any_task_run(lowered)));
            } else {
                out.push(GoStmt::Discard(lowered));
            }
        } else {
            // `name = expr` binding. The binding's type is the RHS expr's type
            // (let-binders aren't in the per-local table); lower + `:=`.
            let (bn, lid) = d.binders[0].clone();
            let gname = self.fresh_local_named(lid, Some(bn.as_str()));
            // A PARAMETERISED let-binding (`selectRecent db = Db.query db …`) is
            // a local function — emit a Go closure. Inlining the body instead
            // (the previous behaviour) leaves each param referenced as an
            // undefined `v_N` ident (`undefined: v_2`, examples 18/36/37).
            let is_fn = !d.params.is_empty();
            let numeric_count = self.numeric.local_params.get(&lid).copied().unwrap_or(0);
            if is_fn || numeric_count > 0 {
                self.register_local_function(d, lid, numeric_count);
            }
            let lowered = if numeric_count > 0 {
                self.lower_numeric_local(d, lid, numeric_count)
            } else if !is_fn {
                let ty = self.expr_ty(d.body);
                self.lower_expr(d.body, &ty)
            } else {
                let function = self.lower_local_fn((lid, 0), &d.params, d.body);
                self.freeze_closure_context(function, d.body)
            };
            self.local_tys.insert(lid, lowered.ty.clone());
            // A SELF-RECURSIVE local function references its own name inside the
            // closure body. Go's `name := func(){ … name … }` leaves `name`
            // undefined in its own initializer, so declare then assign — `var name
            // T; name = func…` (issue #162). Only local FUNCTIONS can be
            // self-recursive here (a value `x = … x …` is ill-typed and never
            // reaches codegen), so gate on `is_fn` to keep every ordinary binding
            // on the `:=` path byte-identical.
            let recursive = is_fn && {
                let mut refs: HashSet<LocalId> = HashSet::new();
                self.collect_local_refs(d.body, &mut refs);
                refs.contains(&lid)
            };
            if recursive {
                out.push(GoStmt::VarDecl(gname.clone(), lowered.ty.clone()));
                out.push(GoStmt::Assign(gname.clone(), lowered));
            } else {
                out.push(GoStmt::Short(gname.clone(), lowered));
            }
            // `_ = name` so a let binding the body ignores does not trip Go's
            // "declared and not used" (matches the oracle's per-binding discard).
            if gname != "_" {
                out.push(GoStmt::Expr(GoExpr::new(
                    GoExprKind::Ident(format!("_ = {gname}")),
                    GoTy::Unit,
                )));
            }
        }
    }

    /// Lower a parameterised local binding (`f x y = body`) into a Go closure
    /// `func(x, y) R { <destructure>; return body }`. Mirrors `lower_def`'s
    /// param binding; used for `let`-bound helper functions.
    ///
    /// `binder` is the local's own id and its numeric evidence count (the
    /// hidden params `lower_numeric_local` puts before the value params). When
    /// every reference the body makes to it is a saturated call in tail
    /// position, the body is the same `for {}` loop `lower_def` builds for a
    /// top-level def (doc 07 §4): each tail self-call reassigns the params and
    /// continues, so a local loop of millions of steps runs at a constant Go
    /// stack instead of one frame (and one `rt.RecGuard`) per step.
    fn lower_local_fn(
        &mut self,
        binder: (LocalId, usize),
        params: &[PatId],
        body: ExprId,
    ) -> GoExpr {
        // Row-polymorphism detection for the LOCAL fn — the same rule `lower_def`
        // applies to a top-level def's params, but scoped to THIS closure's
        // params + its body result. A param whose inferred type is an OPEN record
        // sharing its row-var with the result (or another param) must lower to
        // `any` so the body's record reads/updates take the reflective
        // `rt.Field`/`rt.RecordUpdate` path. A subset closed struct would DROP the
        // row-carried fields (#171: `addValues acc = { acc | value = … }` erased
        // `acc` to `struct{Value any}` and lost `name`, so a foldl accumulator
        // came back with a zeroed `name`). `lower_def` runs this for top-level
        // defs; local fns went through `bind_param` with no row-poly awareness.
        let (rp_params, rp_result) = self.local_fn_row_poly(params, body);

        let mut gparams: Vec<GoParam> = Vec::new();
        let mut destructure: Vec<GoStmt> = Vec::new();
        let mut ptys: Vec<GoTy> = Vec::new();
        for (i, p) in params.iter().enumerate() {
            let (pname, mut pty, binds) = self.bind_param(*p, None, None);
            if *rp_params.get(i).unwrap_or(&false) {
                pty = GoTy::Any;
                if let Pattern::Var(id) = &self.body.pats[*p] {
                    self.local_tys.insert(*id, GoTy::Any);
                }
            }
            ptys.push(pty.clone());
            gparams.push(GoParam {
                name: pname,
                ty: pty,
            });
            destructure.extend(binds);
        }
        // Row-poly result → `any` (matches the reflective `rt.RecordUpdate` body),
        // mirroring `lower_def`'s `result_row_poly` handling.
        let ret_ty = if rp_result {
            GoTy::Any
        } else {
            self.expr_ty(body)
        };
        let mut stmts = destructure;
        // Gated as `lower_def` gates it: simple params only (a destructure
        // would have to run again per iteration).
        let tco_target = Some(binder).filter(|(lid, _)| {
            stmts.is_empty() && self.is_tail_recursive(body, TcoTarget::Local(*lid), params.len())
        });
        if let Some((lid, count)) = tco_target {
            // The enclosing def's loop context (if any) is not this
            // function's: its params are frozen copies in here
            // (`freeze_closure_context` runs on this closure), and a tail call
            // to the enclosing def from inside this closure is an ordinary
            // call. Restore it after.
            let outer = self.tco.replace(TcoCtx {
                def: TcoTarget::Local(lid),
                numeric: (ty::numeric::NumericBinder::Local(lid), count),
                arity: params.len(),
                params: gparams
                    .iter()
                    .map(|p| (p.name.clone(), p.ty.clone()))
                    .collect(),
                group: Vec::new(),
                tag: None,
            });
            let mut loop_body: Vec<GoStmt> = Vec::new();
            self.lower_tail_stmts(body, &ret_ty, &mut loop_body);
            self.tco = outer;
            stmts.push(GoStmt::Loop(loop_body));
        } else {
            let b = self.lower_expr(body, &ret_ty);
            stmts.push(GoStmt::Return(Some(b)));
        }
        let fn_ty = GoTy::Func(ptys, Box::new(ret_ty.clone()));
        GoExpr::new(GoExprKind::FuncLit(gparams, ret_ty, stmts), fn_ty)
    }

    /// Row-polymorphism flags for a LOCAL fn — `(per-param, result)`. Mirrors the
    /// free `row_poly_flags` (which reads the enclosing def's `body.params` +
    /// `types.result`), but over THIS closure's `params` and its body-expr result
    /// type (`types.exprs[body]`). A position is row-poly when its inferred type
    /// is an OPEN record whose extension-var name is SHARED (count ≥ 2) across the
    /// param/result positions — the row var flows through, as in
    /// `\acc -> { acc | value = … }`.
    fn local_fn_row_poly(&mut self, params: &[PatId], body: ExprId) -> (Vec<bool>, bool) {
        // By reference into the def's table, as `lower_def` reads its own
        // flags (#350 C4): nothing is rebuilt.
        let types = self.types;
        let param_refs: Vec<Option<ty::tytable::TyRef>> = params
            .iter()
            .map(|p| match &self.body.pats[*p] {
                Pattern::Var(id) => types.local_ref(*id),
                _ => None,
            })
            .collect();
        let result_ref = types.expr_ref(body);
        // The positions the owned form mapped up front, so `used_types` gets
        // the same names.
        for r in param_refs.iter().flatten() {
            self.goty_ref(*r);
        }
        if let Some(ty::tytable::View::Tuple(xs)) = result_ref.map(|r| types.table().view(r)) {
            for x in xs {
                self.goty_ref(*x);
            }
        }
        retained_types::row_poly_positions_ref(types.table(), &param_refs, result_ref, &mut |r| {
            let g = self.goty_ref(r);
            self.goty_collides(&g)
        })
    }

    /// Does a lowered Go type name a nominal record OTHER than the app's Model?
    /// An open row that lowers to such a record resolved to it by field name
    /// alone (see `row_poly_positions`).
    fn goty_collides(&self, g: &GoTy) -> bool {
        match g {
            GoTy::Named(n, _) => goty_names_non_model_record(n, self.record_fields, self.env),
            _ => false,
        }
    }

    // ---- expression lowering -------------------------------------------

    /// Lower one expression, with `cur_span` set to its span for the duration,
    /// so a diagnostic raised while lowering it (or its callee) points at it.
    fn lower_expr(&mut self, e: ExprId, expected: &GoTy) -> GoExpr {
        let prev = self.cur_span;
        if let Some(sp) = self.body.expr_span(e) {
            self.cur_span = Some(sp);
        }
        let out = base::ensure_stack(|| self.lower_expr_at(e, expected));
        self.cur_span = prev;
        out
    }

    /// Where a diagnostic raised now points: the expression being lowered, else
    /// the top-level definition's name.
    fn here(&self) -> Option<base::Span> {
        self.cur_span.or(self.def_span)
    }

    /// Record a lowering warning at [`Self::here`].
    fn warn(&mut self, message: String) {
        let span = self.here();
        self.warnings.push(LowerDiag::new(message, span));
    }

    /// Record a hard lowering error at [`Self::here`].
    fn error(&mut self, message: String) {
        let span = self.here();
        self.errors.push(LowerDiag::new(message, span));
    }

    /// The name of the builtin container constructor `e` builds (`Just x`,
    /// `Nothing`, `Ok x`, `Err e`), applied to all its arguments.
    fn builtin_container_ctor(&self, e: ExprId) -> Option<&'static str> {
        let (cr, argc) = match &self.body.exprs[e] {
            Expr::Var(Res::Ctor(cr)) => (cr, 0),
            Expr::Call(callee, args) => match &self.body.exprs[*callee] {
                Expr::Var(Res::Ctor(cr)) => (cr, args.len()),
                _ => return None,
            },
            _ => return None,
        };
        let name = self.db.def_loc(cr.def)?.name;
        match (name.as_str(), argc) {
            ("Nothing", 0) => Some("Nothing"),
            ("Just", 1) => Some("Just"),
            ("Ok", 1) => Some("Ok"),
            ("Err", 1) => Some("Err"),
            _ => None,
        }
    }

    fn lower_expr_at(&mut self, e: ExprId, expected: &GoTy) -> GoExpr {
        let container_slot = std::mem::take(&mut self.container_record_slot);
        let mut record_at_slot = false;
        let mut actual = self.expr_ty(e);
        // Transparent control-flow (`if` / `case` / `let … in body`) has no value
        // of its own — its arms/body flow DIRECTLY into the slot the whole
        // expression occupies. When the caller's `expected` slot is more specific
        // than this node's own (frequently type-erased) inferred type, thread the
        // expected type down so each arm targets IT (doc 07 §2: lower children
        // with their expected `GoTy`). This is what the oracle does — it types the
        // emitted IIFE by the slot, not by an erased `List a` inference — and it
        // makes a concrete arm value (`pawnTable() : []int`) land in a matching
        // `func() []int` slot instead of a spurious `func() []any` (16-skychess).
        // Guard on `expected != Any`: `Any` means "no constraint", so keep the
        // node's own concrete inference (a concrete arm flowing into an `any` slot
        // needs no per-arm widening).
        if *expected != GoTy::Any
            && actual != *expected
            && matches!(
                &self.body.exprs[e],
                Expr::If { .. } | Expr::Case { .. } | Expr::Let { .. }
            )
        {
            actual = expected.clone();
        }
        // An EMPTY list literal `[]` holds no element, so it has no shape of its
        // own: its inferred `List a` leaves `a` free and it lowers as `[]any{}`,
        // which a typed slot (`[]State_AiSlot_R` in a record field) then narrows
        // with `rt.AsListT` (doc 14 R1, "primitive join"). Build it at the slot's
        // slice type instead (lever §5.2, slot-typed construction). §1: the slot's
        // Go shape is known at emit time and the value carries none, so `[]T{}`
        // is exactly the value the narrowing would have produced.
        if matches!(&self.body.exprs[e], Expr::List(es) if es.is_empty())
            && matches!(expected, GoTy::Slice(el) if **el != GoTy::Any)
            && matches!(&actual, GoTy::Slice(el) if **el == GoTy::Any)
        {
            actual = expected.clone();
        }
        // Same principle, applied to a RECORD LITERAL: `{ key = k, value = v }`
        // has no identity beyond its fields, so the slot it flows into is the
        // authoritative statement of which record it is. The literal's own
        // inferred type is frequently under-determined — the lowerer's typed
        // table is deliberately NOT annotation-seeded (`Typer::body_types`), so a
        // constructor's param-valued fields read back as unsolved vars — and
        // `sky_ty_to_go` then cannot pick a nominal for it. Taking the slot type
        // is both more accurate and strictly more typed: the literal is built AS
        // the declared struct (`Main_Kv_R{Key: k, Value: v}`) instead of being
        // built anonymously and narrowed back with `rt.Coerce`.
        //
        // Guarded to the case where the slot is a nominal record carrying EXACTLY
        // this literal's field names, so it can only ever replace a coercion into
        // that same nominal — never re-target the literal at an unrelated shape.
        // The same rule for the ANONYMOUS struct element of a builtin container
        // ctor, when it carries a function field (C-8: `{ w = Just { a = 4, f =
        // String.fromInt } }` where `w : Maybe { a : Int, f : Int -> String }`).
        // `rt.Just[struct{…}]` is monomorphised to the slot, so the literal must
        // be BUILT at that struct (doc 14 lever §5.2); see
        // `container_record_slot` for why this is scoped to that one position.
        if container_slot && *expected != GoTy::Any {
            if let (Expr::Record(fields), GoTy::Struct(_)) = (&self.body.exprs[e], expected) {
                if Self::slot_typed_fn_record(fields, expected) {
                    actual = expected.clone();
                    record_at_slot = true;
                }
            }
            if let (Expr::Record(fields), GoTy::Named(..)) = (&self.body.exprs[e], expected) {
                if self.slot_typed_generic_fn_record(fields, expected) {
                    actual = expected.clone();
                    record_at_slot = true;
                }
            }
        }
        // The same principle for an EMPTY list literal: `[]` has no element to
        // carry an identity, so a concrete slice slot (`training = []` in a
        // `List AiTrainingRun` field) is the authoritative statement of its type.
        // Its own inference is `List a` with `a` unsolved (`[]any`), which was
        // built as `[]any{}` and narrowed back with `rt.AsListT[T]`; build it AS
        // `[]T{}` instead (doc 14 lever §5.2, slot-typed construction; §1: the
        // slot's Go type is known at emit time and the literal has no value of
        // its own, so no narrowing is needed).
        if let (Expr::List(elems), GoTy::Slice(_)) = (&self.body.exprs[e], expected) {
            if elems.is_empty() && actual != *expected {
                actual = expected.clone();
            }
        }
        if *expected != GoTy::Any && actual != *expected {
            if let (Expr::Record(fields), GoTy::Named(n, _)) = (&self.body.exprs[e], expected) {
                if let Some(decl) = self.record_fields.get(n.as_str()) {
                    // `record_fields` is keyed by the GO field name (capitalised);
                    // the literal carries Sky names.
                    let mut lit: Vec<String> =
                        fields.iter().map(|(n, _)| capitalize(n.as_str())).collect();
                    let mut dec: Vec<String> = decl.iter().map(|(n, _)| n.clone()).collect();
                    lit.sort_unstable();
                    dec.sort_unstable();
                    if lit == dec {
                        actual = expected.clone();
                    }
                }
            }
            // A builtin container constructor (`Just x`, `Nothing`, `Ok x`,
            // `Err e`) has no identity beyond its payload, so an ERASED slot of
            // the same container (`rt.SkyMaybe[any]`, the field of a
            // polymorphic def's record argument, doc 14 R12) is built at the
            // slot: `rt.Just[any](x)` widens the payload into `any` for free,
            // where `rt.Just[Main_Msg](x)` had to be narrowed back with
            // `rt.MaybeCoerce[any]` (R1, "primitive join"). Only when every type
            // argument of the slot is the value's own or `any`, so a typed
            // payload never loses a type the slot keeps (doc 14 §1, lever §5.2).
            if self.builtin_container_ctor(e).is_some() {
                if let (GoTy::Named(sn, sa), GoTy::Named(an, aa)) = (expected, &actual) {
                    if sn == an
                        && (sn == "rt.SkyMaybe" || sn == "rt.SkyResult")
                        && sa.len() == aa.len()
                        && sa.iter().zip(aa).all(|(s, a)| s == a || *s == GoTy::Any)
                    {
                        actual = expected.clone();
                    }
                }
            }
            // The same rule for an ANONYMOUS struct slot: the record argument
            // of a polymorphic def, which erases its type variables (doc 14
            // R12; `Ui.button [] { onPress = Just Clicked, label = … }` is the
            // slot `struct{ Label Std_Ui_Element; OnPress rt.SkyMaybe[any] }`).
            // A literal typed more precisely than that slot
            // (`rt.SkyMaybe[Main_Msg]`) was built at its own struct and narrowed
            // back through a struct adapter (R1, "primitive join"). Both
            // shapes are known at emit time (doc 14 §1), so the literal is
            // built AT the slot (lever §5.2), each field lowered at the slot's
            // field type. Only when the two structs carry exactly the same
            // field names, so it never re-targets the literal at another shape.
            if let (Expr::Record(fields), GoTy::Struct(slot), GoTy::Struct(own)) =
                (&self.body.exprs[e], expected, &actual)
            {
                let mut lit: Vec<String> =
                    fields.iter().map(|(n, _)| capitalize(n.as_str())).collect();
                let mut dec: Vec<String> =
                    slot.iter().map(|(n, _)| n.as_str().to_string()).collect();
                let mut mine: Vec<String> =
                    own.iter().map(|(n, _)| n.as_str().to_string()).collect();
                lit.sort_unstable();
                dec.sort_unstable();
                mine.sort_unstable();
                if lit == dec && mine == dec {
                    actual = expected.clone();
                }
            }
        }
        // `expected` is threaded alongside `actual` because a KERNEL referenced as
        // a value is emitted as its raw `any`-based runtime symbol: whether that
        // needs a bridge depends on the SLOT it lands in, not on the node's own
        // inferred type. See `kernel_value_eta` / `nullary_kernel_value`.
        self.record_at_slot = record_at_slot;
        let node = self.lower_expr_inner(e, &actual, expected);
        self.record_at_slot = false;
        self.coerce_if_needed(node, expected)
    }

    fn coerce_if_needed(&mut self, x: GoExpr, expected: &GoTy) -> GoExpr {
        // `expected == Any` is an implicit upcast in Go (concrete → any); skip.
        // But `any → concrete` is a REAL narrowing (Go never auto-narrows), so we
        // must NOT skip when the SOURCE is `any` (the 02/07 mismatch class).
        if &x.ty == expected || *expected == GoTy::Any {
            return x;
        }
        // B3 (#229): in a generic def, any conversion between two different
        // Go types of which one holds a type parameter (a narrowing, a
        // container rebuild, or a `func_shape_eta` adapter from `func(T1) …`
        // to `func(any) …`) refuses the generic emit: the def is lowered
        // erased, which never needs it.
        if self.generic.is_some()
            && (generic_sig::has_tyvar(&x.ty) || generic_sig::has_tyvar(expected))
        {
            self.generic_refused = true;
        }
        // A func VALUE landing in a func SLOT of a different shape is not a
        // narrowing at all — it is an ADAPTATION, and it has a static answer.
        // See `func_shape_eta`.
        if let Some(eta) = self.func_shape_eta(&x, expected) {
            return eta;
        }
        let reason = if x.ty == GoTy::Any {
            CoerceReason::FfiReturn
        } else {
            CoerceReason::PrimitiveJoin
        };
        GoExpr::new(
            GoExprKind::Coerce {
                inner: Box::new(x.clone()),
                from: x.ty.clone(),
                to: expected.clone(),
                reason,
            },
            expected.clone(),
        )
    }

    /// The narrowing performed INSIDE an eta wrapper, categorised honestly.
    ///
    /// [`Self::coerce_if_needed`] infers a [`CoerceReason`] from the shape alone,
    /// and any `any → T` narrowing it sees is attributed to `FfiReturn`. Inside an
    /// eta wrapper that attribution is wrong: the `any` did not come back from Go
    /// FFI, it is the erased HOF slot (`func(any) bool`) being un-erased at the
    /// boundary the wrapper exists to create. Reusing the generic inference here
    /// would file every one of these under "FFI return" and quietly corrupt the
    /// doc-08 §6 origin catalogue — the same catalogue that decides which
    /// categories are lowering-closeable and which are floor. So name the reason
    /// at the site that knows it: [`CoerceReason::GenericErase`].
    ///
    /// Delegates to `coerce_if_needed` for the no-op cases (`x.ty == to`, or a
    /// widening into `any`, which Go performs implicitly) so the two paths cannot
    /// disagree about when a narrowing is needed at all.
    fn eta_narrow(&mut self, x: GoExpr, to: &GoTy) -> GoExpr {
        if &x.ty == to || *to == GoTy::Any {
            return self.coerce_if_needed(x, to);
        }
        GoExpr::new(
            GoExprKind::Coerce {
                inner: Box::new(x.clone()),
                from: x.ty.clone(),
                to: to.clone(),
                reason: CoerceReason::GenericErase,
            },
            to.clone(),
        )
    }

    /// A func VALUE flowing into a func SLOT of a different Go shape — doc 08
    /// §5.3 category 6, "polymorphic kernel-fn arg". Eta-expand at the SLOT's
    /// shape instead of emitting `rt.Coerce[func(…)…]`.
    ///
    /// WHY this is not a coercion. Go function types are nominal in their
    /// parameters and result, so `rt.Coerce[func(any) bool]` applied to a
    /// `func(Attr) bool` can never satisfy its own `v.(T)` fast path
    /// (`runtime-go/rt/rt.go`, `Coerce`). It falls through to `makeFuncAdapter`
    /// → `adaptFuncValueWithCapture`, a `reflect.MakeFunc` thunk that on EVERY
    /// invocation allocates a `[]reflect.Value`, re-boxes each argument through
    /// `reflect.ValueOf(a.Interface())`, concatenates the captured args and
    /// `reflect.Value.Call`s. The wrapper is built once per enclosing call; the
    /// reflect dispatch is paid once per ELEMENT. `Std.Ui`'s marker scan —
    /// `List.any (\a -> isMarker name a) attrs` — pays it six times per element
    /// of every layout.
    ///
    /// The shape is fully known HERE: `from` and `to` are both concrete `GoTy`s
    /// at this point. So emit the adaptation the compiler can already prove —
    /// a closure at the target shape whose params narrow inward and whose
    /// result widens back — reusing the same eta-expansion
    /// [`Self::kernel_value_eta`] (kernels) and [`Self::lower_ctor_value`]
    /// (constructors) already perform for their own shape mismatches. The ABI
    /// stays fully erased: one emit per definition, no monomorphisation, no
    /// binary growth.
    ///
    /// Returns `None` — leaving the runtime coerce in place — when the bridge
    /// is NOT statically expressible:
    ///
    ///   * the source is not itself a Go func (an `any`-typed thunk in a func
    ///     slot IS a genuine runtime narrowing);
    ///   * the ARITIES differ and the two shapes do not line up by currying
    ///     (see [`Self::curry_bridge`], which handles every shape that does:
    ///     `func(int) func(Job) Job` into a `func(int, Job) Job` slot);
    ///   * the source expression is not a func literal, a plain identifier or a
    ///     selector. The eta wrapper CALLS the source once per invocation, so a
    ///     source that is itself a call (`mkPredicate cfg`) would be
    ///     re-evaluated per element — trading a reflect dispatch for a rebuilt
    ///     closure. Those keep the once-per-slot coerce.
    ///
    /// The `None` conditions live in [`Self::func_shape_eta_applies`], because a
    /// caller needs to ask them WITHOUT running the transform.
    fn func_shape_eta(&mut self, x: &GoExpr, expected: &GoTy) -> Option<GoExpr> {
        if !Self::func_shape_eta_applies(x, expected) {
            return None;
        }
        let (GoTy::Func(from_ps, from_r), GoTy::Func(to_ps, to_r)) = (&x.ty, expected) else {
            return None;
        };
        // ── The ARITIES differ: bridge the currying statically. ────────────
        // See `curry_bridge`.
        if from_ps.len() != to_ps.len() {
            return self.curry_bridge(x, expected);
        }
        let (from_ps, from_r) = (from_ps.clone(), (**from_r).clone());
        let (to_ps, to_r) = (to_ps.clone(), (**to_r).clone());

        if self.function_value_needs_capture(x) {
            return Some(self.with_frozen_values(vec![x.clone()], |cx, values| {
                cx.func_shape_eta(&values[0], expected)
                    .expect("captured symbol preserves a proven function shape")
            }));
        }

        // ── Source is a func LITERAL: retype it in place. ──────────────────
        // Wrapping a literal in a second closure would build the inner closure
        // on every call unless Go's inliner happens to fold the direct call, so
        // rewrite the literal's own params instead: declare them at the SLOT's
        // types under fresh names and bind the body's original names to the
        // narrowed values. Measured (M1, Go 1.26, six probes × six attributes):
        // in-place ~1.8-4.2 µs/op vs ~4.3-9.0 µs/op for the wrapper form, at
        // identical allocation counts.
        if let GoExprKind::FuncLit(ps, _, body) = &x.kind {
            if ps.len() == to_ps.len() {
                let (ps, body) = (ps.clone(), body.clone());
                let mut gparams: Vec<GoParam> = Vec::new();
                let mut prelude: Vec<GoStmt> = Vec::new();
                for (i, p) in ps.iter().enumerate() {
                    if p.ty == to_ps[i] {
                        gparams.push(p.clone());
                        continue;
                    }
                    let fresh = format!("_e{}", self.local_counter);
                    self.local_counter += 1;
                    gparams.push(GoParam {
                        name: fresh.clone(),
                        ty: to_ps[i].clone(),
                    });
                    // A blank param binds nothing, so there is nothing to
                    // narrow — and `_ := …` is not Go.
                    if p.name == "_" {
                        continue;
                    }
                    let src = GoExpr::new(GoExprKind::Ident(fresh), to_ps[i].clone());
                    let narrowed = self.eta_narrow(src, &p.ty);
                    prelude.push(GoStmt::Short(p.name.clone(), narrowed));
                    // The original param may be unused; a Go LOCAL may not be.
                    prelude.push(GoStmt::Discard(GoExpr::new(
                        GoExprKind::Ident(p.name.clone()),
                        p.ty.clone(),
                    )));
                }
                // Result: widening to `any` is implicit at a Go `return`, so an
                // `any` slot needs only the declared result type changed. A
                // CONCRETE slot needs each tail return coerced.
                let mut body = body;
                if to_r != from_r && to_r != GoTy::Any {
                    body = self.coerce_tail_returns(body, &to_r);
                }
                prelude.extend(body);
                return Some(GoExpr::new(
                    GoExprKind::FuncLit(gparams, to_r, prelude),
                    expected.clone(),
                ));
            }
        }

        // ── Source is a symbol: wrap it. ──────────────────────────────────
        if !matches!(&x.kind, GoExprKind::Ident(_) | GoExprKind::Selector(_, _)) {
            return None;
        }
        let mut gparams: Vec<GoParam> = Vec::new();
        let mut args: Vec<GoExpr> = Vec::new();
        for (i, to_p) in to_ps.iter().enumerate() {
            let fresh = format!("_e{}", self.local_counter);
            self.local_counter += 1;
            gparams.push(GoParam {
                name: fresh.clone(),
                ty: to_p.clone(),
            });
            let a = GoExpr::new(GoExprKind::Ident(fresh), to_p.clone());
            args.push(self.eta_narrow(a, &from_ps[i]));
        }
        let call = GoExpr::new(GoExprKind::Call(Box::new(x.clone()), args), from_r.clone());
        let ret = self.eta_narrow(call, &to_r);
        Some(GoExpr::new(
            GoExprKind::FuncLit(gparams, to_r, vec![GoStmt::Return(Some(ret))]),
            expected.clone(),
        ))
    }

    /// Exactly [`Self::func_shape_eta`]'s `None` conditions, as a predicate with
    /// no side effects — so `func_shape_eta` returning `Some` is equivalent to
    /// this returning `true`.
    ///
    /// `func_shape_eta` mints `_e{n}` names off `self.local_counter` as it goes,
    /// so "call it and discard the result if I don't like the answer" is not
    /// free: every later temporary in the same function body shifts number, and
    /// emitted Go with nothing to do with the decision changes. A caller that
    /// must know whether the eta will succeed BEFORE committing to it — see
    /// [`Self::list_hof_typed`] — asks here instead. One shared predicate is
    /// what keeps the two from drifting: a `None` condition added to the
    /// transform without being added here would let `list_hof_typed` burn
    /// counters on a path it then abandons.
    fn func_shape_eta_applies(x: &GoExpr, expected: &GoTy) -> bool {
        let (GoTy::Func(from_ps, from_r), GoTy::Func(to_ps, to_r)) = (&x.ty, expected) else {
            return false;
        };
        if from_ps.len() != to_ps.len() {
            return Self::curry_shape_ok(&x.ty, expected);
        }
        // A narrowing into a SLICE or a MAP is not a type assertion — codegen
        // renders it `rt.AsListT[T]` / `rt.AsMapT[V]`, both of which REBUILD the
        // container element-by-element. Inside an eta closure that rebuild is
        // paid per INVOCATION, so a `List.foldl` whose accumulator is a `Dict`
        // would copy the whole accumulator on every element — O(n·k) where the
        // reflect adapter hands the same map through in O(1). Never trade an
        // O(1) reflect box for an O(n) copy: leave those to the runtime coerce.
        // A `Dict` (`GoTy::Map`) is NOT in this set any more: since v0.29.0 a
        // Dict is the persistent `rt.SkyDict[V]`, and `rt.AsMapT[V]` passes a
        // `SkyDict[V]` through in O(1) (the erased kernels keep a Dict's value
        // type), so the eta's narrowing costs what the reflect adapter's
        // `Coerce` did, without the per-call `reflect.Call`.
        let rebuilds = |t: &GoTy| matches!(t, GoTy::Slice(_));
        if from_ps
            .iter()
            .zip(to_ps.iter())
            .any(|(f, t)| f != t && rebuilds(f))
            || (to_r != from_r && rebuilds(to_r))
        {
            return false;
        }
        match &x.kind {
            GoExprKind::FuncLit(ps, _, _) => ps.len() == to_ps.len(),
            _ => true,
        }
    }

    /// A func VALUE whose Go arity differs from the func SLOT it lands in, where
    /// the two shapes line up by currying. Sky curries and Go does not, so one
    /// Sky type has several Go shapes: `withRank : Int -> Job -> Job` defined
    /// with ONE parameter (`withRank n = update (…)`) emits
    /// `func(int) func(Job) Job`, while every slot of that Sky type is the flat
    /// `func(int, Job) Job` (`sky_ty_to_go` flattens the arrow spine).
    ///
    /// Both shapes are known at emit time (doc 14 §1), so emit the adaptation
    /// statically (doc 14 lever §5.1, eta-expansion at the slot's shape): a
    /// closure at the slot's shape that applies the source group by group,
    /// `func(_e0 int, _e1 Job) Job { return Main_withRank(_e0)(_e1) }`, and the
    /// reverse when the source takes more arguments than one slot layer gives
    /// (a nested closure collects the rest). Before this, the value went to the
    /// runtime `rt.CoerceFuncSlot` adapter, which handles only the
    /// uncurried-to-curried direction: it called `withRank` with the first
    /// argument, dropped the second, and returned the zero `Job` — a silent
    /// wrong value that panicked at the next pattern match.
    ///
    /// A source that is not a plain symbol is bound once in an IIFE first, so a
    /// call is never re-evaluated per invocation. Returns `None` exactly when
    /// [`Self::curry_shape_ok`] is false.
    fn curry_bridge(&mut self, x: &GoExpr, expected: &GoTy) -> Option<GoExpr> {
        if !Self::curry_shape_ok(&x.ty, expected) {
            return None;
        }
        if !self.function_value_needs_capture(x) && matches!(&x.kind, GoExprKind::Ident(_)) {
            return Some(self.curry_bridge_at(x.clone(), expected));
        }
        let tmp = self.fresh_temp();
        let bound = GoExpr::new(GoExprKind::Ident(tmp.clone()), x.ty.clone());
        let inner = self.curry_bridge_at(bound, expected);
        Some(GoExpr::new(
            GoExprKind::Block(vec![
                GoStmt::Short(tmp, x.clone()),
                GoStmt::Return(Some(inner)),
            ]),
            expected.clone(),
        ))
    }

    /// The closure at the slot's shape `slot` around `callee` (a symbol).
    fn curry_bridge_at(&mut self, callee: GoExpr, slot: &GoTy) -> GoExpr {
        let GoTy::Func(sps, sr) = slot else {
            return self.eta_narrow(callee, slot);
        };
        let (sps, sr) = (sps.clone(), (**sr).clone());
        let (params, args) = self.curry_fresh_params(&sps);
        let body = self.curry_apply(callee, args, &sr);
        GoExpr::new(
            GoExprKind::FuncLit(params, sr, vec![GoStmt::Return(Some(body))]),
            slot.clone(),
        )
    }

    /// Fresh Go params of the given types, with an `Ident` argument for each.
    fn curry_fresh_params(&mut self, tys: &[GoTy]) -> (Vec<GoParam>, Vec<GoExpr>) {
        let mut params = Vec::new();
        let mut args = Vec::new();
        for t in tys {
            let fresh = format!("_e{}", self.local_counter);
            self.local_counter += 1;
            params.push(GoParam {
                name: fresh.clone(),
                ty: t.clone(),
            });
            args.push(GoExpr::new(GoExprKind::Ident(fresh), t.clone()));
        }
        (params, args)
    }

    /// Apply `callee` to the `pending` slot arguments, one Go parameter group at
    /// a time, and produce a value of the slot's result type `slot_ret`. When the
    /// pending arguments do not fill the callee's next group, the slot's result
    /// is itself a func: a nested closure collects the rest. Mirrors
    /// [`Self::curry_apply_ok`] step by step.
    fn curry_apply(&mut self, callee: GoExpr, mut pending: Vec<GoExpr>, slot_ret: &GoTy) -> GoExpr {
        // Clone the parts: `GoTy` implements `Drop`, so a pattern cannot move
        // out of it.
        let (cps, cr) = match &callee.ty {
            GoTy::Func(cps, cr) => (cps.clone(), cr.clone()),
            _ => return self.eta_narrow(callee, slot_ret),
        };
        if pending.len() >= cps.len() {
            let rest = pending.split_off(cps.len());
            let args: Vec<GoExpr> = pending
                .into_iter()
                .zip(cps.iter())
                .map(|(a, p)| self.eta_narrow(a, p))
                .collect();
            let call = GoExpr::new(GoExprKind::Call(Box::new(callee), args), (*cr).clone());
            if rest.is_empty() {
                return self.curry_result(call, slot_ret);
            }
            return self.curry_apply(call, rest, slot_ret);
        }
        let GoTy::Func(sps, sr) = slot_ret else {
            return self.eta_narrow(callee, slot_ret);
        };
        let (sps, sr) = (sps.clone(), (**sr).clone());
        let (params, more) = self.curry_fresh_params(&sps);
        pending.extend(more);
        let body = self.curry_apply(callee, pending, &sr);
        GoExpr::new(
            GoExprKind::FuncLit(params, sr, vec![GoStmt::Return(Some(body))]),
            slot_ret.clone(),
        )
    }

    /// The fully applied call, adapted to the slot's result type: a func result
    /// of another shape is bridged again, anything else narrows (R2).
    fn curry_result(&mut self, call: GoExpr, slot_ret: &GoTy) -> GoExpr {
        if call.ty == *slot_ret {
            return call;
        }
        if matches!((&call.ty, slot_ret), (GoTy::Func(_, _), GoTy::Func(_, _))) {
            if let Some(b) = self.curry_bridge(&call, slot_ret) {
                return b;
            }
        }
        self.eta_narrow(call, slot_ret)
    }

    /// Whether a func of Go type `src` can be bridged to the func slot `slot` by
    /// [`Self::curry_bridge`]: applying it group by group consumes exactly the
    /// slot's arguments (collecting more from a func-typed slot result when a
    /// group is not yet full). A side-effect-free predicate, so
    /// [`Self::func_shape_eta_applies`] can ask it.
    fn curry_shape_ok(src: &GoTy, slot: &GoTy) -> bool {
        // Grouping changes must not hide a per-invocation slice rebuild.
        // Such a callback keeps the erased HOF path, as for equal arities.
        let flatten = |ty: &GoTy| {
            let mut current = ty.clone();
            let mut params = Vec::new();
            loop {
                match current.into_func() {
                    Ok((ps, ret)) if !ps.is_empty() => {
                        params.extend(ps);
                        current = ret;
                    }
                    Ok((ps, ret)) => return (params, GoTy::Func(ps, Box::new(ret))),
                    Err(ret) => return (params, ret),
                }
            }
        };
        let (from, from_ret) = flatten(src);
        let (to, to_ret) = flatten(slot);
        if from
            .iter()
            .zip(&to)
            .any(|(a, b)| a != b && matches!(a, GoTy::Slice(_)))
            || (from_ret != to_ret && matches!(to_ret, GoTy::Slice(_)))
        {
            return false;
        }
        match slot {
            GoTy::Func(sps, sr) if !sps.is_empty() => Self::curry_apply_ok(src, sps.len(), sr),
            _ => false,
        }
    }

    fn curry_apply_ok(callee: &GoTy, pending: usize, slot_ret: &GoTy) -> bool {
        let GoTy::Func(cps, cr) = callee else {
            return false;
        };
        if cps.is_empty() {
            return false;
        }
        if pending >= cps.len() {
            let rest = pending - cps.len();
            // Every argument is consumed: `curry_result` always adapts the
            // result (a func bridged again, anything else narrowed).
            return rest == 0 || Self::curry_apply_ok(cr, rest, slot_ret);
        }
        match slot_ret {
            GoTy::Func(sps, sr) if !sps.is_empty() => {
                Self::curry_apply_ok(callee, pending + sps.len(), sr)
            }
            _ => false,
        }
    }

    /// Coerce every TAIL return of a statement list to `to`. Descends only into
    /// STATEMENT containers — an IIFE (`GoExprKind::Block`) nested in an
    /// expression carries its own returns, which belong to that IIFE's result
    /// type, not to this function's.
    fn coerce_tail_returns(&mut self, body: Vec<GoStmt>, to: &GoTy) -> Vec<GoStmt> {
        // One level per level of the tree it walks: grow the stack on demand.
        base::ensure_stack(|| {
            body.into_iter()
                .map(|s| match s {
                    GoStmt::Return(Some(e)) => GoStmt::Return(Some(self.eta_narrow(e, to))),
                    GoStmt::If(c, t, e) => GoStmt::If(
                        c,
                        self.coerce_tail_returns(t, to),
                        self.coerce_tail_returns(e, to),
                    ),
                    GoStmt::IfTypeAssert {
                        binder,
                        ok,
                        subj,
                        ty,
                        then,
                    } => GoStmt::IfTypeAssert {
                        binder,
                        ok,
                        subj,
                        ty,
                        then: self.coerce_tail_returns(then, to),
                    },
                    GoStmt::Loop(b) => GoStmt::Loop(self.coerce_tail_returns(b, to)),
                    other => other,
                })
                .collect()
        })
    }

    fn lower_expr_inner(&mut self, e: ExprId, actual: &GoTy, expected: &GoTy) -> GoExpr {
        match &self.body.exprs[e] {
            Expr::Int(n) => {
                if let Some(ty::numeric::NumericShape::Number(p)) = self.numeric.expressions.get(&e)
                {
                    let kind = self.number_expr(ty::numeric::NumberEvidence::Param(*p));
                    call_rt(
                        "rt.NumberLiteral",
                        vec![
                            kind,
                            GoExpr::new(GoExprKind::IntLit(*n), GoTy::Bare(Prim::Int)),
                        ],
                        GoTy::Any,
                    )
                } else {
                    GoExpr::new(GoExprKind::IntLit(*n), actual.clone())
                }
            }
            Expr::Float(f) => GoExpr::new(GoExprKind::FloatLit(*f), GoTy::Bare(Prim::Float)),
            Expr::Str(s) => GoExpr::new(GoExprKind::StrLit(s.to_string()), GoTy::Bare(Prim::Str)),
            Expr::Bool(b) => GoExpr::new(GoExprKind::BoolLit(*b), GoTy::Bare(Prim::Bool)),
            Expr::Chr(s) => rune_lit(s),
            Expr::Unit => GoExpr::new(GoExprKind::Ident("struct{}{}".into()), GoTy::Unit),
            Expr::Var(res) => {
                let res = res.clone();
                self.lower_numeric_reference(e)
                    .unwrap_or_else(|| self.lower_var(res, actual, expected))
            }
            Expr::Call(callee, args) => self.lower_call(*callee, args, actual),
            Expr::Binop { op, lhs, rhs, .. } => self.lower_binop(op.as_str(), *lhs, *rhs, actual),
            Expr::Negate(inner) => {
                let x = self.lower_expr(*inner, actual);
                let ty = x.ty.clone();
                // A `number` operand that is not a Go `int`/`float64` (an
                // annotation's `number`, an unconstrained helper param) is a Go
                // `any`: `0 - x` does not build on it ("mismatched types untyped
                // int and any", v0.29.2). `rt.Negate` dispatches on the value,
                // as `negate x` does; the use site narrows the `any` result.
                if !matches!(ty, GoTy::Bare(Prim::Int) | GoTy::Bare(Prim::Float)) {
                    let w = self.widen(x);
                    return call_rt("rt.Negate", vec![w], GoTy::Any);
                }
                // Int negation is CHECKED (v0.33.0 P6): `-minInt` has no Int.
                // `rt.NegInt` is inlinable, so a literal operand still folds
                // in the Go compiler.
                if ty == GoTy::Bare(Prim::Int) {
                    return call_rt("rt.NegInt", vec![x], ty);
                }
                GoExpr::new(
                    GoExprKind::Binary(
                        GoBin::Sub,
                        Box::new(GoExpr::new(GoExprKind::IntLit(0), ty.clone())),
                        Box::new(x),
                    ),
                    ty,
                )
            }
            Expr::If { arms, els } => self.lower_if(arms, *els, actual),
            Expr::Let { defs, body } => self.lower_let_expr(defs, *body, actual),
            Expr::Access(base, field) => {
                let b = self.lower_expr(*base, &GoTy::Any);
                let cap = capitalize(field.as_str());
                // Field access on an `any`-typed base — a lambda param pinned to a
                // list element the combinator erased to `any` (`\r -> r.tx.account`
                // over a `[]any` `Dict.get` result), or a raw untyped kernel value.
                // Go's `.Field` selector is invalid on `any`, so route through the
                // runtime's reflective `rt.Field`. Typed `Any` so the use slot
                // narrows it (matches the oracle's `rt.Field(r, "AmountCents")`).
                if b.ty == GoTy::Any {
                    return GoExpr::new(
                        GoExprKind::Call(
                            Box::new(GoExpr::new(GoExprKind::Ident("rt.Field".into()), GoTy::Any)),
                            vec![
                                b,
                                GoExpr::new(GoExprKind::StrLit(cap), GoTy::Bare(Prim::Str)),
                            ],
                        ),
                        GoTy::Any,
                    );
                }
                // A record ALIAS is NOT monomorphised: a generic field
                // (`type alias Payload a = { value : a, ... }`) erases to a Go
                // `any` field (`Value any`) regardless of the instantiation. When
                // that `any` field is consumed at a CONCRETE slot — directly
                // (`p.value` with `p : Payload Int`) OR after being carried in an
                // ADT variant and re-bound in a case arm (`Filled rec -> rec.value`,
                // where the variant field `V0 Main_Payload_R` binds `rec`
                // nominally) — Go rejects the uncoerced `any` in the concrete
                // context (`cannot use v.Value (any) as int`). Narrow it via
                // `rt.Coerce`, mirroring the container-payload narrowing in
                // `bind_field_pat` / the cons-tail reads. Only fires when the
                // field's DECLARED Go type is `any` and the use slot is concrete —
                // concrete-typed fields keep byte-identical emission.
                let declared_field_ty: Option<GoTy> = match &b.ty {
                    GoTy::Struct(fs) => fs
                        .iter()
                        .find(|(n, _)| n.as_str() == cap)
                        .map(|(_, t)| t.clone()),
                    GoTy::Named(n, args) => {
                        let sky = self
                            .record_fields
                            .get(n)
                            .and_then(|fs| fs.iter().find(|(fn_, _)| fn_.as_str() == cap))
                            .map(|(_, t)| t.clone());
                        // The declared field type is over the record's OWN
                        // type variables; the selector has the type of the
                        // BASE'S instantiation, as `lower_update` and
                        // `lower_record` write it. In a generic def the base
                        // is `Facts_R[T1]` and `v_0.Actions` is
                        // `[]Action_R[T1]`: typing it with the variables
                        // erased (`[]Action_R[any]`) hid the widening into an
                        // erased callee's slot from the B3 check, and the
                        // generic def failed `go build` (v0.34.0, #229).
                        let inst: HashMap<Name, GoTy> = if args.is_empty() {
                            HashMap::new()
                        } else {
                            self.env
                                .record_params
                                .get(n)
                                .map(|ps| ps.iter().cloned().zip(args.iter().cloned()).collect())
                                .unwrap_or_default()
                        };
                        sky.map(|t| {
                            if inst.is_empty() {
                                self.goty(&t)
                            } else {
                                let m = self.cur_module.clone();
                                let gt = sky_ty_to_go_params(&t, self.env, Some(&m), &inst);
                                self.register_used(std::slice::from_ref(&gt));
                                gt
                            }
                        })
                    }
                    _ => None,
                };
                if declared_field_ty.as_ref() == Some(&GoTy::Any) && *actual != GoTy::Any {
                    let sel = GoExpr::new(GoExprKind::Selector(Box::new(b), cap), GoTy::Any);
                    return self.coerce_if_needed(sel, actual);
                }
                // The selector's Go type is the STRUCT'S OWN field type. Go
                // decided it at the `type … struct` declaration; nothing at the
                // use site can change what `v_0.Gamma` statically is.
                //
                // This used to fall back to `actual` (the expected slot) for
                // every non-func field, which inverted the direction of truth: in
                // a def-return slot `actual` is frequently `any`, so a field the
                // emitted struct declares `int` was typed `any` and the outer
                // `coerce_if_needed` narrowed it straight back —
                //
                //     pick : Rec -> Int
                //     pick r = r.gamma      ==>  return rt.AsInt(v_0.Gamma)
                //
                // a runtime narrowing on a fully-HM-typed expression, and a
                // widening of the runtime-narrowing floor. (`r.gamma + 0` was the
                // control: the binop pinned the operand type and the same read
                // emitted `v_0.Gamma + 0` with no narrowing at all — the read was
                // never the problem, the slot-typing was.)
                //
                // The func-typed case is the same rule, and was the only part of
                // it previously honoured: `lower_call` reads a callee field's
                // param types off this node to coerce `any`-returning kernel args
                // (`rt.Basics_not`) into the concrete param slot (`bool`).
                //
                // `declared_field_ty` is computed above and covers both spellings
                // (a `GoTy::Struct` inline record and a `GoTy::Named` alias). The
                // `Any`-declared case already returned above; what reaches here is
                // a CONCRETE declared type, or `None` when the base is neither
                // shape (a type-var / erased base — keep the slot type, which is
                // all we know).
                let field_ty = declared_field_ty.unwrap_or_else(|| actual.clone());
                GoExpr::new(GoExprKind::Selector(Box::new(b), cap), field_ty)
            }
            Expr::Record(fields) => self.lower_record(fields, actual),
            Expr::Update { base, fields } => self.lower_update(*base, fields, actual),
            Expr::Tuple(elems) => self.lower_tuple(elems, actual),
            Expr::List(elems) => self.lower_list(elems, actual),
            Expr::Lambda { params, body } => {
                // A row-polymorphic lambda CAF's root lambda is lowered against its
                // ERASED function type (see `caf_lambda_row_poly_ty`).
                if Some(e) == self.body.root {
                    if let Some(erased) = self.caf_lambda_ty.clone() {
                        let function = self.lower_lambda(params, *body, &erased);
                        return self.freeze_closure_context(function, *body);
                    }
                }
                let slot = if matches!(expected, GoTy::Func(_, _))
                    && !closure::slot_loses_lambda_types(actual, expected, params.len())
                {
                    expected
                } else {
                    actual
                };
                let function = self.lower_lambda(params, *body, slot);
                self.freeze_closure_context(function, *body)
            }
            Expr::Case { subject, branches } => self.lower_case(*subject, branches, actual),
            Expr::Accessor(field) => {
                // `.field` as a function value: `rt.FieldGetter("Field")`, one
                // shared Go closure body for every accessor. An inline
                // `func(_r any) any { return rt.Field(_r, "Field") }` was one Go
                // function per use: 2,198 in a large web:app client, each with its
                // own code and function-table entry (#547 round 2).
                let f = capitalize(field.as_str());
                GoExpr::new(
                    GoExprKind::Ident(format!("rt.FieldGetter(\"{f}\")")),
                    // Type it as the `func(any) any` it actually IS, not bare `any`.
                    // A consumer that applies it (`… |> .field`, `List.map .field
                    // xs`) then sees the closure's `any` RESULT and narrows it to
                    // the concrete slot via `coerce_if_needed`; typing it `any`
                    // made the application result inherit the slot type and skip
                    // the narrowing, so `rt.Field`'s `any` reached e.g. a `return
                    // int` unconverted (issue #161).
                    GoTy::Func(vec![GoTy::Any], Box::new(GoTy::Any)),
                )
            }
            // A parse/resolve recovery node. Its diagnostic halts the build
            // before lowering, so reaching it here is a compiler bug.
            Expr::Error => self.ice("an error-recovery expression reached lowering".into()),
        }
    }

    /// The user-facing error for a Go-FFI / unknown-module reference
    /// `pkg.fun` that lowering cannot emit. Shared by the call path and the
    /// bare-value path so the two never drift apart.
    fn unresolved_foreign_msg(&self, pkg: &str, fun: &str) -> String {
        let sky_namespaced = hir::is_reserved_sky_namespace(pkg);
        if sky_namespaced {
            format!(
                "unknown Sky module `{pkg}`, so `{pkg}.{fun}` cannot be resolved. \
                 Check the spelling of the import — Sky stdlib modules live under \
                 `Std.*` and `Sky.Core.*` / `Sky.Http.*` (e.g. `Sky.Core.List`, \
                 `Std.Db`). This is not a Go-FFI package; `sky install` won't fetch it."
            )
        } else if self
            .ffi
            .has_ffi_slot(&format!("SkyStaleFfiSurface:{pkg}.{fun}"))
        {
            // Marker recorded by `ffi::load_surface` (`ffi::surface::stale_marker`)
            // for a binding of a pre-format-3 surface whose old wrapper cannot
            // be called soundly.
            format!(
                "the Go-FFI surface for `{pkg}` predates surface format 3: since \
                 v0.27.0 every Go value crosses the FFI boundary typed and checked, \
                 and `{pkg}.{fun}` passes a value its old wrapper converts unsoundly \
                 (a Go pointer, an unsigned or narrow integer, a map key, an opaque \
                 Go value or a callback). Fix: run `sky install` to regenerate the \
                 surface. see docs/migration/v0.27.md#ffi-surface-format-3"
            )
        } else if self.ffi.has_package(pkg) {
            format!(
                "no such Go-FFI function `{pkg}.{fun}` — the FFI surface for `{pkg}` \
                 is present but exports no such function, or it takes a value that \
                 cannot be produced from Sky (such as a Go `error` parameter). It \
                 cannot be called from Sky."
            )
        } else {
            format!(
                "`{pkg}` has no generated FFI surface, so `{pkg}.{fun}` cannot be \
                 resolved. Run `sky install` to fetch and inspect its Go module — \
                 the `sky-ffi/` surface is a generated build artifact (regenerated \
                 from your `sky.toml` dependencies), not committed to the repo."
            )
        }
    }

    /// Record an internal compiler error and return a placeholder.
    ///
    /// Lowering never emits `nil` for a value it cannot resolve: a `nil` builds,
    /// and panics at run time the first time it is used. An ICE is a hard
    /// lowering error, so the build driver aborts before `go build` and the
    /// placeholder below is never compiled.
    fn ice(&mut self, what: String) -> GoExpr {
        self.error(format!(
            "internal compiler error: {what} (in module {}). Sky refuses to emit \
             `nil` in its place. Please report this at \
             https://github.com/anzellai/sky/issues with the program that caused it.",
            self.cur_module
        ));
        GoExpr::new(GoExprKind::Nil, GoTy::Any)
    }

    fn lower_var(&mut self, res: Res, actual: &GoTy, expected: &GoTy) -> GoExpr {
        match res {
            Res::Local(id) => {
                let name = self
                    .local_names
                    .get(&id)
                    .cloned()
                    // Fallback must match `fresh_local_named`'s default-hint
                    // format (`v_<id>`), NOT `v<id>` — else a reference lowered
                    // before its binder registered (`undefined: v4`) diverges
                    // from the eventual `v_4` declaration.
                    .unwrap_or_else(|| format!("v_{}", id.0));
                // Use the local's DECLARED Go type, not the caller's expected
                // slot type — the outer `lower_expr` coerces to `expected`. A
                // param declared `RetryPolicy_R` must not report itself as a
                // body-inferred subset record.
                let ty = self
                    .local_tys
                    .get(&id)
                    .cloned()
                    .unwrap_or_else(|| actual.clone());
                GoExpr::new(GoExprKind::Ident(name), ty)
            }
            Res::Def(d) => {
                // A bare record-alias constructor used as a value/first-class
                // function (`Result.map3 Profile …`, `List.map Piece …`): eta
                // to a closure over its fields, same as a `Res::Ctor` value.
                if let Some(pin) = self.record_ctor_pin(d) {
                    return self.lower_ctor_value(d, actual, expected, Some(pin));
                }
                if let Some(raw) = self.kernel_alias.get(&d) {
                    // value-reference to a kernel-alias: use the runtime symbol.
                    // A NULLARY kernel value (`Dict.empty = Ffi.kernel "Dict_empty"`,
                    // `Cmd.none`) whose runtime symbol is a zero-arg func must be
                    // CALLED here too — the alias def carries no params, so a bare
                    // `rt.Dict_empty` is a `func() any` and a typed slot panics.
                    let go = alias_go_name(raw);
                    let nullary = raw
                        .split_once('_')
                        .is_some_and(|(m, f)| crate::kernel::is_nullary_kernel_value(m, f));
                    if nullary {
                        self.nullary_kernel_value(&go, actual, expected)
                    } else if let Some(eta) = self.kernel_value_eta(&go, expected) {
                        // Point-free alias of an arity-≥1 kernel
                        // (`joinStr = String.append`) landing in a concretely-typed
                        // func slot — eta-expand rather than emit the raw
                        // `func(any…) any` symbol. See `kernel_value_eta`.
                        eta
                    } else if let Some(n) = crate::kernel::generic_kernel_value_tyargs(&go) {
                        // A GENERIC runtime kernel used as a first-class value
                        // (`JsonEnc.list identity args`): Go requires the type
                        // args explicit — `any(rt.Basics_identity)` is rejected
                        // ("cannot use generic function … without instantiation").
                        // Instantiate with `any` (Sky's polymorphism erases to
                        // `any` here). A directly-called reference never reaches
                        // this arm — Go infers the args at the call site.
                        let inst = format!("{go}[{}]", ["any"].repeat(n).join(", "));
                        GoExpr::new(
                            GoExprKind::Ident(inst),
                            self.erased_kernel_value_type(&go, actual),
                        )
                    } else {
                        GoExpr::new(
                            GoExprKind::Ident(go.clone()),
                            self.erased_kernel_value_type(&go, actual),
                        )
                    }
                } else if let Some(e) = self.defs.get(&d) {
                    self.discovered.push(d);
                    let go = top_go_name(&e.module_name, &e.name);
                    if e.body.params.is_empty() {
                        // A zero-param top-level binding is emitted as a zero-arg
                        // Go thunk `func M_x() T` (every top-level def becomes a
                        // func, doc 08 §3). Referenced in a *value* slot it must
                        // be CALLED to yield the value — a bare `M_x` is a
                        // `func() T`, not a `T` (Limitation #7 value-slot class,
                        // e.g. `Sky_Test_runMain(tests)`, `Cmd.perform someTask`).
                        // A def WITH params is a genuine function value (HOF
                        // callback) and stays bare.
                        //
                        // When the def's ACTUAL Go return type is `any` — e.g. a
                        // row-polymorphic value `ada = bump {name, age}` whose
                        // callee `bump` returns `any` — but the CALLER's local
                        // inference typed this reference as a concrete struct
                        // (`{name}` from a later `ada.name`), the two disagree and
                        // `go build` rejects `Main_ada().Name` (the func returns
                        // `any`, which has no fields). Trust the def's real return
                        // type: emit the call as `any` so field reads route
                        // through `rt.Field` (see `Expr::Access`). Only overrides
                        // toward `any` (never away from a concrete type), so every
                        // ordinary zero-param call is byte-identical.
                        // NOTE: `actual` (the caller's region inference) can
                        // disagree with the func's REAL emitted return, and NOT only
                        // by full erasure to `any`: an unannotated def whose body
                        // infers `[]any` in isolation but is pinned to a concrete
                        // `[]map[string]string` by THIS consumer leaves the func
                        // emitting `[]any` while `actual` says the concrete slice
                        // (13-skyshop `listAllProducts` into a `Model.products`
                        // update). Typing the call by `actual` there skips the
                        // coercion (types look equal) and `go build` rejects the
                        // `[]any` value in the concrete field. Type the call by the
                        // func's real return (`def_result_tys` invariant: equals what
                        // `lower_def` emits) so the outer `coerce_if_needed` bridges
                        // it to the slot (`rt.AsListT[map[string]string](…)`). When
                        // `def_ret` and `actual` agree (the common case) this is
                        // byte-identical; `any` field reads still route through
                        // `rt.Field` because `def_ret == any → call_ty == any`.
                        // In the CALLER's module, as before #350 C4 (F11).
                        let m = self.cur_module.clone();
                        let call_ty = match self.def_result_goty(d, &m) {
                            Some(t) => t,
                            None => actual.clone(),
                        };
                        let fn_ty = GoTy::Func(vec![], Box::new(call_ty.clone()));
                        GoExpr::new(
                            GoExprKind::Call(
                                Box::new(GoExpr::new(GoExprKind::Ident(go), fn_ty)),
                                vec![],
                            ),
                            call_ty,
                        )
                    } else {
                        // A def WITH params referenced as a first-class VALUE (a
                        // HOF callback: `List.map bump xs`). The emitted symbol
                        // `Main_bump` has exactly the Go signature `lower_def`
                        // produced, and `def_param_tys`/`def_result_tys` ARE that
                        // signature by invariant. The caller's `actual` is its own
                        // region inference for the callback slot, which can be MORE
                        // typed than the symbol really is: a row-polymorphic
                        // annotated def (`bump : { r | a : Int } -> { r | a : Int }`)
                        // emits `func(any) any` (open row → `GoTy::Any`,
                        // goty.rs:226-228), while a `List.map bump [rec]` site infers
                        // the callback slot as `func(Rec) Rec`. Typing the reference
                        // by `actual` there LIES about the symbol, and the typed-map
                        // path (`list_hof_typed`) then trusts `f.ty`, proves the
                        // shape, and emits `rt.List_mapT[Rec, Rec](Main_bump, …)` —
                        // which `go build` rejects because `Main_bump` is
                        // `func(any) any` (the two emission decisions disagree). Type
                        // the reference by the symbol's REAL Go signature so the
                        // `provable` check downstream refuses the typed twin and
                        // falls back to the erased `rt.List_mapAny`, whose `any` slot
                        // the `func(any) any` symbol fits. Mirrors the zero-param
                        // `def_result_tys` rule above; byte-identical whenever `actual`
                        // already agrees with the emitted signature (a closed-record
                        // callback, the common case).
                        let callee_mod = e.module_name.clone();
                        let real_params: Option<Vec<GoTy>> = self.def_param_gotys(d, &callee_mod);
                        let real_ret = self.def_result_goty(d, &callee_mod);
                        let ref_ty = match (real_params, real_ret) {
                            (Some(ps), Some(r)) => GoTy::Func(ps, Box::new(r)),
                            _ => actual.clone(),
                        };
                        // A generic def (#229) has no bare value form: name its
                        // `any` instantiation, whose signature is exactly the
                        // erased slots `ref_ty` is built from (`generic_sig`, B1).
                        let go = match self.generic_sigs.get(&d) {
                            Some(sig) if self.generic_verdict(d) => {
                                format!("{go}[{}]", vec!["any"; sig.tparams.len()].join(", "))
                            }
                            _ => go,
                        };
                        GoExpr::new(GoExprKind::Ident(go), ref_ty)
                    }
                } else {
                    // A reference to a top-level value that has NO definition in
                    // the program. This used to emit `nil`, which `go build`
                    // accepts and which panicked (`NilDereference`) the first
                    // time the value was called: a dangling `exposing` entry
                    // reached here that way. The resolver now rejects that shape
                    // ([E1015] / [E1001]), so arriving here is a compiler bug.
                    // Refuse to emit a nil for it: a hard lowering error aborts
                    // the build before `go build`.
                    let what = match self.db.def_loc(d) {
                        Some(l) => {
                            format!("`{}.{}`", self.db.module_name(l.module), l.name.as_str())
                        }
                        None => format!("definition #{}", d.0),
                    };
                    self.ice(format!("a reference to {what} has no definition to emit"))
                }
            }
            Res::Kernel { module, func } => {
                let go = kernel_go_name(module.as_str(), func.as_str());
                if crate::kernel::is_nullary_kernel_value(module.as_str(), func.as_str()) {
                    self.nullary_kernel_value(&go, actual, expected)
                } else if let Some(eta) = self.kernel_value_eta(&go, expected) {
                    // Same point-free class as the kernel-alias arm above, for a
                    // DIRECT kernel reference. See `kernel_value_eta`.
                    eta
                } else if let Some(n) = crate::kernel::generic_kernel_value_tyargs(&go) {
                    // A GENERIC runtime kernel used as a first-class value
                    // (`JsonEnc.list identity args`): Go requires the type args
                    // explicit — `any(rt.Basics_identity)` is rejected ("cannot
                    // use generic function … without instantiation"). Instantiate
                    // with `any` (Sky's polymorphism erases to `any` here). A
                    // directly-called reference never reaches this arm — Go infers
                    // the args at the call site.
                    let inst = format!("{go}[{}]", ["any"].repeat(n).join(", "));
                    GoExpr::new(
                        GoExprKind::Ident(inst),
                        self.erased_kernel_value_type(&go, actual),
                    )
                } else {
                    GoExpr::new(
                        GoExprKind::Ident(go.clone()),
                        self.erased_kernel_value_type(&go, actual),
                    )
                }
            }
            Res::Ctor(cr) => {
                let pin = self.pinned_union_go(cr.type_);
                self.lower_ctor_value(cr.def, actual, expected, pin)
            }
            Res::Foreign { package, name } => {
                // A Go-FFI reference used as a VALUE. A function with a wrapper
                // lowers to a closure over it (`ffi_value`). Anything else (an
                // unknown module, a missing or zero-arg function) used to emit
                // `nil` with only a warning, a silent runtime panic; it is now the
                // same hard lowering error the call path reports. (`sky test`
                // keys its "suite did not resolve" note on the warning, so it
                // stays.)
                let (pkg, fun) = (package.as_str(), name.as_str());
                if let Some((sym, _typed)) = self.ffi.call_symbol(pkg, fun) {
                    if let Some(v) = self.ffi_value(&sym) {
                        self.ffi_used.insert(pkg.to_string());
                        return v;
                    }
                }
                self.warn(format!("foreign ref {pkg}.{fun}"));
                let msg = self.unresolved_foreign_msg(pkg, fun);
                self.error(msg);
                GoExpr::new(GoExprKind::Nil, GoTy::Any)
            }
            // The resolver reports every `Res::Error` it produces, and the build
            // halts on those diagnostics before lowering runs.
            // Lowering reads the body with every bind line elaborated to the
            // `andThen` the type checker chose (`DefEntry::body`). A placeholder
            // left means the checker made no choice, and it reported that bind
            // line, so the build halted before lowering
            // (docs/design/let-bind-lines.md §4, §5).
            Res::BindAndThen => {
                self.ice("a bind line (`p <- e`) reached lowering with no chosen `andThen`".into())
            }
            Res::Error => self.ice("an unresolved name reached lowering".into()),
        }
    }

    /// Emit a nullary kernel *value* (`Dict.empty`, `Cmd.none`, `Uuid.v7`,
    /// `Math.pi`): its runtime symbol is a zero-arg func, so CALL it (a bare
    /// `func() T` in a value slot panics). The symbol returns Go `any`
    /// (`func Dict_empty() any`, `func Uuid_v7() any`).
    ///
    /// Historically the call node was typed `actual` — a LIE about the symbol.
    /// The lie is harmless while the value is only widened (`any(rt.Dict_empty())`
    /// is valid Go whatever the node claims), which is why it survived; it becomes
    /// a defect the moment the value lands in a CONCRETELY-typed slot, because the
    /// node then claims to already be that type, `coerce_if_needed` sees
    /// `x.ty == expected` and inserts nothing, and raw `any` reaches the typed Go
    /// slot: `return rt.Uuid_v7()` in a `rt.SkyTask[…]` return, which `go build`
    /// rejects ("need type assertion").
    ///
    /// So the narrowing is driven by the SLOT (`expected`), not by the node's own
    /// inferred type: type the call `Any` (the truth) and coerce, but only when
    /// the slot actually demands a concrete type. An `any` slot keeps the
    /// historical bare-call form, so every emission that was already correct is
    /// byte-identical — the `coerce-floor` ratchet is what caught the first,
    /// over-eager version of this fix widening 13 examples.
    ///
    /// The one slot that must NOT be coerced even when concrete is an ANY-KEY map
    /// (`map[interface{}]interface{}` — a `Dict any any` from a widened `foldl`
    /// accumulator). A Sky `Dict k v` is `map[string]V` at runtime, and
    /// `rt.AsMapT` REBUILDS a `map[string]V`, which is a different (invariant) Go
    /// map type, so there is no sound narrowing available.
    fn nullary_kernel_value(&mut self, go: &str, actual: &GoTy, expected: &GoTy) -> GoExpr {
        // A nullary kernel whose typed twin returns the value's own Go type
        // (`Regex.never` → `rt.Regex_neverT()`, a `Sky_Core_Regex_Regex`):
        // called at that type, so a typed slot narrows nothing (doc 14 R5,
        // lever §5.3; §1: the twin's Go result is fixed in `rt` and equals
        // the node's own lowered type).
        if go == "rt.Regex_never" && *actual == GoTy::Named(REGEX_GO.into(), vec![]) {
            let fn_ty = GoTy::Func(vec![], Box::new(actual.clone()));
            return GoExpr::new(
                GoExprKind::Call(
                    Box::new(GoExpr::new(
                        GoExprKind::Ident("rt.Regex_neverT".into()),
                        fn_ty,
                    )),
                    vec![],
                ),
                actual.clone(),
            );
        }
        let any_key_map = matches!(actual, GoTy::Map(k, _) if **k == GoTy::Any);
        // A concrete-key map slot narrowed via `rt.AsMapT` even when the node was
        // only being widened — preserved verbatim so its emission does not move.
        let concrete_key_map = matches!(actual, GoTy::Map(k, _) if **k != GoTy::Any);
        if !any_key_map && (concrete_key_map || *expected != GoTy::Any) {
            let fn_ty = GoTy::Func(vec![], Box::new(GoTy::Any));
            let call = GoExpr::new(
                GoExprKind::Call(
                    Box::new(GoExpr::new(GoExprKind::Ident(go.to_string()), fn_ty)),
                    vec![],
                ),
                GoTy::Any,
            );
            return self.coerce_if_needed(call, actual);
        }
        let fn_ty = GoTy::Func(vec![], Box::new(actual.clone()));
        GoExpr::new(
            GoExprKind::Call(
                Box::new(GoExpr::new(GoExprKind::Ident(go.to_string()), fn_ty)),
                vec![],
            ),
            actual.clone(),
        )
    }

    /// A kernel referenced as a VALUE (never applied) landing in a slot that
    /// demands a CONCRETELY-typed Go function — the point-free alias class
    /// (`tickle = String.toUpper`, `joinStr = String.append`).
    ///
    /// Every runtime kernel is `any`-based (`func String_append(a, b any) any` —
    /// see the [`crate::kernel`] module doc), so the bare symbol is a
    /// `func(any…) any` and `go build` rejects it in a `func(string, string) string`
    /// slot. Emitting it bare while *typing the node `actual`* was the defect: the
    /// node claimed to be the slot's func type, so `coerce_if_needed` inserted
    /// nothing and the raw symbol reached the typed slot verbatim.
    ///
    /// Bridge it with the SAME eta-expansion a partial application already uses —
    /// [`Self::kernel_partial`] with zero given args — producing a closure whose
    /// params carry the slot's concrete types, widening each into the `any`-based
    /// call and coercing the `any` result back to the slot's return type.
    ///
    /// The decision is driven by the SLOT (`expected`), never by the reference's
    /// own inferred type. A kernel passed as a HOF callback
    /// (`List.map String.toUpper xs`) has a perfectly concrete inferred type
    /// (`func(string) string`) yet is only ever widened — `any(rt.String_toUpper)`
    /// is valid Go — so eta-expanding it would add a runtime coercion to output
    /// that was already correct. The first version of this fix keyed on the
    /// inferred type and did exactly that; `coerce-floor` caught it widening the
    /// runtime-coercion floor across 13 examples.
    ///
    /// Returns `None` (leaving the historical bare emission byte-identical) unless
    /// the SLOT is a func of exactly the kernel's RUNTIME arity whose shape the raw
    /// symbol cannot already satisfy:
    ///   * a non-func slot — including `any`, i.e. "only widened" — needs no bridge;
    ///   * an all-`any` `func(any…) any` slot IS the symbol's own shape;
    ///   * an arity mismatch means the slot is not this symbol's call shape
    ///     (a function-returning kernel whose curried Sky type over-counts), and
    ///     eta-expanding to the wrong arity would emit a bad call.
    ///
    /// One arity mismatch IS bridged: a slot with MORE params than the runtime
    /// arity, for a kernel whose result is itself a function. `Handler -> Handler`
    /// (`Handler = Request -> Task Error Response`) flattens to the two-param Go
    /// slot `func(Handler, Request) Task`, while `rt.Middleware_withLogging` takes
    /// one param and returns the wrapped handler. `logged = Mw.withLogging` used
    /// to emit the bare one-param symbol there, which `go build` rejected. See
    /// [`Self::kernel_over_arity_eta`].
    fn erased_kernel_value_type(&self, go: &str, fallback: &GoTy) -> GoTy {
        let arity = self
            .kernel_runtime_arity(go)
            .or_else(|| (go == "rt.List_cons").then_some(2));
        arity.map_or_else(
            || fallback.clone(),
            |n| GoTy::Func(vec![GoTy::Any; n], Box::new(GoTy::Any)),
        )
    }

    fn kernel_value_eta(&mut self, go: &str, expected: &GoTy) -> Option<GoExpr> {
        let GoTy::Func(params, ret) = expected else {
            return None;
        };
        // The `(::)` value in a slot of shape `func(T, []T) []T`
        // (`List.foldl (::) [] xs`): a closure over the typed twin
        // `rt.List_consT[T]`, the same entry point as the `::` operator, so
        // the value form is amortised O(1) too (doc 14 R5, lever §5.1 at the
        // slot's shape + §5.3). An all-`any` slot keeps the bare symbol.
        if go == "rt.List_cons" {
            if let Some((params, ret)) = closure::split_function_type(expected, 2) {
                if let ([h, GoTy::Slice(t)], GoTy::Slice(rt_)) = (params.as_slice(), &ret) {
                    if h == &**t && t == rt_ && *h != GoTy::Any {
                        let (p0, p1) = (
                            format!("_p{}", self.local_counter),
                            format!("_p{}", self.local_counter + 1),
                        );
                        self.local_counter += 2;
                        let call = GoExpr::new(
                            GoExprKind::GenericCall(
                                "rt.List_consT".to_string(),
                                vec![h.clone()],
                                vec![
                                    GoExpr::new(GoExprKind::Ident(p0.clone()), h.clone()),
                                    GoExpr::new(GoExprKind::Ident(p1.clone()), params[1].clone()),
                                ],
                            ),
                            ret.clone(),
                        );
                        let raw = GoExpr::new(
                            GoExprKind::FuncLit(
                                vec![
                                    GoParam {
                                        name: p0,
                                        ty: h.clone(),
                                    },
                                    GoParam {
                                        name: p1,
                                        ty: params[1].clone(),
                                    },
                                ],
                                ret.clone(),
                                vec![GoStmt::Return(Some(call))],
                            ),
                            GoTy::Func(params.clone(), Box::new(ret.clone())),
                        );
                        return Some(self.coerce_if_needed(raw, expected));
                    }
                }
            }
        }
        let arity = self.kernel_runtime_arity(go)?;
        if arity == 0 {
            return None;
        }
        if params.len() > arity {
            let sym = go.strip_prefix("rt.").unwrap_or(go);
            if self.variadic_kernels.contains(sym) {
                return None;
            }
            return Some(self.kernel_over_arity_eta(go, arity, params, ret));
        }
        let (all_params, result) = closure::split_function_type(expected, arity)?;
        let raw_slot = GoTy::Func(all_params.clone(), Box::new(result.clone()));
        if &raw_slot == expected
            && all_params.iter().all(|p| *p == GoTy::Any)
            && result == GoTy::Any
        {
            return None;
        }
        let value = self.kernel_partial(go, &[], arity, &raw_slot);
        Some(self.coerce_if_needed(value, expected))
    }

    /// Eta-expand a function-returning kernel into a slot that takes more params
    /// than the kernel does: `func(_p0 P0, …, _pn Pn) R { return
    /// coerce[func(Pk…Pn) R](rt.K(_p0…_pk-1))(_pk…_pn) }`. The kernel call takes
    /// the first `arity` params widened to `any`; its `any` result is narrowed to
    /// the func type of the remaining params (the same narrowing a fully applied
    /// `Mw.withLogging h` in a `Handler` slot already emits), then applied to them.
    fn kernel_over_arity_eta(
        &mut self,
        go: &str,
        arity: usize,
        params: &[GoTy],
        ret: &GoTy,
    ) -> GoExpr {
        let mut gparams: Vec<GoParam> = Vec::new();
        let mut idents: Vec<GoExpr> = Vec::new();
        for pty in params {
            let pname = format!("_p{}", self.local_counter);
            self.local_counter += 1;
            gparams.push(GoParam {
                name: pname.clone(),
                ty: pty.clone(),
            });
            idents.push(GoExpr::new(GoExprKind::Ident(pname), pty.clone()));
        }
        let rest = idents.split_off(arity);
        let kargs: Vec<GoExpr> = idents.into_iter().map(|e| self.widen(e)).collect();
        let call = GoExpr::new(
            GoExprKind::Call(
                Box::new(GoExpr::new(GoExprKind::Ident(go.into()), GoTy::Any)),
                kargs,
            ),
            GoTy::Any,
        );
        let inner_ty = GoTy::Func(params[arity..].to_vec(), Box::new(ret.clone()));
        let inner = self.coerce_if_needed(call, &inner_ty);
        let applied = GoExpr::new(GoExprKind::Call(Box::new(inner), rest), ret.clone());
        GoExpr::new(
            GoExprKind::FuncLit(gparams, ret.clone(), vec![GoStmt::Return(Some(applied))]),
            GoTy::Func(params.to_vec(), Box::new(ret.clone())),
        )
    }

    fn lower_ctor_value(
        &mut self,
        def: DefId,
        actual: &GoTy,
        expected: &GoTy,
        pin: Option<String>,
    ) -> GoExpr {
        // A bare constructor reference used as a VALUE. For a nullary ctor this
        // is just the constructed value. For a ctor of arity ≥ 1 used as a
        // function value (`onInput UpdateDraft`, `onClick (Select room)` after
        // spine flattening leaves a partial), Sky curries but Go does not — so
        // eta-expand into a closure that applies the ctor to its params.
        let loc = self.db.def_loc(def);
        let cname = loc.map(|l| l.name.as_str().to_string()).unwrap_or_default();
        let arity = self.ctor_arity_pinned(&cname, pin.as_deref());
        if arity == 0 {
            let (_, expr) = self.ctor_call(def, &[], actual, pin);
            return expr;
        }
        // ADT/iota constructors take the untyped `Fields []any` bag — their Go
        // ctor func is `func(any…) T`. Eta-expanding with a CONCRETE param type
        // (adopted from the expected func shape) is unsound: when the closure is
        // later `rt.Coerce`d to a different concrete func type and reflect-called,
        // the arg's real type won't match the declared param (`int` reaching a
        // `rt.SkyADT` param — the cross-module `Msg`-wrapper case). Force `any`
        // params for those; record ctors keep their typed field params.
        let adt_like = matches!(
            self.ctor_union_go_pinned(&cname, pin.as_deref())
                .map(|(_, k)| k),
            Some(NominalKind::Adt) | Some(NominalKind::Iota)
        );
        // Match the expected function shape when known; else `any` params.
        let (param_tys, ret): (Vec<GoTy>, GoTy) = match actual {
            GoTy::Func(ps, r) if ps.len() == arity => {
                let ps = if adt_like {
                    vec![GoTy::Any; arity]
                } else {
                    ps.clone()
                };
                (ps, (**r).clone())
            }
            _ => (vec![GoTy::Any; arity], GoTy::Any),
        };
        // Emit a constructor VALUE as a curried, uniformly `func(any) any` nest
        // (the boxed-Sky-closure convention) rather than a flat/typed
        // `func(T0, …, Tn) R`, in the two cases where the value is dispatched
        // dynamically and the typed form forces reflect:
        //   * arity ≥ 2 — a multi-arg ctor value is only ever applied through
        //     the runtime's currying appliers (`pipelineApply` / `apply-N` /
        //     `SkyCall`), never flat-called (Go cannot call a curried Sky
        //     function directly). e.g. a `Std.Codec` record constructor.
        //   * arity 1 into a BOXED-CLOSURE slot — an `any` slot, OR a
        //     `func(any…) any` slot (a Sky higher-order param: `Cmd.perform
        //     task GotTodos`, `getJson … GotTodos`, an event handler). Such a
        //     slot dispatches the value via `SkyCall`/`pipelineApply`, whose
        //     `func(any) any` fast path a typed `func(any) Msg` misses; matching
        //     the slot's `func(any) any` shape hits it (and needs no coerce
        //     bridge, which produced the un-fast-pathable shape before).
        // The typed HOF path (a 1-arg ctor into a `func(A) B` slot with a
        // CONCRETE param/return — `List.map Ctor xs`) keeps the flat typed form
        // below, so the typed twin still type-checks. The reflect form these
        // replace needs `reflect.Type.NumIn` to recover the arity, which TinyGo
        // does not implement (the panic on a Sky.Spa client's non-empty record
        // decode + task-completion dispatch).
        let is_boxed_slot = |t: &GoTy| -> bool {
            matches!(t, GoTy::Any)
                || matches!(t, GoTy::Func(ps, r)
                    if ps.iter().all(|p| *p == GoTy::Any) && **r == GoTy::Any)
        };
        let boxed_closure = arity >= 2 || (arity == 1 && is_boxed_slot(expected));
        if boxed_closure {
            return self.curried_any(arity, "_p", |cx, params| {
                // ctor args: each `any` lambda param coerced to its field type
                // (`rt.AsInt(_p0)`, …). `ctor_emit` widens/coerces per ctor kind.
                let arg_exprs: Vec<GoExpr> = params
                    .into_iter()
                    .zip(param_tys.iter())
                    .map(|(id, pty)| cx.coerce_if_needed(id, pty))
                    .collect();
                let ctor_val = cx.ctor_emit(&cname, arg_exprs, &ret, pin.as_deref());
                cx.coerce_if_needed(ctor_val, &ret)
            });
        }
        let mut gparams: Vec<GoParam> = Vec::new();
        let mut arg_exprs: Vec<GoExpr> = Vec::new();
        for pty in param_tys.iter().take(arity) {
            let pname = format!("_p{}", self.local_counter);
            self.local_counter += 1;
            gparams.push(GoParam {
                name: pname.clone(),
                ty: pty.clone(),
            });
            // ADT/iota ctor params are the untyped `Fields []any` bag; record
            // ctor params are typed. `ctor_emit` widens/coerces per kind, so
            // hand it the raw typed ident and let it decide.
            arg_exprs.push(GoExpr::new(GoExprKind::Ident(pname), pty.clone()));
        }
        let ctor_val = self.ctor_emit(&cname, arg_exprs, &ret, pin.as_deref());
        let body = self.coerce_if_needed(ctor_val, &ret);
        let fn_ty = GoTy::Func(param_tys, Box::new(ret.clone()));
        GoExpr::new(
            GoExprKind::FuncLit(gparams, ret, vec![GoStmt::Return(Some(body))]),
            fn_ty,
        )
    }

    /// Widen a lowered expression to the `any` slot it crosses into.
    ///
    /// For a non-function value this is the identity `any(e)` wrap (`Widen`),
    /// byte-identical to the historical free `widen`. For a FUNCTION VALUE whose
    /// Go shape is not already the uniform all-`any` form, it emits a curried
    /// `func(any) any` nest (the boxed-Sky-closure convention) instead of
    /// `any(func(T0,…) R)`: the adapter calls `e` as a DIRECT typed Go call
    /// (reflection-free) with each `any` param narrowed to `e`'s declared param
    /// type, and its result re-widened.
    ///
    /// Why here: `widen` is invoked ONLY at an `any` slot, and a Sky function
    /// value reaches the runtime's reflect appliers (`SkyCall` / `pipelineApply`
    /// / `sky_call` / `performTask`) exactly once it has been erased to `any`.
    /// Boxing at this boundary makes every dynamically-dispatched function value
    /// hit one `func(any) any` fast path (reflection-free — TinyGo implements no
    /// `reflect.Value.Call` / `reflect.Type.NumIn`), while every TYPED-slot
    /// callback stays untouched: the typed HOF twin (`rt.List_mapT[A,B]`) passes
    /// its `func(A) B` callback UN-widened, so this never regresses it. Mirrors
    /// `lower_ctor_value`'s boxed nest; see doc 14 §5.1 (eta at the slot shape)
    /// + §9.2 (the closeable `rt.SkyCall` dispatch population).
    fn widen(&mut self, e: GoExpr) -> GoExpr {
        if e.ty == GoTy::Any {
            return e;
        }
        // Box a function value into the uniform `func(any) any` shape (callable),
        // then wrap in the explicit `any(...)`. A non-function value boxes to
        // itself, so this stays byte-identical (`any(e)`).
        let boxed = self.box_func_value(e);
        GoExpr::new(GoExprKind::Widen(Box::new(boxed)), GoTy::Any)
    }

    /// Box a function VALUE into the uniform curried `func(any) any` convention
    /// and return the CALLABLE func value (NOT an `any(...)` wrap). A value that
    /// is already the all-`any` shape, or not a function, is returned unchanged.
    ///
    /// The result is callable directly (`box(f)(x)`) AND upcasts to `any`
    /// implicitly when stored, so `coerce_if_needed`'s Any path can box a func
    /// crossing into an `any` slot WITHOUT breaking a caller that applies it as a
    /// Go call (a pipeline `x |> f`); `widen` wraps this for an explicit slot.
    fn box_func_value(&mut self, e: GoExpr) -> GoExpr {
        let (ps, r) = match &e.ty {
            GoTy::Func(ps, r)
                if !ps.is_empty() && !(ps.iter().all(|p| *p == GoTy::Any) && **r == GoTy::Any) =>
            {
                (ps.clone(), (**r).clone())
            }
            _ => return e,
        };
        // A func LITERAL's discarded parameter (`\_ v acc -> …`, emitted `_`)
        // is read by nothing, so it takes the erased slot's `any` as it is:
        // narrowing it (`rt.AsString(_ps0[0])`) checks a value no code reads.
        // The literal has no other use, so retyping its `_` changes no caller.
        let mut e = e;
        let mut ps = ps;
        if let GoExprKind::FuncLit(params, _, _) = &mut e.kind {
            if params.len() == ps.len() && params.iter().any(|p| p.name == "_" && p.ty != GoTy::Any)
            {
                for p in params.iter_mut() {
                    if p.name == "_" {
                        p.ty = GoTy::Any;
                    }
                }
                ps = params.iter().map(|p| p.ty.clone()).collect();
                e.ty = GoTy::Func(ps.clone(), Box::new(r.clone()));
            }
        }
        let capture = self.function_value_needs_capture(&e);
        if capture {
            return self.with_frozen_values(vec![e], |cx, mut values| {
                cx.box_func_value(values.remove(0))
            });
        }
        let arity = ps.len();
        // Direct typed call `e(narrow(_w0), …)`, each `any` param narrowed to
        // `e`'s declared param type — reflection-free after the landed
        // ResultCoerceOk / narrow_call struct arm. The innermost body is the
        // call result, widened to `any` by `curried_any` (recurses: a
        // func-returning `e` boxes its result too). The result is the outermost
        // `func(any) any` — returned CALLABLE (not wrapped).
        self.curried_any(arity, "_w", |cx, params| {
            let call_args: Vec<GoExpr> = params
                .into_iter()
                .zip(ps.iter())
                .map(|(id, pty)| cx.coerce_if_needed(id, pty))
                .collect();
            GoExpr::new(GoExprKind::Call(Box::new(e), call_args), r)
        })
    }

    /// A curried Sky function value of `arity ≥ 1` in the boxed-closure
    /// convention: a `func(any) any` that takes one argument per call and,
    /// after the last, returns `body(args)` widened to `any`. `body` receives
    /// one `any`-typed expression per parameter.
    ///
    /// Below [`FLAT_CURRY_MIN_ARITY`] this is the nest
    /// `func(_p0 any) any { return any(func(_p1 any) any { … }) }`. From that
    /// arity up it is one flat closure over an argument slice,
    /// `rt.CurryN(n, func(_ps []any) any { … _ps[0] … _ps[n-1] … })`, because
    /// the nest costs the Go compiler O(n²): level k captures the k parameters
    /// before it, so every level is its own closure type and body. A 74-field
    /// record constructor used as a `Codec.object` argument was a 74-deep nest;
    /// 177 of them in one generated app cost `go tool compile` about 1.9 GB of
    /// its 5.6 GB peak (measured, go1.26.1). Both forms apply one argument at a
    /// time and share nothing between partial applications, so behaviour is the
    /// same (`rt.CurryN` copies its argument slice on every step).
    fn curried_any(
        &mut self,
        arity: usize,
        prefix: &str,
        body: impl FnOnce(&mut Self, Vec<GoExpr>) -> GoExpr,
    ) -> GoExpr {
        let fn_any = GoTy::Func(vec![GoTy::Any], Box::new(GoTy::Any));
        if arity >= FLAT_CURRY_MIN_ARITY {
            let ps = format!("_ps{}", self.local_counter);
            self.local_counter += 1;
            let slice = GoExpr::new(
                GoExprKind::Ident(ps.clone()),
                GoTy::Slice(Box::new(GoTy::Any)),
            );
            let params: Vec<GoExpr> = (0..arity)
                .map(|i| {
                    GoExpr::new(
                        GoExprKind::Index(
                            Box::new(slice.clone()),
                            Box::new(GoExpr::new(
                                GoExprKind::IntLit(i as i64),
                                GoTy::Bare(Prim::Int),
                            )),
                        ),
                        GoTy::Any,
                    )
                })
                .collect();
            let value = body(self, params);
            let ret_body = self.widen(value);
            let flat = GoExpr::new(
                GoExprKind::FuncLit(
                    vec![GoParam {
                        name: ps,
                        ty: GoTy::Slice(Box::new(GoTy::Any)),
                    }],
                    GoTy::Any,
                    vec![GoStmt::Return(Some(ret_body))],
                ),
                GoTy::Func(vec![GoTy::Slice(Box::new(GoTy::Any))], Box::new(GoTy::Any)),
            );
            return GoExpr::new(
                GoExprKind::Call(
                    Box::new(GoExpr::new(
                        GoExprKind::Ident("rt.CurryN".into()),
                        GoTy::Any,
                    )),
                    vec![
                        GoExpr::new(GoExprKind::IntLit(arity as i64), GoTy::Bare(Prim::Int)),
                        flat,
                    ],
                ),
                fn_any,
            );
        }
        let pnames: Vec<String> = (0..arity)
            .map(|_| {
                let n = format!("{prefix}{}", self.local_counter);
                self.local_counter += 1;
                n
            })
            .collect();
        let params: Vec<GoExpr> = pnames
            .iter()
            .map(|pn| GoExpr::new(GoExprKind::Ident(pn.clone()), GoTy::Any))
            .collect();
        let value = body(self, params);
        // Wrap from the innermost param outward. Every lambda returns `any` (the
        // value, or the next lambda boxed) so its Go type is uniformly
        // `func(any) any`.
        let mut ret_body = self.widen(value);
        let mut lambda: Option<GoExpr> = None;
        for pn in pnames.iter().rev() {
            if let Some(inner) = lambda.take() {
                ret_body = self.widen(inner);
            }
            lambda = Some(GoExpr::new(
                GoExprKind::FuncLit(
                    vec![GoParam {
                        name: pn.clone(),
                        ty: GoTy::Any,
                    }],
                    GoTy::Any,
                    vec![GoStmt::Return(Some(ret_body.clone()))],
                ),
                fn_any.clone(),
            ));
        }
        lambda.expect("arity ≥ 1 → ≥ 1 lambda")
    }

    /// Lower a constructor application (0+ args). Handles builtin Ok/Err/Just/
    /// Nothing/True/False and user ADT/iota/record constructors.
    fn ctor_call(
        &mut self,
        def: DefId,
        args: &[ExprId],
        actual: &GoTy,
        pin: Option<String>,
    ) -> (bool, GoExpr) {
        let loc = self.db.def_loc(def);
        let cname = loc.map(|l| l.name.as_str().to_string()).unwrap_or_default();
        // Partial application of a multi-arg constructor (`JobDone jid` where
        // `JobDone : Int -> Result … -> Msg`, `Piece kind` for a record ctor) is
        // a function VALUE — eta-expand the missing params into a closure. Go has
        // no currying, so a direct under-applied call is "not enough arguments in
        // call to <Ctor>" (examples 16/18). Builtin container ctors keep their
        // fixed arity handling in `ctor_emit`.
        let arity = self.ctor_arity_pinned(&cname, pin.as_deref());
        let builtin = matches!(
            cname.as_str(),
            "Ok" | "Err" | "Just" | "Nothing" | "True" | "False"
        );
        if !builtin && args.len() < arity {
            return (true, self.ctor_partial(&cname, args, arity, actual, pin));
        }
        // For a sealed-ADT ctor (typed params), lower each arg with its declared
        // field Go-type as the expected slot so the value lands typed and the
        // `coerce_if_needed` in `ctor_emit` elides — zero construction coerces in
        // the common (already-typed) case. Bag / builtin ctors keep `any`.
        let sealed = self.sealed_ctor_field_gotys(&cname, pin.as_deref());
        let from_container = sealed.is_none();
        let field_tys =
            sealed.or_else(|| self.builtin_container_fn_field_gotys(&cname, actual, args));
        let lowered_args: Vec<GoExpr> = match &field_tys {
            Some(ftys) => args
                .iter()
                .enumerate()
                .map(|(i, a)| {
                    let slot = ftys.get(i).unwrap_or(&GO_ANY);
                    self.container_record_slot =
                        from_container && matches!(slot, GoTy::Struct(_) | GoTy::Named(..));
                    let x = self.lower_expr(*a, slot);
                    self.container_record_slot = false;
                    x
                })
                .collect(),
            None => args
                .iter()
                .map(|a| self.lower_expr(*a, &GoTy::Any))
                .collect(),
        };
        let expr = self.ctor_emit(&cname, lowered_args, actual, pin.as_deref());
        (true, expr)
    }

    /// The variant field Go-types for a ctor IFF it belongs to a sealed ADT union
    /// (else `None`, so bag/builtin ctors keep `any`-typed argument lowering).
    /// Disambiguated by the pinned owning union, mirroring `ctor_arity_pinned`.
    fn sealed_ctor_field_gotys(&self, cname: &str, pin: Option<&str>) -> Option<Vec<GoTy>> {
        let (go_type, kind) = self.ctor_union_go_pinned(cname, pin)?;
        if kind != NominalKind::Adt || !self.sealed_unions.contains(&go_type) {
            return None;
        }
        self.ctor_field_gotys
            .get(&(go_type, cname.to_string()))
            .cloned()
    }

    /// The wrapped element Go-type for a builtin container ctor (`Just`/`Ok`/
    /// `Err`), extracted from the concrete container `actual` — but ONLY when
    /// that element is a FUNCTION type. That is the one shape a bare constructor
    /// mis-lowers: `Just Goto` at a `Maybe (String -> Msg)` slot lowers the ctor
    /// at `any` (below, the `None` arm) → `func(any) any`, while `ctor_emit`
    /// monomorphises the Go type param to `rt.Just[func(string) Msg]`, which
    /// `go build` rejects. Threading the concrete function element here lands the
    /// arg at a concrete slot so the existing write-side eta adapter
    /// (`coerce_if_needed`/`func_shape_eta`) fires — exactly as a list literal /
    /// cons already does. Restricted to function elements on purpose: for
    /// scalar / record / ADT payloads the arg stays `any`-lowered (byte-identical
    /// to today), so `payload_from_arg`'s record-narrowing reconciliation in
    /// `ctor_emit` is untouched (see codegen_subset_record_in_ok).
    ///
    /// The one other shape threaded is a RECORD LITERAL argument whose element
    /// is an anonymous struct with a function field (C-8, `Just { a = 4, f =
    /// String.fromInt }` at `Maybe { a : Int, f : Int -> String }`): the literal
    /// is then built at the element struct (doc 14 lever §5.2, see
    /// `slot_typed_fn_record`). Any other argument keeps the `any` lowering.
    fn builtin_container_fn_field_gotys(
        &self,
        cname: &str,
        actual: &GoTy,
        args: &[ExprId],
    ) -> Option<Vec<GoTy>> {
        let elem = match (cname, actual) {
            ("Just", GoTy::Named(n, ts)) if n == "rt.SkyMaybe" && ts.len() == 1 => &ts[0],
            ("Ok", GoTy::Named(n, ts)) if n == "rt.SkyResult" && ts.len() == 2 => &ts[1],
            ("Err", GoTy::Named(n, ts)) if n == "rt.SkyResult" && ts.len() == 2 => &ts[0],
            _ => return None,
        };
        let record_literal_slot = match (elem, args) {
            (GoTy::Struct(_), [a]) => match &self.body.exprs[*a] {
                Expr::Record(fields) => Self::slot_typed_fn_record(fields, elem),
                _ => false,
            },
            // The same for a GENERIC nominal record element with a function field
            // (`Just { restore = r, persist = p }` at `Maybe (Wiring model)`,
            // v0.29.6): `rt.Just[Main_Wiring_R[any]]` is monomorphised to the
            // nominal, so the literal must be built AS that nominal.
            (GoTy::Named(_, targs), [a]) if !targs.is_empty() => match &self.body.exprs[*a] {
                Expr::Record(fields) => self.slot_typed_generic_fn_record(fields, elem),
                _ => false,
            },
            _ => false,
        };
        (matches!(elem, GoTy::Func(_, _)) || record_literal_slot).then(|| vec![elem.clone()])
    }

    /// Eta-expand a partially-applied constructor into a Go closure that applies
    /// the ctor to the supplied args plus fresh params for the missing ones.
    fn ctor_partial(
        &mut self,
        cname: &str,
        given: &[ExprId],
        arity: usize,
        actual: &GoTy,
        pin: Option<String>,
    ) -> GoExpr {
        let arg_exprs: Vec<GoExpr> = given
            .iter()
            .map(|a| self.lower_expr(*a, &GoTy::Any))
            .collect();
        self.with_frozen_values(arg_exprs, |cx, mut arg_exprs| {
            let n_rest = arity - given.len();
            let (rest_tys, ret) = closure::split_function_type(actual, n_rest)
                .unwrap_or_else(|| (vec![GoTy::Any; n_rest], GoTy::Any));
            let mut gparams: Vec<GoParam> = Vec::new();
            for pty in &rest_tys {
                let pname = format!("_p{}", cx.local_counter);
                cx.local_counter += 1;
                gparams.push(GoParam {
                    name: pname.clone(),
                    ty: pty.clone(),
                });
                arg_exprs.push(GoExpr::new(GoExprKind::Ident(pname), pty.clone()));
            }
            let ctor_val = cx.ctor_emit(cname, arg_exprs, &ret, pin.as_deref());
            let body = cx.coerce_if_needed(ctor_val, &ret);
            let fn_ty = GoTy::Func(rest_tys, Box::new(ret.clone()));
            GoExpr::new(
                GoExprKind::FuncLit(gparams, ret, vec![GoStmt::Return(Some(body))]),
                fn_ty,
            )
        })
    }

    /// Emit a constructor call from already-lowered argument expressions.
    fn ctor_emit(
        &mut self,
        cname: &str,
        lowered_args: Vec<GoExpr>,
        actual: &GoTy,
        pin: Option<&str>,
    ) -> GoExpr {
        let cname = cname.to_string();
        // type args for the generic container constructors (Go can't infer the
        // unused type param, e.g. `E` in `Ok`).
        let (res_ea, maybe_a) = match actual {
            GoTy::Named(n, ts) if n == "rt.SkyResult" && ts.len() == 2 => (
                format!("[{}, {}]", render_goty(&ts[0]), render_goty(&ts[1])),
                String::new(),
            ),
            GoTy::Named(n, ts) if n == "rt.SkyMaybe" && ts.len() == 1 => {
                (String::new(), format!("[{}]", render_goty(&ts[0])))
            }
            _ => (String::new(), String::new()),
        };
        // `Ok`/`Just` wrap their argument, so the payload type param is the
        // argument's type. When the EXPECTED payload is an anonymous struct — a
        // record row narrowed by field-access inference at this site (e.g. a
        // function that reads only some fields of a record param but returns the
        // whole record) — while the argument lowered to the full named record,
        // the expected type is the narrowed one. Trust the argument's fuller
        // named type so we emit `rt.Ok[E, User_R](v)`, not
        // `rt.Ok[E, struct{…subset…}](v)` (which fails `go build`).
        let payload_from_arg = |expected: &GoTy| -> GoTy {
            match (expected, lowered_args.first().map(|a| &a.ty)) {
                (GoTy::Struct(_), Some(GoTy::Named(n, targs))) => {
                    GoTy::Named(n.clone(), targs.clone())
                }
                _ => expected.clone(),
            }
        };
        let ok_actual = match actual {
            GoTy::Named(n, ts) if n == "rt.SkyResult" && ts.len() == 2 => {
                GoTy::Named(n.clone(), vec![ts[0].clone(), payload_from_arg(&ts[1])])
            }
            _ => actual.clone(),
        };
        let ok_ea = match &ok_actual {
            GoTy::Named(n, ts) if n == "rt.SkyResult" && ts.len() == 2 => {
                format!("[{}, {}]", render_goty(&ts[0]), render_goty(&ts[1]))
            }
            _ => res_ea.clone(),
        };
        let just_actual = match actual {
            GoTy::Named(n, ts) if n == "rt.SkyMaybe" && ts.len() == 1 => {
                GoTy::Named(n.clone(), vec![payload_from_arg(&ts[0])])
            }
            _ => actual.clone(),
        };
        let just_a = match &just_actual {
            GoTy::Named(n, ts) if n == "rt.SkyMaybe" && ts.len() == 1 => {
                format!("[{}]", render_goty(&ts[0]))
            }
            _ => maybe_a.clone(),
        };
        // An argument whose Go type ERASES a position the payload type fixes,
        // fed to a CONCRETE payload type param, is a `go build` error — `sky
        // check` passed while `go build` failed. Two shapes reach here: a bare
        // `any` (e.g. `x :: xs`, whose `rt.List_cons` returns `any`: `Ok (m ::
        // ms)` in a `Result Error (List Msg)` slot), and an erased INSTANCE of
        // the payload (the result of a polymorphic Sky def, doc 14 R12:
        // `Just (Result.andThen f r)` hands `rt.SkyResult[any, any]` to
        // `rt.Just[rt.SkyResult[E, Rec]]`). Both take the R1 narrowing a user
        // constructor or function argument already gets at the same slot. Every
        // argument that already compiled (typed, or a payload of `any`) is
        // passed through unchanged. A different RECORD struct at the payload
        // position (two same-shape record aliases, see `go_unassignable`) is
        // narrowed the same way.
        //
        // The erased instance also arises for a call to a polymorphic Sky def
        // returning a parametric record alias (`action : String -> msg -> Action
        // msg`): its declared Go return is `Lib_Action_R[any]` (doc 14 R12)
        // while the payload is `Lib_Action_R[Main_Msg]`, so `Just (Lib.action
        // "Edit" Noop)` passed `sky check` and failed `go build` (v0.27.16). The
        // argument is lowered at `any` here (not at the payload slot, see
        // `builtin_container_fn_field_gotys`), so the narrowing every other slot
        // gets from `lower_expr` never ran.
        let narrow_payload = |this: &mut Self, args: Vec<GoExpr>, payload: Option<&GoTy>| {
            let records = this.record_fields;
            let is_record = |n: &str| records.contains_key(n);
            // The all-`any` record literal (`struct{ F any; … }`) against a
            // nominal record whose field `F` is a FUNCTION: Go never assigns
            // `any` to a func field, so this argument cannot compile as it is.
            // The literal itself is built at the nominal where the argument IS a
            // literal (`builtin_container_fn_field_gotys`); this catches every
            // other route by which that literal reaches the payload (v0.29.6).
            let any_into_fn_record = |from: &GoTy, to: &GoTy| match (from, to) {
                (GoTy::Struct(fs), GoTy::Named(n, _)) => records
                    .get(n.as_str())
                    .map(|decl| {
                        decl.iter().any(|(dn, t)| {
                            matches!(&**t, Ty::Fun(..))
                                && fs
                                    .iter()
                                    .any(|(f, ft)| f.as_str() == dn && *ft == GoTy::Any)
                        })
                    })
                    .unwrap_or(false),
                _ => false,
            };
            args.into_iter()
                .map(|a| match payload {
                    Some(p)
                        if go_unassignable(&a.ty, p, &is_record)
                            || any_into_fn_record(&a.ty, p) =>
                    {
                        this.coerce_if_needed(a, p)
                    }
                    _ => a,
                })
                .collect::<Vec<_>>()
        };
        let named_arg = |t: &GoTy, name: &str, i: usize| -> Option<GoTy> {
            match t {
                GoTy::Named(n, ts) if n == name => ts.get(i).cloned(),
                _ => None,
            }
        };
        let expr = match cname.as_str() {
            "Ok" => {
                let p = named_arg(&ok_actual, "rt.SkyResult", 1);
                let args = narrow_payload(self, lowered_args, p.as_ref());
                call_rt(&format!("rt.Ok{ok_ea}"), args, ok_actual)
            }
            "Err" => {
                let p = named_arg(actual, "rt.SkyResult", 0);
                let args = narrow_payload(self, lowered_args, p.as_ref());
                call_rt(&format!("rt.Err{res_ea}"), args, actual.clone())
            }
            "Just" => {
                let p = named_arg(&just_actual, "rt.SkyMaybe", 0);
                let args = narrow_payload(self, lowered_args, p.as_ref());
                call_rt(&format!("rt.Just{just_a}"), args, just_actual)
            }
            "Nothing" => {
                let a = match actual {
                    GoTy::Named(n, ts) if n == "rt.SkyMaybe" && ts.len() == 1 => {
                        render_goty(&ts[0])
                    }
                    _ => "any".to_string(),
                };
                GoExpr::new(
                    GoExprKind::Ident(format!("rt.Nothing[{a}]()")),
                    actual.clone(),
                )
            }
            "True" => GoExpr::new(GoExprKind::BoolLit(true), GoTy::Bare(Prim::Bool)),
            "False" => GoExpr::new(GoExprKind::BoolLit(false), GoTy::Bare(Prim::Bool)),
            _ => {
                // user ctor: find its union go name via nominal + ctor union.
                if let Some((go_type, kind)) = self.ctor_union_go_pinned(&cname, pin) {
                    match kind {
                        NominalKind::Iota => {
                            self.used_types.insert(go_type.clone());
                            GoExpr::new(
                                GoExprKind::Ident(format!("{go_type}_{cname}")),
                                GoTy::Named(go_type, vec![]),
                            )
                        }
                        NominalKind::Adt => {
                            self.used_types.insert(go_type.clone());
                            // A sealed-ADT ctor takes TYPED params (the variant
                            // struct's field types); coerce each arg to its field
                            // type. This elides when the arg is already typed (the
                            // direct-call path lowers args with the field type as
                            // the expected slot); it inserts the necessary narrowing
                            // only for `any`-typed args (the eta-expanded closure
                            // path forces `any` params). Bag ADTs keep `any` params
                            // and pass args unchanged.
                            let args_out = if self.sealed_unions.contains(&go_type) {
                                let ftys = self
                                    .ctor_field_gotys
                                    .get(&(go_type.clone(), cname.clone()))
                                    .cloned()
                                    .unwrap_or_default();
                                lowered_args
                                    .into_iter()
                                    .enumerate()
                                    .map(|(i, a)| match ftys.get(i) {
                                        Some(t) => self.coerce_if_needed(a, t),
                                        None => a,
                                    })
                                    .collect()
                            } else {
                                lowered_args
                            };
                            call_rt(
                                &format!("{go_type}_{cname}"),
                                args_out,
                                GoTy::Named(go_type, vec![]),
                            )
                        }
                        NominalKind::Record => {
                            let ctor = go_type.trim_end_matches("_R").to_string();
                            self.used_types.insert(go_type.clone());
                            // For a GENERIC record ctor (`Cfg_R[T1,…]`) called at
                            // a generic slot (`Cfg_R[Msg]`), map each type-param
                            // field to its concrete instantiation so the arg
                            // coerces to `Msg` (not the erased `any`) and Go's
                            // call-site inference pins `Cfg(...)` to `Cfg_R[Msg]`.
                            // The result GoTy is then the honest `Cfg_R[Msg]`.
                            let generic_subst: HashMap<Name, GoTy> = match actual {
                                GoTy::Named(n, args) if *n == go_type && !args.is_empty() => self
                                    .env
                                    .record_params
                                    .get(&go_type)
                                    .map(|params| {
                                        params.iter().cloned().zip(args.iter().cloned()).collect()
                                    })
                                    .unwrap_or_default(),
                                _ => HashMap::new(),
                            };
                            // Coerce each arg to the record's declared field Go
                            // type (fields are in ctor-param order). A partial
                            // application (`\p1 p2 … -> Overview p1 p2 …`) supplies
                            // `any` rest-params that must narrow to the typed field
                            // — else `Overview(_p1 any, …)` fails against a
                            // `func(string, …)` signature (example 25).
                            let ftys: Vec<GoTy> = self
                                .record_fields
                                .get(&go_type)
                                .map(|fs| {
                                    fs.iter()
                                        .map(|(_, t)| {
                                            sky_ty_to_go_params(
                                                t,
                                                self.env,
                                                Some(&self.cur_module),
                                                &generic_subst,
                                            )
                                        })
                                        .collect()
                                })
                                .unwrap_or_default();
                            let coerced: Vec<GoExpr> = lowered_args
                                .into_iter()
                                .enumerate()
                                .map(|(i, a)| match ftys.get(i) {
                                    Some(t) => self.coerce_if_needed(a, t),
                                    None => a,
                                })
                                .collect();
                            let res_ty = if generic_subst.is_empty() {
                                GoTy::Named(go_type.clone(), vec![])
                            } else {
                                actual.clone()
                            };
                            call_rt(&ctor, coerced, res_ty)
                        }
                    }
                } else {
                    self.ice(format!(
                        "the constructor `{cname}` has no definition to emit"
                    ))
                }
            }
        };
        expr
    }

    fn ctor_union_go(&self, cname: &str) -> Option<(String, NominalKind)> {
        self.ctor_owner.get(cname).cloned()
    }

    /// The owning-union Go name for a ctor, disambiguated by the resolved
    /// `CtorRef.type_` DefId (`pin`) when the bare name collides across two
    /// unions (`AlignLeft` lives in both `Std.Ui.HAlign` and
    /// `Std.Css.TextAlign`). The bare-name `ctor_owner` map picks whichever
    /// union interned last, so a value-position ctor reference in a module
    /// that only imports the OTHER union emits the wrong nominal (and, for an
    /// iota enum, a bare `int` that then fails `rt.Coerce`). Mirrors the
    /// pattern-path disambiguation via `_subj_ty`. Falls back to `ctor_owner`.
    fn ctor_union_go_pinned(
        &self,
        cname: &str,
        pin: Option<&str>,
    ) -> Option<(String, NominalKind)> {
        if let Some(gt) = pin {
            if let Some((k, _)) = self.ctor_in_union.get(&(gt.to_string(), cname.to_string())) {
                return Some((gt.to_string(), *k));
            }
        }
        self.ctor_union_go(cname)
    }

    /// The value-argument count for a ctor, disambiguated by the pinned owning
    /// union (same discipline as `ctor_union_go_pinned`). The bare-name
    /// `ctor_arity` map collides when a record alias's positional-ctor name
    /// equals a nullary ADT ctor (example 25 `Overview`); pin picks the arity
    /// belonging to the SAME nominal the value reference resolved to. Falls back
    /// to the bare map when no pin is available (record-alias ctors resolved as
    /// `Res::Def` carry no union pin).
    fn ctor_arity_pinned(&self, cname: &str, pin: Option<&str>) -> usize {
        if let Some(gt) = pin {
            if let Some(a) = self
                .ctor_arity_in_union
                .get(&(gt.to_string(), cname.to_string()))
            {
                return *a;
            }
        }
        self.ctor_arity
            .get(cname)
            .copied()
            .unwrap_or_else(|| builtin_ctor_arity(cname))
    }

    /// Build the owning-union Go name (`Std_Css_TextAlign`) from a union's
    /// `DefId` (the resolved `CtorRef.type_`). Matches `module_prefix + "_" +
    /// type-name`, the same shape `reg!` interns during type-decl collection.
    fn pinned_union_go(&self, type_: DefId) -> Option<String> {
        let loc = self.db.def_loc(type_)?;
        // Builtin ctors (Ok/Err/Just/Nothing/…) intern their type under the
        // synthetic `BUILTIN_MOD` (`ModuleId(u32::MAX)`), which is not a real
        // module — `module_name` would index out of bounds. They never collide
        // and are handled by name in `ctor_emit`, so no pin is needed.
        if loc.module.index() == u32::MAX {
            return None;
        }
        let mname = self.db.module_name(loc.module).to_string();
        Some(format!("{}_{}", module_prefix(&mname), loc.name.as_str()))
    }

    /// Owning-union Go name + kind for a ctor PATTERN. Prefers the pattern's
    /// resolved `CtorRef.type_` DefId (module-correct) via `pinned_union_go` —
    /// this is what closes the cross-module same-named-ctor collision (finding
    /// C3): `case alphaVal of Alpha.Leaf s -> …` where a sibling module also
    /// declares `type Prim = Leaf … | …` used to assert against
    /// `Beta_Prim_Leaf_V` because the bare-name `ctor_owner` map is
    /// last-writer-wins. The resolved ctor knows its own union, so honour it.
    /// Falls back to the subject's pinned nominal, then the bare-name map
    /// (unresolved ctor / no `CtorRef` — the pre-existing behaviour).
    fn ctor_union_owner(
        &self,
        ctor_ty: Option<DefId>,
        cname: &str,
        subj_ty: &GoTy,
    ) -> Option<(String, NominalKind)> {
        if let Some(t) = ctor_ty {
            if let Some(go) = self.pinned_union_go(t) {
                // Kind is authoritative from the union-scoped map (go is
                // module-correct); the bare map is a same-kind safety net.
                let kind = self
                    .ctor_in_union
                    .get(&(go.clone(), cname.to_string()))
                    .map(|(k, _)| *k)
                    .or_else(|| self.ctor_owner.get(cname).map(|(_, k)| *k))
                    .unwrap_or(NominalKind::Adt);
                return Some((go, kind));
            }
        }
        match subj_ty {
            GoTy::Named(gt, _) => self
                .ctor_in_union
                .get(&(gt.clone(), cname.to_string()))
                .map(|(k, _)| (gt.clone(), *k))
                .or_else(|| self.ctor_owner.get(cname).cloned()),
            _ => self.ctor_owner.get(cname).cloned(),
        }
    }

    /// Declaration-order tag for `cname` in a resolved union `go` (falls back to
    /// the bare-name `ctor_tag` map when the union-scoped entry is absent).
    /// The Go name of `ty` when it is a union whose constructors all take no
    /// arguments (emitted as a named int, `GoTypeDef::IotaEnum`).
    fn iota_go_type(&self, ty: &GoTy) -> Option<String> {
        match ty {
            GoTy::Named(n, a) if a.is_empty() => self
                .ctor_in_union
                .iter()
                .any(|((g, _), (k, _))| g == n && *k == NominalKind::Iota)
                .then(|| n.clone()),
            _ => None,
        }
    }

    fn union_ctor_tag(&self, go: &str, cname: &str) -> usize {
        self.ctor_in_union
            .get(&(go.to_string(), cname.to_string()))
            .map(|(_, t)| *t)
            .or_else(|| self.ctor_tag.get(cname).copied())
            .unwrap_or(0)
    }

    // ---- call / operator / control-flow lowering -----------------------

    /// A record-alias auto-constructor (`type alias Piece = { … }` gives
    /// `Piece : Kind -> Colour -> Piece`) resolves to `Res::Def` (a bodyless
    /// synthesized def), NOT `Res::Ctor`, so the ctor call/value paths must
    /// recognise it here — otherwise `lower_var` emits a zero-arg thunk
    /// `Piece()` and the args apply to its result (`Piece()(kind, colour)` →
    /// "not enough arguments", example 16).
    ///
    /// Returns the Go record type a record-alias auto-constructor `d` builds, from the
    /// module that DECLARES it (`A.Reply` → `A_Reply_R`), never from the bare
    /// name. Two modules may each declare `type alias Reply`: the bare-name
    /// `ctor_owner` / `ctor_arity` maps are last-writer-wins, so a `Reply` value
    /// in module `A` resolved to `B`'s constructor (a 3-field curried func where
    /// `A`'s 2-field record was expected, a `CoerceFailure` at run time). The
    /// pin is passed to every ctor path (`ctor_call`, `lower_ctor_value`,
    /// `ctor_emit`), which then read the union-scoped tables keyed by this Go
    /// name. `None` when `d` is not a registered closed record alias.
    fn record_ctor_pin(&self, d: DefId) -> Option<String> {
        let loc = self.db.def_loc(d)?;
        if loc.module.index() == u32::MAX {
            return None;
        }
        let name = loc.name.as_str().to_string();
        let go = format!(
            "{}_{}_R",
            module_prefix(self.db.module_name(loc.module)),
            name
        );
        match self.ctor_in_union.get(&(go.clone(), name)) {
            Some((NominalKind::Record, _)) => Some(go),
            _ => None,
        }
    }

    /// Every saturated call goes through here: a direct `f x`, and both pipe
    /// forms (`x |> f`, `f <| x`, via `lower_pipe`). So the `Std.App` Msg-type
    /// witness (`tag_app_msg_type`) is added at this one point, whatever form
    /// the source used for `App.app` / `App.web`.
    fn lower_call(&mut self, callee: ExprId, args: &[ExprId], actual: &GoTy) -> GoExpr {
        let call = self.lower_call_untagged(callee, args, actual);
        self.tag_app_msg_type(callee, args, call)
    }

    fn lower_call_untagged(&mut self, callee: ExprId, args: &[ExprId], actual: &GoTy) -> GoExpr {
        // A canonical `Codec.auto` / `Codec.autoCamel` call: its witness type is
        // a root of the generated typed codecs (lower/auto_codec.rs). Recording
        // it changes nothing this call emits.
        if let (Some((auto, camel)), Expr::Var(Res::Def(d)), Some(&witness)) = (
            self.auto_codec_roots,
            &self.body.exprs[callee],
            args.first(),
        ) {
            if *d == auto || *d == camel {
                let snake = *d == auto;
                let t = self.expr_ty(witness);
                self.auto_codec_sites.push((t, snake));
            }
        }
        if let Some(value) = self.lower_numeric_call(callee, args, actual) {
            return value;
        }
        // constructor application?
        if let Expr::Var(Res::Ctor(cr)) = &self.body.exprs[callee] {
            let cr = cr.clone();
            let pin = self.pinned_union_go(cr.type_);
            let (_, e) = self.ctor_call(cr.def, args, actual, pin);
            return e;
        }
        // record-alias auto-constructor applied (resolves as `Res::Def`, see
        // `record_ctor_name`): route through the arity-aware ctor path.
        if let Expr::Var(Res::Def(d)) = &self.body.exprs[callee] {
            let d = *d;
            if let Some(pin) = self.record_ctor_pin(d) {
                let (_, e) = self.ctor_call(d, args, actual, Some(pin));
                return e;
            }
        }
        // kernel-alias direct call → uniform widen-args / coerce-return.
        if let Expr::Var(Res::Def(d)) = &self.body.exprs[callee] {
            if let Some(raw) = self.kernel_alias.get(d) {
                let go = alias_go_name(raw);
                // A VARIADIC-backed alias takes its arity from the declared Sky
                // sig (`kernel_alias_arity`), correcting the Go-source scan's
                // mis-count. Every other alias falls back to the Go scan, which
                // is authoritative (and the only correct source for a
                // `Handler`-returning alias whose curried sig over-counts).
                let arity = self
                    .kernel_alias_arity
                    .get(d)
                    .copied()
                    .or_else(|| self.kernel_runtime_arity(&go));
                if let Some(arity) = arity {
                    if arity > args.len() {
                        return self.kernel_partial(&go, args, arity, actual);
                    }
                    if let Some(e) = self.reject_over_application(&go, arity, args.len(), actual) {
                        return e;
                    }
                }
                return self.kernel_call(&go, args, actual);
            }
        }
        // kernel direct call
        if let Expr::Var(Res::Kernel { module, func }) = &self.body.exprs[callee] {
            let go = kernel_go_name(module.as_str(), func.as_str());
            // `fst`/`snd` on a STATICALLY TYPED tuple is a field read, not a
            // reflective lookup — see `tuple_projection`.
            if let Some(e) = self.tuple_projection(&go, args, actual) {
                return e;
            }
            // Partial application: Sky curries but the Go runtime symbol does not,
            // so an under-applied kernel must eta-expand into a closure instead of
            // emitting an under-applied call. The arity comes from the runtime
            // param count (authoritative), NOT the curried HM type (which
            // over-counts for function-returning kernels).
            if let Some(arity) = self.kernel_runtime_arity(&go) {
                if arity > args.len() {
                    return self.kernel_partial(&go, args, arity, actual);
                }
                if let Some(e) = self.reject_over_application(&go, arity, args.len(), actual) {
                    return e;
                }
            }
            return self.kernel_call(&go, args, actual);
        }
        // Go-FFI direct call (doc 09): `Uuid.newString ()` → the typed wrapper
        // `rt.Go_Uuid_newStringT(…)`. The wrapper drops Sky's `()` unit params
        // (its Go signature takes zero args), so unit call-args are elided.
        //
        // The call's type comes from the binding's PINNED signature: the checker
        // and this lowering's own inference (`ty::compute_body_types`) both
        // instantiate the `skyType` through `SkyDb::ffi_fn`, so `actual` is the
        // wrapper's `SkyResult[…]` (or `any` where the signature is a wildcard).
        // The backstop below refuses anything else rather than narrowing a
        // `SkyResult` to a payload type at run time.
        if let Expr::Var(Res::Foreign { package, name }) = &self.body.exprs[callee] {
            if let Some((sym, typed)) = self.ffi.call_symbol(package.as_str(), name.as_str()) {
                self.ffi_used.insert(package.as_str().to_string());
                let wparams = self.ffi.wrapper_params(&sym);
                // FFI wrappers live in `package skyffi` (a dot-import of rt), not
                // `package rt`, so base rt stays byte-stable and caches across
                // projects. The call + its typed slot aliases are `skyffi.`-qualified.
                let go = format!("skyffi.{sym}");
                // Partial application: the Go wrapper does not curry, so an
                // under-applied call (`Strings.repeat "ab"`) eta-expands into a
                // closure over the remaining parameters instead of emitting an
                // under-applied Go call that `go build` rejects. The count is the
                // wrapper's real Go parameter count (units elided for a typed
                // wrapper), the same authority the call form narrows against.
                let given = if typed {
                    args.iter()
                        .filter(|a| !matches!(&self.body.exprs[**a], Expr::Unit))
                        .count()
                } else {
                    args.len()
                };
                if given < wparams.len() {
                    return self.ffi_partial(&go, args, actual, &wparams, typed);
                }
                if !matches!(actual, GoTy::Any)
                    && !matches!(actual, GoTy::Named(n, _) if n == "rt.SkyResult")
                {
                    self.error(format!(
                        "[E2001] the Go FFI call `{}.{}` returns `Result Error a`, but its \
                         result is used here as `{}` (in module {}). Handle the Result with \
                         `case`, `Result.withDefault` or `Result.andThen`.",
                        package.as_str(),
                        name.as_str(),
                        render_goty(actual),
                        self.cur_module
                    ));
                }
                return self.ffi_call(&go, args, actual, &wparams, typed);
            }
            // A Go-FFI call with no wrapper symbol for `name`. Two distinct
            // causes need two distinct developer actions:
            //   1. NO surface loaded for the package → it was never `sky
            //      install`ed (the `sky-ffi/` surface is a gitignored build
            //      artifact, absent on a fresh clone). Point the dev at `sky
            //      install` — blaming the symbol here is actively misleading.
            //   2. Surface IS present but this symbol is genuinely absent /
            //      inexpressible (e.g. it takes a Go `error` parameter, whose
            //      wrapper is deliberately not emitted — see
            //      `ffi::gen::has_error_param`).
            // Falling through would lower the callee to `nil` → `nil(args)`,
            // which `go build` rejects; reject at check time so `sky check ≡ sky
            // build` holds.
            let pkg = package.as_str();
            let fun = name.as_str();
            // A real Go-FFI package is an import path (`github.com/…`) or a Go
            // std package (`fmt`, `strings`) — NEVER a Sky-namespaced
            // `Std.*` / `Sky.*` qualifier. So a Sky-namespaced name reaching
            // this Foreign fallthrough is an unknown/misspelled STDLIB module
            // (`Std.Lst` for `Std.List`), not a missing Go module. Pointing the
            // dev at `sky install` there is actively misleading — it can never
            // fetch a Sky stdlib module.
            // ONE definition of the predicate, shared with `hir::resolve`'s
            // import-level check (see `hir::is_reserved_sky_namespace`). This site
            // used to own a private copy, and the copy was the whole reason the
            // hole stayed open: only the CALL shape carried the rule, so a value
            // reference through the same unknown module resolved to `nil`.
            let msg = self.unresolved_foreign_msg(pkg, fun);
            self.error(msg);
            return GoExpr::new(GoExprKind::Ident("nil".into()), actual.clone());
        }
        // general call: lower callee + args, coercing each arg to the callee's
        // inferred param type (cross-def boundary coercion). The call's Go type is
        // the callee's DECLARED Go return type (which is `any` for a generic Sky
        // def) — the outer `coerce_if_needed` then narrows it to the slot type.
        let (param_gtys, ret_goty, go_arity): (Option<Vec<GoTy>>, GoTy, Option<usize>) =
            if let Expr::Var(Res::Def(d)) = &self.body.exprs[callee] {
                let d = *d;
                // The callee's param/result types are declared in ITS module — a
                // nominal `Msg`/`Model` there is the callee's, not the caller's.
                let callee_mod = self
                    .defs
                    .get(&d)
                    .map(|e| e.module_name.clone())
                    .unwrap_or_else(|| self.cur_module.clone());
                let ps = self.def_param_gotys(d, &callee_mod);
                let ret = self
                    .def_result_goty(d, &callee_mod)
                    .unwrap_or_else(|| actual.clone());
                // The emitted Go function's arity is the def's value-param count.
                let arity = self.defs.get(&d).map(|e| e.body.params.len());
                (ps, ret, arity)
            } else {
                (None, actual.clone(), None)
            };
        // A pure-Sky `Sky.Core.List` HOF whose Go types this site can prove is
        // re-pointed at its typed runtime twin (`SKY_LIST_HOF_TWINS`). The
        // decision is taken HERE, before any argument is lowered, because it
        // CHOOSES the slots the arguments are lowered at: proven → the typed
        // slots (so the callback is passed by name and the list needs no
        // `rt.AsListT[any]` rebuild), unproven → today's erased slots and
        // today's plain `Call`, byte-identical.
        let hof_plan = match &self.body.exprs[callee] {
            Expr::Var(Res::Def(d)) => {
                let d = *d;
                self.sky_list_hof_plan(d, &args)
            }
            _ => None,
        };
        let (param_gtys, ret_goty) = match &hof_plan {
            Some((_, _, slots, ret)) => (Some(slots.clone()), ret.clone()),
            None => (param_gtys, ret_goty),
        };
        // A generic def (#229, doc 14 R12, lever §5.5) called directly: the
        // type arguments come from the arguments' own Go types (B4), and the
        // arguments are lowered at the instantiated slots, so a typed list
        // passes as it is instead of as a rebuilt `[]any`.
        let generic_call: Option<(String, Vec<GoTy>)> = match (&self.body.exprs[callee], &hof_plan)
        {
            (Expr::Var(Res::Def(d)), None) if self.generic_verdict(*d) => {
                let d = *d;
                let targs = self.generic_call_targs(d, &args);
                self.defs
                    .get(&d)
                    .map(|e| (top_go_name(&e.module_name, &e.name), targs))
            }
            _ => None,
        };
        let (param_gtys, ret_goty) = match (&self.body.exprs[callee], &generic_call) {
            (Expr::Var(Res::Def(d)), Some((_, targs))) => {
                let sig = &self.generic_sigs[d];
                let ps = sig
                    .params
                    .iter()
                    .map(|p| generic_sig::instantiate(p, &sig.tparams, targs))
                    .collect();
                let ret = generic_sig::instantiate(&sig.ret, &sig.tparams, targs);
                (Some(ps), ret)
            }
            _ => (param_gtys, ret_goty),
        };
        // Higher-order list-combinator closure: `List.map (\x -> …) xs`,
        // `List.foldl (\x acc -> …) z xs`. When arg 0 is a lambda and the LAST arg
        // is list-shaped, the closure's element param IS the list's element type.
        // Pin it (via `closure_elem`) so a body-inferred subset `struct{…}` param
        // resolves to the honest runtime element. The element is read from the list
        // arg's OWN recorded Go type, so `func(elem …) …` and the list arg agree by
        // construction — when that element is already the subset struct
        // (18-job-queue's `[]struct{…}` field) the pin is a no-op (byte-identical).
        // Only when the list's Go type is a concrete `Slice` do we know its element
        // (`[]any` → `any`, `[]State_Post_R` → the nominal). A bare `Any` means
        // inference didn't pin the list — leave the closure param untouched (its
        // body-inferred struct is the baseline, and pinning to `any` there would
        // strip the fields a record update needs, 18-job-queue).
        let combinator_elem: Option<GoTy> =
            if args.len() >= 2 && matches!(&self.body.exprs[args[0]], Expr::Lambda { .. }) {
                // Invariant: guarded by `args.len() >= 2`, so `last()` is `Some`.
                let last = args.last().unwrap_or_else(|| {
                    base::bug!("combinator arg list emptied under len>=2 guard")
                });
                // Prefer the source's DECLARED Go type over its use-expr's
                // solved type. When the source list is a function PARAMETER
                // (`panics lines = List.map … lines`), the use-expr's solved
                // type erases to `any` on the lowering path — so `expr_ty`
                // would miss the element and leave the closure param an
                // un-pinned subset struct (the record-update-over-param panic,
                // shop-app bug #2 param variant). The param's `local_ty`
                // carries the annotated `[]Rec`, which pins the element
                // correctly. A CAF source already reports a concrete `Slice`
                // via `expr_ty`, so this only ADDS coverage for the param case.
                let src_ty = match &self.body.exprs[*last] {
                    Expr::Var(Res::Local(id)) => self
                        .local_tys
                        .get(id)
                        .cloned()
                        .filter(|t| matches!(t, GoTy::Slice(_)))
                        .unwrap_or_else(|| self.expr_ty(*last)),
                    _ => self.expr_ty(*last),
                };
                src_ty.into_slice().ok()
            } else {
                None
            };
        let c = self.lower_expr(callee, &GoTy::Any);
        // The instantiation `F[targs]` as a value: the callee of a partial or
        // an over-application (an exact one becomes a `GenericCall` below).
        let c = match (&generic_call, &param_gtys) {
            (Some((go, targs)), Some(ps)) => GoExpr::new(
                GoExprKind::Ident(format!(
                    "{go}[{}]",
                    targs.iter().map(render_goty).collect::<Vec<_>>().join(", ")
                )),
                GoTy::Func(ps.clone(), Box::new(ret_goty.clone())),
            ),
            _ => c,
        };
        // A non-`Def` callee (a typed Go func *value* — e.g. the checkbox cfg's
        // `OnChange func(bool) any` struct field) carries its param types in its
        // own lowered Go func type. Derive the arg-coercion targets from it so an
        // `any`-returning kernel arg (`rt.Basics_not`) narrows to the concrete
        // param slot (`bool`) via `rt.AsBool` — Go rejects a bare `any` in a
        // typed param position ("need type assertion", example 37/38).
        let param_gtys = param_gtys.or_else(|| match &c.ty {
            GoTy::Func(ps, _) if ps.iter().any(|p| *p != GoTy::Any) => Some(ps.clone()),
            _ => None,
        });
        let largs: Vec<GoExpr> = args
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let expected = param_gtys
                    .as_ref()
                    .and_then(|ps| ps.get(i))
                    .cloned()
                    .unwrap_or(GoTy::Any);
                if i == 0 && combinator_elem.is_some() {
                    let at = args
                        .last()
                        .and_then(|list| self.closure_elem_positions(*a, *list));
                    let saved = self.closure_elem.take();
                    let saved_at = std::mem::replace(&mut self.closure_elem_at, at);
                    self.closure_elem = combinator_elem.clone();
                    let e = self.lower_expr(*a, &expected);
                    self.closure_elem = saved;
                    self.closure_elem_at = saved_at;
                    e
                } else {
                    self.lower_expr(*a, &expected)
                }
            })
            .collect();
        // Applying an ERASED callee where a concrete result is expected is a
        // `sky check`-passes / `go build`-fails soundness break, in two shapes:
        //   (a) BARE `any` callee — `(id2 fn) x`, `id2 : a -> a` → `func(any) any`,
        //       whose `any` RESULT is applied directly: Go rejects `<any>(args)`
        //       ("any is not a function").
        //   (b) `func(…) any` callee whose RESULT is used at a concrete type —
        //       `type Endo a = Endo (a -> a); applyZero (Endo f) = f 0` : the ADT
        //       field lowers to `func(any) any`, and `f 0` returns `any` where the
        //       fn returns `Int` ("cannot use v(0) (any) as int … need type
        //       assertion").
        // The LET-bound form defuses (a) for free (its bind site coerces `f`), and
        // a plain record field defuses (b) — but the applied-erased-callee site did
        // neither. Coerce the callee to `func(<arg tys>) ret` so BOTH the call and
        // its result land at the concrete Go type. Fires ONLY when the callee is
        // erased (`any`, or a func with an `any` return) AND the expected result is
        // concrete — a fully-concrete-typed callee is left untouched, so non-broken
        // calls are byte-identical.
        let callee_result_erased =
            matches!(&c.ty, GoTy::Func(_, cret) if matches!(**cret, GoTy::Any));
        // ONLY on an EXACT application. A def called with fewer/more args than
        // its arity is desugared by make_partial / over_apply below, which
        // coerce correctly on their own. Critically, a point-free arity-0 alias
        // applied to an arg (`idish = identity; idish "x"` — go_arity 0, one
        // arg) is an OVER-application whose `ret_goty` is the alias's whole
        // declared type `a -> a` (`func(any) any`), NOT the `func(arg) result`
        // this coercion would build: pre-coercing it wrapped the applied value
        // in `CoerceFuncSlot[func(any) any]` and panicked at runtime. A
        // bound-var callee (the `Endo f` case, arity unknown) keeps firing.
        let exact_application = go_arity.map_or(true, |n| n == largs.len());
        let apply_erased = exact_application
            && (matches!(c.ty, GoTy::Any)
                || (callee_result_erased && !matches!(ret_goty, GoTy::Any)));
        let c = if apply_erased && !largs.is_empty() {
            let fn_ty = GoTy::Func(
                largs.iter().map(|a| a.ty.clone()).collect(),
                Box::new(ret_goty.clone()),
            );
            self.coerce_if_needed(c, &fn_ty)
        } else {
            c
        };
        // A non-`Def` callee (a parameter, a let-bound or lambda-bound function,
        // a record field) applied EXACTLY returns its own Go func type's result
        // — not the use-site's inferred type. The two differ when inference
        // instantiated the result differently from the value's Go type: a
        // `f : Int -> Task Error ()` parameter called inside a `Task.andThen`
        // chain whose later links leave the result var free gives the call
        // `rt.SkyTask[E, any]` by inference while `f` returns
        // `rt.SkyTask[E, struct{}]`; a polymorphic let-bound function
        // (`twice x = ( x, x )`, lowered once at `func(any) rt.T2[any, any]`)
        // is used at `(String, String)`. Labelling the call with the inferred
        // type made `coerce_if_needed` elide the conversion the slot needs, and
        // `go build` rejected the return. Report the real type so the caller's
        // coerce bridges it (doc 14 §1: both shapes are known here; R1).
        let ret_goty = match (&c.ty, go_arity) {
            (GoTy::Func(ps, cret), None)
                if ps.len() == largs.len()
                    && **cret != GoTy::Any
                    && ret_goty != GoTy::Any
                    && **cret != ret_goty =>
            {
                (**cret).clone()
            }
            _ => ret_goty,
        };
        // Partial application: a def of arity N called with M < N args must
        // yield a closure over the remaining params (Sky curries; Go does not).
        // `Result.andThen (validateTime now)` → `func(_p0 any) R { return
        // validateTime(now, rt.AsString(_p0)) }`.
        if let Some(arity) = go_arity {
            if largs.len() < arity {
                return self.make_partial(c, largs, &param_gtys, &ret_goty, arity, actual);
            }
            if largs.len() > arity {
                return self.over_apply(c, largs, arity, &ret_goty);
            }
        } else if let Ok((ps, cod)) = c.ty.clone().into_func() {
            // Under-application of a func VALUE (not a top-level Def, so `go_arity`
            // is None) — e.g. a nested-curried return applied STEPWISE:
            // `((makeAdder 1) 2) 3`, where `makeAdder 1` is a `func(int,int) int`
            // value and `… 2` applies it to ONE arg. Go can't partially apply a
            // fixed-arity func, so wrap the remaining params in a closure (the same
            // shape `make_partial` builds for Defs). Over-application (largs >= arity)
            // and exact calls fall through to the plain call below. (audit #7b
            // stepwise companion to the `lower_lambda` spine-collapse.)
            let arity = ps.len();
            if !largs.is_empty() && largs.len() < arity {
                return self.make_partial(c, largs, &Some(ps), &cod, arity, actual);
            }
            if arity > 0 && largs.len() > arity {
                return self.over_apply(c, largs, arity, &cod);
            }
        }
        if let Some((sym, targs, _, ret)) = hof_plan {
            // The type arguments name concrete Go types; register them so their
            // decls survive the type-reachability BFS even if this is the only
            // site that mentions them.
            self.register_used(&targs);
            return GoExpr::new(GoExprKind::GenericCall(sym.to_string(), targs, largs), ret);
        }
        if let Some((go, targs)) = generic_call {
            self.register_used(&targs);
            return GoExpr::new(GoExprKind::GenericCall(go, targs, largs), ret_goty);
        }
        GoExpr::new(GoExprKind::Call(Box::new(c), largs), ret_goty)
    }

    /// Over-application (audit #7): a def of arity N called with M > N args.
    /// Sky curries and the body returns a function, but Go's direct call is
    /// fixed-arity — `mul3 : Int -> Int -> (Int -> Int); mul3 a b = \c -> …`
    /// called `mul3 2 3 5` would emit `Main_mul3(2, 3, 5)`, which Go rejects
    /// ("too many arguments in call to Main_mul3", a 2-param func). Emit the
    /// N-ary direct call, then apply each remaining arg to the returned closure
    /// in turn (`Main_mul3(2, 3)(5)`), coercing each extra arg to the closure's
    /// Go param type and threading the codomain as the running result type.
    fn over_apply(
        &mut self,
        callee: GoExpr,
        largs: Vec<GoExpr>,
        arity: usize,
        ret: &GoTy,
    ) -> GoExpr {
        let mut it = largs.into_iter();
        let base: Vec<GoExpr> = it.by_ref().take(arity).collect();
        // For an arity-0 function-valued def (`greet = String.append "hi "`),
        // `callee` is ALREADY the forced CAF (`Main_greet()`) that RETURNS the
        // function — wrapping it in an empty `Call` would double-force it to
        // `Main_greet()()`, which `go build` rejects. Start from `callee`
        // directly and apply the args to it.
        let mut call = if arity == 0 {
            callee
        } else {
            GoExpr::new(GoExprKind::Call(Box::new(callee), base), ret.clone())
        };
        let mut cur = ret.clone();
        // Apply the remaining args by BATCHING each round to the running func's
        // arity — a curried return whose lambda body was spine-collapsed to a flat
        // `func(int,int) int` (see `lower_lambda`, audit #7b) must be called
        // `f(a,b)(c,d)`, not one-at-a-time `f(a,b)(c)(d)` which under-applies. A
        // single-codomain func (`func(int) int`, the mul3 case) has arity 1 → one
        // arg per round → identical to the prior behaviour.
        let rest: Vec<GoExpr> = it.collect();
        let mut idx = 0;
        while idx < rest.len() {
            match cur.clone().into_func() {
                Ok((ps, cod)) => {
                    let n = ps.len().max(1);
                    let end = (idx + n).min(rest.len());
                    let batch: Vec<GoExpr> = rest[idx..end]
                        .iter()
                        .enumerate()
                        .map(|(k, e)| {
                            self.coerce_if_needed(e.clone(), ps.get(k).unwrap_or(&GoTy::Any))
                        })
                        .collect();
                    // The LAST round may hold fewer args than the running func
                    // takes: a point-free def whose declared type ends in a
                    // function alias (`add3 : Int -> Int -> Step`, `Step = Int
                    // -> Int`) is a forced CAF of Go type `func(int, int, int)
                    // int`, and `add3 1 2` applies it to two. Go cannot call a
                    // fixed-arity func with fewer args, so close over the rest
                    // (the same closure `make_partial` builds for a Def).
                    if batch.len() < ps.len() {
                        let arity = ps.len();
                        return self.make_partial(call, batch, &Some(ps), &cod, arity, &GoTy::Any);
                    }
                    call = GoExpr::new(GoExprKind::Call(Box::new(call), batch), cod.clone());
                    cur = cod;
                    idx += n;
                }
                Err(_) => {
                    let ea = self.coerce_if_needed(rest[idx].clone(), &GoTy::Any);
                    call = GoExpr::new(GoExprKind::Call(Box::new(call), vec![ea]), GoTy::Any);
                    cur = GoTy::Any;
                    idx += 1;
                }
            }
        }
        call
    }

    /// Build a closure for a partially-applied top-level function. The closure
    /// takes the remaining params as `any` (so the runtime's reflection-based
    /// HOF dispatch can invoke it), coercing each to the callee's real Go param
    /// type inside the wrapped call.
    ///
    /// Except where the SLOT already names the callee's param type: when `slot`
    /// has a proven remaining arrow spine whose param `i` is the callee's own concrete
    /// Go param type, that param is declared at that type and passed straight
    /// through. Both shapes are known at emit time and EQUAL (doc 14 §1), so
    /// declaring it `any` only to `rt.Coerce` it back was an identity narrowing
    /// (R1): `finish ctx job (cloudCleanup ctx job cloud)` emitted
    /// `func(_e2 Adapter_R) { _p1 := _e2; … rt.Coerce[Adapter_R](_p1) }`. A
    /// param whose slot is `any` or differs keeps the `any` form.
    fn make_partial(
        &mut self,
        callee: GoExpr,
        given: Vec<GoExpr>,
        param_gtys: &Option<Vec<GoTy>>,
        ret: &GoTy,
        arity: usize,
        slot: &GoTy,
    ) -> GoExpr {
        let callee = if callee.ty == GoTy::Any {
            let ty = GoTy::Func(
                param_gtys.clone().unwrap_or_else(|| vec![GoTy::Any; arity]),
                Box::new(ret.clone()),
            );
            self.coerce_if_needed(callee, &ty)
        } else {
            callee
        };
        let mut captures = vec![callee];
        captures.extend(given);
        self.with_frozen_values(captures, |cx, values| {
            let mut values = values.into_iter();
            let callee = values
                .next()
                .expect("partial application captures its function");
            cx.make_partial_body(callee, values.collect(), param_gtys, ret, arity, slot)
        })
    }

    fn make_partial_body(
        &mut self,
        callee: GoExpr,
        given: Vec<GoExpr>,
        param_gtys: &Option<Vec<GoTy>>,
        ret: &GoTy,
        arity: usize,
        slot: &GoTy,
    ) -> GoExpr {
        let n_given = given.len();
        let n_rest = arity - n_given;
        let slot_ps = closure::split_function_type(slot, n_rest).map(|(ps, _)| ps);
        let mut rest_params = Vec::new();
        let mut rest_tys = Vec::new();
        let mut call_args = given;
        for i in 0..n_rest {
            let pty = param_gtys
                .as_ref()
                .and_then(|ps| ps.get(n_given + i))
                .cloned()
                .unwrap_or(GoTy::Any);
            let pname = format!("_p{}", self.local_counter);
            self.local_counter += 1;
            let typed = pty != GoTy::Any && slot_ps.as_ref().and_then(|ps| ps.get(i)) == Some(&pty);
            let decl = if typed { pty.clone() } else { GoTy::Any };
            rest_params.push(GoParam {
                name: pname.clone(),
                ty: decl.clone(),
            });
            rest_tys.push(decl.clone());
            let arg_ref = GoExpr::new(GoExprKind::Ident(pname), decl);
            call_args.push(self.coerce_if_needed(arg_ref, &pty));
        }
        let body_call = GoExpr::new(GoExprKind::Call(Box::new(callee), call_args), ret.clone());
        let fn_ty = GoTy::Func(rest_tys, Box::new(ret.clone()));
        GoExpr::new(
            GoExprKind::FuncLit(
                rest_params,
                ret.clone(),
                vec![GoStmt::Return(Some(body_call))],
            ),
            fn_ty,
        )
    }

    /// `func_e applied to value_e`, flattening a partial-application spine on
    /// `func_e` so the emitted call carries the full argument list.
    fn lower_pipe(&mut self, func_e: ExprId, value_e: ExprId, actual: &GoTy) -> GoExpr {
        if let Expr::Call(g, gargs) = &self.body.exprs[func_e] {
            let g = *g;
            let mut full = gargs.clone();
            full.push(value_e);
            return self.lower_call(g, &full, actual);
        }
        // `value_e |> func_e` with a bare function reference is the single-arg
        // application `func_e(value_e)`. Route through `lower_call` so the piped
        // value coerces to the callee's DECLARED param type — a `List.map`-produced
        // `[]any` flowing into `uniqueKeepingFirst : List String -> …` must narrow
        // to `[]string` (35-composite-generics). The prior `Call(f,[a])` lowered the
        // arg with expected `Any`, skipping that boundary coercion. `lower_call`
        // dispatches Res::Def/Kernel/Ctor/FFI identically to a direct call.
        if matches!(&self.body.exprs[func_e], Expr::Var(_)) {
            return self.lower_call(func_e, &[value_e], actual);
        }
        let f = self.lower_expr(func_e, &GoTy::Any);
        // Thread the function value's declared PARAM type as the piped value's
        // expected type, so an erased `[]any`/`any` from an upstream polymorphic
        // pipeline stage narrows to the consumer's concrete param — e.g. a lambda
        // `\rest -> …` typed `func([]Step) …` at the end of `… |> dropWhile p |>
        // (\rest -> …)` (issue #163). Without it the value lowered with expected
        // `Any`, so `coerce_if_needed` skipped the boundary and go build hit
        // `[]any` vs `[]Step`. The return slot is likewise the function's own
        // result type. `coerce_if_needed` elides when the types already match, so
        // a concrete-into-concrete pipe stays byte-identical.
        let (param_ty, ret_ty) = match &f.ty {
            GoTy::Func(ps, r) => (
                ps.first().cloned().unwrap_or_else(|| GoTy::Any),
                (**r).clone(),
            ),
            _ => (GoTy::Any, actual.clone()),
        };
        let a = self.lower_expr(value_e, &param_ty);
        let call = GoExpr::new(GoExprKind::Call(Box::new(f), vec![a]), ret_ty);
        self.coerce_if_needed(call, actual)
    }

    /// The uniform kernel-call rule (doc 07 §6 FFI-return): every runtime kernel
    /// is `any`-based, so widen each arg to `any`, call `go(…)` (result `any`),
    /// then coerce the `any` result to the call's typed slot.
    /// Lower a call to a Go-FFI wrapper. Like `kernel_call`, but Sky's `()` unit
    /// call-args are dropped — the typed wrapper's Go signature has no parameter
    /// for a Sky `Unit` (a `() -> R` binding lowers to a zero-arg Go func). Any
    /// non-unit args are widened to `any` and passed through; the `any` return is
    /// coerced to the call's typed slot (FFI-return coercion).
    /// Coerce/convert an arg to a Go-FFI wrapper's REAL primitive param type.
    /// `want` is the wrapper's Go type string for this slot (`"int64"`,
    /// `"string"`, …). Handles two shapes Go rejects on a bare value:
    ///   * `any → string/int/bool/float64/[]byte`: assert via `rt.As*`.
    ///   * numeric widen (`Int`→`int64`/`int32`/`uint…`, `Float`→`float32`):
    ///     a Go conversion `int64(x)` (asserting `any→int` first when needed) —
    ///     `rt.Coerce[int64]` would be a type ASSERTION and panic (`int` is not
    ///     `int64`). A matching or unrecognised type passes verbatim.
    fn coerce_ffi_prim_arg(&mut self, e: GoExpr, want: Option<&str>) -> GoExpr {
        let Some(want) = want else {
            return e;
        };
        let is_any = e.ty == GoTy::Any;
        match want {
            "string" => self.coerce_if_needed(e, &GoTy::Bare(Prim::Str)),
            "bool" => self.coerce_if_needed(e, &GoTy::Bare(Prim::Bool)),
            "int" => self.coerce_if_needed(e, &GoTy::Bare(Prim::Int)),
            "float64" => self.coerce_if_needed(e, &GoTy::Bare(Prim::Float)),
            "[]byte" => self.coerce_if_needed(e, &GoTy::Bare(Prim::Bytes)),
            // Go integer widths Sky's `Int` (Go `int`) must be CONVERTED to.
            "int64" | "int32" | "int16" | "int8" | "uint" | "uint64" | "uint32" | "uint16"
            | "uint8" | "byte" | "rune" | "uintptr" => {
                let base = if is_any {
                    self.coerce_if_needed(e, &GoTy::Bare(Prim::Int))
                } else {
                    e
                };
                self.go_convert(want, base)
            }
            "float32" => {
                let base = if is_any {
                    self.coerce_if_needed(e, &GoTy::Bare(Prim::Float))
                } else {
                    e
                };
                self.go_convert(want, base)
            }
            // A non-primitive / `any` wrapper param takes the value verbatim (Go
            // widens any concrete type to `any` implicitly).
            _ => e,
        }
    }

    /// Wrap `e` in a Go numeric conversion `T(e)` (e.g. `int64(x)`).
    fn go_convert(&self, go_ty: &str, e: GoExpr) -> GoExpr {
        GoExpr::new(
            GoExprKind::Call(
                Box::new(GoExpr::new(GoExprKind::Ident(go_ty.into()), GoTy::Any)),
                vec![e],
            ),
            GoTy::Named(go_ty.into(), vec![]),
        )
    }

    /// A Go-FFI function used as a VALUE (`Result.andThen Stripe.addressLine1`):
    /// a curried Sky closure over its wrapper, each param narrowed exactly as the
    /// call form narrows it. `None` when the wrapper takes no parameters (a
    /// zero-arg Go function has no function value to pass; it must be called).
    ///
    /// Before v0.25.19 this shape fell through to `nil` with only a warning, and
    /// the program panicked the first time the value was applied.
    fn ffi_value(&mut self, sym: &str) -> Option<GoExpr> {
        let wparams = self.ffi.wrapper_params(sym);
        if wparams.is_empty() {
            return None;
        }
        let go = format!("skyffi.{sym}");
        let base = go
            .strip_prefix("skyffi.")
            .unwrap_or(&go)
            .strip_suffix('T')
            .unwrap_or(&go)
            .to_string();
        Some(self.curried_any(wparams.len(), "_f", |cx, params| {
            let largs: Vec<GoExpr> = params
                .into_iter()
                .enumerate()
                .map(|(pi, e)| cx.ffi_coerce_arg(&base, pi, e, &wparams))
                .collect();
            cx.ffi_emit_call(&go, largs, &GoTy::Any)
        }))
    }

    fn ffi_call(
        &mut self,
        go: &str,
        args: &[ExprId],
        actual: &GoTy,
        wrapper_params: &[String],
        typed: bool,
    ) -> GoExpr {
        // A Go-FFI wrapper (`skyffi.Go_<Pkg>_<fn>T`) has TYPED params, not `any`:
        // each arg must narrow to the wrapper's per-param slot alias
        // `skyffi.FfiT_<base>_P<i>` (`base` = the wrapper name minus the `skyffi.`
        // prefix and the trailing `T`). `rt.Coerce` handles the narrowing —
        // including the reflect.MakeFunc adapter for a Sky closure flowing into a
        // Go `func(...)` slot. Widening to `any` (as a kernel call does) fails `go
        // build` because Go won't pass `any` into a `*mux.Router` / `string` /
        // `func(...)` param.
        let base = go
            .strip_prefix("skyffi.")
            .unwrap_or(go)
            .strip_suffix('T')
            .unwrap_or(go);
        let mut largs: Vec<GoExpr> = Vec::new();
        let mut pi = 0usize;
        for a in args {
            // A TYPED wrapper drops Sky's `()` unit params (zero-arg Go
            // signature) — elide the arg. The UNTYPED fallback keeps `(_ any)`,
            // so its unit param must be passed as the Go unit literal
            // `struct{}{}` (matching how a Sky helper's unit-param call emits).
            if matches!(&self.body.exprs[*a], Expr::Unit) {
                if typed {
                    continue;
                }
                largs.push(GoExpr::new(
                    GoExprKind::Ident("struct{}{}".into()),
                    GoTy::Any,
                ));
                pi += 1;
                continue;
            }
            let e = self.lower_expr(*a, &GoTy::Any);
            largs.push(self.ffi_coerce_arg(base, pi, e, wrapper_params));
            pi += 1;
        }
        self.ffi_emit_call(go, largs, actual)
    }

    /// Eta-expand an under-applied Go-FFI call into a closure over the
    /// remaining wrapper parameters (mirrors [`Self::kernel_partial`]). Each
    /// argument — given or closure parameter — is narrowed to its wrapper slot
    /// exactly as the full call form narrows it ([`Self::ffi_coerce_arg`]), and
    /// the wrapper's `any` result is narrowed to the closure's result type.
    fn ffi_partial(
        &mut self,
        go: &str,
        given: &[ExprId],
        actual: &GoTy,
        wrapper_params: &[String],
        typed: bool,
    ) -> GoExpr {
        let base = go
            .strip_prefix("skyffi.")
            .unwrap_or(go)
            .strip_suffix('T')
            .unwrap_or(go)
            .to_string();
        let mut largs: Vec<GoExpr> = Vec::new();
        let mut pi = 0usize;
        for a in given {
            if typed && matches!(&self.body.exprs[*a], Expr::Unit) {
                continue;
            }
            let e = self.lower_expr(*a, &GoTy::Any);
            largs.push(self.ffi_coerce_arg(&base, pi, e, wrapper_params));
            pi += 1;
        }
        let n_rest = wrapper_params.len() - pi;
        let (rest_tys, ret) = closure::split_function_type(actual, n_rest)
            .unwrap_or_else(|| (vec![GoTy::Any; n_rest], GoTy::Any));
        self.with_frozen_values(largs, |cx, mut largs| {
            let mut gparams: Vec<GoParam> = Vec::new();
            for pty in &rest_tys {
                let pname = cx.fresh_temp();
                gparams.push(GoParam {
                    name: pname.clone(),
                    ty: pty.clone(),
                });
                let e = GoExpr::new(GoExprKind::Ident(pname), pty.clone());
                largs.push(cx.ffi_coerce_arg(&base, pi, e, wrapper_params));
                pi += 1;
            }
            let body = cx.ffi_emit_call(go, largs, &ret);
            let fn_ty = GoTy::Func(rest_tys, Box::new(ret.clone()));
            GoExpr::new(
                GoExprKind::FuncLit(gparams, ret, vec![GoStmt::Return(Some(body))]),
                fn_ty,
            )
        })
    }

    /// Narrow one lowered argument to the Go-FFI wrapper's param slot `pi`.
    /// Shared by the call form ([`Self::ffi_call`]) and the value form
    /// ([`Self::ffi_value`]) so the two always pass an argument the same way.
    fn ffi_coerce_arg(
        &mut self,
        base: &str,
        pi: usize,
        e: GoExpr,
        wrapper_params: &[String],
    ) -> GoExpr {
        {
            let slot_name = format!("FfiT_{base}_P{pi}");
            if self.ffi.has_ffi_slot(&slot_name) {
                // Non-primitive Go param: narrow to its typed slot alias (defined
                // in `package skyffi` alongside the wrapper).
                let slot = GoTy::Named(format!("skyffi.{slot_name}"), vec![]);
                let from = e.ty.clone();
                GoExpr::new(
                    GoExprKind::Coerce {
                        inner: Box::new(e),
                        from,
                        to: slot.clone(),
                        reason: CoerceReason::FfiReturn,
                    },
                    slot,
                )
            } else {
                // Primitive Go param (no typed-slot alias). Coerce/convert the
                // arg to the wrapper's REAL Go param type (from its parsed
                // signature) — `rt.AsString` for `any → string`, a numeric
                // conversion `int64(x)` where Sky's `Int` (Go `int`) must widen
                // to the wrapper's `int64`, etc. A param type we don't recognise
                // (or an already-matching one) passes the value verbatim.
                let want = wrapper_params.get(pi).map(String::as_str);
                self.coerce_ffi_prim_arg(e, want)
            }
        }
    }

    /// Emit the call of Go-FFI wrapper `go` on already-narrowed `largs`,
    /// narrowing its `any` result to `actual`.
    fn ffi_emit_call(&mut self, go: &str, largs: Vec<GoExpr>, actual: &GoTy) -> GoExpr {
        let call = GoExpr::new(
            GoExprKind::Call(
                Box::new(GoExpr::new(GoExprKind::Ident(go.into()), GoTy::Any)),
                largs,
            ),
            GoTy::Any,
        );
        if *actual == GoTy::Any {
            call
        } else {
            GoExpr::new(
                GoExprKind::Coerce {
                    inner: Box::new(call),
                    from: GoTy::Any,
                    to: actual.clone(),
                    reason: CoerceReason::FfiReturn,
                },
                actual.clone(),
            )
        }
    }

    /// The compiler's witness of a Sky.Live app's Msg type, built from the TEA
    /// record `rec` handed to `App.app` / `App.web` / `Live.config`:
    /// `rt.LiveMsgTypeOf[Main_Msg]()`, or `None` when the record's `update`
    /// does not take a concrete sealed ADT (a type variable inside a
    /// polymorphic helper or the stdlib, an iota enum, a non-sealed ADT).
    ///
    /// Why: a direct-send names a `Msg` constructor with a client string, and
    /// the runtime resolves it only within the app's own Msg ADT
    /// (`runtime-go/rt/live_direct_send.go`). The runtime read that ADT from
    /// `update`'s Go signature, but `App.app` / `Live.config` store `update`
    /// in a slot typed `msg -> model -> …`, so the runtime holds an
    /// `any`-typed adapter and the ADT was unknown at boot. Here both shapes
    /// are known statically: the `msg` parameter is the sealed ADT's Go type,
    /// and `reflect` gives its package-qualified name (`main.Main_Msg`), the
    /// exact key `rt.RegisterAdtVariant` registers the ADT under. A wrong or
    /// missing witness leaves the runtime on its fallback; it never names an
    /// ADT the app's `update` does not take.
    fn live_msg_type_of_tea(&mut self, rec: ExprId) -> Option<GoExpr> {
        let rec_ty = self.types.expr(rec)?;
        let Ty::Record(fields, _) = &rec_ty else {
            return None;
        };
        let (_, update) = fields.iter().find(|(n, _)| n.as_str() == "update")?;
        let Ty::Fun(msg, _) = update else {
            return None;
        };
        let msg = (**msg).clone();
        let g = self.goty(&msg);
        let GoTy::Named(name, targs) = &g else {
            return None;
        };
        if !targs.is_empty() || !self.sealed_unions.contains(name) {
            return None;
        }
        Some(GoExpr::new(
            GoExprKind::GenericCall("rt.LiveMsgTypeOf".into(), vec![g.clone()], vec![]),
            GoTy::Any,
        ))
    }

    /// `App.app tea` / `App.web tea` with a concrete Msg type: set the App's
    /// `liveMsgType` field to the witness (`rt.AppWithLiveMsgType`, which
    /// keeps the App's Go type), so `Std.App`'s `Live.config` chain hands it
    /// to the runtime. Every other call is returned as it is.
    fn tag_app_msg_type(&mut self, callee: ExprId, args: &[ExprId], call: GoExpr) -> GoExpr {
        let Expr::Var(Res::Def(d)) = &self.body.exprs[callee] else {
            return call;
        };
        let is_ctor = self.defs.get(d).is_some_and(|e| {
            e.module_name == "Std.App" && matches!(e.name.as_str(), "app" | "web")
        });
        if !is_ctor || args.len() != 1 {
            return call;
        }
        let Some(witness) = self.live_msg_type_of_tea(args[0]) else {
            return call;
        };
        let ty = call.ty.clone();
        GoExpr::new(
            GoExprKind::Call(
                Box::new(GoExpr::new(
                    GoExprKind::Ident("rt.AppWithLiveMsgType".into()),
                    GoTy::Any,
                )),
                vec![call, witness],
            ),
            ty,
        )
    }

    fn kernel_call(&mut self, go: &str, args: &[ExprId], actual: &GoTy) -> GoExpr {
        // An editable generated-project marker is not an optimisation proof.
        // Only this resolved-HIR check can construct the runtime capsule. An
        // arbitrary callable passed to the internal setter stays reference-only.
        if go == "rt.Spa_withGeneratedModelEncoder"
            && args.len() == 2
            && self.validated_auto_model_encoder(args[0])
        {
            let input_type = self.spa_model_input_type(args[0]);
            let full = self.lower_expr(args[0], &GoTy::Any);
            let full = self.widen(full);
            let capsule = GoExpr::new(
                GoExprKind::StructLit(
                    "rt.SpaAutoModelEncoder".into(),
                    vec![("Full".into(), full), ("InputType".into(), input_type)],
                ),
                GoTy::Named("rt.SpaAutoModelEncoder".into(), vec![]),
            );
            let capsule = self.widen(capsule);
            let cfg = self.lower_expr(args[1], &GoTy::Any);
            let cfg = self.widen(cfg);
            return self.kernel_call_lowered(go, vec![capsule, cfg], actual);
        }

        if go == "rt.Spa_withPreparedModelEncoder"
            && args.len() == 4
            && self.validated_prepared_model_encoder(args[2], args[0], args[1])
        {
            // All arguments remain in their original evaluation order. The
            // independent OLD proof alone grants closed-model optimisation.
            let closed = self.validated_auto_model_encoder(args[2]);
            let input_type = self.spa_model_input_type(args[2]);
            let mut lowered = Vec::new();
            for (i, expr) in args.iter().enumerate() {
                let value = self.lower_expr(*expr, &GoTy::Any);
                let value = self.widen(value);
                if i == 2 {
                    let capsule = GoExpr::new(
                        GoExprKind::StructLit(
                            "rt.SpaPreparedEncoderProof".into(),
                            vec![
                                ("Full".into(), value),
                                ("InputType".into(), input_type.clone()),
                                (
                                    "Closed".into(),
                                    GoExpr::new(
                                        GoExprKind::BoolLit(closed),
                                        GoTy::Bare(Prim::Bool),
                                    ),
                                ),
                            ],
                        ),
                        GoTy::Named("rt.SpaPreparedEncoderProof".into(), vec![]),
                    );
                    lowered.push(self.widen(capsule));
                } else {
                    lowered.push(value);
                }
            }
            return self.kernel_call_lowered(go, lowered, actual);
        }
        // `Live.config { init, update, ... }` with a concrete Msg type: hand the
        // runtime that type at config time (see `live_msg_type_of_tea`).
        if go == "rt.Live_config" && args.len() == 1 {
            if let Some(witness) = self.live_msg_type_of_tea(args[0]) {
                let rec = self.lower_expr(args[0], &GoTy::Any);
                let rec = Self::kernel_to_kernel(rec);
                let rec = self.widen(rec);
                let cfg = call_rt("rt.Live_config", vec![rec], GoTy::Any);
                return self.kernel_call_lowered(
                    "rt.Std_App_liveWithMsgType",
                    vec![witness, cfg],
                    actual,
                );
            }
        }
        // Sky.Spa client dispatch de-reflection (docs/skyspa/prod-web.md Path A).
        // `Spa.config { init, update, view, subscriptions }` normally lowers its
        // record to an all-`any` anonymous struct the wasm driver
        // reflect-dispatches (`sky_call`/`sky_call2` → `reflect.Value.Call`),
        // which TinyGo cannot compile. For the Sky.Spa target emit an
        // `rt.SpaFns{…}` of typed adapter CLOSURES that call the app's concrete
        // `Main_update`/`Main_view`/… directly (type assertions, not reflect).
        // The Sky.Live / Tui / Webview SERVER path lowers `Live.config` — a
        // DIFFERENT kernel — so it is untouched and still emits the all-`any`
        // reflect form. On any shape it cannot handle this returns to the normal
        // path, which stays byte-identical (the runtime `Spa_config` keeps a
        // reflect fallback for a non-literal config).
        if go == "rt.Spa_config" && args.len() == 1 {
            let saved = self.local_counter;
            if let Some(fns) = self.try_lower_spa_fns(args[0]) {
                let wfns = self.widen(fns);
                return self.kernel_call_lowered(go, vec![wfns], actual);
            }
            self.local_counter = saved;
        }
        // `Sub.subscribeTopic topic decoder` whose decoder takes a primitive: tag
        // the decoder with the payload kind it expects (`rt.TypedTopicDecoder`),
        // so the runtime refuses a payload of another kind as a classified
        // decode error instead of letting the decoder's lenient narrowing
        // (`rt.AsString` stringifies anything) deliver a wrong value. See
        // `topic_payload_kind`.
        if go == "rt.Sub_subscribeTopic" && args.len() == 2 {
            if let Some(kind) = self.topic_payload_kind(args[1]) {
                let topic = self.lower_expr(args[0], &GoTy::Any);
                let topic = self.widen(topic);
                let dec = self.lower_expr(args[1], &GoTy::Any);
                let dec = self.widen(dec);
                let tagged = GoExpr::new(
                    GoExprKind::Call(
                        Box::new(GoExpr::new(
                            GoExprKind::Ident("rt.TypedTopicDecoder".into()),
                            GoTy::Any,
                        )),
                        vec![
                            GoExpr::new(GoExprKind::StrLit(kind.into()), GoTy::Bare(Prim::Str)),
                            dec,
                        ],
                    ),
                    GoTy::Any,
                );
                return self.kernel_call_lowered(go, vec![topic, tagged], actual);
            }
        }
        // A Dict operation that lets the KEY out routes to the typed-key entry
        // point for that key type (`rt.Dict_toListIntKey` / `rt.Dict_foldlCharKey`
        // / …) so the key decodes back to its Sky type instead of leaking the
        // runtime `map[string]V` string key.
        let specialised = self.dict_typed_key_specialised(go, args);
        let go = specialised.as_deref().unwrap_or(go);
        // A list HOF whose element type AND callback shape are both statically
        // known dispatches to the typed member of the runtime's list-helper
        // family instead of the erased one. Decided from the LOWERED argument
        // types — see `list_hof_typed`, which owns both outcomes so nothing is
        // lowered twice.
        if let Some(hof) = ListHof::of(go) {
            if args.len() == 2 {
                let f = self.lower_expr(args[0], &GoTy::Any);
                let xs = self.lower_expr(args[1], &GoTy::Any);
                if let Some(memo) = self.try_view_memo_hof(hof, go, args, &f, &xs, actual) {
                    return memo;
                }
                return self.list_hof_typed(hof, go, f, xs, actual);
            }
        }
        // `List.map2` / `List.map3`, fully applied: the typed one-pass twin
        // when every list and the callback are provable (`list_map_n_typed`).
        let map_n = match go {
            "rt.List_map2" => Some(("rt.List_map2T", 3)),
            "rt.List_map3" => Some(("rt.List_map3T", 4)),
            _ => None,
        };
        if let Some((typed_symbol, n)) = map_n {
            if args.len() == n {
                // Same proof rules as `List.map` (`list_hof_typed`): the callback
                // and the lists are lowered at `any` and the typed twin is used
                // only when every Go type is proven.
                let f = self.lower_expr(args[0], &GoTy::Any);
                let lists: Vec<GoExpr> = args[1..]
                    .iter()
                    .map(|a| self.lower_expr(*a, &GoTy::Any))
                    .collect();
                return self.list_map_n_typed(go, typed_symbol, f, lists, actual);
            }
        }
        // `toFloat` over a proven Go `int` goes to its typed twin
        // `rt.Basics_toFloatT(int) float64`, so the call carries no `any` box
        // and no R5 return narrowing. Doc 14: origin R5 (the kernel return),
        // lever §5.3 (typed kernel entry point), floor check §1: both the
        // argument (`int`) and the result (`float64`) shapes are known at
        // emit time. An unproven argument keeps the erased call.
        if go == "rt.Basics_toFloat" && args.len() == 1 {
            let n = self.lower_expr(args[0], &GoTy::Bare(Prim::Int));
            if n.ty == GoTy::Bare(Prim::Int) {
                let call = GoExpr::new(
                    GoExprKind::Call(
                        Box::new(GoExpr::new(
                            GoExprKind::Ident("rt.Basics_toFloatT".into()),
                            GoTy::Any,
                        )),
                        vec![n],
                    ),
                    GoTy::Bare(Prim::Float),
                );
                return self.coerce_if_needed(call, actual);
            }
            let wn = self.widen(n);
            return self.kernel_call_lowered(go, vec![wn], actual);
        }
        // A UNARY list kernel that only needs the list's LENGTH, over a proven
        // slice, goes to its typed twin. See `list_unary_prim_twin` for why the
        // table stops where it does.
        // `List.reverse` over a proven slice: the typed twin
        // `rt.List_reverseT[T]` (one fresh `[]T`), instead of the erased
        // `rt.List_reverseAny`, which reflect-boxes every element into a
        // `[]any` that the slot then narrows back element by element. Doc 14
        // R5, lever §5.3; measured by `xtask perf-gate` (cons-reverse).
        if args.len() == 1 && go == "rt.List_reverseAny" {
            let xs = Self::kernel_to_kernel(self.lower_expr(args[0], &GoTy::Any));
            if let GoTy::Slice(e) = &xs.ty {
                if self.slice_elem_ok(e) {
                    let elem = (**e).clone();
                    let ret = xs.ty.clone();
                    let call = GoExpr::new(
                        GoExprKind::GenericCall(
                            "rt.List_reverseT".to_string(),
                            vec![elem],
                            vec![xs],
                        ),
                        ret,
                    );
                    return self.coerce_if_needed(call, actual);
                }
            }
            // Unproven: exactly the general path below.
            let wxs = self.widen(xs);
            return self.kernel_call_lowered(go, vec![wxs], actual);
        }
        // `Dict.get` / `Dict.member` / `Dict.remove` / `Dict.insert` over a
        // typed Dict (`rt.SkyDict[V]`, `GoTy::Map(Str, V)`): a typed twin, so
        // the Dict is never boxed into `any` and the result needs no
        // `rt.AsMapT` narrowing. A key whose Go type is `int` (Sky `Int`) or
        // `string` (Sky `String`) takes the `…IntT` / `…StrT` twin, which
        // encodes the key without boxing it (an Int key into a stack buffer,
        // so a lookup allocates nothing); any other key stays erased for the
        // probe (`…ProbeT`), which needs its runtime kind. Doc 14 R5 (the
        // kernel return, and the `any(d)` widening into it), lever §5.3
        // (typed kernel entry point); floor check (§1): the Dict's Go type is
        // the argument's own lowered `rt.SkyDict[V]`, the key's is its lowered
        // `int` / `string`, and the result is `SkyMaybe[V]` / `bool` /
        // `rt.SkyDict[V]`, all known at emit time. Verified by `xtask
        // perf-gate` (dict-counts: allocations per element) and
        // `lower/tests/dict_probe_typed.rs`.
        let dict_op = match go {
            "rt.Dict_get" if args.len() == 2 => Some("get"),
            "rt.Dict_member" if args.len() == 2 => Some("member"),
            "rt.Dict_remove" if args.len() == 2 => Some("remove"),
            "rt.Dict_insert" if args.len() == 3 => Some("insert"),
            _ => None,
        };
        if let Some(op) = dict_op {
            let k = self.lower_expr(args[0], &GoTy::Any);
            let d_arg = if op == "insert" { args[2] } else { args[1] };
            // A dict that is itself a direct kernel result stays erased (its R5
            // narrowing is dropped, `kernel_to_kernel`), so it takes the erased
            // kernel exactly as before rather than a narrowing into the twin.
            let d = Self::kernel_to_kernel(self.lower_expr(d_arg, &GoTy::Any));
            if let GoTy::Map(kt, v) = &d.ty {
                if **kt == GoTy::Bare(Prim::Str) {
                    let v = (**v).clone();
                    let (key_kind, key) = match &k.ty {
                        GoTy::Bare(Prim::Int) => ("Int", k),
                        GoTy::Bare(Prim::Str) => ("Str", k),
                        _ => ("Probe", self.widen(Self::kernel_to_kernel(k))),
                    };
                    let (base, ret) = match op {
                        "get" => ("get", GoTy::Named("rt.SkyMaybe".into(), vec![v.clone()])),
                        "member" => ("member", GoTy::Bare(Prim::Bool)),
                        "remove" => ("remove", d.ty.clone()),
                        _ => ("insert", d.ty.clone()),
                    };
                    let mut call_args = vec![key];
                    if op == "insert" {
                        let val = self.lower_expr(args[1], &v);
                        call_args.push(self.coerce_if_needed(val, &v));
                    }
                    call_args.push(d);
                    let sym = format!("rt.Dict_{base}{key_kind}T");
                    let call = GoExpr::new(GoExprKind::GenericCall(sym, vec![v], call_args), ret);
                    return self.coerce_if_needed(call, actual);
                }
            }
            let mut largs = vec![self.widen(Self::kernel_to_kernel(k))];
            if op == "insert" {
                let val = self.lower_expr(args[1], &GoTy::Any);
                largs.push(self.widen(val));
            }
            largs.push(self.widen(d));
            return self.kernel_call_lowered(go, largs, actual);
        }
        // `Dict.size d` / `Dict.isEmpty d` over a typed `map[string]V`: `len`
        // through `rt.Dict_sizeT[V]` / `Dict_isEmptyT[V]`, O(1), where the
        // erased kernels reflect-copy a typed map first. Same lever and proof
        // as `get` / `member` above.
        if args.len() == 1 && (go == "rt.Dict_size" || go == "rt.Dict_isEmpty") {
            let d = Self::kernel_to_kernel(self.lower_expr(args[0], &GoTy::Any));
            if let GoTy::Map(kt, v) = &d.ty {
                if **kt == GoTy::Bare(Prim::Str) {
                    let v = (**v).clone();
                    let (sym, ret) = if go == "rt.Dict_size" {
                        ("rt.Dict_sizeT", GoTy::Bare(Prim::Int))
                    } else {
                        ("rt.Dict_isEmptyT", GoTy::Bare(Prim::Bool))
                    };
                    let call = GoExpr::new(
                        GoExprKind::GenericCall(sym.to_string(), vec![v], vec![d]),
                        ret,
                    );
                    return self.coerce_if_needed(call, actual);
                }
            }
            let wd = self.widen(d);
            return self.kernel_call_lowered(go, vec![wd], actual);
        }
        // `Result.withDefault d r` (the Prelude kernel path) over a proven
        // `rt.SkyResult[E, A]`: the typed generic `rt.Result_withDefaultT[E, A]`
        // returns `A`, where the erased kernel returns `any` and the slot
        // narrows it back. Same plan and proof as the `Sky.Core.Result` def
        // path (`sky_list_hof_plan`). Unproven: the erased call, as before.
        if args.len() == 2 && go == "rt.Result_withDefault" {
            if let Some((targs, slots, ret)) = self.result_with_default_plan(args) {
                let d = self.lower_expr(args[0], &slots[0]);
                let r = self.lower_expr(args[1], &slots[1]);
                self.register_used(&targs);
                let call = GoExpr::new(
                    GoExprKind::GenericCall("rt.Result_withDefaultT".into(), targs, vec![d, r]),
                    ret,
                );
                return self.coerce_if_needed(call, actual);
            }
        }
        // `Result.mapError f r` (the Prelude kernel path) over a proven
        // `rt.SkyResult[E, A]` and a callback proven at `func(E) F`: the typed
        // generic `rt.Result_mapErrorT[E, F, A]`. Same plan and proof as the
        // `Sky.Core.Result` def path (`map_error_plan`). Unproven: the erased
        // call, as before.
        if args.len() == 2 && go == "rt.Result_mapError" {
            if let Some((targs, slots, ret)) = self.map_error_plan(args) {
                let fe = self.lower_expr(args[0], &slots[0]);
                let r = self.lower_expr(args[1], &slots[1]);
                if fe.ty == slots[0] && r.ty == slots[1] {
                    self.register_used(&targs);
                    let call = GoExpr::new(
                        GoExprKind::GenericCall("rt.Result_mapErrorT".into(), targs, vec![fe, r]),
                        ret,
                    );
                    return self.coerce_if_needed(call, actual);
                }
                let wf = self.widen(fe);
                let wr = self.widen(r);
                return self.kernel_call_lowered(go, vec![wf, wr], actual);
            }
        }
        // `List.take k` / `List.drop k` over a proven Int and slice: the typed
        // twins `rt.List_takeT[T]` / `List_dropT[T]` are a re-slice, O(1),
        // where the erased kernels reflect-widen the whole list and the slot
        // narrows it back, O(n). Same lever and proof as `reverse` above.
        if args.len() == 2 && (go == "rt.List_take" || go == "rt.List_drop") {
            let k = self.lower_expr(args[0], &GoTy::Any);
            let xs = Self::kernel_to_kernel(self.lower_expr(args[1], &GoTy::Any));
            if let (GoTy::Bare(Prim::Int), GoTy::Slice(e)) = (&k.ty, &xs.ty) {
                if self.slice_elem_ok(e) {
                    let elem = (**e).clone();
                    let ret = xs.ty.clone();
                    let typed = if go == "rt.List_take" {
                        "rt.List_takeT"
                    } else {
                        "rt.List_dropT"
                    };
                    let call = GoExpr::new(
                        GoExprKind::GenericCall(typed.to_string(), vec![elem], vec![k, xs]),
                        ret,
                    );
                    return self.coerce_if_needed(call, actual);
                }
            }
            let largs = vec![self.widen(Self::kernel_to_kernel(k)), self.widen(xs)];
            return self.kernel_call_lowered(go, largs, actual);
        }
        if args.len() == 1 {
            if let Some((typed, ret)) = list_unary_prim_twin(go) {
                let xs = self.lower_expr(args[0], &GoTy::Any);
                if let GoTy::Slice(e) = &xs.ty {
                    if self.slice_elem_ok(e) {
                        let elem = (**e).clone();
                        let call = GoExpr::new(
                            GoExprKind::GenericCall(typed.to_string(), vec![elem], vec![xs]),
                            ret,
                        );
                        return self.coerce_if_needed(call, actual);
                    }
                }
                // Unproven: the erased call, byte-identically, over the argument
                // already lowered above rather than lowered a second time.
                let wxs = self.widen(xs);
                return self.kernel_call_lowered(go, vec![wxs], actual);
            }
        }
        // `Task.map f t` / `Task.sequence ts` over proven Go types: the typed
        // twins `rt.Task_mapT[E, A, B]` / `rt.Task_sequenceT[E, A]`
        // (`runtime-go/rt/rt.go`), see `task_map_plan` / `task_sequence_plan`.
        // Unproven: the erased call, as before.
        if args.len() == 2 && go == "rt.Task_map" {
            if let Some((targs, slots, ret)) = self.task_map_plan(args) {
                let f = self.lower_expr(args[0], &slots[0]);
                let t = self.lower_expr(args[1], &slots[1]);
                if f.ty == slots[0] && t.ty == slots[1] {
                    self.register_used(&targs);
                    let call = GoExpr::new(
                        GoExprKind::GenericCall("rt.Task_mapT".into(), targs, vec![f, t]),
                        ret,
                    );
                    return self.coerce_if_needed(call, actual);
                }
                let wf = self.widen(f);
                let wt = self.widen(Self::kernel_to_kernel(t));
                return self.kernel_call_lowered(go, vec![wf, wt], actual);
            }
        }
        if args.len() == 1 && go == "rt.Task_sequence" {
            if let Some((targs, slot, ret)) = self.task_sequence_plan(args[0]) {
                let ts = self.lower_expr(args[0], &slot);
                if ts.ty == slot {
                    self.register_used(&targs);
                    let call = GoExpr::new(
                        GoExprKind::GenericCall("rt.Task_sequenceT".into(), targs, vec![ts]),
                        ret,
                    );
                    return self.coerce_if_needed(call, actual);
                }
                let wts = self.widen(ts);
                return self.kernel_call_lowered(go, vec![wts], actual);
            }
        }
        let lowered: Vec<GoExpr> = args
            .iter()
            .map(|a| {
                let e = self.lower_expr(*a, &GoTy::Any);
                Self::kernel_to_kernel(e)
            })
            .collect();
        // A kernel whose runtime twin already returns the Sky result's Go type
        // is called through that twin, so its result needs no narrowing. A
        // twin parameter that takes a concrete Go type is used only when the
        // argument already lowers to exactly that type (doc 14 §1: both shapes
        // known at emit time); otherwise the erased call stays. See
        // `kernel_typed_return_twin`.
        let fits = |twin: &TypedTwin| {
            twin.params
                .iter()
                .zip(&lowered)
                .all(|(p, e)| p.as_ref().is_none_or(|want| *want == e.ty))
        };
        let primary = kernel_typed_return_twin(go, lowered.len());
        let chosen = match primary {
            Some(t) if !fits(&t) => kernel_typed_return_alt(go, lowered.len())
                .filter(|a| fits(a))
                .or(Some(t)),
            other => other,
        };
        // A twin whose result is a NOMINAL container (`Regex.fromString`'s
        // `rt.SkyResult[Sky_Core_Error_Error, Sky_Core_Regex_Regex]`) is used
        // only where the call's own type is exactly that, or `any`: anything
        // else would trade the erased kernel's one narrowing for a container
        // rebuild between two typed Results.
        let ret_fits = |twin: &TypedTwin| {
            !matches!(&twin.ret, GoTy::Named(n, _) if n == "rt.SkyResult")
                || twin.ret == *actual
                || *actual == GoTy::Any
        };
        if let Some(twin) = chosen {
            if fits(&twin) && ret_fits(&twin) {
                let targs: Vec<GoExpr> = twin
                    .params
                    .iter()
                    .zip(lowered)
                    .map(|(p, e)| if p.is_some() { e } else { self.widen(e) })
                    .collect();
                let call = GoExpr::new(
                    GoExprKind::Call(
                        Box::new(GoExpr::new(
                            GoExprKind::Ident(twin.symbol.into()),
                            GoTy::Any,
                        )),
                        targs,
                    ),
                    twin.ret,
                );
                return self.coerce_if_needed(call, actual);
            }
            let largs: Vec<GoExpr> = lowered.into_iter().map(|e| self.widen(e)).collect();
            return self.kernel_call_lowered(go, largs, actual);
        }
        let largs: Vec<GoExpr> = lowered.into_iter().map(|e| self.widen(e)).collect();
        self.kernel_call_lowered(go, largs, actual)
    }

    /// A kernel's result passed straight on as another kernel's argument needs
    /// no narrowing: the argument slot is `any` (every runtime kernel is
    /// `any`-based), so `rt.K2(any(rt.Coerce[T](rt.K1(…))))` narrows a value
    /// only to widen it again. Drop the R5 narrowing and hand `K2` exactly what
    /// `K1` returned, which is the representation every kernel consumes
    /// (`Server.html … |> Server.addCookie c` passes the runtime's own
    /// `SkyResponse` on, instead of converting it to the emitted
    /// `Sky_Http_Server_Response_R` and back).
    ///
    /// Doc 14: origin R5 (`kernel_call_lowered`, the kernel return), lever §5.3
    /// generalised to a kernel-to-kernel edge, floor check §1: the slot is `any`,
    /// so no narrowing is required at all. Only an R5 narrowing of a DIRECT
    /// kernel call is dropped; a narrowing of any other value (a user def, a
    /// literal, an FFI return) is kept. The `rt.`-call test decides that, not
    /// the reason: a direct kernel call narrowed by `coerce_if_needed` (R1)
    /// carries `FfiReturn`, and dropping it is the same edge.
    fn kernel_to_kernel(e: GoExpr) -> GoExpr {
        let (kind, ty) = e.into_parts();
        match kind {
            GoExprKind::Coerce {
                inner,
                from: GoTy::Any,
                reason: CoerceReason::KernelReturn | CoerceReason::FfiReturn,
                ..
            } if matches!(&inner.kind, GoExprKind::Call(f, _)
                if matches!(&f.kind, GoExprKind::Ident(n) if n.starts_with("rt.")))
                && inner.ty == GoTy::Any =>
            {
                *inner
            }
            kind => GoExpr { kind, ty },
        }
    }

    /// Build the reflect-free `rt.SpaFns{…}` client dispatch table from a
    /// `Spa.config` record literal. Returns `None` (→ the caller keeps the
    /// byte-identical all-`any` reflect path) when the argument is not a record
    /// literal carrying the `init`/`update`/`view` TEA fields.
    fn try_lower_spa_fns(&mut self, record_id: ExprId) -> Option<GoExpr> {
        let fields = match &self.body.exprs[record_id] {
            Expr::Record(fs) => fs.clone(),
            _ => return None,
        };
        let find = |name: &str| {
            fields
                .iter()
                .find(|(n, _)| n.as_str() == name)
                .map(|(_, e)| *e)
        };
        let init = find("init")?;
        let update = find("update")?;
        let view = find("view")?;
        let subs = find("subscriptions"); // optional (config omits ⇒ no subs)

        let init_c = self.spa_adapter(init, 1, true)?;
        let update_c = self.spa_adapter(update, 2, true)?;
        let view_c = self.spa_adapter(view, 1, false)?;
        let subs_c = match subs {
            Some(s) => self.spa_adapter(s, 1, false)?,
            None => GoExpr::new(GoExprKind::Nil, GoTy::Any),
        };

        Some(GoExpr::new(
            GoExprKind::StructLit(
                "rt.SpaFns".into(),
                vec![
                    ("Init".into(), init_c),
                    ("Update".into(), update_c),
                    ("View".into(), view_c),
                    ("Subs".into(), subs_c),
                ],
            ),
            GoTy::Named("rt.SpaFns".into(), vec![]),
        ))
    }

    /// One typed adapter closure for a Sky.Spa config field. `arity` is the
    /// number of leading `any` parameters the driver invokes it with (1 for
    /// init/view/subscriptions, 2 for update). When `tuple_result` the
    /// `( model, Cmd )` return is repacked into `rt.SkyTuple2` (so the driver
    /// reads `.V0`/`.V1` without reflect); otherwise the result is widened to
    /// `any` (view→Html, subscriptions→Sub). `None` when the field's lowered Go
    /// type is not a function of the expected arity — the caller then falls back
    /// to the reflect path.
    fn spa_adapter(&mut self, field: ExprId, arity: usize, tuple_result: bool) -> Option<GoExpr> {
        // Lower the field value; peel the `any(…)` widen a func-into-`any` slot
        // adds so we see the concrete function value + its Go func type.
        let mut target = self.lower_expr(field, &GoTy::Any);
        while let GoExprKind::Widen(_) = &target.kind {
            if let GoExprKind::Widen(inner) = target.take_kind() {
                target = *inner;
            }
        }
        // Determine param types + call style. An uncurried n-ary Go func
        // (`func(A, B) R` — how 2-arg Sky funcs emit) is called in one go; a
        // curried unary chain (`func(A) func(B) R`) is peeled arrow-by-arrow.
        let (in_tys, uncurried) = match &target.ty {
            GoTy::Func(ins, _) if ins.len() == arity => (ins.clone(), true),
            _ => {
                let mut ins = Vec::new();
                let mut cur = target.ty.clone();
                for _ in 0..arity {
                    match cur.into_func() {
                        Ok((i, out)) if i.len() == 1 => {
                            ins.push(i[0].clone());
                            cur = out;
                        }
                        _ => return None,
                    }
                }
                (ins, false)
            }
        };
        if in_tys.len() != arity {
            return None;
        }

        // Asserted argument for parameter i: `ai.(InTy)`, or bare `ai` when the
        // parameter is already `any` (e.g. init's flags). Type assertions are
        // typed dispatch, not reflect.
        let arg = |i: usize, in_ty: &GoTy| -> GoExpr {
            let a = GoExpr::new(GoExprKind::Ident(format!("a{i}")), GoTy::Any);
            if *in_ty == GoTy::Any {
                a
            } else if self.iota_go_type(in_ty).is_some() {
                // An enum Msg / model (`type Msg = Inc | Dec`) is a named int;
                // a value the driver built from the wire may be its plain
                // `int` ordinal. `rt.EnumOf` is the same one assertion,
                // accepting either shape.
                GoExpr::new(
                    GoExprKind::GenericCall("rt.EnumOf".into(), vec![in_ty.clone()], vec![a]),
                    in_ty.clone(),
                )
            } else {
                GoExpr::new(
                    GoExprKind::TypeAssert(Box::new(a), in_ty.clone()),
                    in_ty.clone(),
                )
            }
        };

        let call = if uncurried {
            let cargs: Vec<GoExpr> = in_tys.iter().enumerate().map(|(i, t)| arg(i, t)).collect();
            GoExpr::new(GoExprKind::Call(Box::new(target), cargs), GoTy::Any)
        } else {
            let mut acc = target;
            for (i, t) in in_tys.iter().enumerate() {
                acc = GoExpr::new(GoExprKind::Call(Box::new(acc), vec![arg(i, t)]), GoTy::Any);
            }
            acc
        };

        let params: Vec<GoParam> = (0..arity)
            .map(|i| GoParam {
                name: format!("a{i}"),
                ty: GoTy::Any,
            })
            .collect();

        let (ret, body) = if tuple_result {
            // p := <call>; return rt.SkyTuple2{V0: any(p.V0), V1: any(p.V1)}
            let p = || GoExpr::new(GoExprKind::Ident("p".into()), GoTy::Any);
            let v0 = self.widen(GoExpr::new(
                GoExprKind::Selector(Box::new(p()), "V0".into()),
                GoTy::Any,
            ));
            let v1 = self.widen(GoExpr::new(
                GoExprKind::Selector(Box::new(p()), "V1".into()),
                GoTy::Any,
            ));
            let repack = GoExpr::new(
                GoExprKind::StructLit(
                    "rt.SkyTuple2".into(),
                    vec![("V0".into(), v0), ("V1".into(), v1)],
                ),
                GoTy::Named("rt.SkyTuple2".into(), vec![]),
            );
            (
                GoTy::Named("rt.SkyTuple2".into(), vec![]),
                vec![
                    GoStmt::Short("p".into(), call),
                    GoStmt::Return(Some(repack)),
                ],
            )
        } else {
            (GoTy::Any, vec![GoStmt::Return(Some(self.widen(call)))])
        };

        let fn_ty = GoTy::Func(vec![GoTy::Any; arity], Box::new(ret.clone()));
        Some(GoExpr::new(GoExprKind::FuncLit(params, ret, body), fn_ty))
    }

    /// The typed dispatch for a two-argument kernel list HOF — doc 08 §6
    /// category 6, "polymorphic kernel-fn arg", activating the §7.4 lever. The
    /// per-element `rt.SkyCall` this removes is explicitly NOT the §8.3 floor:
    /// §8.3 as rescoped at `50c8dcee` names these five helpers and says so.
    ///
    /// # What the erased call costs
    ///
    /// `List.indexedMap (postRow session) posts` on a `[]State_Post_R` emits
    ///
    /// ```go
    /// rt.AsListT[Std_Ui_Element](rt.List_indexedMap(
    ///     any(func(_p0 any, _p1 any) Std_Ui_Element { … }), any(v_1)))
    /// ```
    ///
    /// and the runtime then, per call on a list of n: boxes the slice header,
    /// `asList` reflect-walks it into a fresh `[]any` boxing every element,
    /// `SkyCall`s the callback per element through `reflect.Value.Call` (twice
    /// here — `indexedMap` applies the index first, so each element also builds
    /// a curried closure), collects into a second `[]any`, and `AsListT` walks
    /// that BACK into a `[]Std_Ui_Element`. Three slices and ~7n allocations
    /// where a Go `for` over the typed slice costs one.
    ///
    /// Measured on `19-skyforum` (`docs/perf/runs/forum-rebaseline-20260816/`):
    /// 89–91% of all allocation in an interaction happens inside a
    /// `reflect.Value.Call`, and one fifth of every object allocated is this
    /// round trip's own bookkeeping.
    ///
    /// # What is required before it fires
    ///
    /// Everything is read off the LOWERED Go types, which is what will actually
    /// be emitted — not off `sky_ty_of`, which can be stronger than the lowering
    /// path's own view (doc 13 §D3: `ty::check` seeds annotated params from the
    /// signature and `ty::db::compute_body_types` does not, so "what type-checks"
    /// and "what is emitted" can diverge). Concretely:
    ///
    ///   * the list argument lowered to a real `[]A`, and
    ///   * `A` — and the callback's result type — are PROVABLE ([`provable`]:
    ///     not `any`, not a Go type parameter, and not an anonymous struct), and
    ///   * the callback is either already at the typed shape or is one
    ///     [`Self::func_shape_eta`] can retype without minting anything first.
    ///
    /// Anything else emits **exactly** what it emits today: the same two
    /// arguments, lowered once, `widen`ed, handed to `kernel_call_lowered`. That
    /// is the whole fallback — there is no second lowering, no new coercion, and
    /// no probe-and-relower, so an unproven site is character-for-character the
    /// call it was.
    ///
    /// The one thing that is NOT invariant is the numbering of temporaries
    /// LATER IN THE SAME BODY. `func_shape_eta` mints `_e{n}` off
    /// `self.local_counter`, so a proven site earlier in a function shifts every
    /// subsequent `_v{n}` / `_ok{n}` / `_p{n}` in it by the number of params it
    /// retyped. That is a rename, not a semantic change, and it is deterministic
    /// — `xtask repro` re-emits byte-stable across processes. It is called out
    /// because "byte-identical fallback" would otherwise be read as covering it.
    /// The Go type an argument WILL lower to, read WITHOUT lowering it.
    ///
    /// Deciding after a trial lowering would be a probe-and-relower, and
    /// `list_hof_typed`'s doc below records why that is not allowed: minting a
    /// temporary shifts every subsequent `_e{n}` / `_v{n}` in the enclosing
    /// function, so the UNPROVEN fallback would stop being byte-identical and
    /// `repro` / `roundtrip` would move for calls this change does not touch.
    ///
    /// Same source `combinator_elem` reads (see `lower_call`): a local's
    /// DECLARED Go type — which is exactly what `lower_var` emits for it — else
    /// the node's own solved type.
    fn probe_goty(&mut self, a: ExprId) -> GoTy {
        if let Expr::Var(Res::Local(id)) = &self.body.exprs[a] {
            if let Some(t) = self.local_tys.get(id).cloned() {
                return t;
            }
        }
        self.expr_ty(a)
    }

    /// Can the callback argument reach the typed slot WITHOUT gaining a reflect
    /// adapter it does not have today?
    ///
    /// A callback passed BY NAME lowers to exactly its probed type (`lower_var`
    /// returns an `Ident` typed by `expr_ty`, which is what `probe_goty` read),
    /// so no adaptation can be needed at all. Anything else — a lambda, a
    /// partially applied def — can lower with erased `any` params despite
    /// probing typed, and `coerce_if_needed` then has to retype it in place.
    /// `func_shape_eta_applies` REFUSES to do that when a param or result
    /// narrowing would rebuild a container (`rt.AsListT` / `rt.AsMapT`, paid per
    /// INVOCATION inside an eta closure — see its own comment), and the fallback
    /// is `rt.Coerce[func(…)…]`: a `reflect.MakeFunc` adapter this call site
    /// does not have today, because today its callback lands in an all-`any`
    /// slot and matches exactly.
    ///
    /// So the win at those sites is not a win — it trades a list rebuild for a
    /// per-element reflect dispatch. Refuse them and keep today's emission.
    fn callback_reaches_slot(&self, cb: ExprId, ps: &[GoTy], r: &GoTy) -> bool {
        if matches!(&self.body.exprs[cb], Expr::Var(Res::Def(_))) {
            return true;
        }
        // A Dict narrows in O(1) (`rt.AsMapT` of a `SkyDict[V]`), so only a
        // slice rebuilds; see `func_shape_eta_applies`.
        let rebuilds = |t: &GoTy| matches!(t, GoTy::Slice(_));
        !ps.iter().any(rebuilds) && !rebuilds(r)
    }

    /// `callback_reaches_slot` for the `andThen` / `mapError` twins, whose
    /// callback is never a list combinator's element closure.
    ///
    /// A LAMBDA callback is lowered at the slot's own Go types: `lower_lambda`
    /// takes each param type from the slot (`split_function_type(actual, …)`)
    /// and changes it only for a STRUCT param (the subset-struct widening and
    /// the element pin), which `provable` has already refused, and the
    /// element pin (`closure_elem`) is set only when the LAST argument is a
    /// list, which a Maybe / Result argument is not. So a slice param or
    /// result costs no per-call `rt.AsListT` rebuild here: the lambda is
    /// emitted as `func([]T) …` and matches the slot exactly. That is the
    /// nested bind line of a recursive list walk (`more <- walk rest`, the
    /// `Std.Db.Store` ladders), which the general rule sent to the erased
    /// `Sky.Core.Result.andThen` (doc 14 R12, surfacing as R1 at the caller).
    /// Any other callback keeps the general rule.
    fn monad_callback_reaches_slot(&self, cb: ExprId, ps: &[GoTy], r: &GoTy) -> bool {
        matches!(&self.body.exprs[cb], Expr::Lambda { .. }) || self.callback_reaches_slot(cb, ps, r)
    }

    /// Decide — before any argument is lowered — whether this call to a pure-Sky
    /// `Sky.Core.List` HOF can be re-pointed at its typed runtime twin
    /// (`SKY_LIST_HOF_TWINS`).
    ///
    /// Everything is proven off the Go types the arguments will LOWER to, never
    /// off `sky_ty_of` — doc 13 §D3: what type-checks and what is emitted can
    /// diverge, and on this very def they do. Per-def inference of `foldl`'s body
    /// leaves the callback's codomain a free var distinct from the accumulator's
    /// (`fn : t4 -> t1 -> t14` against `acc : t1`; the recursive occurrence does
    /// not feed its own result type back), and `def_param_tys` then takes the
    /// declared type only for the params that are not a bare `Ty::Var` — so the
    /// accumulator's var name and the callback's codomain var name are different
    /// symbols even WITH the annotation. Reasoning over `Ty::Var` identity here
    /// would be unsound by construction.
    ///
    /// All-or-nothing, and `provable()` is reused unchanged — it is what
    /// excludes the `Any` erasure, a Go type parameter, and the anonymous-struct
    /// shape that `lower_lambda` is still entitled to re-pin underneath us (the
    /// #166 record-narrowing class, which passed every corpus gate twice).
    ///
    /// Returns `(symbol, type args, param slots, result type)`.
    fn sky_list_hof_plan(
        &mut self,
        d: DefId,
        args: &[ExprId],
    ) -> Option<(&'static str, Vec<GoTy>, Vec<GoTy>, GoTy)> {
        let e = self.defs.get(&d)?;
        let (_, _, sym, arity) = SKY_LIST_HOF_TWINS
            .iter()
            .copied()
            .find(|(m, n, _, _)| *m == e.module_name && *n == e.name)?;
        // Under- or over-application yields a closure / a stepwise apply, not a
        // direct call — those keep the erased def, whose signature is what
        // `make_partial` and `over_apply` already build against.
        if args.len() != arity {
            return None;
        }
        match sym {
            // withDefault d r — see `result_with_default_plan`.
            "rt.Result_withDefaultT" => {
                let (targs, slots, ret) = self.result_with_default_plan(args)?;
                Some((sym, targs, slots, ret))
            }
            // foldl fn acc list — Sky applies `fn x acc`, ELEMENT first. The
            // runtime twin matches that order (see `List_foldlElemFirstT`), so
            // the callback needs no permuting wrapper.
            "rt.List_foldlElemFirstT" => {
                let Ok(a) = self.probe_goty(args[2]).into_slice() else {
                    return None;
                };
                let b = self.probe_goty(args[1]);
                if !self.proven(&a) || !self.proven(&b) {
                    return None;
                }
                let want_cb = GoTy::Func(vec![a.clone(), b.clone()], Box::new(b.clone()));
                if closure::split_function_type(&self.probe_goty(args[0]), 2)
                    != Some((vec![a.clone(), b.clone()], b.clone()))
                    || !self.callback_reaches_slot(args[0], &[a.clone(), b.clone()], &b)
                {
                    return None;
                }
                Some((
                    sym,
                    vec![a.clone(), b.clone()],
                    vec![want_cb, b.clone(), GoTy::Slice(Box::new(a))],
                    b,
                ))
            }
            // mapError fn r — see `map_error_plan`.
            "rt.Result_mapErrorT" => {
                let (targs, slots, ret) = self.map_error_plan(args)?;
                Some((sym, targs, slots, ret))
            }
            // andThen fn m — see `and_then_plan`.
            "rt.Maybe_andThenT" | "rt.Result_andThenT" => {
                let (targs, slots, ret) = self.and_then_plan(args, sym == "rt.Result_andThenT")?;
                Some((sym, targs, slots, ret))
            }
            // any pred list
            "rt.List_anyT" => {
                let Ok(a) = self.probe_goty(args[1]).into_slice() else {
                    return None;
                };
                if !self.proven(&a) {
                    return None;
                }
                let want_cb = GoTy::Func(vec![a.clone()], Box::new(GoTy::Bare(Prim::Bool)));
                if self.probe_goty(args[0]) != want_cb
                    || !self.callback_reaches_slot(args[0], &[a.clone()], &GoTy::Bare(Prim::Bool))
                {
                    return None;
                }
                Some((
                    sym,
                    vec![a.clone()],
                    vec![want_cb, GoTy::Slice(Box::new(a))],
                    GoTy::Bare(Prim::Bool),
                ))
            }
            _ => None,
        }
    }

    /// `Result.withDefault d r` whose result is a proven `rt.SkyResult[E, A]`:
    /// the typed generic `rt.Result_withDefaultT[E, A]` (`rt.go`), with `d`
    /// lowered at `A` and `r` at `rt.SkyResult[E, A]`. Shared by the
    /// `Sky.Core.Result` def path (`SKY_LIST_HOF_TWINS`) and the Prelude
    /// kernel path (`kernel_call`).
    ///
    /// Doc 14: origin R12 (the erased polymorphic def returns `any`, so the
    /// CALLER narrows its result, surfacing as R1) and R5 on the kernel path
    /// (`rt.Result_withDefault` returns `any`). Lever §5.3, a typed entry
    /// point. Floor check (§1): `E` and `A` are read off the Go type the
    /// Result argument lowers to, and `provable` refuses `any`, a type
    /// parameter and an anonymous struct, so both shapes are known at emit
    /// time. The erased path narrowed the RESULT (one `rt.Coerce[A]`) and
    /// rebuilt a typed Result as `rt.SkyResult[any, any]`; the typed path
    /// does neither. Where `d` does not already lower to `A` it is narrowed
    /// at its own site instead, one narrowing for one, never more. A func `A`
    /// keeps the erased call: a func default would go through the eta lever,
    /// which this does not need to decide.
    fn result_with_default_plan(
        &mut self,
        args: &[ExprId],
    ) -> Option<(Vec<GoTy>, Vec<GoTy>, GoTy)> {
        if args.len() != 2 {
            return None;
        }
        let r = self.probe_goty(args[1]);
        let GoTy::Named(n, ta) = &r else {
            return None;
        };
        if n != "rt.SkyResult" || ta.len() != 2 {
            return None;
        }
        let (e, a) = (ta[0].clone(), ta[1].clone());
        if !self.proven(&e) || !self.proven(&a) || matches!(a, GoTy::Func(..)) {
            return None;
        }
        Some((vec![e, a.clone()], vec![a.clone(), r.clone()], a))
    }

    /// `Maybe.andThen fn m` / `Result.andThen fn r` (a hand-written chain, or
    /// the `andThen` a bind line chose) whose argument and continuation lower
    /// to proven Go types: the typed generic `rt.Maybe_andThenT[A, B]` /
    /// `rt.Result_andThenT[E, A, B]` (`rt.go`), with `fn` lowered at
    /// `func(A) rt.SkyMaybe[B]` and `m` at `rt.SkyMaybe[A]`.
    ///
    /// Doc 14: origin R12 (`Sky.Core.Maybe.andThen` erases to
    /// `func(func(any) rt.SkyMaybe[any], rt.SkyMaybe[any]) rt.SkyMaybe[any]`,
    /// `lower_def`), which surfaces at the CALLER as R1 (`rt.MaybeCoerce[any]`
    /// on the argument, `rt.MaybeCoerce[B]` on the result) and, once the call
    /// site types its continuation, as R2 (an eta wrapper with an `rt.AsInt`
    /// per parameter). Lever §5.3, a typed entry point for a Sky def (the
    /// def-path form of §5.5, as `result_with_default_plan`). Floor check
    /// (§1): `A`, `B` (and `E`) are read off the Go types the argument and the
    /// continuation lower to, and `provable` refuses `any`, a type parameter
    /// and an anonymous struct, so both shapes are known at emit time. A func
    /// payload keeps the erased call (the eta lever decides those). Unproven:
    /// the erased call, byte-identical. Gate: `coerce-floor` and
    /// `project/tests/and_then_no_new_narrowing.rs`.
    fn and_then_plan(
        &mut self,
        args: &[ExprId],
        result: bool,
    ) -> Option<(Vec<GoTy>, Vec<GoTy>, GoTy)> {
        if args.len() != 2 {
            return None;
        }
        let m = self.probe_goty(args[1]);
        let GoTy::Named(n, ta) = &m else {
            return None;
        };
        let (head, want) = if result {
            ("rt.SkyResult", 2)
        } else {
            ("rt.SkyMaybe", 1)
        };
        if n != head || ta.len() != want {
            return None;
        }
        let a = ta[want - 1].clone();
        let prefix: Vec<GoTy> = ta[..want - 1].to_vec();
        // A LAMBDA continuation may bind a value whose Go type holds `any`
        // (`Json.Encode.Value` is `any`, a `List Value` is `[]any`): the
        // lambda's parameter and result are lowered at exactly those slot
        // types (`monad_callback_reaches_slot`), so the twin instantiated at
        // `any` narrows nothing the erased call did not, and every shape is
        // still known at emit time (doc 14 §1). `E`, a type parameter and an
        // anonymous struct stay refused. Any other callback keeps `provable`.
        let lambda = matches!(&self.body.exprs[args[0]], Expr::Lambda { .. });
        let own = self.own_tparams().to_vec();
        let proven = |t: &GoTy| provable(t, &own) || (lambda && provable_or_any(t, &own));
        if !prefix.iter().all(|t| provable(t, &own)) || !proven(&a) || matches!(a, GoTy::Func(..)) {
            return None;
        }
        let (ps, r) = closure::split_function_type(&self.probe_goty(args[0]), 1)?;
        if ps != vec![a.clone()] {
            return None;
        }
        let GoTy::Named(rn, rta) = &r else {
            return None;
        };
        if rn != head || rta.len() != want || rta[..want - 1] != prefix[..] {
            return None;
        }
        let b = rta[want - 1].clone();
        if !proven(&b) || matches!(b, GoTy::Func(..)) {
            return None;
        }
        if !self.monad_callback_reaches_slot(args[0], &[a.clone()], &r) {
            return None;
        }
        let mut targs = prefix;
        targs.push(a.clone());
        targs.push(b);
        let cb = GoTy::Func(vec![a], Box::new(r.clone()));
        Some((targs, vec![cb, m], r))
    }

    /// `Result.mapError fn r` whose argument and callback lower to proven Go
    /// types: the typed generic `rt.Result_mapErrorT[E, F, A]` (`rt.go`),
    /// with `fn` lowered at `func(E) F` and `r` at `rt.SkyResult[E, A]`. A
    /// bind line per step with its own `mapError` (`x <- step |>
    /// Result.mapError tag`) then keeps the chain on `rt.Result_andThenT`.
    ///
    /// Doc 14: origin R5 on the Prelude kernel path (`rt.Result_mapError`
    /// returns `any`, which the slot narrows back with `rt.ResultCoerceOk`
    /// and a per-field `rt.As*`) and R12 on the `Sky.Core.Result` def path
    /// (the def erases to `any`, so its callback gains an eta wrapper with an
    /// `rt.Coerce` per parameter). Lever §5.3, a typed entry point. Floor
    /// check (§1): `E`, `A` are read off the Go type the argument lowers to
    /// and `F` off the callback's, and `provable` refuses `any`, a type
    /// parameter and an anonymous struct, so every shape is known at emit
    /// time. A func payload keeps the erased call. Unproven: the erased call,
    /// byte-identical. Gate: `coerce-floor` and
    /// `project/tests/and_then_no_new_narrowing.rs`.
    fn map_error_plan(&mut self, args: &[ExprId]) -> Option<(Vec<GoTy>, Vec<GoTy>, GoTy)> {
        if args.len() != 2 {
            return None;
        }
        let r = self.probe_goty(args[1]);
        let GoTy::Named(n, ta) = &r else {
            return None;
        };
        if n != "rt.SkyResult" || ta.len() != 2 || !self.proven(&r) {
            return None;
        }
        let (e, a) = (ta[0].clone(), ta[1].clone());
        if matches!(a, GoTy::Func(..)) || matches!(e, GoTy::Func(..)) {
            return None;
        }
        let (ps, f) = closure::split_function_type(&self.probe_goty(args[0]), 1)?;
        if ps != vec![e.clone()] || !self.proven(&f) || matches!(f, GoTy::Func(..)) {
            return None;
        }
        if !self.monad_callback_reaches_slot(args[0], &[e.clone()], &f) {
            return None;
        }
        let out = GoTy::Named("rt.SkyResult".into(), vec![f.clone(), a.clone()]);
        let cb = GoTy::Func(vec![e.clone()], Box::new(f.clone()));
        Some((vec![e, f, a], vec![cb, r], out))
    }

    /// `Task.map f t` whose task and callback lower to proven Go types: the
    /// typed generic `rt.Task_mapT[E, A, B]` (`rt.go`), with `f` lowered at
    /// `func(A) B` and `t` at `rt.SkyTask[E, A]`.
    ///
    /// Doc 14: origin R5 (`rt.Task_map` is `func(any, any) any`, so the call
    /// site narrows its result, `kernel_call_lowered`) and, for the callback,
    /// R2: a typed callback in the erased `any` slot gets an eta wrapper that
    /// narrows its argument (`eta_narrow`, an `rt.As*` / `rt.Coerce` per
    /// call). Lever §5.3, a typed kernel entry point. Floor check (§1): `E`
    /// and `A` are read off the Go type the task lowers to, `B` off the
    /// callback's, and `provable` refuses `any`, a type parameter and an
    /// anonymous struct, so every shape is known at emit time. A lambda
    /// callback may bind an `any`-represented value (as `and_then_plan`). A
    /// func payload and a kernel callback keep the erased call. The result is a `rt.SkyTask`,
    /// whose narrowing between instantiations is a phantom pointer copy
    /// (`TaskCoerceT`), so no cost moves into a rebuild. Semantics:
    /// `runtime-go/rt/task_twins_test.go`. Gate: `coerce-floor` and
    /// `project/tests/task_typed_emit.rs`.
    fn task_map_plan(&mut self, args: &[ExprId]) -> Option<(Vec<GoTy>, Vec<GoTy>, GoTy)> {
        if args.len() != 2 {
            return None;
        }
        let t = self.probe_goty(args[1]);
        let GoTy::Named(n, ta) = &t else {
            return None;
        };
        if n != "rt.SkyTask" || ta.len() != 2 {
            return None;
        }
        let (e, a) = (ta[0].clone(), ta[1].clone());
        let lambda = matches!(&self.body.exprs[args[0]], Expr::Lambda { .. });
        // A kernel callback (`Task.map String.fromInt t`) stays erased: in the
        // erased slot it is the bare `rt.String_fromInt` and narrows nothing at
        // the call site, where a typed slot gives it an eta wrapper with an
        // `rt.AsString` per call (measured: one more `narrow` token). The twin
        // would move the cost, not remove it.
        let kernel_cb = match &self.body.exprs[args[0]] {
            Expr::Var(Res::Kernel { .. }) => true,
            Expr::Var(Res::Def(d)) => self.kernel_alias.contains_key(d),
            _ => false,
        };
        let own = self.own_tparams().to_vec();
        let proven = |t: &GoTy| provable(t, &own) || (lambda && provable_or_any(t, &own));
        if kernel_cb || !self.proven(&e) || !proven(&a) || matches!(a, GoTy::Func(..)) {
            return None;
        }
        let (ps, b) = closure::split_function_type(&self.probe_goty(args[0]), 1)?;
        if ps != vec![a.clone()] || !proven(&b) || matches!(b, GoTy::Func(..)) {
            return None;
        }
        if !self.monad_callback_reaches_slot(args[0], &[a.clone()], &b) {
            return None;
        }
        let cb = GoTy::Func(vec![a.clone()], Box::new(b.clone()));
        let ret = GoTy::Named("rt.SkyTask".into(), vec![e.clone(), b.clone()]);
        Some((vec![e, a, b], vec![cb, t], ret))
    }

    /// `Task.sequence ts` over a proven `[]rt.SkyTask[E, A]`: the typed
    /// generic `rt.Task_sequenceT[E, A]` (`rt.go`), which returns
    /// `rt.SkyTask[E, []A]`. Doc 14: origin R5 (`rt.Task_sequence` returns
    /// `any`), lever §5.3. Floor check (§1): `E` and `A` are read off the Go
    /// type the list lowers to and `provable` refuses `any`, a type parameter
    /// and an anonymous struct. A func payload keeps the erased call.
    /// Semantics: `runtime-go/rt/task_twins_test.go`.
    fn task_sequence_plan(&mut self, list: ExprId) -> Option<(Vec<GoTy>, GoTy, GoTy)> {
        let ts = self.probe_goty(list);
        let GoTy::Slice(el) = &ts else {
            return None;
        };
        let GoTy::Named(n, ta) = &**el else {
            return None;
        };
        if n != "rt.SkyTask" || ta.len() != 2 || !self.proven(el) {
            return None;
        }
        let (e, a) = (ta[0].clone(), ta[1].clone());
        if matches!(a, GoTy::Func(..)) {
            return None;
        }
        let ret = GoTy::Named(
            "rt.SkyTask".into(),
            vec![e.clone(), GoTy::Slice(Box::new(a.clone()))],
        );
        Some((vec![e, a], ts, ret))
    }

    /// Keep the declarations of the named types in `targs` past the
    /// type-reachability walk, for a generic call that may be the only site
    /// naming them.
    fn register_used(&mut self, targs: &[GoTy]) {
        for t in targs {
            let mut names = Vec::new();
            collect_named(t, &mut names);
            for n in names {
                self.used_types.insert(n);
            }
        }
    }

    fn list_hof_typed(
        &mut self,
        hof: ListHof,
        go: &str,
        f: GoExpr,
        xs: GoExpr,
        actual: &GoTy,
    ) -> GoExpr {
        let erased = |s: &mut Self, f: GoExpr, xs: GoExpr| {
            let wf = s.widen(f);
            let wx = s.widen(xs);
            s.kernel_call_lowered(go, vec![wf, wx], actual)
        };

        // The element type comes from the LIST, whose lowered slice type is the
        // one Go will index. `make_partial` hard-codes its remaining params to
        // `any` (a partially applied top-level def — 23% of the corpus census),
        // so the callback's own param type is NOT a reliable source for it.
        let Ok(elem) = xs.ty.clone().into_slice() else {
            return erased(self, f, xs);
        };
        let Ok((f_ps, f_r)) = f.ty.clone().into_func() else {
            return erased(self, f, xs);
        };
        // #230: an element type that holds `any` (`[]any`, the list of an
        // erased def, doc 14 R12) is still the list's exact Go type. The typed
        // twin instantiated at it is exact when the callback already takes
        // that very type, so nothing is narrowed per element; the result slice
        // is then built at the callback's own result type, and the call site
        // no longer narrows the erased `[]any` back (R5).
        let elem_param = match hof {
            ListHof::IndexedMap => f_ps.get(1),
            _ => f_ps.first(),
        };
        if !self.proven(&elem) && !(self.proven_or_any(&elem) && elem_param == Some(&elem)) {
            return erased(self, f, xs);
        }
        // A KERNEL referenced as a VALUE is the one node whose `GoTy` does not
        // describe the symbol it emits. `List.map String.toUpper xs` lowers to
        // `Ident("rt.String_toUpper")` typed `func(string) string` — the
        // INFERRED Sky type — while `rt.String_toUpper` is `func(s any) any`,
        // because every runtime kernel is `any`-based. `lower_var` types it that
        // way deliberately: at an `any` slot the bare symbol is correct output,
        // and the bridge is `kernel_value_eta`, driven by the SLOT rather than
        // by the reference's own type (see its doc comment, which records the
        // same defect being introduced and caught once before).
        //
        // Everything above reads `f.ty`, so a raw kernel here would put
        // `rt.List_mapT[string, string](rt.String_toUpper, …)` into the output
        // and `go build` would reject it. Refuse. Bridging it instead —
        // `kernel_value_eta` at the typed shape — would work and would trade a
        // reflect dispatch for one widen and one narrow per element, but that is
        // a coercion this does not currently emit, and the rule for an unproven
        // site is to leave it exactly as it was.
        if matches!(&f.kind, GoExprKind::Ident(n) if n.starts_with("rt.") || n.starts_with("skyffi."))
        {
            return erased(self, f, xs);
        }
        let elem = elem.clone();

        // Per-HOF: the callback shape to prove, the Go type arguments, and the
        // result type. `out` is what the typed helper returns — asserted below
        // against what the helper's Go signature actually produces.
        let (want_cb, targs, out) = match hof {
            ListHof::Map => {
                if f_ps.len() != 1 || !self.proven(&f_r) {
                    return erased(self, f, xs);
                }
                let b = f_r.clone();
                (
                    GoTy::Func(vec![elem.clone()], Box::new(b.clone())),
                    vec![elem.clone(), b.clone()],
                    GoTy::Slice(Box::new(b)),
                )
            }
            ListHof::Filter => {
                // A predicate's result is `bool` by construction, so there is
                // nothing extra to prove — but the LOWERED callback must already
                // say so. One that came back `any`-returning is a callback the
                // lowering could not type, not one this may retype.
                if f_ps.len() != 1 || f_r != GoTy::Bare(Prim::Bool) {
                    return erased(self, f, xs);
                }
                (
                    GoTy::Func(vec![elem.clone()], Box::new(GoTy::Bare(Prim::Bool))),
                    vec![elem.clone()],
                    GoTy::Slice(Box::new(elem.clone())),
                )
            }
            ListHof::FilterMap => {
                // `a -> Maybe b` lowers its result to `rt.SkyMaybe[B]`. Matching
                // the NOMINAL is what proves `B`: the erased helper recovers it
                // with `MaybeCoerce[any]` plus a reflect fallback for a typed
                // `SkyMaybe[T]`, and neither is needed once `B` is named.
                let GoTy::Named(n, margs) = &f_r else {
                    return erased(self, f, xs);
                };
                // `B` may be `any` — a `List.filterMap : … -> List any` (the
                // heterogeneous result of `Std.Ui.collectHtmlAttrs`, etc.). The
                // typed twin `List_filterMapT[A, any]` still dispatches `fn`
                // typed (`func(A) SkyMaybe[any]` — reflection-free), and `any` is
                // a valid Go type argument; only a type-var / anonymous-struct
                // `B` would be unrenderable. So allow `any` explicitly instead of
                // falling to the reflect `List_filterMap` (which SkyCalls `fn`
                // per element — the site TinyGo cannot run).
                if f_ps.len() != 1
                    || n != "rt.SkyMaybe"
                    || margs.len() != 1
                    || !(self.proven(&margs[0]) || margs[0] == GoTy::Any)
                {
                    return erased(self, f, xs);
                }
                let b = margs[0].clone();
                (
                    GoTy::Func(vec![elem.clone()], Box::new(f_r.clone())),
                    vec![elem.clone(), b.clone()],
                    GoTy::Slice(Box::new(b)),
                )
            }
            ListHof::IndexedMap => {
                // `Int -> a -> b`, spine-collapsed to a 2-ary Go func. The index
                // param is `int` in the typed shape; today it arrives `any` and
                // the body re-narrows it with `rt.AsInt`.
                if f_ps.len() != 2 || !self.proven(&f_r) {
                    return erased(self, f, xs);
                }
                let b = f_r.clone();
                (
                    GoTy::Func(
                        vec![GoTy::Bare(Prim::Int), elem.clone()],
                        Box::new(b.clone()),
                    ),
                    vec![elem.clone(), b.clone()],
                    GoTy::Slice(Box::new(b)),
                )
            }
        };

        // Already at the shape (a bare top-level def whose Go signature happens
        // to match), or retypable without side effects. `func_shape_eta_applies`
        // is asked BEFORE `func_shape_eta` runs so a callback this cannot prove
        // never shifts the `_e{n}` counter — the fallback stays byte-identical.
        let typed_f = if f.ty == want_cb {
            f.clone()
        } else if Self::func_shape_eta_applies(&f, &want_cb) {
            match self.func_shape_eta(&f, &want_cb) {
                Some(e) if e.ty == want_cb => e,
                // Unreachable while the predicate and the transform agree. If
                // they ever stop agreeing, fall back rather than emit a call
                // whose callback is the wrong Go shape.
                _ => return erased(self, f, xs),
            }
        } else {
            return erased(self, f, xs);
        };

        let call = GoExpr::new(
            GoExprKind::GenericCall(hof.typed_symbol().to_string(), targs, vec![typed_f, xs]),
            out,
        );
        self.coerce_if_needed(call, actual)
    }

    /// `List.map2` / `List.map3` at a call site whose list element types and
    /// callback shape are all statically known: the typed one-pass twin
    /// `rt.List_map2T[A, B, C](fn func(A, B) C, xs []A, ys []B) []C` (and
    /// `List_map3T`), so no element is boxed through `any` and the callback is
    /// called directly, not through `SkyCall`. The same proof rules as
    /// [`Self::list_hof_typed`]'s `Map` arm, one element type per list; any
    /// unproven piece keeps the erased `rt.List_map2` call, byte-identical.
    ///
    /// Doc 14: origin R1 (the HOF callback slot) and R5 (the erased kernel's
    /// `any` return); lever §5.3 (a typed kernel entry point). Floor check
    /// (§1): every slice element type, the callback's Go shape and the result
    /// element are known at emit time, or the site is left erased.
    fn list_map_n_typed(
        &mut self,
        go: &str,
        typed_symbol: &str,
        f: GoExpr,
        lists: Vec<GoExpr>,
        actual: &GoTy,
    ) -> GoExpr {
        let erased = |s: &mut Self, f: GoExpr, lists: Vec<GoExpr>| {
            let mut largs = vec![s.widen(f)];
            for l in lists {
                largs.push(s.widen(l));
            }
            s.kernel_call_lowered(go, largs, actual)
        };
        let mut elems: Vec<GoTy> = Vec::with_capacity(lists.len());
        for l in &lists {
            match l.ty.clone().into_slice() {
                Ok(e) if self.proven(&e) => elems.push(e),
                _ => return erased(self, f, lists),
            }
        }
        let Ok((f_ps, f_r)) = f.ty.clone().into_func() else {
            return erased(self, f, lists);
        };
        if f_ps.len() != lists.len() || !self.proven(&f_r) {
            return erased(self, f, lists);
        }
        // A kernel referenced as a value types as its inferred Sky shape, not
        // as the `any`-based runtime symbol it emits (see `list_hof_typed`).
        if matches!(&f.kind, GoExprKind::Ident(n) if n.starts_with("rt.") || n.starts_with("skyffi."))
        {
            return erased(self, f, lists);
        }
        let want_cb = GoTy::Func(elems.clone(), Box::new(f_r.clone()));
        let typed_f = if f.ty == want_cb {
            f.clone()
        } else if Self::func_shape_eta_applies(&f, &want_cb) {
            match self.func_shape_eta(&f, &want_cb) {
                Some(e) if e.ty == want_cb => e,
                _ => return erased(self, f, lists),
            }
        } else {
            return erased(self, f, lists);
        };
        let mut targs = elems;
        targs.push(f_r.clone());
        let mut cargs = vec![typed_f];
        cargs.extend(lists);
        let call = GoExpr::new(
            GoExprKind::GenericCall(typed_symbol.to_string(), targs, cargs),
            GoTy::Slice(Box::new(f_r)),
        );
        self.coerce_if_needed(call, actual)
    }

    /// [`kernel_call`]'s tail, over ALREADY-LOWERED arguments. Split out so a
    /// caller that had to lower an argument to decide something about it (see
    /// [`tuple_projection`]) can fall back to the ordinary call without lowering
    /// that argument a second time.
    fn kernel_call_lowered(&mut self, go: &str, largs: Vec<GoExpr>, actual: &GoTy) -> GoExpr {
        let call = GoExpr::new(
            GoExprKind::Call(
                Box::new(GoExpr::new(GoExprKind::Ident(go.into()), GoTy::Any)),
                largs,
            ),
            GoTy::Any,
        );
        // `rt.Ffi_call` / `Ffi_callPure` / `Ffi_callTask` (the stdlib's own
        // `Sky.Ffi` calls) return whatever the Go function returns: a genuine
        // Go FFI return (doc 14 R4, floor), not a kernel return (R5).
        let reason = if go.starts_with("rt.Ffi_") {
            CoerceReason::FfiReturn
        } else {
            CoerceReason::KernelReturn
        };
        if *actual == GoTy::Any {
            call
        } else {
            GoExpr::new(
                GoExprKind::Coerce {
                    inner: Box::new(call),
                    from: GoTy::Any,
                    to: actual.clone(),
                    reason,
                },
                actual.clone(),
            )
        }
    }

    /// The runtime parameter count of kernel symbol `go` (`rt.String_append`), or
    /// `None` when it isn't a known runtime symbol (defensive — then no
    /// eta-expansion, so a full application still lowers correctly). This is the
    /// authoritative kernel arity: `rt.Middleware_withCors(origins, handler)` is 2,
    /// even though `withCors : List String -> Handler -> Handler` has 3 curried
    /// arrows once `Handler = Request -> Task` unfolds.
    fn kernel_runtime_arity(&self, go: &str) -> Option<usize> {
        let sym = go.strip_prefix("rt.").unwrap_or(go);
        self.kernel_arity.get(sym).copied()
    }

    /// `fst`/`snd` applied to a value whose Go type is a STATICALLY TYPED tuple
    /// (`rt.T2[Main_Rec_R, int]`) is a plain field read — `v_0.V0` — whose Go
    /// type is the element type Go already declared.
    ///
    /// The reflective route was emitting, for `pick p = (fst p).gamma` on
    /// `( Rec, Int )`:
    ///
    /// ```go
    /// func Main_pick(v_0 rt.T2[Main_Rec_R, int]) int {
    ///     return rt.AsInt(rt.Field(rt.Basics_fst(any(v_0)), "Gamma"))
    /// }
    /// ```
    ///
    /// The element type reached the SIGNATURE and was then thrown away one line
    /// later: `rt.Basics_fst` takes and returns `any`, so the argument was widened
    /// (`any(v_0)`), the record came back `any`, the field had to be read
    /// reflectively (`rt.Field`), and the result had to be narrowed (`rt.AsInt`).
    /// Three runtime operations to read a field Go could resolve statically.
    ///
    /// This does NOT go through `rt.Basics_fstT`: that companion takes the
    /// value-erased `SkyTuple2` (= `T2[any, any]`), a DIFFERENT nominal from
    /// `rt.T2[Main_Rec_R, int]`, so reaching it would need the very widening
    /// being removed. `T2`'s fields are `V0`/`V1` (see `runtime-go/rt/rt.go`),
    /// and Go resolves the selector on the instantiated generic statically.
    ///
    /// Deliberately narrow: exactly one argument, a 2-element `GoTy::Tuple`
    /// (`fst`/`snd` are pair-only). An erased tuple keeps `GoTy::Any` elements,
    /// so it still reads `.V0` — typed `any`, exactly what the reflective route
    /// produced, minus the widen/lookup round-trip. `None` means "not `fst`/`snd`
    /// of one argument": the caller carries on with the unchanged kernel path.
    ///
    /// It lowers that argument EXACTLY ONCE and owns BOTH outcomes — a pair
    /// becomes the selector, anything else becomes the ordinary reflective call
    /// built from the same lowered argument. `lower_expr` is not a pure query: it
    /// mints local names, records discovered defs, and can push diagnostics. A
    /// "probe, discard, fall through and re-lower" shape would double every one
    /// of those — including the local-name counter, which would silently move
    /// emitted bytes — for each `fst`/`snd` whose argument was not a typed pair.
    fn tuple_projection(&mut self, go: &str, args: &[ExprId], actual: &GoTy) -> Option<GoExpr> {
        let idx = match go {
            "rt.Basics_fst" => 0usize,
            "rt.Basics_snd" => 1usize,
            _ => return None,
        };
        let [arg] = args else { return None };
        let t = self.lower_expr(*arg, &GoTy::Any);
        if let GoTy::Tuple(elems) = &t.ty {
            if elems.len() == 2 {
                let ety = elems[idx].clone();
                return Some(GoExpr::new(
                    GoExprKind::Selector(Box::new(t), format!("V{idx}")),
                    ety,
                ));
            }
        }
        // Not a statically typed pair — the unchanged reflective call, built from
        // the argument already lowered above.
        let wt = self.widen(t);
        Some(self.kernel_call_lowered(go, vec![wt], actual))
    }

    /// A kernel applied to MORE arguments than its runtime symbol takes.
    ///
    /// `Path.join "a" "b"` used to lower to `rt.Path_join("a", "b")` and hand the
    /// user a raw Go error — *too many arguments in call to rt.Path_join, have
    /// (any, any), want (any)* — which breaks `sky check ≡ sky build` (AGENTS.md).
    /// The type layer is the real fix and now rejects that program ([E2007], via
    /// `Path.join`'s declared signature); this is the CLASS backstop, because the
    /// type layer can only fire where a signature exists. A kernel-qualifier
    /// member whose pseudo-module declares no Sky signature (the set is measured
    /// and frozen by `project/tests/kernel_signature_coverage.rs`) infers as a
    /// bare flex var, and a flex var absorbs any number of arrows — so without
    /// this, every remaining member of that class can still reach `go build` with
    /// a raw error.
    ///
    /// Same register as the `[E1001]` and Go-FFI-fallthrough rejects: refuse at
    /// check time rather than emit Go we know does not compile.
    ///
    /// VARIADIC symbols are exempt — `func F(a any, rest ...any)` scans as a fixed
    /// arity it does not have, and `F a b c` is legal Go.
    ///
    /// Firing here can never break a working program: the alternative on this
    /// path is an over-applied Go call, which `go build` already rejects.
    fn reject_over_application(
        &mut self,
        go: &str,
        arity: usize,
        given: usize,
        actual: &GoTy,
    ) -> Option<GoExpr> {
        if given <= arity {
            return None;
        }
        let sym = go.strip_prefix("rt.").unwrap_or(go);
        if self.variadic_kernels.contains(sym) {
            return None;
        }
        self.error(format!(
            "[E2007] `{sym}` takes {arity} argument(s), but is called with {given} \
             (in module {}). Its result is not a function, so the extra argument(s) \
             have nothing to apply to.",
            self.cur_module
        ));
        Some(GoExpr::new(GoExprKind::Nil, actual.clone()))
    }

    /// Eta-expand a partially-applied kernel into a Go closure. A kernel runtime
    /// symbol (`rt.String_append(a, b any) any`) has no currying, so a direct
    /// under-applied call (`String.append "hi "` — 1 arg to a 2-arg kernel) emits
    /// `rt.String_append("hi ")`, which `go build` rejects ("not enough
    /// arguments"). Instead emit `func(_p any) any { return rt.String_append("hi ", _p) }`.
    /// Mirrors [`ctor_partial`]; kernel params are `any`, so the closure widens
    /// each fresh param into the call and coerces the `any` result to `ret`.
    /// `arity` is the runtime param count (from [`kernel_runtime_arity`]), so a
    /// FULL application never reaches here — only genuine under-applications.
    fn kernel_partial(
        &mut self,
        go: &str,
        given: &[ExprId],
        arity: usize,
        actual: &GoTy,
    ) -> GoExpr {
        let arg_exprs: Vec<GoExpr> = given
            .iter()
            .map(|a| {
                let e = self.lower_expr(*a, &GoTy::Any);
                self.widen(e)
            })
            .collect();
        self.with_frozen_values(arg_exprs, |cx, mut arg_exprs| {
            let n_rest = arity - given.len();
            let (rest_tys, ret) = closure::split_function_type(actual, n_rest)
                .unwrap_or_else(|| (vec![GoTy::Any; n_rest], GoTy::Any));
            let mut gparams: Vec<GoParam> = Vec::new();
            for pty in &rest_tys {
                let pname = format!("_p{}", cx.local_counter);
                cx.local_counter += 1;
                gparams.push(GoParam {
                    name: pname.clone(),
                    ty: pty.clone(),
                });
                // The kernel symbol takes `any` params — widen the typed closure param.
                arg_exprs.push(cx.widen(GoExpr::new(GoExprKind::Ident(pname), pty.clone())));
            }
            let call = GoExpr::new(
                GoExprKind::Call(
                    Box::new(GoExpr::new(GoExprKind::Ident(go.into()), GoTy::Any)),
                    arg_exprs,
                ),
                GoTy::Any,
            );
            let body = cx.coerce_if_needed(call, &ret);
            let fn_ty = GoTy::Func(rest_tys, Box::new(ret.clone()));
            GoExpr::new(
                GoExprKind::FuncLit(gparams, ret, vec![GoStmt::Return(Some(body))]),
                fn_ty,
            )
        })
    }

    fn lower_binop(&mut self, op: &str, lhs: ExprId, rhs: ExprId, actual: &GoTy) -> GoExpr {
        // string/appendable ++ → rt.Concat; :: → rt.List_cons; pipes desugar.
        match op {
            "++" => {
                let l = self.lower_expr(lhs, &GoTy::Any);
                let r = self.lower_expr(rhs, &GoTy::Any);
                // string concat is the dominant case in the CLI corpus.
                if actual == &GoTy::Bare(Prim::Str) || l.ty == GoTy::Bare(Prim::Str) {
                    // Go's `+` needs both operands statically `string`. An operand
                    // that stayed `any` (an untyped kernel return like
                    // `Db.getField`, whose Sky sig is loose) must narrow via
                    // `rt.AsString` at the concat boundary — otherwise `go build`
                    // rejects `string + any`.
                    return GoExpr::new(
                        GoExprKind::Binary(
                            GoBin::Add,
                            Box::new(coerce_to_str(l)),
                            Box::new(coerce_to_str(r)),
                        ),
                        GoTy::Bare(Prim::Str),
                    );
                }
                // A LIST `++` whose two operands carry the SAME statically-known
                // Go slice type goes to the typed twin instead. Doc 14 §5.3
                // (typed runtime entry point), same lever family as the Stage 2
                // list HOFs and the Stage 3 Sky-def twins — and, like them,
                // `rt.List_appendT` was already compiled into every Sky binary
                // and simply unreachable.
                //
                // What the erased form costs, per evaluation on lists of n and
                // m: `rt.Concat` sees two typed slices, misses its `[]any` fast
                // path, and calls `rt.AsList` on EACH — a reflect walk boxing
                // every element into a fresh `[]any` — concatenates those into a
                // third slice, and the enclosing slot then reflect-narrows all
                // n+m elements BACK with `rt.AsListT[T]`. Five slices and
                // ~2(n+m) element boxes where one `append` into one fresh slice
                // does it.
                //
                // `provable` carries its usual three refusals; note that it also
                // rules out `[]any ++ []any`, which is deliberate — `rt.Concat`
                // already fast-paths that pair without reflect, so re-pointing it
                // would add a call site and buy nothing.
                if let (GoTy::Slice(le), GoTy::Slice(re)) = (&l.ty, &r.ty) {
                    if le == re && self.proven(le) {
                        let elem = (**le).clone();
                        let out = GoTy::Slice(Box::new(elem.clone()));
                        let call = GoExpr::new(
                            GoExprKind::GenericCall(
                                "rt.List_appendT".to_string(),
                                vec![elem],
                                vec![l, r],
                            ),
                            out,
                        );
                        return self.coerce_if_needed(call, actual);
                    }
                }
                // `rt.Concat` returns Go `any` (list `++`); type the node `Any`
                // so the enclosing slot narrows via `rt.AsListT` rather than
                // feeding `any` into a `[]T` slot.
                call_rt("rt.Concat", vec![self.widen(l), self.widen(r)], GoTy::Any)
            }
            "::" => {
                let elem = actual.elem_ty();
                let l = self.lower_expr(lhs, &elem);
                let r = self.lower_expr(rhs, actual);
                // A tail that lowers to a Go slice `[]T` conses through the
                // typed twin `rt.List_consT[T]`, typed `[]T`, with no widen of
                // the tail and no `rt.AsListT` narrow of the result: amortised
                // O(1) on the cons blocks of `runtime-go/rt/list_block.go`.
                //
                // Doc 14: origin R5 (the erased kernel return `any` narrowed
                // back with `rt.AsListT[T]` by `coerce_if_needed`, R1), lever
                // §5.3 (a typed kernel entry point). Floor check (§1): the
                // tail's Go type is `r.ty`, the slot's is `actual`, both known
                // at emit time; the twin is used only when they are the same
                // `[]T` (or the slot is `any`, which only widens). `T` may be
                // `any`, a struct or a type parameter: Go's type checker
                // decides the claim, so a wrong one is a `go build` error,
                // never a silent miscompile (§5.3, first property). The head
                // is used as it is when it lowers to `T`, widened when `T` is
                // `any`, and narrowed by one O(1) element coerce when it is an
                // erased `any` under a provable `T`; any other head shape keeps
                // the erased call. Verified by `xtask perf-gate`
                // (`erasedTypedCons` must be 0) and `coerce-floor` (narrow goes
                // down). The erased `rt.List_cons` stays for a tail that is
                // genuinely erased.
                if let GoTy::Slice(e) = &r.ty {
                    let t = (**e).clone();
                    let out_ty = r.ty.clone();
                    let slot_ok = *actual == r.ty || *actual == GoTy::Any;
                    let head = if l.ty == t {
                        Some(l.clone())
                    } else if t == GoTy::Any {
                        Some(self.widen(l.clone()))
                    } else if l.ty == GoTy::Any && self.proven(&t) {
                        Some(self.coerce_if_needed(l.clone(), &t))
                    } else {
                        None
                    };
                    if let (true, Some(head)) = (slot_ok, head) {
                        let call = GoExpr::new(
                            GoExprKind::GenericCall(
                                "rt.List_consT".to_string(),
                                vec![t],
                                vec![head, r],
                            ),
                            out_ty,
                        );
                        return self.coerce_if_needed(call, actual);
                    }
                }
                // x :: xs  →  rt.List_cons(x, xs). `rt.List_cons` returns Go
                // `any`, so the node's type is `Any`; the enclosing slot
                // (`lower_expr`) coerces to the expected `[]T` via `rt.AsListT`.
                // Typing it `[]T` here would suppress that coercion and feed an
                // `any` value into a `[]T` slot (`go build` rejects it).
                call_rt(
                    "rt.List_cons",
                    vec![self.widen(l), self.widen(r)],
                    GoTy::Any,
                )
            }
            "|>" => {
                // a |> f  ==  f a. Flatten when `f` is a partial application
                // (`Result.withDefault "x"`) so kernels/Sky funcs (uncurried in
                // Go) receive the full arg list: `f(partial…, a)`.
                self.lower_pipe(rhs, lhs, actual)
            }
            "<|" => {
                // f <| a  ==  f a. Flatten `f`'s spine similarly.
                self.lower_pipe(lhs, rhs, actual)
            }
            ">>" | "<<" => {
                // Function composition. `f >> g` = ComposeL(f, g) (apply f then
                // g); `f << g` = ComposeR(f, g) (apply g then f) — matching the
                // oracle (`rt.ComposeL(inc, dbl)` / `rt.ComposeR(inc, dbl)`). The
                // generic `rt.ComposeL[A,B,C]`/`ComposeR` infer their type params
                // from the `func` arguments, so the operands must be lowered at
                // their OWN function types, NOT widened to `any` (Go cannot infer
                // `func(A) B` from an `any` value). The result is the composed
                // function `func(A) C`, so type the node `actual`.
                let lty = self.expr_ty(lhs);
                let rty = self.expr_ty(rhs);
                let l = self.lower_expr(lhs, &lty);
                let r = self.lower_expr(rhs, &rty);
                let helper = if op == ">>" {
                    "rt.ComposeL"
                } else {
                    "rt.ComposeR"
                };
                call_rt(helper, vec![l, r], actual.clone())
            }
            _ => {
                let l = self.lower_expr(lhs, &GoTy::Any);
                let r = self.lower_expr(rhs, &GoTy::Any);
                if let Some(b) = go_binop(op) {
                    // Both operands statically a MATCHING primitive → Go's native
                    // operator (`count + 1`, `n < 10`, `s == "q"`). Otherwise an
                    // operand is `any` (a kernel / `rt.IntDiv` return, a case
                    // binder that stayed flex): Go rejects `int + any` / `any >
                    // any`, so route through the runtime's any-based helper
                    // (`rt.Add`/`rt.Lte`/…) — result `any`, narrowed at the use
                    // slot. Matches the oracle (`rt.Sub(7, rt.IntDiv(sq, 8))`).
                    let both_prim = matches!(l.ty, GoTy::Bare(_))
                        && matches!(r.ty, GoTy::Bare(_))
                        && l.ty == r.ty;
                    // Float `+`/`-`/`*` must NOT emit Go's native operator: on
                    // arm64 Go contracts `a*b + c` into a single-rounding FMA,
                    // producing a last-ulp-different result from the oracle,
                    // which routes float arithmetic through `rt.Add`/`rt.Mul`
                    // (each returns a rounded float64 boxed in `any`, so the
                    // intermediate product is rounded before the add — no FMA
                    // fusion). Route float arithmetic through the same rt
                    // helpers so results are byte-identical. Int arithmetic is
                    // exact (native == rt), and float comparisons yield bool
                    // (no fusion), so both stay native.
                    let float_arith =
                        l.ty == GoTy::Bare(Prim::Float) && matches!(op, "+" | "-" | "*");
                    // Int `+`/`-`/`*` is CHECKED (v0.33.0 P6): a result outside
                    // the 64-bit range is the classified NumericOverflow, never a
                    // wrapped number. Both operands are Go `int` here, so the
                    // typed `rt.AddInt(int, int) int` (inlinable) takes them as
                    // they are: no operand is boxed and nothing is narrowed (doc
                    // 14: no narrowing site added).
                    if both_prim && l.ty == GoTy::Bare(Prim::Int) && matches!(op, "+" | "-" | "*") {
                        return checked_int_binop(op, l, r);
                    }
                    if both_prim && !float_arith {
                        let ty = if is_cmp(op) {
                            GoTy::Bare(Prim::Bool)
                        } else {
                            l.ty.clone()
                        };
                        return GoExpr::new(GoExprKind::Binary(b, Box::new(l), Box::new(r)), ty);
                    }
                    if op == "&&" || op == "||" {
                        // Logical ops need bool operands; coerce, keep the Go op.
                        let lb = self.coerce_if_needed(l, &GoTy::Bare(Prim::Bool));
                        let rb = self.coerce_if_needed(r, &GoTy::Bare(Prim::Bool));
                        return GoExpr::new(
                            GoExprKind::Binary(b, Box::new(lb), Box::new(rb)),
                            GoTy::Bare(Prim::Bool),
                        );
                    }
                    let helper = match op {
                        "+" => "rt.Add",
                        "-" => "rt.Sub",
                        "*" => "rt.Mul",
                        "==" => "rt.Eq",
                        "/=" => "rt.NotEq",
                        "<" => "rt.Lt",
                        ">" => "rt.Gt",
                        "<=" => "rt.Lte",
                        ">=" => "rt.Gte",
                        _ => "rt.Add",
                    };
                    call_rt(helper, vec![self.widen(l), self.widen(r)], GoTy::Any)
                } else {
                    // Float `/` over two operands that lower to Go `float64`:
                    // the typed twin `rt.DivF(float64, float64) float64`
                    // (doc 14 R5, lever §5.3). Both shapes are known at emit
                    // time (§1), so neither operand is boxed into `any` and the
                    // result is not narrowed back. `rt.DivF` keeps `rt.Div`'s
                    // classified `DivisionByZero` panic, and one IEEE division
                    // has nothing to fuse, so the value is the float64 `rt.Div`
                    // returns (runtime-go/rt/div_float_test.go).
                    if op == "/"
                        && l.ty == GoTy::Bare(Prim::Float)
                        && r.ty == GoTy::Bare(Prim::Float)
                    {
                        return call_rt("rt.DivF", vec![l, r], GoTy::Bare(Prim::Float));
                    }
                    let rtname = match op {
                        "//" => "rt.IntDiv",
                        "%" => "rt.Rem",
                        "/" => "rt.Div",
                        "^" => "rt.Pow",
                        ">>" | "<<" => "rt.Compose",
                        _ => "rt.Add",
                    };
                    // These runtime helpers all return Go `any` (they type-switch
                    // on their `any` operands). Typing the node as its TRUE Go
                    // static type (`any`) rather than the Sky-inferred `actual`
                    // lets `coerce_if_needed` narrow it (`rt.CoerceInt(...)`) at
                    // the use site — matching the oracle. Typing it `actual`
                    // (e.g. `int`) is a lie: Go's `:=` infers `any` and the value
                    // then fails to satisfy an `int` slot.
                    call_rt(rtname, vec![self.widen(l), self.widen(r)], GoTy::Any)
                }
            }
        }
    }

    fn lower_if(&mut self, arms: &[(ExprId, ExprId)], els: ExprId, actual: &GoTy) -> GoExpr {
        // build a typed IIFE with nested ifs (works as an expression).
        let arms = arms.to_vec();
        let mut stmts: Vec<GoStmt> = Vec::new();
        self.build_if_chain(&arms, els, actual, &mut stmts);
        GoExpr::new(GoExprKind::Block(stmts), actual.clone())
    }

    fn build_if_chain(
        &mut self,
        arms: &[(ExprId, ExprId)],
        els: ExprId,
        actual: &GoTy,
        out: &mut Vec<GoStmt>,
    ) {
        if let Some(((cond, then), rest)) = arms.split_first() {
            let c = self.lower_expr(*cond, &GoTy::Bare(Prim::Bool));
            let t = self.lower_expr(*then, actual);
            let mut els_stmts: Vec<GoStmt> = Vec::new();
            self.build_if_chain(rest, els, actual, &mut els_stmts);
            out.push(GoStmt::If(c, vec![GoStmt::Return(Some(t))], els_stmts));
        } else {
            let e = self.lower_expr(els, actual);
            out.push(GoStmt::Return(Some(e)));
        }
    }

    // ---- tail-call optimisation (Limitation #8) ---------------------------

    /// True iff `root` references `def` (via a `Res::Def` call) at least once,
    /// and EVERY such reference is a saturated call in tail position. Mirrors
    /// the oracle `Sky.Build.TailCallOpt.isTailRecursive`:
    /// `countTailSelfCalls > 0 && countNonTailSelfCalls == 0`.
    fn is_tail_recursive(&self, root: ExprId, def: TcoTarget, arity: usize) -> bool {
        let tail = self.count_tail_self(root, def, arity, true);
        let non_tail = self.count_nontail_self(root, def, arity, true);
        tail > 0 && non_tail == 0
    }

    /// `callee` resolves to the function `def` itself (a self-reference): the
    /// top-level def, or the `let`-bound local function.
    fn is_self_call(&self, callee: ExprId, def: TcoTarget) -> bool {
        match (&self.body.exprs[callee], def) {
            (Expr::Var(Res::Def(d)), TcoTarget::Def(target)) => *d == target,
            (Expr::Var(Res::Local(l)), TcoTarget::Local(target)) => *l == target,
            _ => false,
        }
    }

    /// Any reference to top-level `def` ANYWHERE in the subtree rooted at `e`
    /// (not just tail / call position). Used to gate CAF memoisation: a
    /// self-referential zero-arg binding (`conn = case … Err _ -> conn`) must
    /// NOT be memoised, because its compute closure would re-enter the cell's
    /// `sync.Once.Do` and deadlock — it stays a plain re-evaluating function
    /// (which is also the correct behaviour for such a retry loop). Walks via
    /// `expr_children`, the canonical complete child enumerator, so a new AST
    /// node that adds a child there is covered here too.
    fn body_references_def(&self, e: ExprId, def: DefId) -> bool {
        // One level per level of the tree it walks: grow the stack on demand.
        base::ensure_stack(|| {
            if matches!(&self.body.exprs[e], Expr::Var(Res::Def(d)) if *d == def) {
                return true;
            }
            self.expr_children(e)
                .into_iter()
                .any(|c| self.body_references_def(c, def))
        })
    }

    /// True when the subtree rooted at `e` contains a record UPDATE whose base
    /// is the local `pid` (`{ pid | f = v }`). Used to widen a subset-struct
    /// param to `any` so its update goes reflective — an anonymous struct can't
    /// carry a full-record update without dropping fields. Does NOT descend into
    /// nested lambdas (a different param binds `pid` there).
    fn param_is_updated(&self, e: ExprId, pid: LocalId) -> bool {
        // One level per level of the tree it walks: grow the stack on demand.
        base::ensure_stack(|| {
            if let Expr::Update { base, .. } = &self.body.exprs[e] {
                if matches!(&self.body.exprs[*base], Expr::Var(Res::Local(l)) if *l == pid) {
                    return true;
                }
            }
            if matches!(&self.body.exprs[e], Expr::Lambda { .. }) {
                return false;
            }
            self.expr_children(e)
                .into_iter()
                .any(|c| self.param_is_updated(c, pid))
        })
    }

    /// The first "fresh-value" kernel (`Uuid.v4` / entropy `Random.*` /
    /// `Time.now` / `Crypto.random*`) reached in the subtree rooted at `e`,
    /// WITHOUT descending into nested lambda bodies (a fresh-value call inside
    /// a lambda runs per-invocation, not at memoisation time). Used to warn
    /// when a memoised top-level CAF forces one of these to a single frozen
    /// value — the footgun that silently gave colliding UUIDs / a frozen clock
    /// after CAF memoisation landed.
    fn find_fresh_value_kernel(&self, e: ExprId) -> Option<(String, String)> {
        // One level per level of the tree it walks: grow the stack on demand.
        base::ensure_stack(|| {
            match &self.body.exprs[e] {
                // Direct kernel reference (rare at user sites).
                Expr::Var(Res::Kernel { module, func })
                    if is_fresh_value_kernel(module.as_str(), func.as_str()) =>
                {
                    return Some((module.as_str().to_string(), func.as_str().to_string()));
                }
                // The usual case: `Uuid.v4` is a `Res::Def` to the stdlib alias
                // whose body is `Ffi.kernel "Uuid_v4"` — resolve it to the symbol.
                Expr::Var(Res::Def(d)) => {
                    if let Some(sym) = self.kernel_alias.get(d) {
                        if let Some((m, f)) = fresh_value_symbol_parts(sym) {
                            return Some((m, f));
                        }
                    }
                }
                _ => {}
            }
            // A fresh-value call inside a lambda fires per-call; skip that subtree.
            if matches!(&self.body.exprs[e], Expr::Lambda { .. }) {
                return None;
            }
            for c in self.expr_children(e) {
                if let Some(hit) = self.find_fresh_value_kernel(c) {
                    return Some(hit);
                }
            }
            None
        })
    }

    /// Header-name lint: `Dict.get "x-api-key" req.headers` (or `Dict.member`,
    /// or the piped `req.headers |> Dict.get "…"`) with a literal name that is
    /// not in canonical MIME form. The runtime stores every request and
    /// response header under its canonical name (`X-Api-Key`, `X-Real-Ip`),
    /// whatever case the client sent, so such a lookup never matches. HTTP
    /// header names are case-insensitive (RFC 9110 section 5.1); the lint names
    /// the canonical key and `Server.header` / `Http.header`, which ignore case.
    /// It keys on the field name `headers`, so it also fires on a user record
    /// with a `headers` Dict; the message says when to ignore it.
    fn lint_header_dict_lookups(&mut self) {
        let mut hits: Vec<(ExprId, String, String, String)> = Vec::new();
        for (id, expr) in self.body.exprs.iter() {
            let (callee, key, dict) = match expr {
                Expr::Call(c, args) if args.len() == 2 => (*c, args[0], args[1]),
                Expr::Call(c, args) if args.len() == 1 => match &self.body.exprs[*c] {
                    Expr::Call(inner, first) if first.len() == 1 => (*inner, first[0], args[0]),
                    _ => continue,
                },
                Expr::Binop { op, lhs, rhs, .. } if op.as_str() == "|>" => {
                    match &self.body.exprs[*rhs] {
                        Expr::Call(c, args) if args.len() == 1 => (*c, args[0], *lhs),
                        _ => continue,
                    }
                }
                _ => continue,
            };
            let func = match &self.body.exprs[callee] {
                Expr::Var(Res::Def(d)) => match self.kernel_alias.get(d).map(String::as_str) {
                    Some("Dict_get") => "get",
                    Some("Dict_member") => "member",
                    _ => continue,
                },
                Expr::Var(Res::Kernel { module, func })
                    if module.as_str().ends_with("Dict")
                        && matches!(func.as_str(), "get" | "member") =>
                {
                    if func.as_str() == "get" {
                        "get"
                    } else {
                        "member"
                    }
                }
                _ => continue,
            };
            let Expr::Str(name) = &self.body.exprs[key] else {
                continue;
            };
            if !matches!(&self.body.exprs[dict], Expr::Access(_, f) if f.as_str() == "headers") {
                continue;
            }
            let canonical = canonical_header_name(name);
            if canonical != name.as_ref() {
                hits.push((id, func.to_string(), name.to_string(), canonical));
            }
        }
        for (id, func, name, canonical) in hits {
            let prev = self.cur_span;
            if let Some(sp) = self.body.expr_span(id) {
                self.cur_span = Some(sp);
            }
            self.warn(format!(
                "`Dict.{func} \"{name}\"` on `.headers` never matches an HTTP header: Sky \
                 stores every request and response header under its canonical name \
                 (`{canonical}`), whatever case the client sent. Write `\"{canonical}\"`, or \
                 use `Server.header \"{name}\" req` (a request) or `Http.header \"{name}\" resp` \
                 (a response), which ignore case. Ignore this if `headers` is your own Dict."
            ));
            self.cur_span = prev;
        }
    }

    /// Store builder lint (v0.29.2, `store_lint.rs`): a literal column name a
    /// `Std.Db.Store` builder, `findBy` or a query builder names that the
    /// store's codec does not have. The stdlib's own bodies are not linted.
    fn lint_store_builder_columns(&mut self) {
        if self.cur_module.starts_with("Std.") || self.cur_module.starts_with("Sky.") {
            return;
        }
        struct Defs<'d>(&'d BTreeMap<DefId, DefEntry>);
        impl crate::store_lint::DefLookup for Defs<'_> {
            fn lookup(&self, d: DefId) -> Option<(&str, &str, &Body)> {
                self.0
                    .get(&d)
                    .map(|e| (e.module_name.as_str(), e.name.as_str(), &*e.body))
            }
        }
        let findings = crate::store_lint::lint(self.body, &Defs(self.defs));
        for f in findings {
            let prev = self.cur_span;
            if let Some(sp) = self.body.expr_span(f.at) {
                self.cur_span = Some(sp);
            }
            self.warn(f.message);
            self.cur_span = prev;
        }
    }

    /// Every child expression, for a NON-tail (`inTail = false`) walk. Includes
    /// let-def RHS bodies (a self-call there is non-tail) and `if` conditions.
    /// New AST variants MUST get an arm here — a missing child → a missed
    /// self-call → a misclassified (and thus miscompiled) TCO candidate.
    /// Field names read on the local `param` (`param.field`) anywhere in the
    /// subtree rooted at `e`. Used by `lower_lambda`'s SOUND WIDENING: when a
    /// closure param's Go type is a lossy SUBSET struct (an open record row whose
    /// unresolved tail dropped a field), and the body reads a field the struct
    /// omits, the param is widened to `any` so the access routes through
    /// `rt.Field` instead of emitting `v.Field` on a struct that lacks it.
    fn fields_read_on_local(&self, e: ExprId, param: LocalId, out: &mut HashSet<String>) {
        // One level per level of the tree it walks: grow the stack on demand.
        base::ensure_stack(|| {
            if let Expr::Access(base, field) = &self.body.exprs[e] {
                if let Expr::Var(Res::Local(l)) = &self.body.exprs[*base] {
                    if *l == param {
                        out.insert(field.as_str().to_string());
                    }
                }
            }
            for c in self.expr_children(e) {
                self.fields_read_on_local(c, param, out);
            }
        })
    }

    fn expr_children(&self, e: ExprId) -> Vec<ExprId> {
        match &self.body.exprs[e] {
            Expr::Int(_)
            | Expr::Float(_)
            | Expr::Str(_)
            | Expr::Chr(_)
            | Expr::Bool(_)
            | Expr::Unit
            | Expr::Var(_)
            | Expr::Accessor(_)
            | Expr::Error => vec![],
            Expr::List(es) | Expr::Tuple(es) => es.clone(),
            Expr::Record(fs) => fs.iter().map(|(_, v)| *v).collect(),
            Expr::Update { base, fields } => {
                let mut v = vec![*base];
                v.extend(fields.iter().map(|(_, x)| *x));
                v
            }
            Expr::Negate(x) => vec![*x],
            Expr::Access(x, _) => vec![*x],
            Expr::Lambda { body, .. } => vec![*body],
            Expr::Call(c, args) => {
                let mut v = vec![*c];
                v.extend(args.iter().copied());
                v
            }
            Expr::Binop { lhs, rhs, .. } => vec![*lhs, *rhs],
            Expr::If { arms, els } => {
                let mut v = Vec::new();
                for (c, b) in arms {
                    v.push(*c);
                    v.push(*b);
                }
                v.push(*els);
                v
            }
            Expr::Let { defs, body } => {
                let mut v: Vec<ExprId> = defs.iter().map(|d| d.body).collect();
                v.push(*body);
                v
            }
            Expr::Case { subject, branches } => {
                let mut v = vec![*subject];
                v.extend(branches.iter().map(|b| b.body));
                v
            }
        }
    }

    /// Count self-references in TAIL position. Tail-position propagators
    /// (`if`/`case`/`let` bodies) recurse in tail; every other node breaks tail
    /// context and its children are walked NON-tail (arg positions never count).
    fn count_tail_self(&self, e: ExprId, def: TcoTarget, arity: usize, in_tail: bool) -> usize {
        // One level per level of the tree it walks: grow the stack on demand.
        base::ensure_stack(|| match &self.body.exprs[e] {
            Expr::If { arms, els } if in_tail => {
                arms.iter()
                    .map(|(_, b)| self.count_tail_self(*b, def, arity, true))
                    .sum::<usize>()
                    + self.count_tail_self(*els, def, arity, true)
            }
            Expr::Let { body, .. } if in_tail => self.count_tail_self(*body, def, arity, true),
            Expr::Case { branches, .. } if in_tail => branches
                .iter()
                .map(|b| self.count_tail_self(b.body, def, arity, true))
                .sum(),
            Expr::Call(callee, args)
                if in_tail && self.is_self_call(*callee, def) && args.len() == arity =>
            {
                1 + args
                    .iter()
                    .map(|a| self.count_tail_self(*a, def, arity, false))
                    .sum::<usize>()
            }
            _ => self
                .expr_children(e)
                .iter()
                .map(|c| self.count_tail_self(*c, def, arity, false))
                .sum(),
        })
    }

    /// Count self-references in NON-tail position. Any self-call that is not a
    /// saturated tail call (wrong arity, or outside tail position) counts —
    /// a non-zero result disqualifies TCO.
    fn count_nontail_self(&self, e: ExprId, def: TcoTarget, arity: usize, in_tail: bool) -> usize {
        // One level per level of the tree it walks: grow the stack on demand.
        base::ensure_stack(|| {
            match &self.body.exprs[e] {
                Expr::If { arms, els } if in_tail => {
                    arms.iter()
                        .map(|(_, b)| self.count_nontail_self(*b, def, arity, true))
                        .sum::<usize>()
                        + self.count_nontail_self(*els, def, arity, true)
                }
                Expr::Let { body, .. } if in_tail => {
                    self.count_nontail_self(*body, def, arity, true)
                }
                Expr::Case { branches, .. } if in_tail => branches
                    .iter()
                    .map(|b| self.count_nontail_self(b.body, def, arity, true))
                    .sum(),
                // Saturated tail call: don't count, but walk its args non-tail.
                Expr::Call(callee, args)
                    if in_tail && self.is_self_call(*callee, def) && args.len() == arity =>
                {
                    args.iter()
                        .map(|a| self.count_nontail_self(*a, def, arity, false))
                        .sum()
                }
                // Any other self-call (non-tail position, or wrong arity): count it.
                Expr::Call(callee, args) if self.is_self_call(*callee, def) => {
                    1 + args
                        .iter()
                        .map(|a| self.count_nontail_self(*a, def, arity, false))
                        .sum::<usize>()
                }
                _ => self
                    .expr_children(e)
                    .iter()
                    .map(|c| self.count_nontail_self(*c, def, arity, false))
                    .sum(),
            }
        })
    }

    /// Lower `e` at a TAIL position of a TCO'd def, pushing statements into
    /// `out` (a `for {}` loop block). Control-flow propagators recurse in
    /// statement form (so `continue` stays inside the loop, never inside a
    /// scoping IIFE); a saturated self-call becomes a `continue` jump; every
    /// other leaf is a `return`.
    fn lower_tail_stmts(&mut self, e: ExprId, ret: &GoTy, out: &mut Vec<GoStmt>) {
        // One level per level of the tree it walks: grow the stack on demand.
        base::ensure_stack(|| {
            match self.body.exprs[e].clone() {
                Expr::If { arms, els } => self.build_tail_if_chain(&arms, els, ret, out),
                Expr::Let { defs, body } => {
                    // Pre-register binders (forward refs). Def RHSs are lowered
                    // normally — a self-call in a let-RHS stays a recursive call
                    // (correct; only tail-position calls become jumps).
                    for d in &defs {
                        for (bn, lid) in &d.binders {
                            let _ = self.fresh_local_named(*lid, Some(bn.as_str()));
                        }
                    }
                    // Same dependency order + mutual-recursion handling as
                    // every other `let` (a forward reference in a tail `let`
                    // was emitted in source order here before).
                    self.lower_let_defs(&defs, out);
                    self.lower_tail_stmts(body, ret, out);
                }
                Expr::Case {
                    subject, branches, ..
                } => {
                    self.emit_case(subject, &branches, ret, true, out);
                }
                _ => {
                    if let Some(js) = self.try_tail_jump(e) {
                        out.extend(js);
                    } else {
                        let g = self.lower_expr(e, ret);
                        out.push(GoStmt::Return(Some(g)));
                    }
                }
            }
        })
    }

    /// The tail-position `if`-chain of a TCO'd def: like `build_if_chain`, but
    /// each `then`/`else` branch is walked by `lower_tail_stmts` instead of
    /// terminating in a plain `return`.
    fn build_tail_if_chain(
        &mut self,
        arms: &[(ExprId, ExprId)],
        els: ExprId,
        ret: &GoTy,
        out: &mut Vec<GoStmt>,
    ) {
        if let Some(((cond, then), rest)) = arms.split_first() {
            let c = self.lower_expr(*cond, &GoTy::Bare(Prim::Bool));
            let mut then_stmts: Vec<GoStmt> = Vec::new();
            self.lower_tail_stmts(*then, ret, &mut then_stmts);
            let mut els_stmts: Vec<GoStmt> = Vec::new();
            self.build_tail_if_chain(rest, els, ret, &mut els_stmts);
            out.push(GoStmt::If(c, then_stmts, els_stmts));
        } else {
            self.lower_tail_stmts(els, ret, out);
        }
    }

    /// If `e` is a saturated self-call under the active TCO context, emit the
    /// tail jump: compute each new param value into a temporary (clobber-safe —
    /// a later arg may read an earlier param), assign every param from its
    /// temporary, then `continue`. Args are coerced to the param's Go type via
    /// the same `lower_expr(expected)` path `lower_call` uses. Returns `None`
    /// when `e` is not a tail jump (the caller then emits a normal `return`).
    fn try_tail_jump(&mut self, e: ExprId) -> Option<Vec<GoStmt>> {
        let tco = self.tco.clone()?;
        let (callee, args) = match &self.body.exprs[e] {
            Expr::Call(c, a) => (*c, a.clone()),
            _ => return None,
        };
        // A group loop (#467): the callee is one of its members.
        let member = tco.group.iter().enumerate().find(|(_, m)| {
            matches!(&self.body.exprs[callee], Expr::Var(Res::Local(l)) if *l == m.lid)
                && args.len() == m.params.len()
        });
        let (numeric, params, tag) = match member {
            Some((index, m)) => (m.numeric, m.params.clone(), Some(index)),
            None if tco.group.is_empty()
                && self.is_self_call(callee, tco.def)
                && args.len() == tco.arity =>
            {
                (tco.numeric, tco.params.clone(), None)
            }
            None => return None,
        };
        let mut stmts: Vec<GoStmt> = Vec::new();
        let mut assigns: Vec<GoStmt> = Vec::new();
        let (binder, count) = numeric;
        let evidence = self.number_args(callee, count);
        for (i, value) in evidence.into_iter().enumerate() {
            let temporary = self.fresh_temp();
            stmts.push(GoStmt::Short(temporary.clone(), value));
            assigns.push(GoStmt::Assign(
                numeric::number_name(ty::numeric::NumericParam { binder, index: i }),
                GoExpr::new(GoExprKind::Ident(temporary), numeric::number_ty()),
            ));
        }
        for (i, a) in args.iter().enumerate() {
            let (pname, pty) = params[i].clone();
            let val = self.lower_expr(*a, &pty);
            if pname == "_" {
                // Sky is strict even when the callee discards the value.
                // Evaluate in argument order before any loop reassignment.
                stmts.push(GoStmt::Discard(val));
                continue;
            }
            let tmp = self.fresh_temp();
            stmts.push(GoStmt::Short(tmp.clone(), val));
            assigns.push(GoStmt::Assign(
                pname,
                GoExpr::new(GoExprKind::Ident(tmp), pty),
            ));
        }
        stmts.extend(assigns);
        if let (Some(index), Some(var)) = (tag, tco.tag.as_ref()) {
            stmts.push(GoStmt::Assign(
                var.clone(),
                GoExpr::new(GoExprKind::IntLit(index as i64), GoTy::Bare(Prim::Int)),
            ));
        }
        stmts.push(GoStmt::Continue);
        Some(stmts)
    }

    /// Collect every `Res::Local` referenced anywhere in expression `e`. Used to
    /// dependency-order `let` bindings: Sky allows an out-of-source-order forward
    /// reference (`let a = b + 1; b = 5 in a`), but Go requires declare-before-use,
    /// so the emitter must place `b` ahead of `a`. A missed variant only drops a
    /// dependency edge (degrading to source order — the prior behaviour), never a
    /// crash, but every `Expr` variant is covered here.
    fn collect_local_refs(&self, e: ExprId, out: &mut HashSet<LocalId>) {
        // One level per level of the tree it walks: grow the stack on demand.
        base::ensure_stack(|| match &self.body.exprs[e] {
            Expr::Var(Res::Local(l)) => {
                out.insert(*l);
            }
            Expr::Var(_)
            | Expr::Int(_)
            | Expr::Float(_)
            | Expr::Str(_)
            | Expr::Chr(_)
            | Expr::Bool(_)
            | Expr::Unit
            | Expr::Accessor(_)
            | Expr::Error => {}
            Expr::List(es) | Expr::Tuple(es) => {
                for &x in es {
                    self.collect_local_refs(x, out);
                }
            }
            Expr::Record(fs) => {
                for (_, x) in fs {
                    self.collect_local_refs(*x, out);
                }
            }
            Expr::Update { base, fields } => {
                self.collect_local_refs(*base, out);
                for (_, x) in fields {
                    self.collect_local_refs(*x, out);
                }
            }
            Expr::Negate(x) | Expr::Access(x, _) => self.collect_local_refs(*x, out),
            Expr::Lambda { body, .. } => self.collect_local_refs(*body, out),
            Expr::Call(f, args) => {
                self.collect_local_refs(*f, out);
                for &x in args {
                    self.collect_local_refs(x, out);
                }
            }
            Expr::Binop { lhs, rhs, .. } => {
                self.collect_local_refs(*lhs, out);
                self.collect_local_refs(*rhs, out);
            }
            Expr::If { arms, els } => {
                for (c, t) in arms {
                    self.collect_local_refs(*c, out);
                    self.collect_local_refs(*t, out);
                }
                self.collect_local_refs(*els, out);
            }
            Expr::Let { defs, body } => {
                for d in defs {
                    self.collect_local_refs(d.body, out);
                }
                self.collect_local_refs(*body, out);
            }
            Expr::Case { subject, branches } => {
                self.collect_local_refs(*subject, out);
                for b in branches {
                    self.collect_local_refs(b.body, out);
                }
            }
        })
    }

    /// Return the emission order of a `let` group's defs as dependency
    /// GROUPS, so each group is emitted AFTER every sibling group whose binders
    /// it references. Go requires declare-before-use; Sky's `let` is
    /// forward-referencing (doc 05 §4, "`let` is forward-referencing").
    ///
    /// The acyclic part is a stable Kahn topo-sort (each pass emits, in source
    /// order, every def whose deps are emitted), one def per group, so a `let`
    /// with no cycle keeps its prior emission order byte for byte. What is left
    /// after Kahn is every def on, or downstream of, a cycle: those are split
    /// into strongly connected components (Tarjan) and emitted in dependency
    /// order. A component of two or more defs is a MUTUALLY RECURSIVE group
    /// (`follow n = … piece …; piece n = … follow …`), which
    /// [`Self::lower_let_defs`] emits as `var` declarations first and closure
    /// assignments after, so every closure can name every other.
    fn order_let_defs(&self, defs: &[hir::LocalDef]) -> Vec<Vec<usize>> {
        let n = defs.len();
        if n <= 1 {
            return (0..n).map(|i| vec![i]).collect();
        }
        // binder LocalId -> the def index that introduces it.
        let mut owner: HashMap<LocalId, usize> = HashMap::new();
        for (i, d) in defs.iter().enumerate() {
            for (_, lid) in &d.binders {
                owner.insert(*lid, i);
            }
        }
        // deps[i] = sibling def indices that def i references (must precede it).
        let mut deps: Vec<HashSet<usize>> = vec![HashSet::new(); n];
        for (i, d) in defs.iter().enumerate() {
            let mut refs = HashSet::new();
            self.collect_local_refs(d.body, &mut refs);
            for r in refs {
                if let Some(&j) = owner.get(&r) {
                    if j != i {
                        deps[i].insert(j);
                    }
                }
            }
        }
        // Kahn, stable: each pass emits every not-yet-emitted def whose deps are
        // all satisfied, scanning in source order so independent defs keep their
        // original order.
        let mut emitted = vec![false; n];
        let mut order: Vec<Vec<usize>> = Vec::with_capacity(n);
        loop {
            let mut progressed = false;
            for i in 0..n {
                if !emitted[i] && deps[i].iter().all(|&j| emitted[j]) {
                    emitted[i] = true;
                    order.push(vec![i]);
                    progressed = true;
                }
            }
            if !progressed {
                break;
            }
        }
        if emitted.iter().all(|&e| e) {
            return order;
        }
        // The rest: strongly connected components of the remaining defs,
        // emitted dependencies first. Tarjan finishes a component only after
        // every component it reaches, which is exactly deps-first order;
        // starting the walks in source order keeps the result deterministic.
        struct Tarjan<'a> {
            deps: &'a [HashSet<usize>],
            live: &'a [bool],
            index: Vec<Option<usize>>,
            low: Vec<usize>,
            on_stack: Vec<bool>,
            stack: Vec<usize>,
            next: usize,
            out: Vec<Vec<usize>>,
        }
        impl Tarjan<'_> {
            fn visit(&mut self, v: usize) {
                self.index[v] = Some(self.next);
                self.low[v] = self.next;
                self.next += 1;
                self.stack.push(v);
                self.on_stack[v] = true;
                let mut ws: Vec<usize> = self.deps[v]
                    .iter()
                    .copied()
                    .filter(|&w| self.live[w])
                    .collect();
                ws.sort_unstable();
                for w in ws {
                    match self.index[w] {
                        None => {
                            self.visit(w);
                            self.low[v] = self.low[v].min(self.low[w]);
                        }
                        Some(iw) if self.on_stack[w] => {
                            self.low[v] = self.low[v].min(iw);
                        }
                        Some(_) => {}
                    }
                }
                if Some(self.low[v]) == self.index[v] {
                    let mut comp = Vec::new();
                    while let Some(w) = self.stack.pop() {
                        self.on_stack[w] = false;
                        comp.push(w);
                        if w == v {
                            break;
                        }
                    }
                    comp.sort_unstable();
                    self.out.push(comp);
                }
            }
        }
        let live: Vec<bool> = emitted.iter().map(|&e| !e).collect();
        let mut t = Tarjan {
            deps: &deps,
            live: &live,
            index: vec![None; n],
            low: vec![0; n],
            on_stack: vec![false; n],
            stack: Vec::new(),
            next: 0,
            out: Vec::new(),
        };
        for i in 0..n {
            if live[i] && t.index[i].is_none() {
                t.visit(i);
            }
        }
        order.extend(t.out);
        order
    }

    /// Lower a `let` group's defs into `out`, in [`Self::order_let_defs`]
    /// order. The ONE place every `let` form (an expression `let`, a tail
    /// `let`, `main`'s `let`) emits its bindings, so all three order forward
    /// references and mutual recursion the same way.
    ///
    /// A singleton group goes through [`Self::lower_let_def`], which already
    /// handles a SELF-recursive local function (`var f T; f = func…`, #162).
    /// A group of two or more MUTUALLY recursive local functions declares every
    /// member before assigning any: `var follow_1 func(int) int`, `var piece_2
    /// func(int) int`, then `follow_1 = func…`, `piece_2 = func…`. Go's `:=`
    /// would leave the later name undefined inside the earlier closure
    /// (`undefined: piece_2`). Only parameterised functions qualify: a closure
    /// does not run when it is assigned, so the order of the assignments is
    /// free. A cycle through a plain VALUE (`a = f 1; f n = … a …`) has no
    /// such freedom (the value would read its partner before it is set), so it
    /// keeps the source-order emission.
    fn lower_let_defs(&mut self, defs: &[hir::LocalDef], out: &mut Vec<GoStmt>) {
        for group in self.order_let_defs(defs) {
            let all_fns = group.len() > 1
                && group
                    .iter()
                    .all(|&i| !defs[i].params.is_empty() && defs[i].binders.len() == 1);
            if !all_fns {
                for i in group {
                    self.lower_let_def(&defs[i], out);
                }
                continue;
            }
            for &i in &group {
                let d = &defs[i];
                let (_, lid) = &d.binders[0];
                let count = self.numeric.local_params.get(lid).copied().unwrap_or(0);
                self.register_local_function(d, *lid, count);
            }
            // Mutual tail calls only: one loop for the whole group (#467).
            if let Some(stmts) = self.lower_tail_group(defs, &group) {
                out.extend(stmts);
                continue;
            }
            let mut assigns: Vec<(String, GoExpr)> = Vec::with_capacity(group.len());
            for &i in &group {
                let d = &defs[i];
                let (bn, lid) = d.binders[0].clone();
                let gname = self.fresh_local_named(lid, Some(bn.as_str()));
                let count = self.numeric.local_params.get(&lid).copied().unwrap_or(0);
                let lowered = if count > 0 {
                    self.lower_numeric_local(d, lid, count)
                } else {
                    let function = self.lower_local_fn((lid, 0), &d.params, d.body);
                    self.freeze_closure_context(function, d.body)
                };
                self.local_tys.insert(lid, lowered.ty.clone());
                assigns.push((gname, lowered));
            }
            for (gname, lowered) in &assigns {
                out.push(GoStmt::VarDecl(gname.clone(), lowered.ty.clone()));
            }
            for (gname, lowered) in assigns {
                out.push(GoStmt::Assign(gname.clone(), lowered));
                out.push(GoStmt::Expr(GoExpr::new(
                    GoExprKind::Ident(format!("_ = {gname}")),
                    GoTy::Unit,
                )));
            }
        }
    }

    fn lower_let_expr(&mut self, defs: &[hir::LocalDef], body: ExprId, actual: &GoTy) -> GoExpr {
        let defs = defs.to_vec();
        // Pre-register every binder's Go name BEFORE lowering any body, so a
        // forward reference (`let a = b + 1; b = 5 in a` — Sky allows these)
        // resolves to the SAME name the binder will emit, instead of the
        // `undefined: v_<id>` fallback.
        for d in &defs {
            // Pre-register EVERY binder (a tuple/record destructure introduces
            // several), so a forward reference to any of them resolves to the
            // name its binding will emit.
            for (bn, lid) in &d.binders {
                let _ = self.fresh_local_named(*lid, Some(bn.as_str()));
            }
        }
        let mut stmts: Vec<GoStmt> = Vec::new();
        // Dependency-order the defs so a forward reference emits its target first
        // (Go requires declare-before-use; names are pre-registered above so a
        // genuine cycle still resolves by name).
        self.lower_let_defs(&defs, &mut stmts);
        let b = self.lower_expr(body, actual);
        stmts.push(GoStmt::Return(Some(b)));
        GoExpr::new(GoExprKind::Block(stmts), actual.clone())
    }

    /// True when `slot` is an anonymous `GoTy::Struct` that has at least one
    /// FUNCTION field and whose field names are exactly this literal's. Such a
    /// slot is where a record literal must be built at the slot's own shape
    /// (doc 14 lever §5.2): the all-`any` anonymous struct `lower_record` uses
    /// for a func-field record (the TEA-cfg form) is not assignable to it, and a
    /// container ctor (`rt.Just[struct{…}]`) gives the `coerce_if_needed`
    /// fall-through no chance to bridge it (C-8).
    fn slot_typed_fn_record(fields: &[(Name, ExprId)], slot: &GoTy) -> bool {
        let GoTy::Struct(fts) = slot else {
            return false;
        };
        if !fts.iter().any(|(_, t)| matches!(t, GoTy::Func(_, _))) {
            return false;
        }
        let mut lit: Vec<String> = fields.iter().map(|(n, _)| capitalize(n.as_str())).collect();
        let mut dec: Vec<String> = fts.iter().map(|(n, _)| n.as_str().to_string()).collect();
        lit.sort_unstable();
        dec.sort_unstable();
        lit == dec
    }

    /// A record literal whose fields are exactly those of the GENERIC nominal
    /// record `slot` (`Main_Wiring_R[any]`), which has a function field. This is
    /// the shape `lower_record` would otherwise build as the all-`any` TEA-cfg
    /// literal (`generic_func_cfg`), which no typed container accepts.
    fn slot_typed_generic_fn_record(&self, fields: &[(Name, ExprId)], slot: &GoTy) -> bool {
        let GoTy::Named(n, targs) = slot else {
            return false;
        };
        if targs.is_empty() {
            return false;
        }
        let Some(decl) = self.record_fields.get(n.as_str()) else {
            return false;
        };
        if !decl.iter().any(|(_, t)| matches!(&**t, Ty::Fun(..))) {
            return false;
        }
        let mut lit: Vec<String> = fields.iter().map(|(n, _)| capitalize(n.as_str())).collect();
        let mut dec: Vec<String> = decl.iter().map(|(n, _)| n.clone()).collect();
        lit.sort_unstable();
        dec.sort_unstable();
        lit == dec
    }

    fn lower_record(&mut self, fields: &[(Name, ExprId)], actual: &GoTy) -> GoExpr {
        // A func-field record literal that is the element of a builtin
        // container ctor is built at the container's concrete struct: each func
        // field lowers at its concrete func slot (eta-adapted where the value's
        // shape differs), so the rendered literal IS the slot type and needs no
        // `rt.Coerce` (C-8, doc 14 lever §5.2). Set by `lower_expr_at` for this
        // node only (`record_at_slot`); every other func-field record (the TEA
        // cfg form) keeps the all-`any` literal below.
        let slot_typed = std::mem::take(&mut self.record_at_slot);
        // resolve the struct name from `actual` (Named(...)); order fields by the
        // Go struct's field order via capitalisation match.
        //
        // When `actual` is NOT a nominal `_R` record (e.g. an anonymous record
        // flowing into an `any`-typed kernel slot — the TEA cfg record passed to
        // `rt.Cli_program`/`Tui_app`/`Live_app`/`Webview_app`), there is no
        // declared struct type to key the composite literal against. The oracle
        // emits an *anonymous* Go struct with every field typed `any`
        // (`struct{ Init any; Update any; … }{Init: …, …}`); the runtime
        // reflect-dispatches those fields. Reproduce that exactly.
        // A GENERIC nominal record (`Cfg_R[Msg]`) whose fields include a
        // FUNCTION type is a TEA cfg destined for kernel reflect-dispatch
        // (`Webview.app { init, update, view, … }`). Its concrete generic func
        // fields (`Init func(struct{}) rt.T2[Model, any]`) don't match the raw
        // Go function VALUES supplied for them (`Main_init_ : func(any) …`), and
        // no coerce bridges a bare function reference (it claims the slot type).
        // The non-generic TEA cfg path already emits these as an all-`any`
        // anonymous struct that the runtime reflect-dispatches — keep that form
        // here too. Tightly scoped to the newly-generic func-field case so every
        // other record (incl. non-generic nominal func-field records) is
        // byte-identical.
        // Not when the literal was adopted at a typed container slot
        // (`slot_typed`, set from `builtin_container_fn_field_gotys`): there the
        // container is monomorphised to this nominal, so the all-`any` form is a
        // `go build` error (v0.29.6), and each func field lowers at its typed
        // slot instead (eta-adapted by `coerce_if_needed`, doc 14 lever §5.1).
        let generic_func_cfg = !slot_typed
            && matches!(actual, GoTy::Named(n, args)
            if !args.is_empty()
                && self
                    .record_fields
                    .get(n)
                    .map(|fs| fs.iter().any(|(_, t)| matches!(&**t, Ty::Fun(..))))
                    .unwrap_or(false));
        let nominal = matches!(actual, GoTy::Named(_, _)) && !generic_func_cfg;
        if nominal {
            if let GoTy::Named(n, _) = actual {
                self.used_types.insert(n.clone());
            }
        }
        // For a GENERIC record slot (`Cfg_R[Msg]`), map each type-param var to
        // its concrete instantiation so a type-param field (`onPress : msg`)
        // gets its expected Go type (`Msg`) — NOT the erased `any` — matching
        // the struct's concrete field type `T1 = Msg` (else `go build` rejects
        // an `any` value assigned into a `T1` field).
        let generic_subst: HashMap<Name, GoTy> = match actual {
            GoTy::Named(n, args) if nominal && !args.is_empty() => self
                .env
                .record_params
                .get(n)
                .map(|params| {
                    params
                        .iter()
                        .cloned()
                        .zip(args.iter().cloned())
                        .collect::<HashMap<Name, GoTy>>()
                })
                .unwrap_or_default(),
            _ => HashMap::new(),
        };
        // declared field types for this record `_R`, if known.
        let field_tys: HashMap<String, Ty> = match actual {
            GoTy::Named(n, _) if nominal => self
                .record_fields
                .get(n)
                .map(|fs| fs.iter().map(|(n, t)| (n.clone(), (**t).clone())).collect())
                .unwrap_or_default(),
            _ => HashMap::new(),
        };
        // A concrete anonymous-struct slot: `actual` is a `GoTy::Struct` none of
        // whose fields is a function or `any`. This is the JSON-decoder record
        // whose enclosing lambda return type is `struct{ Done bool; Id int; Title
        // string }` (06-json) — the field values must lower to their CONCRETE Go
        // field types and the literal must render those same concrete types, so
        // the rendered `struct{…}{…}` matches the claimed slot type (otherwise an
        // all-`any` literal is claimed to be a `struct{…bool…}` and `go build`
        // rejects it). Records with function fields (the TEA cfg passed to
        // Live_app/Tui_app) DELIBERATELY stay all-`any` — the runtime
        // reflect-dispatches them and the oracle emits all-`any` there.
        // Also covers the MIXED case: a record with some CONCRETE and some `any`
        // fields (a polymorphic record-returning helper, `wrap v = { val = v, tag =
        // "w" }` → `{ val : a, tag : String }` → `struct{ Tag string; Val any }`).
        // The declared return renders the concrete fields concretely, so the
        // literal must too — rendering it all-`any` (`struct{ Tag any; Val any }`)
        // mismatches the declared `Tag string` and `go build` rejects the return.
        // Condition: NO function field (those TEA-cfg records reflect-dispatch and
        // stay all-`any`) AND at least one non-`any` field (an all-`any` record
        // keeps the sorted all-`any` fallback below — byte-identical). `any`-typed
        // fields render per-field as `any`, matching the slot.
        let concrete_struct: Option<Vec<(String, GoTy)>> = match actual {
            GoTy::Struct(fts)
                if !fts.is_empty()
                    && (slot_typed
                        || (fts.iter().all(|(_, t)| !matches!(t, GoTy::Func(_, _)))
                            && fts.iter().any(|(_, t)| !matches!(t, GoTy::Any)))) =>
            {
                Some(
                    fts.iter()
                        .map(|(n, t)| (n.as_str().to_string(), t.clone()))
                        .collect(),
                )
            }
            _ => None,
        };
        let fs: Vec<(String, GoExpr)> = fields
            .iter()
            .map(|(n, v)| {
                let cap = capitalize(n.as_str());
                let expected = if let Some(cs) = &concrete_struct {
                    cs.iter()
                        .find(|(fn_, _)| *fn_ == cap)
                        .map(|(_, t)| t.clone())
                        .unwrap_or(GoTy::Any)
                } else if !generic_subst.is_empty() {
                    // generic slot: resolve type-param fields to their concrete
                    // instantiation (shares `sky_ty_to_go_params` with the decl).
                    field_tys
                        .get(&cap)
                        .map(|t| {
                            sky_ty_to_go_params(t, self.env, Some(&self.cur_module), &generic_subst)
                        })
                        .unwrap_or(GoTy::Any)
                } else {
                    field_tys
                        .get(&cap)
                        .map(|t| self.goty(t))
                        .unwrap_or(GoTy::Any)
                };
                let lowered = self.lower_expr(*v, &expected);
                (cap, lowered)
            })
            .collect();
        let mut all_any_fallback = false;
        let go_name = if nominal {
            match actual {
                // A generic instantiation (`Cfg_R[Msg]`) must render its type
                // args in the composite literal head, not the bare `Cfg_R`.
                GoTy::Named(_, args) if !args.is_empty() => render_goty(actual),
                GoTy::Named(n, _) => n.clone(),
                // Invariant: `nominal` is set iff `actual` is a `GoTy::Named`
                // (established where `nominal`/`actual` are computed above); a
                // non-Named here means that invariant was broken upstream.
                other => base::bug!("nominal record literal with non-Named actual GoTy: {other:?}"),
            }
        } else if concrete_struct.is_some() {
            // Render the concrete struct type so the literal's Go type equals the
            // claimed `actual` (keyed-literal order is field-name independent).
            render_goty(actual)
        } else {
            // Anonymous struct type with every field `any`, field names sorted
            // (L4 deterministic emission). Keyed composite-literal order is
            // independent of the type decl's field order, so sorting is safe.
            all_any_fallback = true;
            let mut names: Vec<String> = fs.iter().map(|(c, _)| c.clone()).collect();
            names.sort();
            let decls = names
                .iter()
                .map(|c| format!("{c} any"))
                .collect::<Vec<_>>()
                .join("; ");
            format!("struct{{ {decls} }}")
        };
        // Honest type of the emitted literal — the type its RENDERED Go form
        // genuinely has, so the OUTER `lower_expr` `coerce_if_needed(node,
        // expected)` (the ONLY caller of `lower_expr_inner`, line 1613) can bridge
        // it to the destination slot correctly.
        //
        // For the nominal (`_R`) / `concrete_struct` branches the rendered literal
        // IS `actual` (fields rendered concretely / keyed against the `_R` decl),
        // so `actual.clone()` is honest.
        //
        // For the all-`any` fallback the literal is `struct{…any…}`. Claiming the
        // CONCRETE `actual` here (this happens when `actual` is a `GoTy::Struct`
        // with a func field — the `concrete_struct` guard rejects func fields
        // because Sky function values are runtime `func(any)any` and can't be
        // assigned to a concretely-typed Go func field) was the check≢build hole:
        // the outer `coerce_if_needed` saw `ty == expected` and inserted nothing,
        // so the raw all-`any` literal reached a concrete param and `go build`
        // rejected it (`struct{Flag any;…}` vs `struct{Flag bool;…}`). Claiming
        // the HONEST all-`any` struct type instead lets the outer machinery decide:
        //   * destination is a CONCRETE struct (`apply : {…} -> …` param) → the
        //     outer coerce narrows via `rt.Coerce[<concrete struct>](struct{…any…}{…})`
        //     — the runtime narrows field-by-field, incl. func fields (the oracle's
        //     `apply(rt.Coerce[Anon_R_…](struct{…any…}{…}))`).
        //   * destination is `any` (the TEA cfg record passed to
        //     `Live_app`/`Tui_app`/`Webview_app` — `kernel_call` lowers the arg with
        //     `expected == Any` then `widen`s) → the outer coerce no-ops
        //     (`expected == Any`) and `widen` wraps `any(struct{…any…}{…})`. Since
        //     `widen` wraps whenever `ty != Any` (true for BOTH the old concrete
        //     claim and this all-`any` claim), the emitted bytes are IDENTICAL to
        //     before this fix — the TEA cfg path is preserved byte-for-byte.
        // NOTE: we DON'T call `coerce_if_needed` here — doing so against the
        // record's OWN `actual` would force a coerce even when the true destination
        // is `any` (over-coercing every TEA cfg). The outer `coerce_if_needed`
        // knows the real destination slot; defer to it.
        let honest_ty = if all_any_fallback {
            match actual {
                GoTy::Struct(fts) if fts.iter().any(|(_, t)| !matches!(t, GoTy::Any)) => {
                    let mut names: Vec<String> = fs.iter().map(|(c, _)| c.clone()).collect();
                    names.sort();
                    GoTy::Struct(
                        names
                            .into_iter()
                            .map(|n| (Name::new(&n), GoTy::Any))
                            .collect(),
                    )
                }
                // A generic func-cfg (`AppCfg_R[Model, Msg]`) emitted as the
                // all-`any` anonymous struct: claim that anon struct (NOT the
                // generic nominal) so a concrete destination slot narrows via
                // `rt.Coerce` instead of asserting the raw anon struct IS the
                // generic nominal (the check≢build hole). A destination `any`
                // slot (the kernel TEA-cfg arg) widens either way — byte-
                // identical there.
                GoTy::Named(_, args) if !args.is_empty() && generic_func_cfg => {
                    let mut names: Vec<String> = fs.iter().map(|(c, _)| c.clone()).collect();
                    names.sort();
                    GoTy::Struct(
                        names
                            .into_iter()
                            .map(|n| (Name::new(&n), GoTy::Any))
                            .collect(),
                    )
                }
                _ => actual.clone(),
            }
        } else {
            actual.clone()
        };
        GoExpr::new(GoExprKind::StructLit(go_name, fs), honest_ty)
    }

    fn lower_update(&mut self, base: ExprId, fields: &[(Name, ExprId)], actual: &GoTy) -> GoExpr {
        // { base | f = v } → func() T { _u := base; _u.F = v; return _u }()
        // A record update yields EXACTLY the base record's Go type (`_u := base`
        // copies it whole), NOT the update expression's body-inferred type
        // (which is a *subset* record when only some fields are read/written).
        // Take the base's own lowered type as the block/`_u` type; the outer
        // `lower_expr` coerces the block to the caller's `expected` if needed.
        let b = self.lower_expr(base, &GoTy::Any);
        let uty = b.ty.clone();
        // A ROW-POLYMORPHIC base (`bump r = { r | age = … }`, base lowers to
        // `any`) has no static Go struct to `_u.Field = v` into. Route the whole
        // update through the runtime's reflective `rt.RecordUpdate(base,
        // map[string]any{"Field": v})`, exactly as the oracle does. The updated
        // values lower with `any` as their expected type (no declared field
        // types are known) and widen. `rt.RecordUpdate` copies the base
        // (map- or struct-backed) and overwrites the named fields reflectively.
        if uty == GoTy::Any {
            let pairs: Vec<(String, GoExpr)> = fields
                .iter()
                .map(|(n, v)| {
                    let cap = capitalize(n.as_str());
                    let inner = self.lower_expr(*v, &GoTy::Any);
                    let lowered = self.widen(inner);
                    (format!("\"{cap}\""), lowered)
                })
                .collect();
            let map_lit = GoExpr::new(
                GoExprKind::StructLit("map[string]any".to_string(), pairs),
                GoTy::Any,
            );
            let widen_b = self.widen(b);
            return GoExpr::new(
                GoExprKind::Call(
                    Box::new(GoExpr::new(
                        GoExprKind::Ident("rt.RecordUpdate".into()),
                        GoTy::Any,
                    )),
                    vec![widen_b, map_lit],
                ),
                GoTy::Any,
            );
        }
        // Declared field types of the base record `_R` — so each updated field's
        // value lowers with its Go field type as `expected` (a kernel `any`
        // return like `rt.Basics_not(...)` is then coerced to the field's `bool`,
        // not fed raw into a typed struct field — `go build` rejects the latter).
        let mut field_tys: HashMap<String, Ty> = match &uty {
            GoTy::Named(n, _) => self
                .record_fields
                .get(n)
                .map(|fs| {
                    fs.iter()
                        .map(|(fn_, t)| (fn_.clone(), (**t).clone()))
                        .collect()
                })
                .unwrap_or_default(),
            _ => HashMap::new(),
        };
        // Fallback: an anonymous record wrapped in a custom type
        // (`type Query a = Query { … }`) is never a top-level Record decl, so it is
        // absent from `record_fields` → its field types are unknown → a typed-slice
        // field would take a raw `any` (from `x :: xs` / `xs ++ ys`) with NO
        // coercion, and `go build` rejects assigning `any` to a `[]T` field (a
        // check≢build hole). Read the declared field types straight from the base's
        // inferred Sky record type so the update coerces each field exactly like a
        // record literal does.
        //
        // Read only here: `sky_ty_of` rebuilds the base's whole record type, and
        // the common case (a nominal base) never needs it.
        if field_tys.is_empty() {
            if let Some(Ty::Record(fs, _)) = &self.sky_ty_of(base) {
                field_tys = fs
                    .iter()
                    .map(|(n, t)| (capitalize(n.as_str()), t.clone()))
                    .collect();
            }
        }
        // The declared field types are over the record's OWN type variables;
        // the field `_u.F` has the type of the BASE'S instantiation
        // (`Holder_R[T1]` in a generic def, `Holder_R[int]` at `Holder Int`).
        // Map each record parameter to the base's type argument, as a record
        // literal does (`lower_record`), so a field mentioning a parameter is
        // written at its instantiated type, never at the erased one (#229: a
        // `struct{ Held Wiring_R[any] }` assigned to a `Wiring_R[T1]` field
        // failed `go build`).
        let inst: HashMap<Name, GoTy> = match &uty {
            GoTy::Named(n, args) if !args.is_empty() => self
                .env
                .record_params
                .get(n)
                .map(|params| params.iter().cloned().zip(args.iter().cloned()).collect())
                .unwrap_or_default(),
            _ => HashMap::new(),
        };
        let mut stmts = vec![GoStmt::Short("_u".into(), b)];
        let uref = GoExpr::new(GoExprKind::Ident("_u".into()), uty.clone());
        for (n, v) in fields {
            let cap = capitalize(n.as_str());
            let expected = match field_tys.get(&cap) {
                Some(t) if !inst.is_empty() => {
                    let m = self.cur_module.clone();
                    let gt = sky_ty_to_go_params(t, self.env, Some(&m), &inst);
                    self.register_used(std::slice::from_ref(&gt));
                    gt
                }
                Some(t) => self.goty(t),
                None => GoTy::Any,
            };
            let lowered = self.lower_expr(*v, &expected);
            stmts.push(GoStmt::AssignField(uref.clone(), cap, lowered));
        }
        stmts.push(GoStmt::Return(Some(uref)));
        // Return the block typed as the base record; the caller's `lower_expr`
        // reconciles against the true `expected` slot type. (The `actual`
        // argument is this node's *body-inferred* subset type — deliberately
        // not used as the result type.)
        let _ = actual;
        GoExpr::new(GoExprKind::Block(stmts), uty)
    }

    fn lower_tuple(&mut self, elems: &[ExprId], actual: &GoTy) -> GoExpr {
        let tys: Vec<GoTy> = match actual {
            GoTy::Tuple(ts) => ts.clone(),
            _ => vec![GoTy::Any; elems.len()],
        };
        let args: Vec<GoExpr> = elems
            .iter()
            .enumerate()
            .map(|(i, e)| self.lower_expr(*e, tys.get(i).unwrap_or(&GoTy::Any)))
            .collect();
        // Runtime has typed tuple structs `rt.T2`..`rt.T9` (fields V0..Vn); arity
        // ≥10 uses the slice-backed `rt.SkyTupleN{ Vs []any }`. (Previously arity
        // ≥4 emitted an undefined `rt.MkTupleN` — a check≢build hole; even the
        // oracle mis-coerced a 4-tuple to `rt.T3` and panicked at runtime, so this
        // is compatible-AND-better.)
        if elems.len() <= 9 {
            // `rt.T{n}` struct fields are V0, V1, … (runtime rt.go
            // `type T2[A, B any] struct { V0 A; V1 B }`).
            let fields: Vec<(String, GoExpr)> = args
                .into_iter()
                .enumerate()
                .map(|(i, a)| (format!("V{i}"), a))
                .collect();
            let tname = GoTy::Tuple(tys);
            return GoExpr::new(
                GoExprKind::StructLit(
                    format!("rt.T{}{}", elems.len(), tuple_type_args(&tname)),
                    fields,
                ),
                actual.clone(),
            );
        }
        // arity ≥10 → `rt.SkyTupleN{ Vs: []any{…} }` (slice-backed, heterogeneous).
        let vs = GoExpr::new(
            GoExprKind::SliceLit(GoTy::Any, args.into_iter().map(|a| self.widen(a)).collect()),
            GoTy::Any,
        );
        GoExpr::new(
            GoExprKind::StructLit("rt.SkyTupleN".to_string(), vec![("Vs".to_string(), vs)]),
            actual.clone(),
        )
    }

    fn lower_list(&mut self, elems: &[ExprId], actual: &GoTy) -> GoExpr {
        let elem = actual.elem_ty();
        let args: Vec<GoExpr> = elems.iter().map(|e| self.lower_expr(*e, &elem)).collect();
        GoExpr::new(GoExprKind::SliceLit(elem, args), actual.clone())
    }

    fn lower_lambda(&mut self, params: &[PatId], body: ExprId, actual: &GoTy) -> GoExpr {
        let mut params = params.to_vec();
        let mut body = body;
        // Adjacent lambda nodes contain no intervening computation and may
        // share a binder group at a fully applying runtime callback boundary.
        let target_group = match actual {
            GoTy::Func(ps, _) => ps.len(),
            _ => params.len(),
        };
        while params.len() < target_group {
            if let Expr::Lambda {
                params: inner,
                body: next,
            } = &self.body.exprs[body]
            {
                params.extend(inner.clone());
                body = *next;
            } else {
                break;
            }
        }
        let (pt, rt) = closure::split_function_type(actual, params.len())
            .unwrap_or_else(|| (vec![GoTy::Any; params.len()], self.expr_ty(body)));
        let mut gparams = Vec::new();
        let mut destructure: Vec<GoStmt> = Vec::new();
        let mut elem_pinned = false;
        // Row-polymorphism of THIS lambda (see `row_poly_positions`): a param
        // whose open row flows into the (tuple-wrapped) result and whose Go type
        // is a nominal record it only COLLIDES with by field name must take the
        // reflective `any` path, or the caller's wider record is coerced down to
        // that record and its other fields are reset (the immediately-applied
        // `(\_ model -> ( { model | f = … }, cmd )) req m` shape). Only the
        // colliding positions change; every other lambda lowers as before.
        let (rp_params, rp_result) = self.local_fn_row_poly(&params, body);
        let mut rp_changed = false;
        for (i, p) in params.iter().enumerate() {
            let mut ty = pt.get(i).cloned().unwrap_or(GoTy::Any);
            if self.closure_elem.is_none()
                && *rp_params.get(i).unwrap_or(&false)
                && self.goty_collides(&ty)
            {
                ty = GoTy::Any;
                rp_changed = true;
            }
            // A closure param whose body-inferred Go type collapsed to an ANONYMOUS
            // subset `struct{…}` (only the fields the closure reads: `\r ->
            // r.tx.account`) never matches the runtime value a LIST COMBINATOR
            // passes — the real element is the list's own Go type. `closure_elem`
            // (set at the combinator call site) carries it; pin the FIRST such subset
            // param to it (the element position for map/filter/foldl `\elem …` and
            // indexedMap `\idx elem …` — idx is `int`, not a struct, so the element
            // is still the first struct). An erased `any` element → field access
            // routes through `rt.Field` (see `Expr::Access`); a nominal `_R` element
            // → typed field access + record update stay valid. When the list element
            // IS that same anonymous struct (18-job-queue: `[]struct{…}` field), the
            // pin is a no-op — byte-identical to before. Non-combinator lambdas keep
            // their struct param (no `closure_elem`) — no regression.
            //
            // WHICH param is the element comes from the solved Sky types when they
            // can tell (`closure_elem_at`): an accumulator is never the element,
            // even when it is the first anonymous struct. `List.foldl (\it acc ->
            // …)` over a list of NAMED records has a nominal `it` and a
            // `struct{…}` `acc`; the "first struct" rule alone pinned `acc` to the
            // element's record, and `go build` failed on `acc`'s own fields. The
            // same held for an accumulator-first user fold (`\acc it -> …`).
            let at_elem = match &self.closure_elem_at {
                Some(at) => at.get(i).copied().unwrap_or(false),
                None => !elem_pinned,
            };
            if at_elem && matches!(ty, GoTy::Struct(_)) {
                if let Some(elem) = self.closure_elem.clone() {
                    ty = elem;
                    elem_pinned = true;
                }
            }
            // SOUND WIDENING: if the param's Go type is a struct that OMITS a field
            // the body actually reads on this param, widen to `any` (the access then
            // routes through `rt.Field`). This fires when an OPEN record row
            // (`{a, b | ρ}`, ρ unresolved) lowered to a lossy SUBSET struct — the
            // dropped tail held the read field. Example: a `List.find` predicate
            // `\e -> e.primary` over `List {email, verified | ρ}` where ρ should
            // carry `primary`; `goty` emitted `struct{Email; Verified}` and the body
            // reads `.Primary`. Emitting a field read on a struct that lacks the
            // field is a GUARANTEED `go build` failure, so widening here can never
            // regress a program that currently compiles.
            let widen_param =
                if let (Pattern::Var(pid), GoTy::Struct(sfields)) = (&self.body.pats[*p], &ty) {
                    let pid = *pid;
                    let present: HashSet<String> = sfields
                        .iter()
                        .map(|(n, _)| n.as_str().to_string())
                        .collect();
                    let mut read: HashSet<String> = HashSet::new();
                    self.fields_read_on_local(body, pid, &mut read);
                    let capf = |s: &str| -> String {
                        let mut ch = s.chars();
                        match ch.next() {
                            Some(c) => c.to_ascii_uppercase().to_string() + ch.as_str(),
                            None => String::new(),
                        }
                    };
                    // Widen when the body reads a field the subset struct lacks, OR
                    // when the param is the base of a record-UPDATE. An anonymous
                    // subset `struct{…}` cannot soundly carry `{ r | f = v }`: the
                    // update yields the FULL record, but a struct-typed slot drops
                    // the un-updated fields (physically), so a later consumer that
                    // reads them hits `reflect: struct{F} as struct{G}`. Widening to
                    // `any` routes the update through the reflective rt.RecordUpdate
                    // path, which preserves every field. The ROOT fix for the
                    // record-update-narrowing panic class (shop-app bug #2) —
                    // covers map-chains ([]any element), foldl accumulators, and any
                    // source whose concrete element type isn't recoverable. A param
                    // pinned to a concrete Named record is NOT a `struct{…}` here, so
                    // it keeps the fast typed path.
                    read.iter().any(|f| !present.contains(&capf(f)))
                    // Update-base widening ONLY when the param was NOT pinned to
                    // the source list's real element (`!elem_pinned`). A pinned
                    // subset struct IS the honest runtime element (a genuinely
                    // `[]struct{…}` list — 18-job-queue), so its update is
                    // already sound and staying typed avoids needless reflective
                    // coercions. An UN-pinned subset struct is the update-row
                    // narrowing artifact over an erased ([]any) element whose
                    // true value is a full record — THAT is the unsound case to
                    // widen (map-chains, caseD).
                    || (!elem_pinned && self.param_is_updated(body, pid))
                } else {
                    false
                };
            if widen_param {
                ty = GoTy::Any;
            }
            let name = match &self.body.pats[*p] {
                Pattern::Var(id) => {
                    let n = self.fresh_local_named(*id, None);
                    self.local_tys.insert(*id, ty.clone());
                    n
                }
                Pattern::Anything | Pattern::Unit => "_".to_string(),
                _ => {
                    // Destructured lambda param (`\(_, result) -> …`): bind a
                    // temp, then emit the inner bindings at the body head — the
                    // same shape as `bind_param` for top-level defs.
                    let n = self.fresh_temp();
                    let subj = GoExpr::new(GoExprKind::Ident(n.clone()), ty.clone());
                    let (_cond, binds) = self.pattern_test(&subj, &ty, *p);
                    // Discard every inner binder (`_ = v`): a lambda that
                    // ignores a destructured name (`\( j, s, a ) -> j`) must
                    // not trip Go's "declared and not used".
                    let discards = discard_binds(&binds);
                    destructure.extend(binds);
                    destructure.extend(discards);
                    n
                }
            };
            gparams.push(GoParam { name, ty });
        }
        // The element pin is consumed by THIS lambda's params only; a nested lambda
        // in the body is a different closure (its own combinator call sets its own
        // `closure_elem`). Clear so the body doesn't inherit this one.
        self.closure_elem = None;
        self.closure_elem_at = None;
        // Record-update-over-param narrowing fix (shop-app bug #2).
        // For `\r -> { r | f = v }` mapped over a typed list, the row-poly
        // solver (on the erased-`List.map` lowering path) leaves the update's
        // row OPEN and it reads back as the SUBSET of updated fields — so the
        // expected return `rt` is an anonymous `struct{ F }` that has PHYSICALLY
        // DROPPED the un-updated fields. A later `List.map` reading a different
        // field then invokes its closure on that subset struct → `reflect:
        // Call using struct{F} as struct{G}`. But the param `r` is pinned to
        // the list's element type (a concrete record), and updating a record
        // yields the SAME record — so the real result type is that full record.
        // Emit it: the lambda is boxed to `any` at the erased call site (no
        // caller signature to violate), and a downstream narrow consumer can
        // narrow FROM the full record, which the subset can't reconstruct.
        let rt = if rp_result {
            let colliding = |g: &GoTy, this: &Self| this.goty_collides(g);
            match &rt {
                g if colliding(g, self) => {
                    rp_changed = true;
                    GoTy::Any
                }
                GoTy::Tuple(xs) if xs.iter().any(|x| colliding(x, self)) => {
                    rp_changed = true;
                    GoTy::Tuple(
                        xs.iter()
                            .map(|x| {
                                if colliding(x, self) {
                                    GoTy::Any
                                } else {
                                    x.clone()
                                }
                            })
                            .collect(),
                    )
                }
                _ => rt,
            }
        } else {
            rt
        };
        let rt = if matches!(rt, GoTy::Struct(_)) {
            match &self.body.exprs[body] {
                Expr::Update { base, .. } => match &self.body.exprs[*base] {
                    // The update yields its base param's type. A concrete Named
                    // record → the full typed record. A param WIDENED to `any`
                    // (subset-struct base — see widen_param) → `any`, so the
                    // reflective rt.RecordUpdate result isn't re-narrowed to the
                    // dropping struct. Either way, never the narrow struct.
                    Expr::Var(Res::Local(pid)) => match self.local_tys.get(pid) {
                        Some(full @ GoTy::Named(_, _)) => full.clone(),
                        Some(GoTy::Any) => GoTy::Any,
                        _ => rt,
                    },
                    _ => rt,
                },
                _ => rt,
            }
        } else {
            rt
        };
        let b = match (&self.body.exprs[body], &rt) {
            (Expr::Tuple(elems), GoTy::Tuple(_)) if self.caf_lambda_ty.is_some() || rp_changed => {
                let elems = elems.clone();
                self.lower_tuple(&elems, &rt)
            }
            _ => self.lower_expr(body, &rt),
        };
        let mut stmts = destructure;
        stmts.push(GoStmt::Return(Some(b)));
        // A row-poly erasure changed the signature: the literal's type is its
        // own (erased) one, and the enclosing slot adapts to it. The same holds
        // for the update-base widening above: `\s -> { s | rank = n }` whose
        // param is an anonymous record struct is emitted `func(any) any` (the
        // param widened to `any`, the result following its base). Typing that
        // literal by `actual` (`func(struct{…}) struct{…}`) lied about it, so
        // the slot's adaptation was skipped and `go build` rejected the call
        // (`update : ({ name : String, rank : Int } -> { … }) -> Job -> Job`).
        // Record the emitted binder group, including any remaining function
        // result. The enclosing slot adapts it without merging source stages.
        let emitted = GoTy::Func(
            gparams.iter().map(|p| p.ty.clone()).collect(),
            Box::new(rt.clone()),
        );
        let lit_ty = emitted;
        GoExpr::new(GoExprKind::FuncLit(gparams, rt, stmts), lit_ty)
    }

    fn lower_case(&mut self, subject: ExprId, branches: &[CaseBranch], actual: &GoTy) -> GoExpr {
        let mut stmts: Vec<GoStmt> = Vec::new();
        self.emit_case(subject, branches, actual, false, &mut stmts);
        GoExpr::new(GoExprKind::Block(stmts), actual.clone())
    }

    /// Lower a `case` as statements pushed into `out`. `tail` = the case sits in
    /// the tail position of a TCO'd def: each branch body is walked by
    /// `lower_tail_stmts` (so a tail self-call becomes `continue`, and nested
    /// control-flow stays in statement form), and the subject binder gets a
    /// FRESH name so a sibling/nested case in the same flat loop scope does not
    /// redeclare `_subj`. In non-tail mode this is byte-identical to the prior
    /// `lower_case` (fixed `_subj` binder, branch bodies end in `return`).
    fn emit_case(
        &mut self,
        subject: ExprId,
        branches: &[CaseBranch],
        actual: &GoTy,
        tail: bool,
        out: &mut Vec<GoStmt>,
    ) {
        let branches = branches.to_vec();
        // In tail mode the case is emitted directly into the loop block (not a
        // scoping IIFE), so `_subj` would collide with a sibling / enclosing
        // case. Give each tail case its own subject binder.
        let subj_name = if tail {
            let n = format!("_subj{}", self.local_counter);
            self.local_counter += 1;
            n
        } else {
            "_subj".to_string()
        };
        let subj = self.lower_expr(subject, &GoTy::Any);
        // `_subj := subj` binds `_subj` to EXACTLY the lowered subject's Go type,
        // so that is the authoritative type for payload extraction — it can be
        // more concrete than the caller's recorded inference (a callee whose
        // recovered return is `SkyResult[E, []map]` while the call site inferred
        // `SkyResult[E, []any]`). Trusting the recorded type there mislabels the
        // `Ok rows` binder `[]any` and `return rows` skips its `[]map → []any`
        // coercion (example 17). Fall back to the recorded type only when the
        // lowered subject is itself `any`.
        let mut subj_ty = if subj.ty != GoTy::Any {
            subj.ty.clone()
        } else {
            self.expr_ty(subject)
        };
        // When the subject's Go type is `any` (a record field / FFI value the
        // per-def inference couldn't pin) but the branches match a USER ADT /
        // iota constructor, `_subj.Tag` / `_subj == Iota_Const` fail to compile
        // (`any` has no `.Tag`; `any == int` is a type mismatch). Coerce the
        // subject to the nominal the patterns imply so tag/equality tests type.
        let subj = if subj.ty == GoTy::Any && subj_ty != GoTy::Any {
            // The emitted subject VALUE is `any` (e.g. a call to a Sky helper
            // whose Go return erased to `any` because its body forwards a raw
            // FFI value) but caller-side inference pinned a concrete
            // `subj_ty` (`rt.SkyResult[…]` / a nominal ADT). `_subj.Tag` /
            // field reads are generated against `subj_ty`, so the bound `_subj`
            // must actually BE that type — coerce the `any` value up to it.
            // Common in FFI-heavy code where the callee's return stayed `any`
            // but the call expression's HM type is a Result/Maybe (doc 09).
            self.coerce_if_needed(subj, &subj_ty)
        } else if subj_ty == GoTy::Any {
            if let Some(nom) = self.pattern_nominal(&branches) {
                subj_ty = nom.clone();
                self.coerce_if_needed(subj, &nom)
            } else if let Some(cont) = self.pattern_container(&branches) {
                // Builtin container patterns (Ok/Err, Just/Nothing) on an
                // `any`-typed subject — e.g. a Sky function whose recovered
                // return stayed `any`, or an FFI value flowing into a `case`.
                // `_subj.Tag` / `.OkValue` need a concrete `rt.SkyResult` /
                // `rt.SkyMaybe`; coerce to the element-erased shape so the tag
                // + payload reads type-check. Element types stay `any`; each
                // arm's binder re-coerces to its own inferred type (2538).
                subj_ty = cont.clone();
                self.coerce_if_needed(subj, &cont)
            } else {
                subj
            }
        } else {
            subj
        };
        // Emit the branch bodies into a temp buffer first, so we can tell
        // whether they actually reference the subject binder before deciding how
        // to bind it.
        let subj_ref = GoExpr::new(GoExprKind::Ident(subj_name.clone()), subj_ty.clone());
        let mut body: Vec<GoStmt> = Vec::new();
        for br in &branches {
            self.lower_case_branch(&subj_ref, &subj_ty, br, actual, tail, &mut body);
        }
        // fallthrough guard (exhaustiveness should prevent reaching here).
        body.push(GoStmt::Expr(GoExpr::new(
            GoExprKind::Ident("panic(rt.Unreachable(\"case\"))".into()),
            GoTy::Unit,
        )));
        // Bind the subject with `:=` only when an arm actually reads it. A `case`
        // whose arms are ALL wildcards / unit (`case n of _ -> …`) never touches
        // `_subj`, and Go rejects an unused `:=` local — so valid Sky would emit
        // un-buildable Go (a `sky check ≢ go build` hole). Any other pattern —
        // a literal (`_subj == lit`), constructor (`_subj.Tag`), binder
        // (`x := _subj`), or destructure — reads it, so a mixed case still binds
        // as before and the corpus emission is byte-identical. When unread, fall
        // back to `_ = subj`: still evaluates the subject (side effects
        // preserved), declares nothing.
        let subj_read = !branches
            .iter()
            .all(|br| matches!(self.body.pats[br.pat], Pattern::Anything | Pattern::Unit));
        if subj_read {
            out.push(GoStmt::Short(subj_name, subj));
        } else {
            out.push(GoStmt::Discard(subj));
        }
        out.extend(body);
    }

    /// The nominal Go type implied by a case's branch patterns — the owning ADT
    /// / iota type of the first USER constructor pattern found. Builtin
    /// container patterns (Ok/Err/Just/Nothing/True/False) are skipped; they
    /// route through `rt.SkyResult` / `rt.SkyMaybe` / `bool`, not a bare nominal.
    fn pattern_nominal(&self, branches: &[CaseBranch]) -> Option<GoTy> {
        for br in branches {
            if let Pattern::Ctor { ctor, name, .. } = &self.body.pats[br.pat] {
                let cname = name.as_str();
                if matches!(cname, "Ok" | "Err" | "Just" | "Nothing" | "True" | "False") {
                    continue;
                }
                // Prefer the resolved ctor's own union (module-correct) over the
                // last-writer bare-name map — C3 cross-module collision fix.
                let ctor_ty = ctor.as_ref().map(|c| c.type_);
                if let Some((go_type, _kind)) = self.ctor_union_owner(ctor_ty, cname, &GoTy::Any) {
                    return Some(GoTy::Named(go_type, vec![]));
                }
            }
        }
        None
    }

    /// The builtin container Go type implied by a case's branch patterns when
    /// the subject is `any`: `rt.SkyResult[any, any]` for Ok/Err, `rt.SkyMaybe
    /// [any]` for Just/Nothing. Element types are erased to `any` — the exact
    /// element inference is unavailable when the subject itself lowered to
    /// `any`, and each arm's binder re-coerces to its own recorded type. Returns
    /// `None` when no container constructor appears (a user ADT / literal case,
    /// handled by `pattern_nominal`).
    fn pattern_container(&self, branches: &[CaseBranch]) -> Option<GoTy> {
        for br in branches {
            if let Pattern::Ctor { name, .. } = &self.body.pats[br.pat] {
                match name.as_str() {
                    "Ok" | "Err" => {
                        return Some(GoTy::Named(
                            "rt.SkyResult".into(),
                            vec![GoTy::Any, GoTy::Any],
                        ));
                    }
                    "Just" | "Nothing" => {
                        return Some(GoTy::Named("rt.SkyMaybe".into(), vec![GoTy::Any]));
                    }
                    _ => {}
                }
            }
        }
        None
    }

    fn lower_case_branch(
        &mut self,
        subj: &GoExpr,
        subj_ty: &GoTy,
        br: &CaseBranch,
        actual: &GoTy,
        tail: bool,
        out: &mut Vec<GoStmt>,
    ) {
        // Sealed-ADT top-level ctor pattern → idiomatic comma-ok type-switch case:
        //   `if _vN, _okN := _subj.(Union_Ctor_V); _okN { <typed .V{i} binds>; body }`
        // Typed dispatch — the variant struct binds once, field reads are direct
        // typed `_vN.V{i}` (no `rt.Coerce` on the payload).
        if let Pattern::Ctor { ctor, name, args } = &self.body.pats[br.pat] {
            let cname = name.as_str();
            let ctor_ty = ctor.as_ref().map(|c| c.type_);
            if !is_builtin_ctor(cname) {
                if let Some(union) = self.sealed_adt_union(ctor_ty, cname, subj_ty) {
                    let args = args.clone();
                    let vstruct_ty = GoTy::Named(format!("{union}_{cname}_V"), vec![]);
                    let binder_name = format!("_v{}", self.local_counter);
                    self.local_counter += 1;
                    let ok = format!("_ok{}", self.local_counter);
                    self.local_counter += 1;
                    let struct_val =
                        GoExpr::new(GoExprKind::Ident(binder_name.clone()), vstruct_ty.clone());
                    let (subcond, binds) =
                        self.adt_variant_binds(&struct_val, &union, cname, &args);
                    let binder = if binds.is_empty() && subcond.is_none() {
                        "_".to_string()
                    } else {
                        binder_name
                    };
                    let discards = discard_binds(&binds);
                    let mut then_inner: Vec<GoStmt> = Vec::new();
                    then_inner.extend(self.cov_arm_mark(br.pat));
                    then_inner.extend(binds);
                    then_inner.extend(discards);
                    if tail {
                        self.lower_tail_stmts(br.body, actual, &mut then_inner);
                    } else {
                        let body = self.lower_expr(br.body, actual);
                        then_inner.push(GoStmt::Return(Some(body)));
                    }
                    let then = match subcond {
                        Some(c) => vec![GoStmt::If(c, then_inner, vec![])],
                        None => then_inner,
                    };
                    out.push(GoStmt::IfTypeAssert {
                        binder,
                        ok,
                        subj: subj.clone(),
                        ty: vstruct_ty,
                        then,
                    });
                    return;
                }
            }
        }
        let (cond, binds) = self.pattern_test(subj, subj_ty, br.pat);
        // Discard every pattern-bound name (`_ = v`) so an arm that ignores its
        // binding (`Just _ -> …` bound as `v := _subj.JustValue`) does not trip
        // Go's "declared and not used". `_ = v` is always legal — harmless when
        // the var IS used. Mirrors the oracle's per-binding discard.
        let discards = discard_binds(&binds);
        let mut then: Vec<GoStmt> = Vec::new();
        then.extend(self.cov_arm_mark(br.pat));
        then.extend(binds);
        then.extend(discards);
        if tail {
            self.lower_tail_stmts(br.body, actual, &mut then);
        } else {
            let body = self.lower_expr(br.body, actual);
            then.push(GoStmt::Return(Some(body)));
        }
        match cond {
            Some(c) => out.push(GoStmt::If(c, then, vec![])),
            None => out.extend(then),
        }
    }

    /// Build a boolean test for a pattern against `subj`, plus the binding stmts
    /// that run when it matches. `None` cond = irrefutable (wildcard/var).
    fn pattern_test(
        &mut self,
        subj: &GoExpr,
        subj_ty: &GoTy,
        p: PatId,
    ) -> (Option<GoExpr>, Vec<GoStmt>) {
        match &self.body.pats[p] {
            Pattern::Anything | Pattern::Unit => (None, vec![]),
            Pattern::Var(id) => {
                let name = self.fresh_local_named(*id, None);
                // When the payload is extracted as `any` (a container of
                // `SkyResult[any,any]`/`SkyMaybe[any]` whose element inference
                // stayed flex) but the binder's OWN inferred type is concrete
                // (`Ok profile` used as `profile.Name` → `profile : Profile`),
                // coerce the extracted value to the binder's type so field /
                // ctor access type-checks. Narrowing-only: guarded on the
                // subject being `any`, so typed containers keep their exact
                // element type (and the coercion elides via `from == to`).
                let recorded = self.types.local_ref(*id).map(|r| self.goty_ref(r));
                let bound = match recorded {
                    Some(rt) if subj.ty == GoTy::Any && rt != GoTy::Any => {
                        self.coerce_if_needed(subj.clone(), &rt)
                    }
                    _ => subj.clone(),
                };
                // Register the bound var's REAL Go type, so a later reference
                // coerces to its use-slot rather than trusting the slot type.
                // Critical for cons tails bound from `rt.SkyTailSlice` (`[]any`)
                // that flow into a `[]T` param.
                self.local_tys.insert(*id, bound.ty.clone());
                (None, vec![GoStmt::Short(name, bound)])
            }
            Pattern::Int(n) => (
                Some(GoExpr::new(
                    GoExprKind::Binary(
                        GoBin::Eq,
                        Box::new(subj.clone()),
                        Box::new(GoExpr::new(GoExprKind::IntLit(*n), GoTy::Bare(Prim::Int))),
                    ),
                    GoTy::Bare(Prim::Bool),
                )),
                vec![],
            ),
            Pattern::Str(s) => (
                Some(GoExpr::new(
                    GoExprKind::Binary(
                        GoBin::Eq,
                        Box::new(subj.clone()),
                        Box::new(GoExpr::new(
                            GoExprKind::StrLit(s.to_string()),
                            GoTy::Bare(Prim::Str),
                        )),
                    ),
                    GoTy::Bare(Prim::Bool),
                )),
                vec![],
            ),
            Pattern::Bool(b) => (
                Some(GoExpr::new(
                    GoExprKind::Binary(
                        GoBin::Eq,
                        Box::new(subj.clone()),
                        Box::new(GoExpr::new(GoExprKind::BoolLit(*b), GoTy::Bare(Prim::Bool))),
                    ),
                    GoTy::Bare(Prim::Bool),
                )),
                vec![],
            ),
            Pattern::Ctor { ctor, name, args } => {
                let (ctor_ty, name, args) =
                    (ctor.as_ref().map(|c| c.type_), name.clone(), args.clone());
                // An ERASED subject (`any`: an ADT bag payload, an `any` list
                // element, an alias-wrapped payload) cannot have `.Tag` /
                // `.OkValue` / `.Fields[i]` read off it, nor stand as a Go
                // `bool`. Narrow it once to the ctor's own nominal first — the
                // same narrowing `ctor_pattern` / `bind_field_pat` /
                // `adt_variant_binds` apply to the payloads they extract (doc 14
                // R6), done HERE so every route into a ctor pattern gets it.
                let (subj, subj_ty) = self.narrow_ctor_subject(subj, subj_ty, p);
                self.ctor_pattern(&subj, &subj_ty, ctor_ty, name.as_str(), &args)
            }
            Pattern::Alias(inner, id) => {
                let (inner, id) = (*inner, *id);
                let name = self.fresh_local_named(id, None);
                // An `as` binding over an erased subject: narrow the subject to
                // the inner pattern's nominal (`(Ok req) as whole` →
                // `rt.SkyResult[any, any]`) so the inner test reads a typed
                // value, and bind the alias to that SAME narrowed value with its
                // real Go type registered — the `Pattern::Var` discipline. The
                // alias previously bound the raw `any` with no registered type,
                // and the inner ctor test read `.Tag` off `any` (`go build`
                // failed: `_subj.Fields[0].Tag undefined`).
                let (subj, subj_ty) = if *subj_ty == GoTy::Any {
                    match self.pattern_nominal_ty(&self.body.pats[inner]) {
                        Some(to) if to != GoTy::Any => {
                            let e = narrow_erased(subj.clone(), &to);
                            (e, to)
                        }
                        _ => (subj.clone(), subj_ty.clone()),
                    }
                } else {
                    (subj.clone(), subj_ty.clone())
                };
                let (c, mut binds) = self.pattern_test(&subj, &subj_ty, inner);
                self.local_tys.insert(id, subj.ty.clone());
                binds.insert(0, GoStmt::Short(name, subj));
                (c, binds)
            }
            Pattern::Cons(h, t) => {
                let (h, t) = (*h, *t);
                let elem = subj_ty.elem_ty();
                let (len_fn, elem_fn, tail_fn, head_ty, tail_ty) = destructure_ops(subj);
                // guard: at least one element.
                let cond = GoExpr::new(
                    GoExprKind::Binary(
                        GoBin::Ge,
                        Box::new(call_rt(len_fn, vec![subj.clone()], GoTy::Bare(Prim::Int))),
                        Box::new(int_lit(1)),
                    ),
                    GoTy::Bare(Prim::Bool),
                );
                let head_raw = call_rt(elem_fn, vec![subj.clone(), int_lit(0)], head_ty);
                let head = self.coerce_if_needed(head_raw, &elem);
                // The tail keeps the subject's own element type, so a use in a
                // `[]T` slot needs no narrowing. On the untyped path it is
                // `[]any` and a `[]T` slot narrows it via `rt.AsListT`.
                let tail = call_rt(tail_fn, vec![subj.clone()], tail_ty);
                let (ch, mut binds) = self.pattern_test(&head, &elem, h);
                let (ct, tb) = self.pattern_test(&tail, subj_ty, t);
                binds.extend(tb);
                (and_opt(Some(cond), and_opt(ch, ct)), binds)
            }
            Pattern::List(pats) => {
                let pats = pats.clone();
                let elem = subj_ty.elem_ty();
                let (len_fn, elem_fn, _, head_ty, _) = destructure_ops(subj);
                // guard: exact length match.
                let mut cond = Some(GoExpr::new(
                    GoExprKind::Binary(
                        GoBin::Eq,
                        Box::new(call_rt(len_fn, vec![subj.clone()], GoTy::Bare(Prim::Int))),
                        Box::new(int_lit(pats.len() as i64)),
                    ),
                    GoTy::Bare(Prim::Bool),
                ));
                let mut binds = Vec::new();
                for (i, sp) in pats.iter().enumerate() {
                    let raw = call_rt(
                        elem_fn,
                        vec![subj.clone(), int_lit(i as i64)],
                        head_ty.clone(),
                    );
                    let el = self.coerce_if_needed(raw, &elem);
                    let (c, b) = self.pattern_test(&el, &elem, *sp);
                    cond = and_opt(cond, c);
                    binds.extend(b);
                }
                (cond, binds)
            }
            Pattern::Tuple(pats) => {
                let pats = pats.clone();
                let mut cond = None;
                let mut binds = Vec::new();
                // A CONCRETE tuple subject (`rt.T2[float64, int]` / the slice-backed
                // `rt.SkyTupleN`) reads elements by direct field access. An `any`
                // subject — a HOF-erased callback param (foldr's `func(any,any)any`),
                // a let/case-bound erased value, `fst`/`snd` of an erased pair — has
                // NO `.V{i}` field (`_t0.V0 undefined`, #170). Reading it reflectively
                // via `rt.TupleField` (returns `any`, shape-erased across every tuple
                // instantiation) is the robust route the sibling `Cons`/`List` arms
                // and `fst`/`snd` already take; coercing the whole subject to a
                // reconstructed generic instantiation is fragile (Go generics are
                // invariant). Element types then come from each binder's own inferred
                // type, not the erased subject.
                match subj_ty {
                    GoTy::Tuple(ts) => {
                        let elem_tys = ts.clone();
                        let slice_backed = pats.len() >= 10;
                        for (i, sp) in pats.iter().enumerate() {
                            let ety = elem_tys.get(i).cloned().unwrap_or(GoTy::Any);
                            // Arity 2..9 read `.V{i}` on `rt.T{n}`; arity ≥10 read
                            // `.Vs[i]` on the slice-backed `rt.SkyTupleN`. On a TYPED
                            // tuple the field is already concrete, so
                            // `coerce_if_needed(ety, ety)` elides the redundant narrow.
                            let raw = if slice_backed {
                                let vs = GoExpr::new(
                                    GoExprKind::Selector(Box::new(subj.clone()), "Vs".to_string()),
                                    GoTy::Any,
                                );
                                GoExpr::new(
                                    GoExprKind::Index(
                                        Box::new(vs),
                                        Box::new(GoExpr::new(
                                            GoExprKind::IntLit(i as i64),
                                            GoTy::Bare(Prim::Int),
                                        )),
                                    ),
                                    GoTy::Any,
                                )
                            } else {
                                GoExpr::new(
                                    GoExprKind::Selector(Box::new(subj.clone()), format!("V{i}")),
                                    ety.clone(),
                                )
                            };
                            let field = self.coerce_if_needed(raw, &ety);
                            let (c, b) = self.pattern_test(&field, &ety, *sp);
                            cond = and_opt(cond, c);
                            binds.extend(b);
                        }
                    }
                    _ => {
                        // `any` subject → reflective per-element read + coerce to the
                        // binder's own inferred Go type (so a bound var carries its
                        // real type for a nested `case` / downstream typed use).
                        for (i, sp) in pats.iter().enumerate() {
                            let ety = self.pattern_binder_goty(*sp).unwrap_or(GoTy::Any);
                            let raw = call_rt(
                                "rt.TupleField",
                                vec![subj.clone(), int_lit(i as i64)],
                                GoTy::Any,
                            );
                            let field = self.coerce_if_needed(raw, &ety);
                            let (c, b) = self.pattern_test(&field, &ety, *sp);
                            cond = and_opt(cond, c);
                            binds.extend(b);
                        }
                    }
                }
                (cond, binds)
            }
            Pattern::Record(fields) => {
                let fields = fields.clone();
                // field Go-types from the nominal `_R` struct when known, at
                // the SUBJECT'S instantiation (`Facts_R[T1]` in a generic def):
                // the binder `x := v.F` has the struct's field type there, so
                // typing it with the variables erased hid a widening from the
                // B3 check (v0.34.0, #229; see `Expr::Access`).
                let field_tys: HashMap<String, GoTy> = match subj_ty {
                    GoTy::Named(gn, args) => {
                        let inst: HashMap<Name, GoTy> = if args.is_empty() {
                            HashMap::new()
                        } else {
                            self.env
                                .record_params
                                .get(gn)
                                .map(|ps| ps.iter().cloned().zip(args.iter().cloned()).collect())
                                .unwrap_or_default()
                        };
                        self.record_fields
                            .get(gn)
                            .map(|fs| {
                                fs.iter()
                                    .map(|(cap, t)| {
                                        let gt = if inst.is_empty() {
                                            sky_ty_to_go_in(t, self.env, Some(&self.cur_module))
                                        } else {
                                            sky_ty_to_go_params(
                                                t,
                                                self.env,
                                                Some(&self.cur_module),
                                                &inst,
                                            )
                                        };
                                        (cap.clone(), gt)
                                    })
                                    .collect()
                            })
                            .unwrap_or_default()
                    }
                    _ => HashMap::new(),
                };
                // The binders' types name Go types (an instantiated record
                // alias among them): register them, as `Expr::Access` does.
                let used: Vec<GoTy> = field_tys.values().cloned().collect();
                self.register_used(&used);
                // An `any` subject (a generic ADT payload extracted as `any`:
                // `Full { x, y }` where `Box a`'s payload erased) has no `.Cap`
                // field — `_v.X undefined`. Read fields reflectively via `rt.Field`
                // (the same route `Expr::Access` takes on an `any` record) and
                // coerce to the binder's own inferred type. Mirrors the reflective
                // Tuple/Cons/List arms. A concrete Named / Struct subject keeps
                // direct field access (fast path, byte-identical).
                let reflective = matches!(subj_ty, GoTy::Any);
                let mut binds = Vec::new();
                for (fname, lid) in &fields {
                    let cap = capitalize(fname.as_str());
                    let fty = if reflective {
                        self.local_ty(*lid)
                    } else {
                        field_tys.get(&cap).cloned().unwrap_or(GoTy::Any)
                    };
                    let name = self.fresh_local_named(*lid, Some(fname.as_str()));
                    self.local_tys.insert(*lid, fty.clone());
                    let read = if reflective {
                        let cap_lit = GoExpr::new(GoExprKind::StrLit(cap), GoTy::Bare(Prim::Str));
                        let raw = call_rt("rt.Field", vec![subj.clone(), cap_lit], GoTy::Any);
                        self.coerce_if_needed(raw, &fty)
                    } else {
                        GoExpr::new(
                            GoExprKind::Selector(Box::new(subj.clone()), cap),
                            fty.clone(),
                        )
                    };
                    binds.push(GoStmt::Short(name, read));
                }
                (None, binds)
            }
            Pattern::Chr(s) => (
                Some(GoExpr::new(
                    GoExprKind::Binary(GoBin::Eq, Box::new(subj.clone()), Box::new(rune_lit(s))),
                    GoTy::Bare(Prim::Bool),
                )),
                vec![],
            ),
            Pattern::Float(_) | Pattern::Error => {
                self.warn("unsupported pattern in case — treated as wildcard".into());
                (None, vec![])
            }
        }
    }

    fn ctor_pattern(
        &mut self,
        subj: &GoExpr,
        _subj_ty: &GoTy,
        ctor_ty: Option<DefId>,
        cname: &str,
        args: &[PatId],
    ) -> (Option<GoExpr>, Vec<GoStmt>) {
        let args = args.to_vec();
        // Payload types from the container's Go type (rt.SkyResult[E,A] etc.).
        let (a_ty, e_ty) = match _subj_ty {
            GoTy::Named(n, ts) if n == "rt.SkyResult" && ts.len() == 2 => {
                (ts[1].clone(), ts[0].clone())
            }
            GoTy::Named(n, ts) if n == "rt.SkyMaybe" && ts.len() == 1 => (ts[0].clone(), GoTy::Any),
            _ => (GoTy::Any, GoTy::Any),
        };
        match cname {
            "Ok" | "Just" => {
                let field = if cname == "Ok" {
                    "OkValue"
                } else {
                    "JustValue"
                };
                let (subc, binds) = self.bind_field_pat(subj, &args, field, &a_ty);
                (and_opt(Some(tag_eq(subj, 0)), subc), binds)
            }
            "Err" => {
                let (subc, binds) = self.bind_field_pat(subj, &args, "ErrValue", &e_ty);
                (and_opt(Some(tag_eq(subj, 1)), subc), binds)
            }
            "Nothing" => (Some(tag_eq(subj, 1)), vec![]),
            "True" => (Some(subj.clone()), vec![]),
            "False" => (
                Some(GoExpr::new(
                    GoExprKind::Binary(
                        GoBin::Eq,
                        Box::new(subj.clone()),
                        Box::new(GoExpr::new(
                            GoExprKind::BoolLit(false),
                            GoTy::Bare(Prim::Bool),
                        )),
                    ),
                    GoTy::Bare(Prim::Bool),
                )),
                vec![],
            ),
            _ => {
                // Disambiguate the owning union: prefer the resolved ctor's own
                // union (module-correct — closes the cross-module same-named-ctor
                // collision C3), then the subject's pinned nominal, then the
                // bare-name `ctor_owner` map (which collides for a ctor name
                // shared across two unions — `AlignLeft`, or `Leaf` in two
                // modules' `type Prim`).
                let owner: Option<(String, NominalKind)> =
                    self.ctor_union_owner(ctor_ty, cname, _subj_ty);
                if let Some((go, NominalKind::Iota)) = &owner {
                    // A subject typed as the enum compares with `==`. A subject
                    // that is `any` (a payload in the ADT bag, a runtime-built
                    // value) may hold the enum's named int or a plain `int`
                    // ordinal: `any == Named_Const` would be false for the
                    // latter, so the tag test goes through `rt.EnumTagIs`, which
                    // compares by kind (not a coerce, not a narrowing).
                    let typed = matches!(&subj.ty, GoTy::Named(n, a) if n == go && a.is_empty());
                    let cond = if typed {
                        GoExpr::new(
                            GoExprKind::Binary(
                                GoBin::Eq,
                                Box::new(subj.clone()),
                                Box::new(GoExpr::new(
                                    GoExprKind::Ident(format!("{go}_{cname}")),
                                    GoTy::Any,
                                )),
                            ),
                            GoTy::Bare(Prim::Bool),
                        )
                    } else {
                        let tag = self.union_ctor_tag(go, cname);
                        call_rt(
                            "rt.EnumTagIs",
                            vec![subj.clone(), int_lit(tag as i64)],
                            GoTy::Bare(Prim::Bool),
                        )
                    };
                    return (Some(cond), vec![]);
                }
                // Sealed-ADT NESTED ctor pattern (`SendMessage (Inner x)` reached
                // via recursion). Tag test via `rt.EnumTagIs` (works whether `subj`
                // is the sealed interface or `any`; NOT a coerce) short-circuits the
                // typed `subj.(Union_Ctor_V).V{i}` field reads — so those reads are
                // only evaluated when the tag matched.
                if let Some((go, NominalKind::Adt)) = &owner {
                    if self.sealed_unions.contains(go) {
                        let tag = self.union_ctor_tag(go, cname);
                        let tag_cond = call_rt(
                            "rt.EnumTagIs",
                            vec![subj.clone(), int_lit(tag as i64)],
                            GoTy::Bare(Prim::Bool),
                        );
                        let vstruct_ty = GoTy::Named(format!("{go}_{cname}_V"), vec![]);
                        let struct_val = GoExpr::new(
                            GoExprKind::TypeAssert(Box::new(subj.clone()), vstruct_ty.clone()),
                            vstruct_ty,
                        );
                        let (subcond, binds) =
                            self.adt_variant_binds(&struct_val, go, cname, &args);
                        return (and_opt(Some(tag_cond), subcond), binds);
                    }
                }
                // Non-sealed ADT bag: match by declaration-order tag; bind
                // Fields[i]. Prefer the resolved-union tag, then the
                // subject-pinned tag, then the bare-name map.
                let tag = match &owner {
                    Some((go, _)) => self.union_ctor_tag(go, cname),
                    None => match _subj_ty {
                        GoTy::Named(gt, _) => self
                            .ctor_in_union
                            .get(&(gt.clone(), cname.to_string()))
                            .map(|(_, t)| *t)
                            .or_else(|| self.ctor_tag.get(cname).copied())
                            .unwrap_or(0),
                        _ => self.ctor_tag.get(cname).copied().unwrap_or(0),
                    },
                };
                let mut cond = Some(tag_eq(subj, tag));
                let mut binds = Vec::new();
                for (i, a) in args.iter().enumerate() {
                    // Field i's target type: a bound var carries its own type; a
                    // nested pattern narrows through `any`.
                    let vty = match &self.body.pats[*a] {
                        Pattern::Var(id) => self.local_ty(*id),
                        // A nested ctor pattern (`SendMessage (Ok result)`)
                        // needs its payload field coerced from `any` to the
                        // sub-pattern's own ADT type, else the recursive
                        // `_subj.Fields[i].Tag` reads `.Tag` off `any` (27/28).
                        // An `as` binding over one (`Wrap ((Ok req) as whole)`,
                        // the form the Sky.Spa split writes for a server arm)
                        // narrows the same way — `pattern_nominal_ty` sees
                        // through the alias.
                        p @ (Pattern::Ctor { .. }
                        | Pattern::Tuple(_)
                        | Pattern::Record(_)
                        | Pattern::Alias(..)) => self.pattern_nominal_ty(p).unwrap_or(GoTy::Any),
                        _ => GoTy::Any,
                    };
                    let field = GoExpr::new(
                        GoExprKind::Index(
                            Box::new(GoExpr::new(
                                GoExprKind::Selector(Box::new(subj.clone()), "Fields".into()),
                                GoTy::Slice(Box::new(GoTy::Any)),
                            )),
                            Box::new(GoExpr::new(
                                GoExprKind::IntLit(i as i64),
                                GoTy::Bare(Prim::Int),
                            )),
                        ),
                        GoTy::Any,
                    );
                    // Fields[i] is `any`; narrow to the sub-pattern's type.
                    let elem = if vty == GoTy::Any {
                        field
                    } else {
                        GoExpr::new(
                            GoExprKind::Coerce {
                                inner: Box::new(field),
                                from: GoTy::Any,
                                to: vty.clone(),
                                reason: CoerceReason::GenericErase,
                            },
                            vty.clone(),
                        )
                    };
                    // Recurse so nested patterns (`Wrap (Just x)`, literal payload
                    // matches) contribute their own guard + bindings, not just a
                    // bare Var.
                    let (c, b) = self.pattern_test(&elem, &vty, *a);
                    cond = and_opt(cond, c);
                    binds.extend(b);
                }
                (cond, binds)
            }
        }
    }

    /// Resolve the owning union of `cname` (disambiguated by `subj_ty`'s pinned
    /// nominal, as elsewhere) and return its Go name IFF it is a sealed-interface
    /// ADT union — else `None`. Used to route a ctor pattern to typed variant
    /// dispatch instead of the `rt.SkyADT` bag.
    fn sealed_adt_union(
        &self,
        ctor_ty: Option<DefId>,
        cname: &str,
        subj_ty: &GoTy,
    ) -> Option<String> {
        match self.ctor_union_owner(ctor_ty, cname, subj_ty) {
            Some((go, NominalKind::Adt)) if self.sealed_unions.contains(&go) => Some(go),
            _ => None,
        }
    }

    /// Given `struct_val` — a Go expression of a sealed-ADT variant struct type
    /// (`Union_Ctor_V`) — build the field bindings + nested sub-condition for its
    /// argument patterns. Each field reads directly as the declared typed
    /// `struct_val.V{i}` (no `rt.Coerce`); nested sub-patterns recurse.
    fn adt_variant_binds(
        &mut self,
        struct_val: &GoExpr,
        union: &str,
        ctor: &str,
        args: &[PatId],
    ) -> (Option<GoExpr>, Vec<GoStmt>) {
        let ftys = self
            .ctor_field_gotys
            .get(&(union.to_string(), ctor.to_string()))
            .cloned()
            .unwrap_or_default();
        let mut cond: Option<GoExpr> = None;
        let mut binds: Vec<GoStmt> = Vec::new();
        for (i, a) in args.iter().enumerate() {
            let fty = ftys.get(i).cloned().unwrap_or(GoTy::Any);
            // #172: when the field is `any` (an element-erased ADT payload —
            // e.g. `Loaded a` where `a` erased to `any`) but the sub-pattern is
            // itself a container / ADT / tuple (`Loaded (Just x)`,
            // `Wrap (Ok v)`), narrow the extracted `.V{i}` to the sub-pattern's
            // nominal so the recursive `pattern_test` reads `.Tag` / `.V{j}` off
            // a concrete struct rather than off `any` (which emits
            // `_v.V0.Tag undefined` in Go). Mirrors `bind_field_pat`.
            let sub_ty = if fty == GoTy::Any {
                self.pattern_nominal_ty(&self.body.pats[*a])
                    .unwrap_or(GoTy::Any)
            } else {
                fty.clone()
            };
            // When the field's declared Go type is known (not `any`), the
            // selector already HAS that type: the variant struct is typed
            // (`type Main_Msg_Tick_V struct { V0 int }`) and `struct_val` is the
            // asserted variant. Read it directly. Wrapping it in an `any -> T`
            // Coerce boxed a typed field and asserted it straight back
            // (`rt.AsInt(_v0.V0)`): doc 14 R6 on a sealed app ADT, closed by
            // §5.2, as both shapes are known here and equal (§1). Same rule as
            // `bind_field_pat` (R8). Only an `any` field narrows, to the
            // sub-pattern's nominal.
            let field = if sub_ty == GoTy::Any || fty != GoTy::Any {
                GoExpr::new(
                    GoExprKind::Selector(Box::new(struct_val.clone()), format!("V{i}")),
                    fty.clone(),
                )
            } else {
                let raw = GoExpr::new(
                    GoExprKind::Selector(Box::new(struct_val.clone()), format!("V{i}")),
                    GoTy::Any,
                );
                GoExpr::new(
                    GoExprKind::Coerce {
                        inner: Box::new(raw),
                        from: GoTy::Any,
                        to: sub_ty.clone(),
                        reason: CoerceReason::GenericErase,
                    },
                    sub_ty.clone(),
                )
            };
            let (c, b) = self.pattern_test(&field, &sub_ty, *a);
            cond = and_opt(cond, c);
            binds.extend(b);
        }
        (cond, binds)
    }

    /// Narrow an ERASED (`any`) subject of ctor pattern `p` to the ctor's own
    /// nominal when the ctor test reads structure off it: `.Tag` / `.OkValue` /
    /// `.JustValue` / `.ErrValue` (Result, Maybe), `.Tag` / `.Fields[i]` (a
    /// non-sealed ADT bag) or the Go `bool` itself (`True` / `False`). A sealed
    /// ADT (`rt.EnumTagIs` + a type assertion) and an iota enum (`==` against a
    /// constant) already work on `any`, so they keep the subject as it is. A
    /// typed subject is returned unchanged. Doc 14 §1: the ctor head names the
    /// nominal at emit time, so this is the closeable R6 narrowing, stamped
    /// `GenericErase` like the payload narrowings in `ctor_pattern`.
    fn narrow_ctor_subject(&self, subj: &GoExpr, subj_ty: &GoTy, p: PatId) -> (GoExpr, GoTy) {
        if *subj_ty != GoTy::Any {
            return (subj.clone(), subj_ty.clone());
        }
        let Pattern::Ctor { ctor, name, .. } = &self.body.pats[p] else {
            return (subj.clone(), subj_ty.clone());
        };
        let needs = match name.as_str() {
            "Ok" | "Err" | "Just" | "Nothing" | "True" | "False" => true,
            other => matches!(
                self.ctor_union_owner(ctor.as_ref().map(|c| c.type_), other, &GoTy::Any),
                Some((go, NominalKind::Adt)) if !self.sealed_unions.contains(&go)
            ),
        };
        if !needs {
            return (subj.clone(), subj_ty.clone());
        }
        match self.pattern_nominal_ty(&self.body.pats[p]) {
            Some(to) if to != GoTy::Any => (narrow_erased(subj.clone(), &to), to),
            _ => (subj.clone(), subj_ty.clone()),
        }
    }

    /// The nominal Go type a (sub-)pattern matches against, derived structurally
    /// from its ctor head — so a payload extracted as `any` can be narrowed
    /// before the recursive `pattern_test` reads `.Tag` / `.V{i}` off it.
    fn pattern_nominal_ty(&self, p: &Pattern) -> Option<GoTy> {
        match p {
            // `(Ok req) as whole` matches what its inner pattern matches.
            Pattern::Alias(inner, _) => self.pattern_nominal_ty(&self.body.pats[*inner]),
            Pattern::Ctor { ctor, name, .. } => match name.as_str() {
                "Ok" | "Err" => Some(GoTy::Named(
                    "rt.SkyResult".into(),
                    vec![GoTy::Any, GoTy::Any],
                )),
                "Just" | "Nothing" => Some(GoTy::Named("rt.SkyMaybe".into(), vec![GoTy::Any])),
                "True" | "False" => Some(GoTy::Bare(Prim::Bool)),
                // Prefer the resolved ctor's own union (module-correct — C3)
                // over the last-writer bare-name map.
                other => self
                    .ctor_union_owner(ctor.as_ref().map(|c| c.type_), other, &GoTy::Any)
                    .map(|(go, _)| GoTy::Named(go, Vec::new())),
            },
            Pattern::Tuple(pats) => {
                let elems = pats
                    .iter()
                    .map(|sp| {
                        self.pattern_nominal_ty(&self.body.pats[*sp])
                            .unwrap_or(GoTy::Any)
                    })
                    .collect();
                Some(GoTy::Tuple(elems))
            }
            _ => None,
        }
    }

    /// Extract a container payload field (`OkValue`/`JustValue`/`ErrValue`) and
    /// match the sub-pattern against it, recursing so nested patterns
    /// (`Ok (Just user)`, `Err (Custom msg)`) contribute their own guard +
    /// bindings rather than being silently dropped.
    fn bind_field_pat(
        &mut self,
        subj: &GoExpr,
        args: &[PatId],
        field: &str,
        ty: &GoTy,
    ) -> (Option<GoExpr>, Vec<GoStmt>) {
        if let Some(a) = args.first() {
            // The payload's declared type. When it is `any` (element-erased
            // container, `rt.SkyResult[E, any]`) but the sub-pattern is itself a
            // container / ADT (`Ok (Just x)`, `Ok (Custom e)`), narrow the
            // extracted `.OkValue` to the sub-pattern's nominal so the recursive
            // `pattern_test` reads `.Tag` off a concrete `rt.SkyMaybe` / ADT
            // rather than off `any`. Mirrors the sealed-ADT `Fields[i]` arm.
            //
            // When the payload's type is NOT `any`, the selector already has
            // that Go type: every caller binds `subj` at its exact Go type
            // (`_subj := …` in `lower_case`, a typed param, a typed temp), so
            // `_subj.ErrValue` of an `rt.SkyResult[E, A]` IS an `E`. Read it
            // directly. Wrapping it in an `any → E` Coerce boxed a typed value
            // and asserted it straight back (`rt.Coerce[Sky_Core_Error_Error]
            // (_subj.ErrValue)`, `rt.AsInt(_subj.OkValue)`) — doc 14 R8,
            // closed by §5.2: both shapes are known here and equal (§1).
            let sub_ty = if *ty == GoTy::Any {
                self.pattern_nominal_ty(&self.body.pats[*a])
                    .unwrap_or(GoTy::Any)
            } else {
                ty.clone()
            };
            let raw = GoExpr::new(
                GoExprKind::Selector(Box::new(subj.clone()), field.into()),
                GoTy::Any,
            );
            let field_expr = if sub_ty == GoTy::Any || *ty != GoTy::Any {
                GoExpr::new(
                    GoExprKind::Selector(Box::new(subj.clone()), field.into()),
                    ty.clone(),
                )
            } else {
                GoExpr::new(
                    GoExprKind::Coerce {
                        inner: Box::new(raw),
                        from: GoTy::Any,
                        to: sub_ty.clone(),
                        reason: CoerceReason::GenericErase,
                    },
                    sub_ty.clone(),
                )
            };
            return self.pattern_test(&field_expr, &sub_ty, *a);
        }
        (None, vec![])
    }
}

fn int_lit(n: i64) -> GoExpr {
    GoExpr::new(GoExprKind::IntLit(n), GoTy::Bare(Prim::Int))
}

/// Is Go type name `n` a nominal record that is NOT the app's TEA Model? (See
/// `row_poly_positions`: an open row that lowered to such a record resolved to
/// it by field name alone.)
fn goty_names_non_model_record(n: &str, record_fields: &RecordFields<'_>, env: &TypeEnv) -> bool {
    record_fields.contains_key(n) && env.model.as_ref().map(|(_, m)| m.as_str()) != Some(n)
}

/// The top-level record extension-variable NAME of an inferred type, if it is an
/// open record. Read-back names row vars by union-find id, so a name that recurs
/// across positions is literally the SAME row var.
fn record_ext_name(ty: Option<&Ty>) -> Option<&Name> {
    match ty {
        Some(Ty::Record(_, Some(name))) => Some(name),
        _ => None,
    }
}

/// The open-record extension-var names a RESULT position carries: the record
/// itself when the result is an open record, or each open record that is a
/// DIRECT element of a result tuple — the TEA `( { model | f = … }, Cmd.none )`
/// shape. A row var that flows from a parameter into a tuple-wrapped result is
/// just as row-polymorphic as one returned bare.
fn result_ext_names(ty: Option<&Ty>) -> Vec<&Name> {
    match ty {
        Some(Ty::Record(_, Some(name))) => vec![name],
        Some(Ty::Tuple(xs)) => xs.iter().filter_map(|x| record_ext_name(Some(x))).collect(),
        _ => Vec::new(),
    }
}

/// The erased function type of a zero-param def whose value is a LAMBDA that is
/// row-polymorphic (`onRequest = \req model -> ( { model | f = … }, Cmd.none )`):
/// the lambda's own type with every row-poly param — and the result, when it
/// carries the shared row — replaced by `any`. `None` when the def is not such
/// a lambda or nothing is row-polymorphic, so every other CAF is unchanged.
///
/// Why: a generalised lambda keeps its record param OPEN (`{ ρ | f }`). Without
/// this, the open row resolved by field NAME to whichever nominal record has
/// exactly those fields (a one-field `{ f }` response record the split
/// generates, a user alias), and the Model passed in was coerced DOWN to it —
/// every other field silently reset to its zero value. The equivalent
/// top-level `f req model = …` is already erased by `row_poly_flags`; this makes
/// the eta-expanded lambda form lower the same way, and `lower_local_fn`
/// (via `local_fn_row_poly`) emits the matching `func(any, any) any` literal.
fn caf_lambda_row_poly_ty(body: &Body, types: &BodyTypes) -> Option<Ty> {
    if !body.params.is_empty() {
        return None;
    }
    let root = body.root?;
    let Expr::Lambda { params, .. } = &body.exprs[root] else {
        return None;
    };
    let fun = &types.result()?;
    let mut ps: Vec<Ty> = Vec::new();
    let mut cur = fun;
    while let Ty::Fun(a, b) = cur {
        if ps.len() == params.len() {
            break;
        }
        ps.push((**a).clone());
        cur = b;
    }
    if ps.len() != params.len() {
        return None;
    }
    let ret = cur.clone();
    use std::collections::HashMap as Hm;
    let mut counts: Hm<Name, u32> = Hm::new();
    for t in &ps {
        if let Some(n) = record_ext_name(Some(t)) {
            *counts.entry(n.clone()).or_insert(0) += 1;
        }
    }
    for n in result_ext_names(Some(&ret)) {
        *counts.entry(n.clone()).or_insert(0) += 1;
    }
    let shared = |n: &Name| counts.get(n).copied().unwrap_or(0) >= 2;
    let any = || Ty::Var(Name::new("any"));
    let mut changed = false;
    let ps: Vec<Ty> = ps
        .into_iter()
        .map(|t| {
            if record_ext_name(Some(&t)).is_some_and(shared) {
                changed = true;
                any()
            } else {
                t
            }
        })
        .collect();
    // The result: an open record carrying the shared row → `any`; a tuple keeps
    // its shape with each such record ELEMENT erased (`rt.T2[any, Cmd]`), so the
    // `( { model | … }, cmd )` literal is built without narrowing its record.
    let ret = match ret.into_tuple() {
        Ok(xs) => Ty::Tuple(
            xs.into_iter()
                .map(|x| {
                    if record_ext_name(Some(&x)).is_some_and(shared) {
                        changed = true;
                        any()
                    } else {
                        x
                    }
                })
                .collect(),
        ),
        Err(r) if record_ext_name(Some(&r)).is_some_and(shared) => {
            changed = true;
            any()
        }
        Err(r) => r,
    };
    if !changed {
        return None;
    }
    Some(
        ps.into_iter()
            .rev()
            .fold(ret, |acc, p| Ty::Fun(Box::new(p), Box::new(acc))),
    )
}

/// Row-polymorphism flags for a def: `(per-param, result)`. A position is
/// row-polymorphic when its inferred type is an OPEN record whose extension-var
/// name is SHARED with another param/result position (count ≥ 2) — i.e. the row
/// variable flows between the parameter and the result, as in
/// `bump r = { r | age = r.age + 1 }` : `{age|ρ} -> {age|ρ}`. Those positions
/// must lower to `any` (reflective `rt.Field`/`rt.RecordUpdate`) instead of a
/// closed Go struct, otherwise a caller's wider record has its extra fields
/// coerced away (the row-poly result-access bug). Single-occurrence open rows
/// (subset-of-nominal params, locally-consumed records) are NOT row-poly and
/// keep their concrete struct — baseline-identical.
/// The owned form, the test oracle of `retained_types::row_poly_flags_ref`.
#[cfg(test)]
fn row_poly_flags(
    body: &Body,
    types: &BodyTypes,
    collides: &dyn Fn(&Ty) -> bool,
) -> (Vec<bool>, bool) {
    let param_tys: Vec<Option<Ty>> = body
        .params
        .iter()
        .map(|p| match &body.pats[*p] {
            Pattern::Var(id) => types.local(*id),
            _ => None,
        })
        .collect();
    row_poly_positions(&param_tys, types.result().as_ref(), collides)
}

/// The shared core of [`row_poly_flags`] / `local_fn_row_poly`: `(per-param,
/// result)` row-polymorphism flags over explicit param + result types.
///
/// * The ORIGINAL rule (unchanged): a param or a bare-record result whose open
///   row var is shared with another param / the bare-record result.
/// * The TUPLE rule: a row var that flows from a param into a record that is a
///   DIRECT element of a tuple result (the TEA `( { model | f = … }, cmd )`
///   shape) is just as row-polymorphic. It flags a position ONLY when that
///   position's Go type is a nominal record it merely COLLIDES with by field
///   name (`collides`) — the one case that coerced the caller's wider record
///   DOWN and silently reset its other fields. A position that resolves to the
///   app's Model, or already erases to `any`, keeps its Go type, so every
///   program that was already correct lowers byte-for-byte as before.
/// The owned form, the test oracle of `retained_types::row_poly_flags_ref`.
#[cfg(test)]
fn row_poly_positions(
    param_tys: &[Option<Ty>],
    result: Option<&Ty>,
    collides: &dyn Fn(&Ty) -> bool,
) -> (Vec<bool>, bool) {
    use std::collections::HashMap as Hm;
    let mut old_counts: Hm<Name, u32> = Hm::new();
    for t in param_tys
        .iter()
        .map(|t| t.as_ref())
        .chain(std::iter::once(result))
    {
        if let Some(name) = record_ext_name(t) {
            *old_counts.entry(name.clone()).or_insert(0) += 1;
        }
    }
    let mut new_counts: Hm<Name, u32> = Hm::new();
    for t in param_tys.iter().map(|t| t.as_ref()) {
        if let Some(name) = record_ext_name(t) {
            *new_counts.entry(name.clone()).or_insert(0) += 1;
        }
    }
    for name in result_ext_names(result) {
        *new_counts.entry(name.clone()).or_insert(0) += 1;
    }
    let old_shared = |n: &Name| old_counts.get(n).copied().unwrap_or(0) >= 2;
    let new_shared = |n: &Name| new_counts.get(n).copied().unwrap_or(0) >= 2;
    let pflags = param_tys
        .iter()
        .map(|t| match (record_ext_name(t.as_ref()), t) {
            (Some(n), Some(ty)) => old_shared(n) || (new_shared(n) && collides(ty)),
            _ => false,
        })
        .collect();
    let rflag = record_ext_name(result).is_some_and(old_shared)
        || match result {
            Some(Ty::Tuple(xs)) => xs
                .iter()
                .any(|x| record_ext_name(Some(x)).is_some_and(new_shared) && collides(x)),
            _ => false,
        };
    (pflags, rflag)
}

/// For every `name := …` short-binding in `binds`, emit a `_ = name` discard
/// statement, so a pattern arm that ignores its binding does not trip Go's
/// "declared and not used". `_ = name` is always legal Go.
fn discard_binds(binds: &[GoStmt]) -> Vec<GoStmt> {
    binds
        .iter()
        .filter_map(|s| match s {
            GoStmt::Short(name, _) if name != "_" => Some(GoStmt::Expr(GoExpr::new(
                GoExprKind::Ident(format!("_ = {name}")),
                GoTy::Unit,
            ))),
            _ => None,
        })
        .collect()
}

/// Combine two optional pattern-guard conditions with `&&` (identity: `None`).
fn and_opt(a: Option<GoExpr>, b: Option<GoExpr>) -> Option<GoExpr> {
    match (a, b) {
        (None, x) | (x, None) => x,
        (Some(a), Some(b)) => Some(GoExpr::new(
            GoExprKind::Binary(GoBin::And, Box::new(a), Box::new(b)),
            GoTy::Bare(Prim::Bool),
        )),
    }
}

/// The builtin container / bool constructors, which route through
/// `rt.SkyResult` / `rt.SkyMaybe` / `bool` rather than a user nominal — never
/// sealed-ADT variant dispatch.
fn is_builtin_ctor(cname: &str) -> bool {
    matches!(cname, "Ok" | "Err" | "Just" | "Nothing" | "True" | "False")
}

/// Narrow an erased (`any`) pattern subject to the nominal `to` its pattern
/// matches — the `GenericErase` narrowing of doc 14 R6 (an erased payload
/// un-erased at the pattern that names its shape).
fn narrow_erased(x: GoExpr, to: &GoTy) -> GoExpr {
    GoExpr::new(
        GoExprKind::Coerce {
            inner: Box::new(x),
            from: GoTy::Any,
            to: to.clone(),
            reason: CoerceReason::GenericErase,
        },
        to.clone(),
    )
}

fn tag_eq(subj: &GoExpr, tag: usize) -> GoExpr {
    GoExpr::new(
        GoExprKind::Binary(
            GoBin::Eq,
            Box::new(GoExpr::new(
                GoExprKind::Selector(Box::new(subj.clone()), "Tag".into()),
                GoTy::Bare(Prim::Int),
            )),
            Box::new(GoExpr::new(
                GoExprKind::IntLit(tag as i64),
                GoTy::Bare(Prim::Int),
            )),
        ),
        GoTy::Bare(Prim::Bool),
    )
}

// ---- free helpers -------------------------------------------------------

#[cfg(test)]
fn peel_params(sig: &Ty) -> Vec<&Ty> {
    let mut out = Vec::new();
    let mut cur = sig;
    while let Ty::Fun(a, b) = cur {
        out.push(&**a);
        cur = b;
    }
    out
}

/// The return type of a signature after peeling exactly `n` leading arrows
/// (the def's value-param count). A sig with fewer arrows than params stops
/// early and returns whatever remains (defensive). The test oracle of the
/// signature spine (`retained_types::legacy_caches`).
#[cfg(test)]
fn sig_result_after(sig: &Ty, n: usize) -> Ty {
    let mut cur = sig;
    for _ in 0..n {
        match cur {
            Ty::Fun(_, b) => cur = b,
            _ => break,
        }
    }
    cur.clone()
}

/// The PROCESS ENTRY's task force. Runs the entry Task and honours its result:
/// an `Err` is reported and the process exits non-zero.
///
/// This used to be a bare `_ = rt.AnyTaskRun(<main>)`, which threw the entry's
/// `Result` into the blank identifier. A `main : Task Error ()` that FAILED
/// therefore printed nothing about the failure and exited 0 — so every gate
/// keyed on exit status was blind to app-level failure. That is how a golden
/// file came to hold one byte encoding a dead `Db.connect` and stayed green.
///
/// Kept separate from [`any_task_run`] deliberately. `rt.AnyTaskRun` is shared
/// with user-level `Task.run` / `Task.perform` and with every `let _ = <task>`
/// discard, where "run it and ignore the result" is the CORRECT semantics —
/// teaching the shared helper to exit the process would break them. Only the
/// process entry has an exit code to report through, so only the process entry
/// gets this wrapper.
///
/// Emits:
/// ```go
/// if _skyEntry := rt.AnyTaskRun(<main>); rt.ResultTag(_skyEntry) == 1 {
///     _ = rt.Log_error(rt.Debug_toString(rt.ResultErr(_skyEntry)))
///     _ = rt.System_exit(1)
/// }
/// ```
/// `ResultTag` returns -1 for a non-`SkyResult` and 0 for `Ok`, so only a real
/// `Err` (tag 1) trips it — a succeeding entry is untouched and still exits 0.
fn entry_task_run(expr: GoExpr, out: &mut Vec<GoStmt>) {
    const ENTRY: &str = "_skyEntry";
    out.push(GoStmt::Short(ENTRY.to_string(), any_task_run(expr)));
    let entry_ref = || GoExpr::new(GoExprKind::Ident(ENTRY.to_string()), GoTy::Any);
    let cond = GoExpr::new(
        GoExprKind::Binary(
            GoBin::Eq,
            Box::new(call_rt(
                "rt.ResultTag",
                vec![entry_ref()],
                GoTy::Bare(Prim::Int),
            )),
            Box::new(GoExpr::new(GoExprKind::IntLit(1), GoTy::Bare(Prim::Int))),
        ),
        GoTy::Bare(Prim::Bool),
    );
    // `rt.Log_error` follows the Task-everywhere doctrine and returns a LAZY
    // thunk — discarding it would emit nothing at all, which is most of the
    // defect. Force it through the ordinary auto-force path.
    let report = any_task_run(call_rt(
        "rt.Log_error",
        // `Basics_errorToStringT` routes a Sky `Error` through `renderSkyError`,
        // so the entry reports "Unexpected: deliberate entry failure" rather than
        // a raw Go struct dump; it falls back to `%v` for any other error type.
        vec![call_rt(
            "rt.Basics_errorToStringT",
            vec![call_rt("rt.ResultErr", vec![entry_ref()], GoTy::Any)],
            GoTy::Bare(Prim::Str),
        )],
        GoTy::Any,
    ));
    let exit = call_rt(
        "rt.System_exit",
        vec![GoExpr::new(GoExprKind::IntLit(1), GoTy::Bare(Prim::Int))],
        GoTy::Any,
    );
    out.push(GoStmt::If(
        cond,
        vec![GoStmt::Discard(report), GoStmt::Discard(exit)],
        Vec::new(),
    ));
}

/// Whether a value of Go type `from` ERASES (holds `any` at) a position where
/// the slot type `to` is concrete, so Go cannot assign it without a narrowing.
///
/// `any` against anything but `any` erases. Two instances of the same generic
/// shape (`rt.SkyResult[any, any]` against `rt.SkyResult[E, Rec]`, `[]any`
/// against `[]int`, a tuple, a map, a func, an anonymous struct with the same
/// fields) erase when any pair of their parts does: Go generic instances are
/// distinct types, never assignable to each other. Any other pair (identical
/// types, a named record against its anonymous struct, a variant against its
/// interface) is left to Go's own assignability, so this never adds a
/// narrowing to an argument that already compiles.
#[cfg(test)]
fn erases_against(from: &GoTy, to: &GoTy) -> bool {
    go_unassignable(from, to, &|_| false)
}

/// [`erases_against`], plus one more shape Go never assigns: two DISTINCT
/// record structs at the same position (`is_record` names the emitted `_R`
/// record types). Sky record aliases are structural, so `Who.Who` and
/// `Main.Ident` with the same fields are ONE Sky type, while the lowering may
/// carry them as two Go structs — a sealed variant reads its field by the
/// alias's NAME (`Who_Who_R`), a record field or slot resolves the expanded
/// record STRUCTURALLY to the first alias with that shape (`Main_Ident_R`).
/// `rt.Just[Main_Ident_R](v)` with `v : Who_Who_R` is then a `go build` error.
/// A pair of different record nominals therefore takes the R1 narrowing too.
fn go_unassignable(from: &GoTy, to: &GoTy, is_record: &dyn Fn(&str) -> bool) -> bool {
    let rec = |x: &GoTy, y: &GoTy| go_unassignable(x, y, is_record);
    let some = |xs: &[GoTy], ys: &[GoTy]| -> bool {
        xs.len() == ys.len() && xs.iter().zip(ys).any(|(x, y)| rec(x, y))
    };
    match (from, to) {
        (_, GoTy::Any) => false,
        (GoTy::Any, _) => true,
        (GoTy::Named(a, xs), GoTy::Named(b, ys)) => {
            if a == b {
                some(xs, ys)
            } else {
                is_record(a) && is_record(b)
            }
        }
        (GoTy::Slice(x), GoTy::Slice(y)) => rec(x, y),
        (GoTy::Map(k1, v1), GoTy::Map(k2, v2)) => rec(k1, k2) || rec(v1, v2),
        (GoTy::Tuple(xs), GoTy::Tuple(ys)) => some(xs, ys),
        (GoTy::Func(p1, r1), GoTy::Func(p2, r2)) => {
            p1.len() == p2.len() && (some(p1, p2) || rec(r1, r2))
        }
        (GoTy::Struct(f1), GoTy::Struct(f2)) => {
            f1.len() == f2.len()
                && f1
                    .iter()
                    .zip(f2)
                    .any(|((n1, t1), (n2, t2))| n1 == n2 && rec(t1, t2))
        }
        _ => false,
    }
}

/// `rt.AnyTaskRun(expr)` — force a Task at an entry boundary (doc 08 §3).
fn any_task_run(expr: GoExpr) -> GoExpr {
    GoExpr::new(
        GoExprKind::Call(
            Box::new(GoExpr::new(
                GoExprKind::Ident("rt.AnyTaskRun".into()),
                GoTy::Any,
            )),
            vec![expr],
        ),
        GoTy::Any,
    )
}

/// The list-destructuring runtime helpers to use for `subj`, as
/// `(len, elem, tail, elem-result-ty, tail-result-ty)`.
///
/// The `any`-taking `rt.SkyLen` / `rt.SkyElem` / `rt.SkyTailSlice` route through
/// `rt.AsList`. That fast-paths a `[]any`, but a `[]T` for any other T misses
/// the assertion and falls to the reflect arm, which allocates a fresh `[]any`
/// and boxes EVERY element into it. Measured on a 16-element `[]struct{…}`
/// (`runtime-go/rt/sky_destructure_typed_test.go`): **18 allocations per call**,
/// each — so a cons loop rebuilt the whole list once per iteration, quadratic in
/// n for an O(n) walk.
///
/// When the subject's Go type is already a slice, the typed `…T` helpers compile
/// to `len(xs)` / `xs[i]` / `xs[1:]` and allocate nothing. Go infers the type
/// argument from the slice, so the call sites need no explicit one.
///
/// The decision keys on `subj.ty` — the Go type of the EXPRESSION being emitted
/// — and not on the `subj_ty` type-context the caller threads alongside it.
/// Those two can disagree, and it is `subj.ty` that decides whether the emitted
/// Go actually type-checks: passing a non-slice to `rt.SkyLenT` is a `go build`
/// failure, whereas an over-conservative fall back to the `any` path is only a
/// missed optimisation.
fn destructure_ops(subj: &GoExpr) -> (&'static str, &'static str, &'static str, GoTy, GoTy) {
    match &subj.ty {
        GoTy::Slice(t) => (
            "rt.SkyLenT",
            "rt.SkyElemT",
            "rt.SkyTailSliceT",
            (**t).clone(),
            GoTy::Slice(t.clone()),
        ),
        _ => (
            "rt.SkyLen",
            "rt.SkyElem",
            "rt.SkyTailSlice",
            GoTy::Any,
            GoTy::Slice(Box::new(GoTy::Any)),
        ),
    }
}

fn call_rt(name: &str, args: Vec<GoExpr>, ty: GoTy) -> GoExpr {
    GoExpr::new(
        GoExprKind::Call(
            Box::new(GoExpr::new(GoExprKind::Ident(name.into()), GoTy::Any)),
            args,
        ),
        ty,
    )
}

/// The PURE-SKY `Sky.Core.List` HOFs that have a fully-typed runtime twin a
/// provable call site can be re-pointed at.
///
/// `ListHof` below covers the KERNEL list HOFs — the ones `kernel_call` sees,
/// because their Sky def is `Ffi.kernel "…"`. `foldl` and `any` are not those:
/// they are ordinary Sky source (`sky-stdlib/Sky/Core/List.sky`), auto-TCO'd to
/// a Go `for` loop, so no kernel symbol is ever resolved for them and
/// `ListHof::of` never fires. Their typed runtime twins have therefore been
/// compiled into every Sky binary and simply unreachable.
///
/// **The def is NOT changed.** `Sky_Core_List_foldl` keeps its erased signature
/// (`func(func(any, any) any, any, []any) any`), and every value-position
/// reference (`Task.map List.head`), every partial application and every
/// unprovable call site still names it — byte-identically. Only a call site
/// that can prove ALL of its Go types is re-pointed. That is what keeps a bare
/// generic identifier (which `go build` rejects: "cannot use generic function
/// without instantiation") and a `GoTy::TyVar` leaking into a caller's scope
/// both UNREACHABLE rather than merely handled.
///
/// Increment 1 of a staged rollout — widening this table requires re-running
/// the measurement. `member` and `head` are deliberately absent: they RELOCATE
/// cost rather than remove it. `member` lowers `x == y` to `rt.Eq`, which takes
/// `any`, so a typed element costs two heap boxes per element where today's
/// `any` params cost none; `head`/`find` return `rt.SkyMaybe[T]` while their
/// consumers take `rt.SkyMaybe[any]`, a distinct instantiation needing a
/// reflective `rt.MaybeCoerce` rebuild — and neither `rt.Eq` nor
/// `rt.MaybeCoerce` is in the `coerce-floor` gate's TRACKED set, so the gate
/// would score both relocations as wins.
///
/// Fields: `(module, def name, typed runtime symbol, value arity)`.
const SKY_LIST_HOF_TWINS: &[(&str, &str, &str, usize)] = &[
    ("Sky.Core.List", "foldl", "rt.List_foldlElemFirstT", 3),
    ("Sky.Core.List", "any", "rt.List_anyT", 2),
    (
        "Sky.Core.Result",
        "withDefault",
        "rt.Result_withDefaultT",
        2,
    ),
    ("Sky.Core.Maybe", "andThen", "rt.Maybe_andThenT", 2),
    ("Sky.Core.Result", "andThen", "rt.Result_andThenT", 2),
    ("Sky.Core.Result", "mapError", "rt.Result_mapErrorT", 2),
];

/// The UNARY list kernels whose typed twin returns a Go PRIMITIVE, keyed by the
/// erased symbol the kernel table already resolves to.
///
/// `rt.List_isEmpty` is `func(any) any` and its body calls the unexported
/// `asList`, so on a typed `[]T` — which is every list in a well-typed Sky
/// program — it MISSES the `[]any` fast path, reflect-walks the slice, and boxes
/// every element into a fresh `[]any`, in order to compute `len(items) == 0`.
/// The call site additionally boxes the slice header (`any(xs)`) on the way in
/// and narrows the boxed `bool` back with `rt.AsBool` on the way out.
/// `rt.List_isEmptyT[T]` (`rt.go:3669`) is `len(xs) == 0` — like the Stage 2 and
/// Stage 3 twins it has been compiled into every Sky binary and unreachable.
///
/// **The table stops at the twins that return a Go PRIMITIVE, and that boundary
/// is load-bearing rather than a stopping point chosen for time.** `bool` and
/// `int` need no container rebuilt on the way out, so the twin is a strict
/// removal. `rt.List_headT` returns `rt.SkyMaybe[A]` where its consumers take
/// `rt.SkyMaybe[any]`, a distinct Go instantiation needing a reflective
/// `rt.MaybeCoerce` rebuild — it RELOCATES the cost rather than removing it,
/// which is the same reason `head` is absent from `SKY_LIST_HOF_TWINS` above.
/// `rt.List_reverseT` / `takeT` / `dropT` return `[]A` and qualify on that
/// test; since v0.29.0 `kernel_call` routes them separately (with `::` and
/// the `List.cons` value, doc 14 §5.3), measured by `xtask perf-gate`.
///
/// Fields: `(typed runtime symbol, the twin's Go return type)`.
/// A kernel whose runtime has a TYPED twin taking the same `any` arguments and
/// returning the Sky result's Go type directly, keyed by the erased symbol and
/// the full argument count. A direct, fully applied call goes to the twin, so
/// the call site narrows nothing; a value reference or a partial application
/// keeps the erased symbol.
///
/// Doc 14: origin R5 (the kernel return, `kernel_call_lowered`), lever §5.3
/// (a typed kernel entry point). Floor check (§1): the twin's Go result type
/// is fixed in `runtime-go/rt` and the slot's is the call's own lowered type,
/// so both are known at emit time. The three `Sky.Core.Error` readers read
/// the erased stdlib ADT inside the runtime (one reflective walk, `DomainOf`)
/// instead of through three Sky payload narrowings (R6, §4.5); the ADT's
/// representation is unchanged. Verified by `coerce-floor` (apps/relay) and
/// `runtime-go/rt/error_kernels_test.go`.
/// A typed runtime twin: its symbol, one entry per parameter (`None` takes the
/// argument widened to `any`, `Some(t)` takes it only when it lowers to exactly
/// `t`), and its Go result type.
/// The emitted Go name of `Sky.Core.Regex.Regex` (an unsealed stdlib ADT,
/// `type Sky_Core_Regex_Regex = rt.SkyADT`).
const REGEX_GO: &str = "Sky_Core_Regex_Regex";

/// The emitted Go names of the Std.Image.Canvas handles (unsealed stdlib ADTs,
/// `type Std_Image_Canvas_Canvas = rt.SkyADT`).
const CANVAS_GO: &str = "Std_Image_Canvas_Canvas";
const CANVAS_MASK_GO: &str = "Std_Image_Canvas_Mask";
const CANVAS_FONT_GO: &str = "Std_Image_Canvas_Font";

/// The emitted Go name of `Std.Xml.Node` (an unsealed stdlib ADT,
/// `type Std_Xml_Node = rt.SkyADT`).
const XML_NODE_GO: &str = "Std_Xml_Node";

struct TypedTwin {
    symbol: &'static str,
    params: Vec<Option<GoTy>>,
    ret: GoTy,
}

fn kernel_typed_return_twin(go: &str, nargs: usize) -> Option<TypedTwin> {
    let int = || GoTy::Bare(Prim::Int);
    let str_ = || GoTy::Bare(Prim::Str);
    let bool_ = || GoTy::Bare(Prim::Bool);
    let float = || GoTy::Bare(Prim::Float);
    let maybe = |t: GoTy| GoTy::Named("rt.SkyMaybe".into(), vec![t]);
    let canvas = || GoTy::Named(CANVAS_GO.into(), vec![]);
    let twin = |symbol: &'static str, params: Vec<Option<GoTy>>, ret: GoTy| {
        Some(TypedTwin {
            symbol,
            params,
            ret,
        })
    };
    match (go, nargs) {
        ("rt.Error_isRetryable", 1) => twin("rt.Error_isRetryableT", vec![None], bool_()),
        // v0.29.9: the generated typed codec's JSON text (runtime-go/rt/
        // codec_auto_gen.go), used by `Codec.toJson` on an `auto` codec.
        ("rt.Codec_autoJson", 2) => twin(
            "rt.Codec_autoJsonT",
            vec![Some(bool_()), None],
            maybe(str_()),
        ),
        ("rt.Error_domain", 1) => twin("rt.Error_domainT", vec![None], maybe(str_())),
        ("rt.Error_retryAfter", 1) => twin("rt.Error_retryAfterT", vec![None], maybe(int())),
        // v0.28.0: the length, trim, replace and match twins
        // (runtime-go/rt/kernel_twins_test.go checks each against its erased
        // kernel), used when every argument is a proven string.
        ("rt.String_length", 1) => twin("rt.String_lengthT", vec![Some(str_())], int()),
        ("rt.String_trim", 1) => twin("rt.String_trimT", vec![Some(str_())], str_()),
        ("rt.String_replace", 3) => twin(
            "rt.String_replaceT",
            vec![Some(str_()), Some(str_()), Some(str_())],
            str_(),
        ),
        // v0.29.0: a Regex is a compiled value (erased `any`), the subject a
        // proven string.
        ("rt.Regex_contains", 2) => twin("rt.Regex_containsT", vec![None, Some(str_())], bool_()),
        ("rt.Regex_find", 2) => twin("rt.Regex_findT", vec![None, Some(str_())], maybe(str_())),
        ("rt.Regex_findAll", 2) => twin(
            "rt.Regex_findAllT",
            vec![None, Some(str_())],
            GoTy::Slice(Box::new(str_())),
        ),
        ("rt.Regex_split", 2) => twin(
            "rt.Regex_splitT",
            vec![None, Some(str_())],
            GoTy::Slice(Box::new(str_())),
        ),
        // `Regex.fromString` over a proven String returns the Go type of
        // `Result Error Regex` itself: both ADTs are emitted `= rt.SkyADT`
        // (unsealed stdlib ADTs, `should_seal_prefix`), and
        // `rt.Regex_fromStringT` returns `rt.SkyResult[rt.SkyADT, rt.SkyADT]`.
        ("rt.Regex_fromString", 1) => twin(
            "rt.Regex_fromStringT",
            vec![Some(str_())],
            GoTy::Named(
                "rt.SkyResult".into(),
                vec![
                    GoTy::Named("Sky_Core_Error_Error".into(), vec![]),
                    GoTy::Named(REGEX_GO.into(), vec![]),
                ],
            ),
        ),
        // v0.29.0 core helpers (runtime-go/rt/core_helpers_test.go checks
        // each against its erased kernel).
        ("rt.String_indexes", 2) => twin(
            "rt.String_indexesT",
            vec![Some(str_()), Some(str_())],
            GoTy::Slice(Box::new(int())),
        ),
        ("rt.Char_isAlphaNum", 1) => twin(
            "rt.Char_isAlphaNumT",
            vec![Some(GoTy::Bare(Prim::Rune))],
            bool_(),
        ),
        ("rt.Char_isSpace", 1) => twin(
            "rt.Char_isSpaceT",
            vec![Some(GoTy::Bare(Prim::Rune))],
            bool_(),
        ),
        // `Std.Db`'s row readers already return their Go type
        // (runtime-go/rt/db_auth.go), so each is its own twin: a column read
        // narrows nothing (doc 14 R5, lever §5.3).
        ("rt.Db_getField", 2) => twin("rt.Db_getField", vec![None, None], str_()),
        ("rt.Db_getString", 2) => twin("rt.Db_getString", vec![None, None], str_()),
        ("rt.Db_getInt", 2) => twin("rt.Db_getInt", vec![None, None], int()),
        ("rt.Db_getFloat", 2) => twin("rt.Db_getFloat", vec![None, None], float()),
        ("rt.Db_getBool", 2) => twin("rt.Db_getBool", vec![None, None], bool_()),
        // Pre-existing typed twins, each checked against its erased form in
        // runtime-go/rt/kernel_twins_test.go.
        ("rt.String_fromInt", 1) => twin("rt.String_fromIntT", vec![Some(int())], str_()),
        ("rt.String_toUpper", 1) => twin("rt.String_toUpperT", vec![Some(str_())], str_()),
        ("rt.String_toLower", 1) => twin("rt.String_toLowerT", vec![Some(str_())], str_()),
        ("rt.String_endsWith", 2) => twin(
            "rt.String_endsWithT",
            vec![Some(str_()), Some(str_())],
            bool_(),
        ),
        ("rt.String_startsWith", 2) => twin(
            "rt.String_startsWithT",
            vec![Some(str_()), Some(str_())],
            bool_(),
        ),
        ("rt.String_contains", 2) => twin(
            "rt.String_containsT",
            vec![Some(str_()), Some(str_())],
            bool_(),
        ),
        ("rt.String_join", 2) => twin(
            "rt.String_joinT",
            vec![Some(str_()), Some(GoTy::Slice(Box::new(str_())))],
            str_(),
        ),
        ("rt.Encoding_urlEncode", 1) => twin("rt.Encoding_urlEncodeT", vec![Some(str_())], str_()),
        ("rt.Basics_not", 1) => twin("rt.Basics_notT", vec![Some(bool_())], bool_()),
        // v0.29.0 String walking twins (runtime-go/rt/string_fast.go,
        // string_fast_test.go checks each against the []rune reference): over
        // a proven Int and String they walk to the index without converting
        // the whole string. The erased-argument twins below are the
        // `kernel_typed_return_alt` shape for an erased argument.
        ("rt.String_left", 2) => twin("rt.String_leftTA", vec![Some(int()), Some(str_())], str_()),
        ("rt.String_right", 2) => {
            twin("rt.String_rightTA", vec![Some(int()), Some(str_())], str_())
        }
        ("rt.String_dropLeft", 2) => twin(
            "rt.String_dropLeftTA",
            vec![Some(int()), Some(str_())],
            str_(),
        ),
        ("rt.String_dropRight", 2) => twin(
            "rt.String_dropRightTA",
            vec![Some(int()), Some(str_())],
            str_(),
        ),
        ("rt.String_slice", 3) => twin(
            "rt.String_sliceT",
            vec![Some(int()), Some(int()), Some(str_())],
            str_(),
        ),
        // `String.uncons` returns its tuple by value: no `any` box per
        // character (`SkyMaybe[T2[rune, string]]`).
        ("rt.String_uncons", 1) => twin(
            "rt.String_unconsT",
            vec![Some(str_())],
            maybe(GoTy::Tuple(vec![GoTy::Bare(Prim::Rune), str_()])),
        ),
        ("rt.String_toList", 1) => twin(
            "rt.String_toListT",
            vec![Some(str_())],
            GoTy::Slice(Box::new(GoTy::Bare(Prim::Rune))),
        ),
        ("rt.String_fromList", 1) => twin(
            "rt.String_fromListT",
            vec![Some(GoTy::Slice(Box::new(GoTy::Bare(Prim::Rune))))],
            str_(),
        ),
        ("rt.String_concat", 1) => twin(
            "rt.String_concatT",
            vec![Some(GoTy::Slice(Box::new(str_())))],
            str_(),
        ),
        ("rt.JsonEnc_encode", 2) => twin("rt.JsonEnc_encodeT", vec![None, None], str_()),
        ("rt.String_fromFloat", 1) => twin("rt.String_fromFloatAnyT", vec![None], str_()),
        // Typed Math / Basics / List / Regex companions (P8), checked against
        // the erased kernels in kernel_twins_test.go.
        ("rt.Math_sqrt", 1) => twin("rt.Math_sqrtT", vec![Some(float())], float()),
        ("rt.Math_sin", 1) => twin("rt.Math_sinT", vec![Some(float())], float()),
        ("rt.Math_cos", 1) => twin("rt.Math_cosT", vec![Some(float())], float()),
        ("rt.Math_tan", 1) => twin("rt.Math_tanT", vec![Some(float())], float()),
        ("rt.Math_log", 1) => twin("rt.Math_logT", vec![Some(float())], float()),
        ("rt.Math_exp", 1) => twin("rt.Math_expT", vec![Some(float())], float()),
        ("rt.Math_pow", 2) => twin("rt.Math_powT", vec![Some(float()), Some(float())], float()),
        ("rt.Math_floor", 1) => twin("rt.Math_floorT", vec![Some(float())], int()),
        ("rt.Math_ceil", 1) => twin("rt.Math_ceilT", vec![Some(float())], int()),
        ("rt.Math_round", 1) => twin("rt.Math_roundT", vec![Some(float())], int()),
        ("rt.Math_abs", 1) => twin("rt.Math_absT", vec![Some(int())], int()),
        ("rt.Math_min", 2) => twin("rt.Math_minT", vec![Some(int()), Some(int())], int()),
        ("rt.Math_max", 2) => twin("rt.Math_maxT", vec![Some(int()), Some(int())], int()),
        ("rt.Basics_modBy", 2) => twin("rt.Basics_modByT", vec![Some(int()), Some(int())], int()),
        ("rt.Math_wrapAdd", 2) => twin("rt.Math_wrapAddT", vec![Some(int()), Some(int())], int()),
        ("rt.Math_wrapSub", 2) => twin("rt.Math_wrapSubT", vec![Some(int()), Some(int())], int()),
        ("rt.Math_wrapMul", 2) => twin("rt.Math_wrapMulT", vec![Some(int()), Some(int())], int()),
        ("rt.Math_wrapNegate", 1) => twin("rt.Math_wrapNegateT", vec![Some(int())], int()),
        ("rt.List_range", 2) => twin(
            "rt.List_rangeT",
            vec![Some(int()), Some(int())],
            GoTy::Slice(Box::new(int())),
        ),
        ("rt.Regex_replace", 3) => twin(
            "rt.Regex_replaceT",
            vec![None, Some(str_()), Some(str_())],
            str_(),
        ),
        // v0.28.0 phase 4: the kernels the Std.Ai training, store and cloud
        // code calls most (kernel_twins_test.go checks each against its
        // erased form). `String.split` / `isEmpty` / `lines` take proven
        // strings (the pre-existing `String_splitT` / `String_isEmptyT`);
        // `System.getenvOr`, `Secret.reveal` and `Crypto.sha256` assert the
        // erased kernel's one result type inside the runtime.
        ("rt.String_split", 2) => twin(
            "rt.String_splitT",
            vec![Some(str_()), Some(str_())],
            GoTy::Slice(Box::new(str_())),
        ),
        ("rt.String_isEmpty", 1) => twin("rt.String_isEmptyT", vec![Some(str_())], bool_()),
        ("rt.String_lines", 1) => twin(
            "rt.String_linesT",
            vec![Some(str_())],
            GoTy::Slice(Box::new(str_())),
        ),
        ("rt.System_getenvOr", 2) => twin("rt.System_getenvOrT", vec![None, None], str_()),
        ("rt.Secret_reveal", 1) => twin("rt.Secret_revealT", vec![None], str_()),
        ("rt.Crypto_sha256", 1) => twin("rt.Crypto_sha256T", vec![None], str_()),
        // v0.29.0 Std.Xml: a Node is an opaque handle (erased `any`); each
        // accessor returns its Go type directly (runtime-go/rt
        // xml_kernels_test.go checks each against its erased kernel).
        ("rt.Xml_parse", 1) => twin(
            "rt.Xml_parseT",
            vec![Some(str_())],
            GoTy::Named(
                "rt.SkyResult".into(),
                vec![
                    GoTy::Named("Sky_Core_Error_Error".into(), vec![]),
                    GoTy::Named(XML_NODE_GO.into(), vec![]),
                ],
            ),
        ),
        ("rt.Xml_name", 1) => twin("rt.Xml_nameT", vec![None], str_()),
        ("rt.Xml_namespace", 1) => twin("rt.Xml_namespaceT", vec![None], str_()),
        ("rt.Xml_text", 1) => twin("rt.Xml_textT", vec![None], str_()),
        ("rt.Xml_attributes", 1) => twin(
            "rt.Xml_attributesT",
            vec![None],
            GoTy::Slice(Box::new(GoTy::Tuple(vec![str_(), str_()]))),
        ),
        ("rt.Xml_children", 1) => twin(
            "rt.Xml_childrenT",
            vec![None],
            GoTy::Slice(Box::new(GoTy::Named(XML_NODE_GO.into(), vec![]))),
        ),
        ("rt.Xml_elements", 1) => twin(
            "rt.Xml_elementsT",
            vec![None],
            GoTy::Slice(Box::new(GoTy::Named(XML_NODE_GO.into(), vec![]))),
        ),
        ("rt.Xml_elementsNamed", 2) => twin(
            "rt.Xml_elementsNamedT",
            vec![Some(str_()), None],
            GoTy::Slice(Box::new(GoTy::Named(XML_NODE_GO.into(), vec![]))),
        ),
        ("rt.Xml_attribute", 2) => {
            twin("rt.Xml_attributeT", vec![Some(str_()), None], maybe(str_()))
        }
        ("rt.Xml_encode", 2) => twin("rt.Xml_encodeT", vec![None, None], str_()),
        ("rt.Xml_document", 2) => twin("rt.Xml_documentT", vec![None, None], str_()),
        // v0.29.0 Std.Image.Canvas: a Canvas, a Mask and a Font are opaque
        // handles (erased `any` in, the handle ADT out); each drawing step
        // returns the Canvas ADT itself (runtime-go/rt/canvas_kernels_test.go
        // checks each twin against its erased kernel).
        ("rt.Image_canvasBlank", 3) => twin("rt.Image_canvasBlankT", vec![None; 3], canvas()),
        ("rt.Image_canvasFromImage", 1) => twin("rt.Image_canvasFromImageT", vec![None], canvas()),
        ("rt.Image_canvasRect", 7) => twin("rt.Image_canvasRectT", vec![None; 7], canvas()),
        ("rt.Image_canvasRoundedRect", 8) => {
            twin("rt.Image_canvasRoundedRectT", vec![None; 8], canvas())
        }
        ("rt.Image_canvasEllipse", 7) => twin("rt.Image_canvasEllipseT", vec![None; 7], canvas()),
        ("rt.Image_canvasArc", 8) => twin("rt.Image_canvasArcT", vec![None; 8], canvas()),
        ("rt.Image_canvasLine", 7) => twin("rt.Image_canvasLineT", vec![None; 7], canvas()),
        ("rt.Image_canvasPaste", 6) => twin("rt.Image_canvasPasteT", vec![None; 6], canvas()),
        ("rt.Image_canvasPasteCanvas", 6) => {
            twin("rt.Image_canvasPasteCanvasT", vec![None; 6], canvas())
        }
        ("rt.Image_canvasPasteExact", 4) => {
            twin("rt.Image_canvasPasteExactT", vec![None; 4], canvas())
        }
        ("rt.Image_canvasBlur", 2) => twin("rt.Image_canvasBlurT", vec![None; 2], canvas()),
        ("rt.Image_canvasResize", 4) => twin("rt.Image_canvasResizeT", vec![None; 4], canvas()),
        ("rt.Image_canvasText", 7) => twin("rt.Image_canvasTextT", vec![None; 7], canvas()),
        ("rt.Image_canvasRoundedMask", 3) => twin(
            "rt.Image_canvasRoundedMaskT",
            vec![None; 3],
            GoTy::Named(CANVAS_MASK_GO.into(), vec![]),
        ),
        ("rt.Image_canvasEllipseMask", 2) => twin(
            "rt.Image_canvasEllipseMaskT",
            vec![None; 2],
            GoTy::Named(CANVAS_MASK_GO.into(), vec![]),
        ),
        ("rt.Image_canvasAlphaMask", 1) => twin(
            "rt.Image_canvasAlphaMaskT",
            vec![None],
            GoTy::Named(CANVAS_MASK_GO.into(), vec![]),
        ),
        ("rt.Image_canvasDefaultFont", 1) => twin(
            "rt.Image_canvasDefaultFontT",
            vec![None],
            GoTy::Named(CANVAS_FONT_GO.into(), vec![]),
        ),
        // #230: the largest kernel-return families of the coerce-floor census
        // (docs/coverage/coerce-floor-reasons.tsv) with one result type and
        // no typed-parameter twin: erased-argument twins that assert it
        // (runtime-go/rt/kernel_twins.go, TestErasedArgumentTwinsMatchErased).
        // `Basics_errorToStringT` is the pre-existing twin, the same body.
        ("rt.Char_toCode", 1) => twin("rt.Char_toCodeAnyT", vec![None], int()),
        ("rt.Basics_errorToString", 1) => twin("rt.Basics_errorToStringT", vec![None], str_()),
        ("rt.Encoding_base64Encode", 1) => twin("rt.Encoding_base64EncodeAnyT", vec![None], str_()),
        ("rt.Bytes_length", 1) => twin("rt.Bytes_lengthT", vec![None], int()),
        ("rt.String_padLeft", 3) => twin("rt.String_padLeftT", vec![None, None, None], str_()),
        ("rt.String_padRight", 3) => twin("rt.String_padRightT", vec![None, None, None], str_()),
        ("rt.String_repeat", 2) => twin("rt.String_repeatT", vec![None, None], str_()),
        ("rt.Crypto_hmacSha256", 2) => twin("rt.Crypto_hmacSha256T", vec![None, None], str_()),
        ("rt.Crypto_constantTimeEqual", 2) => {
            twin("rt.Crypto_constantTimeEqualT", vec![None, None], bool_())
        }
        ("rt.Time_format", 2) => twin("rt.Time_formatT", vec![None, None], str_()),
        ("rt.Db_snakeName", 1) => twin("rt.Db_snakeNameT", vec![None], str_()),
        ("rt.Db_dialect", 1) => twin("rt.Db_dialectT", vec![None], str_()),
        ("rt.Db_storeProblem", 2) => twin("rt.Db_storeProblemT", vec![None, None], str_()),
        ("rt.Codec_autoSchema", 2) => twin("rt.Codec_autoSchemaT", vec![None, None], str_()),
        ("rt.Codec_colTypeKind", 1) => twin("rt.Codec_colTypeKindT", vec![None], str_()),
        _ => None,
    }
}

/// A second typed twin for a kernel whose first one takes other argument
/// types: `Math.min` / `Math.max` over two `Float`s.
fn kernel_typed_return_alt(go: &str, nargs: usize) -> Option<TypedTwin> {
    let float = || GoTy::Bare(Prim::Float);
    let twin = |symbol: &'static str, ret: GoTy| {
        Some(TypedTwin {
            symbol,
            params: vec![Some(float()), Some(float())],
            ret,
        })
    };
    // Erased-argument twins that assert the erased result's one Go type
    // inside the runtime (runtime-go/rt/kernel_twins.go): the shape for an
    // index or a string that is not proven.
    let erased2 = |symbol: &'static str| {
        Some(TypedTwin {
            symbol,
            params: vec![None, None],
            ret: GoTy::Bare(Prim::Str),
        })
    };
    let erased = |symbol: &'static str, n: usize, ret: GoTy| {
        Some(TypedTwin {
            symbol,
            params: vec![None; n],
            ret,
        })
    };
    match (go, nargs) {
        ("rt.Math_min", 2) => twin("rt.Math_minFloatT", float()),
        ("rt.Math_max", 2) => twin("rt.Math_maxFloatT", float()),
        ("rt.String_left", 2) => erased2("rt.String_leftT"),
        ("rt.String_right", 2) => erased2("rt.String_rightT"),
        ("rt.String_dropLeft", 2) => erased2("rt.String_dropLeftT"),
        ("rt.String_dropRight", 2) => erased2("rt.String_dropRightT"),
        // #230: the erased-argument form of a twin whose primary takes typed
        // parameters, for a call whose argument lowers to `any`.
        ("rt.String_fromInt", 1) => erased("rt.String_fromIntAnyT", 1, GoTy::Bare(Prim::Str)),
        ("rt.String_join", 2) => erased("rt.String_joinAnyT", 2, GoTy::Bare(Prim::Str)),
        ("rt.Math_round", 1) => erased("rt.Math_roundAnyT", 1, GoTy::Bare(Prim::Int)),
        ("rt.Basics_modBy", 2) => erased("rt.Basics_modByAnyT", 2, GoTy::Bare(Prim::Int)),
        ("rt.Basics_not", 1) => erased("rt.Basics_notAnyT", 1, GoTy::Bare(Prim::Bool)),
        _ => None,
    }
}

fn list_unary_prim_twin(go: &str) -> Option<(&'static str, GoTy)> {
    match go {
        "rt.List_isEmpty" => Some(("rt.List_isEmptyT", GoTy::Bare(Prim::Bool))),
        "rt.List_length" => Some(("rt.List_lengthT", GoTy::Bare(Prim::Int))),
        _ => None,
    }
}

/// The kernel list HOFs that have a fully-typed runtime twin, keyed by the
/// erased symbol the kernel table already resolves to.
///
/// Deliberately NOT the whole `List.*` surface. `foldl`, `find`, `any` and
/// `all` are pure Sky source in `sky-stdlib/Sky/Core/List.sky` — already
/// tail-call-optimised to a Go `for` loop — so there is no `rt.List_*` call
/// site to redirect when they are reached through `Sky.Core.List`; only the
/// kernel pseudo-module reaches `rt.List_foldl`, and specialising one of the
/// two routes would make performance depend on how the user spelled the import.
/// `foldr` IS a kernel alias and IS eligible, and is left for a later tranche:
/// it takes three arguments, so it needs its own accumulator-type proof rather
/// than reusing the two-argument shape below.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ListHof {
    Map,
    Filter,
    FilterMap,
    IndexedMap,
}

impl ListHof {
    fn of(go: &str) -> Option<Self> {
        match go {
            "rt.List_mapAny" => Some(ListHof::Map),
            "rt.List_filterAny" => Some(ListHof::Filter),
            "rt.List_filterMap" => Some(ListHof::FilterMap),
            "rt.List_indexedMap" => Some(ListHof::IndexedMap),
            _ => None,
        }
    }

    /// The `runtime-go/rt` symbol. Each is the exact-semantics twin of the
    /// erased helper it replaces, empty case included — see the comment above
    /// `List_filterMapT` in `rt.go` for why that is not a formality.
    fn typed_symbol(self) -> &'static str {
        match self {
            ListHof::Map => "rt.List_mapT",
            ListHof::Filter => "rt.List_filterT",
            ListHof::FilterMap => "rt.List_filterMapT",
            ListHof::IndexedMap => "rt.List_indexedMapT",
        }
    }
}

/// Is this Go type a thing the emitter may name in a type argument and index a
/// slice of — i.e. is it STATICALLY PROVEN, rather than merely present?
///
/// Three rejections, each for its own reason:
///
///   * `Any` — the erasure itself. A row-polymorphic record reaches here as
///     `Any` (`goty.rs:226-228`: an OPEN row returns `GoTy::Any` so field reads
///     route through the reflective `rt.Field` and the full runtime value
///     survives). A CLOSED record is a `Named("Foo_R")` and is fine.
///   * `TyVar` — a Go generic parameter. Naming it in an instantiation would
///     leak the enclosing function's type parameter into a helper that does not
///     declare it.
///   * `Struct` — an ANONYMOUS struct, and this is the D2 trap, not a
///     stylistic preference. `lower_lambda` re-pins a struct element type to
///     `closure_elem` and WIDENS it to `any` when the body reads a field the
///     subset struct lacks or uses it as a record-update base. A typed loop
///     over a `GoTy::Struct` element would therefore commit to a shape the
///     lambda lowering is still entitled to change underneath it — the same
///     record-narrowing class as issue #166, which passed every corpus gate
///     twice while dropping fields in `12-skyvote` and `16-skychess`.
///
/// Recursive, because a `Named`'s type arguments and a `Slice`'s element are
/// just as capable of being erased as the outer type is.
///
/// `own` lists the type parameters of the generic def being lowered (#229):
/// inside its body they are in scope, so a twin may name them
/// (`rt.List_lengthT[T1]`). Everywhere else it is empty.
fn provable(t: &GoTy, own: &[String]) -> bool {
    // One level per level of the tree it walks: grow the stack on demand.
    base::ensure_stack(|| match t {
        GoTy::TyVar(n) => own.contains(n),
        GoTy::Any | GoTy::Struct(_) => false,
        GoTy::Bare(_) | GoTy::Unit => true,
        GoTy::Slice(e) => provable(e, own),
        GoTy::Map(k, v) => provable(k, own) && provable(v, own),
        GoTy::Tuple(es) => es.iter().all(|e| provable(e, own)),
        GoTy::Named(_, args) => args.iter().all(|a| provable(a, own)),
        GoTy::Func(ps, r) => ps.iter().all(|p| provable(p, own)) && provable(r, own),
    })
}

/// The element type of a list a STRUCTURAL list twin (`reverse`, `take`,
/// `drop`, `length`, `isEmpty`) may be instantiated at: the twin only moves
/// or counts elements, so any Go type the list really has is exact, `any`
/// included (`[]any`, #230). A type parameter and an anonymous struct are
/// still refused (`provable_or_any`).
fn slice_elem_exact(e: &GoTy, own: &[String]) -> bool {
    provable_or_any(e, own)
}

/// `provable`, with `any` accepted at any depth: the Go type of a value whose
/// Sky type is `any`-represented (`Json.Encode.Value`). A type parameter and
/// an anonymous struct are still refused. Used only where the consumer is a
/// lambda lowered at the same slot (`and_then_plan`).
fn provable_or_any(t: &GoTy, own: &[String]) -> bool {
    base::ensure_stack(|| match t {
        GoTy::TyVar(n) => own.contains(n),
        GoTy::Any | GoTy::Bare(_) | GoTy::Unit => true,
        GoTy::Struct(_) => false,
        GoTy::Slice(e) => provable_or_any(e, own),
        GoTy::Map(k, v) => provable_or_any(k, own) && provable_or_any(v, own),
        GoTy::Tuple(es) => es.iter().all(|e| provable_or_any(e, own)),
        GoTy::Named(_, args) => args.iter().all(|a| provable_or_any(a, own)),
        GoTy::Func(ps, r) => ps.iter().all(|p| provable_or_any(p, own)) && provable_or_any(r, own),
    })
}

/// Narrow an operand of a Go string `+` to `string`. A statically-`string`
/// operand passes through unchanged; anything else (an `any`-typed kernel
/// return, a flex case binder) routes through `rt.AsString` so `go build`
/// accepts `string + string` rather than rejecting `string + any`.
fn coerce_to_str(e: GoExpr) -> GoExpr {
    if e.ty == GoTy::Bare(Prim::Str) {
        return e;
    }
    let from = e.ty.clone();
    GoExpr::new(
        GoExprKind::Coerce {
            inner: Box::new(e),
            from,
            to: GoTy::Bare(Prim::Str),
            reason: CoerceReason::FfiReturn,
        },
        GoTy::Bare(Prim::Str),
    )
}

/// A checked Int `+`/`-`/`*` over two Go `int` operands (v0.33.0 P6): the
/// typed runtime helper `rt.AddInt` / `rt.SubInt` / `rt.MulInt` checks the
/// result and raises the classified NumericOverflow
/// (runtime-go/rt/int_checked.go). Nothing is folded here: the helpers are
/// inlinable, so the Go compiler folds two constant operands itself, and two
/// literals whose result does not fit still build (Go rejects an overflowing
/// constant expression, which `9223372036854775807 + 1` was before) and fail
/// loudly when they run. Each new call stands exactly where the native
/// operator stood, which `xtask emit-diff`'s `checked-int-ops` rule reads back.
fn checked_int_binop(op: &str, l: GoExpr, r: GoExpr) -> GoExpr {
    let int = GoTy::Bare(Prim::Int);
    let helper = match op {
        "+" => "rt.AddInt",
        "-" => "rt.SubInt",
        _ => "rt.MulInt",
    };
    call_rt(helper, vec![l, r], int)
}

fn go_binop(op: &str) -> Option<GoBin> {
    Some(match op {
        "+" => GoBin::Add,
        "-" => GoBin::Sub,
        "*" => GoBin::Mul,
        "==" => GoBin::Eq,
        "/=" => GoBin::Ne,
        "<" => GoBin::Lt,
        ">" => GoBin::Gt,
        "<=" => GoBin::Le,
        ">=" => GoBin::Ge,
        "&&" => GoBin::And,
        "||" => GoBin::Or,
        _ => return None,
    })
}

fn is_cmp(op: &str) -> bool {
    matches!(op, "==" | "/=" | "<" | ">" | "<=" | ">=")
}

fn tuple_type_args(t: &GoTy) -> String {
    if let GoTy::Tuple(xs) = t {
        // Typed-tuple codegen: each element renders
        // to its concrete Go type, so a `(String, Int)` literal emits
        // `rt.T2[string, int]{…}`. A floor/type-var element is `GoTy::Any`,
        // which renders to `"any"` — so a partially-typed tuple keeps that
        // position `any` (e.g. `rt.T2[any, int]`). Phase 0 hardened the
        // runtime reflection sites (fst/snd/Dict.fromList) so these typed
        // instantiations flow soundly.
        let parts: Vec<String> = xs.iter().map(render_goty).collect();
        format!("[{}]", parts.join(", "))
    } else {
        String::new()
    }
}

/// A local Go-*type* renderer for the Raw ADT/record constructor strings. Types
/// only — expressions are always proper IR nodes (keeps `codegen` a leaf, no
/// crate cycle). Mirrors `codegen::render_ty`.
fn render_goty(t: &GoTy) -> String {
    // One level per level of the tree it walks: grow the stack on demand.
    base::ensure_stack(|| {
        match t {
            GoTy::Bare(p) => p.go_name().to_string(),
            GoTy::Unit => "struct{}".to_string(),
            GoTy::Any => "any".to_string(),
            // A Set's declared type names its element; its Go type is `any`.
            GoTy::Named(n, _) if n == crate::ir::SET_DECLARED => "any".to_string(),
            GoTy::Named(n, args) if args.is_empty() => n.clone(),
            GoTy::Named(n, args) => {
                let a: Vec<String> = args.iter().map(render_goty).collect();
                format!("{n}[{}]", a.join(", "))
            }
            GoTy::Slice(t) => format!("[]{}", render_goty(t)),
            GoTy::Map(_, v) => format!("rt.SkyDict[{}]", render_goty(v)),
            GoTy::Func(ps, r) => {
                let a: Vec<String> = ps.iter().map(render_goty).collect();
                format!("func({}) {}", a.join(", "), render_goty(r))
            }
            // Tuples render as the runtime `rt.TN[…]` generic instantiation with
            // each element's concrete Go type (typed-tuple codegen). A
            // `GoTy::Any` element renders to `"any"`, so a floor/type-var position
            // stays `any` (partial typing, e.g. `rt.T2[any, int]`). Phase 0
            // hardened the runtime reflection sites to accept these typed shapes.
            GoTy::Tuple(xs) => match xs.len() {
                // Typed structs `rt.T2`..`rt.T9`; arity ≥10 → slice-backed
                // `rt.SkyTupleN` (must match codegen::render_tuple_ty + lower_tuple).
                2..=9 => format!(
                    "rt.T{}[{}]",
                    xs.len(),
                    xs.iter().map(render_goty).collect::<Vec<_>>().join(", ")
                ),
                _ => "rt.SkyTupleN".to_string(),
            },
            GoTy::TyVar(n) => n.clone(),
            GoTy::Struct(fs) => {
                let parts: Vec<String> = fs
                    .iter()
                    .map(|(n, t)| format!("{} {}", n.as_str(), render_goty(t)))
                    .collect();
                format!("struct{{ {} }}", parts.join("; "))
            }
        }
    })
}

#[cfg(test)]
mod qualified_type_tests {
    use super::*;
    use crate::goty::{sky_ty_to_go, TypeEnv};
    use crate::ir::GoTy;
    use hir::SourceDb;

    fn parse_mod(src: &str) -> syntax::Parse {
        syntax::parse(src, base::FileId(0))
    }

    /// Regression: a union variant field typed with a QUALIFIED cross-module type
    /// (`A.Msg`) must resolve to that module's Go type (`A_Msg`), distinct from a
    /// same-module local `Msg` (`B_Msg`). Before qualifier preservation, `A.Msg`
    /// collapsed to bare `Msg` at `ast_type_to_ty` and resolved (wrongly) to
    /// `B_Msg` — so a cross-module-field union could not be sealed with the
    /// correct field type (the `rt.Coerce: expected <nil>, got int` panic class in
    /// `10-live-component`).
    #[test]
    fn qualified_variant_field_resolves_to_declaring_module() {
        let mut db = SourceDb::new();
        db.add_module(
            "A",
            parse_mod("module A exposing (..)\n\ntype Msg = AOne | ATwo Int\n"),
        );
        db.add_module(
            "B",
            parse_mod("module B exposing (..)\n\nimport A\n\ntype Msg = BLocal | Wrap A.Msg\n"),
        );

        let (nominal, nominal_by_module, decls) = collect_types(&db);
        let env = TypeEnv {
            nominal,
            nominal_by_module,
            ..Default::default()
        };

        // B declares its OWN `Msg` (→ `B_Msg`) whose `Wrap` variant carries `A.Msg`.
        let b_msg = decls
            .iter()
            .find(|d| d.go_name == "B_Msg")
            .expect("B_Msg decl present");
        let wrap_args = match &b_msg.kind {
            TypeDeclKind::Adt(vs) => vs
                .iter()
                .find(|(cn, _)| cn == "Wrap")
                .map(|(_, args)| args.clone())
                .expect("Wrap variant present"),
            _ => panic!("B_Msg should be a (sealed-eligible) ADT"),
        };
        assert_eq!(wrap_args.len(), 1, "Wrap carries exactly one field");

        // The qualifier is preserved (requalified to the full declaring module).
        assert_eq!(
            wrap_args[0],
            Ty::app("A.Msg", vec![]),
            "the Wrap field Ty keeps its `A.` qualifier"
        );

        // …and it maps to A's Go type, NOT B's same-named `Msg`.
        assert_eq!(
            sky_ty_to_go(&wrap_args[0], &env),
            GoTy::Named("A_Msg".to_string(), vec![]),
            "A.Msg must resolve to A_Msg (declaring module), not B_Msg"
        );

        // Sanity: a BARE local `Msg` reference inside B still resolves to `B_Msg`
        // (same-module names are byte-identical to pre-fix behaviour).
        assert_eq!(
            sky_ty_to_go_in(&Ty::app("Msg", vec![]), &env, Some("B")),
            GoTy::Named("B_Msg".to_string(), vec![]),
            "a same-module bare `Msg` still resolves to B_Msg"
        );

        // And both distinct Go types actually exist as separate decls.
        assert!(decls.iter().any(|d| d.go_name == "A_Msg"));
        assert!(decls.iter().any(|d| d.go_name == "B_Msg"));
    }

    /// An `import X as C` alias must requalify to the declaring module, so `C.Msg`
    /// (alias) still resolves to `A_Msg`.
    #[test]
    fn aliased_import_qualifier_requalifies_to_module() {
        let mut db = SourceDb::new();
        db.add_module(
            "A",
            parse_mod("module A exposing (..)\n\ntype Msg = AOne | ATwo Int\n"),
        );
        db.add_module(
            "B",
            parse_mod(
                "module B exposing (..)\n\nimport A as C\n\ntype Msg = BLocal | Wrap C.Msg\n",
            ),
        );

        let (nominal, nominal_by_module, decls) = collect_types(&db);
        let env = TypeEnv {
            nominal,
            nominal_by_module,
            ..Default::default()
        };

        let b_msg = decls.iter().find(|d| d.go_name == "B_Msg").unwrap();
        let wrap_args = match &b_msg.kind {
            TypeDeclKind::Adt(vs) => vs
                .iter()
                .find(|(cn, _)| cn == "Wrap")
                .map(|(_, args)| args.clone())
                .unwrap(),
            _ => panic!("B_Msg should be an ADT"),
        };
        // requalified from alias `C` to the full module name `A`.
        assert_eq!(wrap_args[0], Ty::app("A.Msg", vec![]));
        assert_eq!(
            sky_ty_to_go(&wrap_args[0], &env),
            GoTy::Named("A_Msg".to_string(), vec![])
        );
    }
}

#[cfg(test)]
mod memoised_effect_lint_tests {
    //! Unit coverage for the memoised-CAF stale-read lint's decision core (the
    //! classifiers where correctness + false-positive risk live). The end-to-end
    //! firing is exercised by the CLI fixtures / example sweep; here we pin the
    //! kernel/type classification so a future edit can't silently start warning
    //! on the blessed handle pattern or stop warning on a DB read.
    use super::*;

    #[test]
    fn store_read_kernels_classify_but_connect_does_not() {
        // Reads that go stale when frozen.
        assert!(is_store_read_kernel("Db", "query"));
        assert!(is_store_read_kernel("Db", "queryObjects"));
        assert!(is_store_read_kernel("Db", "queryObjectGroups"));
        assert!(is_store_read_kernel("Db", "getById"));
        assert!(is_store_read_kernel("Db", "findManyByField"));
        assert!(is_store_read_kernel("Std.Db", "getById")); // fully-qualified alias
                                                            // The blessed memoised-HANDLE kernels must NOT be reads.
        assert!(!is_store_read_kernel("Db", "connect"));
        assert!(!is_store_read_kernel("Db", "open"));
        assert!(!is_store_read_kernel("Db", "close"));
        // WRITES / DDL are run-once-intended, NOT stale reads (boot initDb).
        assert!(!is_store_read_kernel("Db", "exec"));
        assert!(!is_store_read_kernel("Db", "execRaw"));
        // Env / unrelated kernels are not store reads.
        assert!(!is_store_read_kernel("System", "getenv"));
    }

    #[test]
    fn kernel_effect_covers_fresh_and_read_not_env() {
        assert_eq!(kernel_effect("Time", "now"), Some(EffectKind::Fresh));
        assert_eq!(kernel_effect("Uuid", "v4"), Some(EffectKind::Fresh));
        assert_eq!(kernel_effect("Db", "query"), Some(EffectKind::StoreRead));
        // System.getenv is a read-once-intended pattern (apiKey) — never flagged.
        assert_eq!(kernel_effect("System", "getenv"), None);
        assert_eq!(kernel_effect("Db", "connect"), None);
        // Writes are run-once-intended, not stale reads.
        assert_eq!(kernel_effect("Db", "exec"), None);
    }

    #[test]
    fn stale_data_result_gates_correctly() {
        // Stale-able DATA → fire-eligible.
        assert!(is_stale_data_result(&Ty::app(
            "List",
            vec![Ty::app("Product", vec![])]
        )));
        assert!(is_stale_data_result(&Ty::app("String", vec![])));
        assert!(is_stale_data_result(&Ty::app("Int", vec![])));
        // Result/Task wrapping DATA is transparent → still fire-eligible.
        assert!(is_stale_data_result(&Ty::app(
            "Result",
            vec![
                Ty::app("Error", vec![]),
                Ty::app("List", vec![Ty::app("Post", vec![])])
            ]
        )));

        // Handles / config descriptors → suppressed.
        assert!(!is_stale_data_result(&Ty::app("Db", vec![])));
        assert!(!is_stale_data_result(&Ty::app("Pool", vec![])));
        assert!(!is_stale_data_result(&Ty::app("Std.Db.Db", vec![]))); // qualified
                                                                       // FP1: `products : Store Product` — a table/config descriptor.
        assert!(!is_stale_data_result(&Ty::app(
            "Store",
            vec![Ty::app("Product", vec![])]
        )));
        // FP2: `ensureMigrations : Result Error ()` — a completion signal.
        assert!(!is_stale_data_result(&Ty::app(
            "Result",
            vec![Ty::app("Error", vec![]), Ty::Unit]
        )));
        // `db : Result Error Db` — Result wrapping a handle → suppressed.
        assert!(!is_stale_data_result(&Ty::app(
            "Result",
            vec![Ty::app("Error", vec![]), Ty::app("Db", vec![])]
        )));
        // Unit + function results → suppressed.
        assert!(!is_stale_data_result(&Ty::Unit));
        assert!(!is_stale_data_result(&Ty::Fun(
            Box::new(Ty::Unit),
            Box::new(Ty::app("Int", vec![]))
        )));
    }

    #[test]
    fn merge_prefers_store_read_then_fresh() {
        use EffectKind::*;
        assert_eq!(merge_effect(Some(Fresh), Some(StoreRead)), Some(StoreRead));
        assert_eq!(merge_effect(Some(StoreRead), Some(Fresh)), Some(StoreRead));
        assert_eq!(merge_effect(Some(Fresh), None), Some(Fresh));
        assert_eq!(merge_effect(None, None), None);
    }
}

#[cfg(test)]
mod tco_tests {
    //! Regression: a tail-recursive user function lowers to a `for {}` loop
    //! (param-reassignment + `continue`), NOT a recursive Go self-call — the
    //! Limitation #8 auto-TCO pass. Ported from the oracle
    //! `Sky.Build.TailCallOpt`.
    use super::*;
    use hir::SourceDb;

    fn parse_mod(src: &str) -> syntax::Parse {
        syntax::parse(src, base::FileId(0))
    }

    /// Recursively test whether any `GoStmt` in `body` (or nested) matches `f`.
    fn any_stmt(body: &[GoStmt], f: &dyn Fn(&GoStmt) -> bool) -> bool {
        // One level per level of the tree it walks: grow the stack on demand.
        base::ensure_stack(|| {
            body.iter().any(|s| {
                f(s) || match s {
                    GoStmt::Loop(b) => any_stmt(b, f),
                    GoStmt::If(_, t, e) => any_stmt(t, f) || any_stmt(e, f),
                    GoStmt::IfTypeAssert { then, .. } => any_stmt(then, f),
                    _ => false,
                }
            })
        })
    }

    #[test]
    fn tail_recursive_def_emits_loop_not_recursion() {
        let mut db = SourceDb::new();
        let src = "module Main exposing (main)\n\
                   \n\
                   countDown : Int -> Int -> Int\n\
                   countDown n acc =\n\
                   \x20   if n <= 0 then acc else countDown (n - 1) (acc + 1)\n\
                   \n\
                   main : Int\n\
                   main = countDown 5 0\n";
        let mid = db.add_module("Main", parse_mod(src));
        let out = lower_program(&db, mid);

        let f = out
            .items
            .iter()
            .find_map(|it| match it {
                GoItem::Func(fd) if fd.name == "Main_countDown" => Some(fd),
                _ => None,
            })
            .expect("Main_countDown must be lowered (reachable from main)");

        // (1) The body is a single forever-loop — the TCO wrap.
        assert!(
            matches!(f.body.as_slice(), [GoStmt::Loop(_)]),
            "tail-recursive body must be wrapped in a single `for {{}}` loop, got: {:?}",
            f.body
        );

        // (2) A tail self-call became a `continue` jump.
        assert!(
            any_stmt(&f.body, &|s| matches!(s, GoStmt::Continue)),
            "the tail self-call must lower to `continue`"
        );

        // (3) A param is reassigned before the jump (loop state update).
        assert!(
            any_stmt(&f.body, &|s| matches!(s, GoStmt::Assign(_, _))),
            "the tail jump must reassign a parameter"
        );

        // (4) No recursive Go self-call survives anywhere in the emitted func —
        // the whole point of TCO. `Main_countDown` must not appear in the body's
        // debug rendering (params are `v_*`; the name field is separate).
        let body_dbg = format!("{:?}", f.body);
        assert!(
            !body_dbg.contains("Main_countDown"),
            "TCO'd body must contain NO recursive call to Main_countDown; body: {body_dbg}"
        );
    }

    /// Lower `src` and return the Debug rendering of every emitted item whose
    /// name starts with `Main_` (the functions and their depth twins).
    fn main_items_dbg(src: &str) -> String {
        let mut db = SourceDb::new();
        let mid = db.add_module("Main", parse_mod(src));
        let out = lower_program(&db, mid);
        out.items
            .iter()
            .filter_map(|it| match it {
                GoItem::Func(fd) if fd.name.starts_with("Main_") => Some(format!("{fd:?}")),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// A `let`-bound function whose only self-calls are saturated tail calls
    /// is a `for {}` loop, like a top-level one: no depth twin, no
    /// `rt.RecGuard`, a `continue` per tail call. Before v0.34.4 each call was
    /// a Go call with `rt.RecGuard`, so `f 5000000` ended in RecursionLimit.
    #[test]
    fn let_bound_tail_recursion_emits_a_loop() {
        let cases = [
            // The plain case, unannotated (numeric evidence params).
            (1, "f n =\n    let\n        go i acc =\n            if i <= 0 then acc else go (i - 1) (acc + 1)\n    in\n    go n 0\n"),
            // Annotated.
            (1, "f : Int -> Int\nf n =\n    let\n        go : Int -> Int -> Int\n        go i acc =\n            if i <= 0 then acc else go (i - 1) (acc + 1)\n    in\n    go n 0\n"),
            // A closure that captures an outer variable (`n`, `step`).
            (1, "f : Int -> Int\nf n =\n    let\n        step = 2\n\n        go : Int -> Int -> Int\n        go i acc =\n            if i <= 0 then acc + n else go (i - step) (acc + 1)\n    in\n    go n 0\n"),
            // Nested: a local loop inside another local function.
            (1, "f : Int -> Int\nf n =\n    let\n        outer : Int -> Int\n        outer m =\n            let\n                go : Int -> Int -> Int\n                go i acc =\n                    case i of\n                        0 ->\n                            acc\n\n                        _ ->\n                            go (i - 1) (acc + m)\n            in\n            go m 0\n    in\n    outer n\n"),
            // Inside the tail `else` of a top-level loop.
            (2, "f : Int -> Int\nf n =\n    if n <= 0 then\n        0\n\n    else\n        let\n            go : Int -> Int -> Int\n            go i acc =\n                if i <= 0 then acc else go (i - 1) (acc + 1)\n        in\n        f (go n 0 - n - 1)\n"),
        ];
        for (loops, body) in cases {
            let src = format!(
                "module Main exposing (main)\n\nimport Std.Log exposing (println)\n\n{body}\nmain =\n    println (String.fromInt (f 5))\n"
            );
            let dbg = main_items_dbg(&src);
            assert_eq!(
                dbg.matches("Loop(").count(),
                loops,
                "loops for:\n{body}\n{dbg}"
            );
            assert!(dbg.contains("Continue"), "no tail jump for:\n{body}\n{dbg}");
            assert!(
                !dbg.contains("__skyrec") && !dbg.contains("RecGuard"),
                "a local tail loop must not keep a recursive depth twin:\n{body}\n{dbg}"
            );
        }
    }

    /// The gate still refuses a local function with a NON-tail self-call: it
    /// stays a recursive closure with its depth twin (`rt.RecGuard`).
    #[test]
    fn let_bound_non_tail_recursion_keeps_the_guard() {
        let src = "module Main exposing (main)\n\nimport Std.Log exposing (println)\n\nf : Int -> Int\nf n =\n    let\n        go : Int -> Int\n        go i =\n            if i <= 0 then 0 else 1 + go (i - 1)\n    in\n    go n\n\nmain =\n    println (String.fromInt (f 5))\n";
        let dbg = main_items_dbg(src);
        assert!(
            dbg.contains("RecGuard"),
            "a non-tail local recursion must keep its depth guard:\n{dbg}"
        );
        assert!(!dbg.contains("Continue"), "no tail jump expected:\n{dbg}");
    }

    /// #467: `let` functions that call each other only in tail position are
    /// one loop (a dispatch closure with a tag), with no depth twin and no
    /// `rt.RecGuard`. Before v0.34.5 each call between them was a Go call, and
    /// `isEven 10000000` ended in RecursionLimit.
    #[test]
    fn let_bound_mutual_tail_recursion_emits_one_loop() {
        let cases = [
            "f n =\n    let\n        even k =\n            if k == 0 then True else odd (k - 1)\n\n        odd k =\n            if k == 0 then False else even (k - 1)\n    in\n    even n\n",
            "f : Int -> Bool\nf n =\n    let\n        even : Int -> Bool\n        even k =\n            if k == 0 then True else odd (k - 1)\n\n        odd : Int -> Bool\n        odd k =\n            if k == 0 then False else even (k - 1)\n    in\n    even n\n",
            "f : Int -> Int\nf n =\n    let\n        a : Int -> Int -> Int\n        a i acc =\n            if i <= 0 then acc else b (i - 1) (acc + 1) \"x\"\n\n        b : Int -> Int -> String -> Int\n        b i acc s =\n            case s of\n                \"x\" ->\n                    a (i - 1) (acc + n)\n\n                _ ->\n                    b i acc \"x\"\n    in\n    a n 0\n",
        ];
        for body in cases {
            let src = format!(
                "module Main exposing (main)\n\nimport Std.Log exposing (println)\n\n{body}\nmain =\n    println (if f 5 == f 5 then \"y\" else \"n\")\n"
            );
            let dbg = main_items_dbg(&src);
            assert_eq!(dbg.matches("Loop(").count(), 1, "loops for:\n{body}\n{dbg}");
            assert!(dbg.contains("Continue"), "no tail jump for:\n{body}\n{dbg}");
            assert!(
                !dbg.contains("__skyrec") && !dbg.contains("RecGuard"),
                "a mutual let tail loop must not keep a depth twin:\n{body}\n{dbg}"
            );
        }
    }

    /// The group gate refuses a member with a NON-tail call to another
    /// member: the group keeps its closures and their depth twins.
    #[test]
    fn let_bound_mutual_non_tail_recursion_keeps_the_guard() {
        let src = "module Main exposing (main)\n\nimport Std.Log exposing (println)\n\nf : Int -> Int\nf n =\n    let\n        a : Int -> Int\n        a i =\n            if i <= 0 then 0 else 1 + b (i - 1)\n\n        b : Int -> Int\n        b i =\n            a (i - 1)\n    in\n    a n\n\nmain =\n    println (String.fromInt (f 5))\n";
        let dbg = main_items_dbg(src);
        assert!(
            dbg.contains("RecGuard"),
            "a non-tail mutual recursion must keep its guard:\n{dbg}"
        );
        assert!(!dbg.contains("Continue"), "no tail jump expected:\n{dbg}");
    }
}

#[cfg(test)]
mod erases_against_tests {
    //! The predicate that decides whether a builtin constructor (`Just` / `Ok`
    //! / `Err`) narrows its argument to the payload type. It must say yes to
    //! every shape Go cannot assign (a bare `any`, an erased generic instance)
    //! and no to every shape that already compiles, or it would add a needless
    //! narrowing (a coerce-floor increase).
    use super::*;

    fn named(n: &str, ts: Vec<GoTy>) -> GoTy {
        GoTy::Named(n.to_string(), ts)
    }

    #[test]
    fn an_erased_instance_of_the_payload_erases() {
        let int = GoTy::Bare(Prim::Int);
        let rec = named("Main_Rec_R", vec![]);
        let err = named("Sky_Core_Error_Error", vec![]);
        assert!(erases_against(&GoTy::Any, &rec));
        assert!(erases_against(
            &named("rt.SkyResult", vec![GoTy::Any, GoTy::Any]),
            &named("rt.SkyResult", vec![err.clone(), rec.clone()])
        ));
        assert!(erases_against(
            &named("rt.SkyMaybe", vec![GoTy::Any]),
            &named("rt.SkyMaybe", vec![rec.clone()])
        ));
        assert!(erases_against(
            &GoTy::Slice(Box::new(GoTy::Any)),
            &GoTy::Slice(Box::new(int.clone()))
        ));
        assert!(erases_against(
            &GoTy::Tuple(vec![GoTy::Any, int.clone()]),
            &GoTy::Tuple(vec![rec.clone(), int.clone()])
        ));
    }

    #[test]
    fn a_shape_go_already_assigns_does_not_erase() {
        let int = GoTy::Bare(Prim::Int);
        let rec = named("Main_Rec_R", vec![]);
        let err = named("Sky_Core_Error_Error", vec![]);
        let typed = named("rt.SkyResult", vec![err.clone(), rec.clone()]);
        // Identical, a payload of `any`, a payload position of `any`.
        assert!(!erases_against(&typed, &typed));
        assert!(!erases_against(&typed, &GoTy::Any));
        assert!(!erases_against(
            &typed,
            &named("rt.SkyResult", vec![err.clone(), GoTy::Any])
        ));
        // A named record against an anonymous struct, a variant against its
        // union: Go's own assignability decides, no narrowing is added.
        let anon = GoTy::Struct(vec![(Name::new("N"), int.clone())]);
        assert!(!erases_against(&rec, &anon));
        assert!(!erases_against(
            &named("Main_Fig_Circle_V", vec![]),
            &named("Main_Fig", vec![])
        ));
        assert!(!erases_against(&int, &int));
    }
}

/// The canonical form of an HTTP header name, exactly as Go's
/// `textproto.CanonicalMIMEHeaderKey` computes it (the form the runtime stores
/// request and response header names in): the first letter and every letter
/// after a hyphen upper case, the rest lower case. A name holding a byte that
/// is not a valid header-field byte is returned unchanged, as Go does.
pub(crate) fn canonical_header_name(name: &str) -> String {
    let valid = |b: u8| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b);
    if name.is_empty() || !name.bytes().all(valid) {
        return name.to_string();
    }
    let mut out = String::with_capacity(name.len());
    let mut upper = true;
    for b in name.bytes() {
        let c = if upper {
            b.to_ascii_uppercase()
        } else {
            b.to_ascii_lowercase()
        };
        out.push(c as char);
        upper = b == b'-';
    }
    out
}

#[cfg(test)]
mod canonical_header_name_tests {
    use super::canonical_header_name;

    #[test]
    fn matches_go_canonical_mime_header_key() {
        for (input, want) in [
            ("x-sky-api-key", "X-Sky-Api-Key"),
            ("X-SKY-API-KEY", "X-Sky-Api-Key"),
            ("X-Sky-Api-Key", "X-Sky-Api-Key"),
            ("X-Real-IP", "X-Real-Ip"),
            ("content-type", "Content-Type"),
            ("www-authenticate", "Www-Authenticate"),
            ("x_api_key", "X_api_key"),
            ("bad header", "bad header"),
            ("", ""),
        ] {
            assert_eq!(canonical_header_name(input), want, "{input}");
        }
    }
}

#[cfg(test)]
mod shared_body_owner_tests {
    use super::*;

    #[test]
    fn reached_bodies_share_resolved_arenas_and_preserve_expression_ids() {
        let mut db = hir::SourceDb::new();
        let parsed = syntax::parse(
            "module Main exposing (..)\nhelper x = (x, [x, x])\nmain = helper 7\n",
            base::FileId(0),
        );
        assert!(parsed.errors().is_empty() && parsed.error_node_count() == 0);
        let module = db.add_module("Main", parsed);
        let resolved = db.resolve(module);
        let ids: Vec<_> = resolved.top_defs.iter().map(|d| d.def).collect();
        let body_count = resolved.bodies.len();
        let entries: Vec<_> = ids
            .iter()
            .map(|def| {
                assert!(resolved.bodies.contains_key(def));
                DefBody {
                    owner: std::sync::Arc::clone(&resolved),
                    def: *def,
                    elaborated: None,
                }
            })
            .collect();
        for entry in &entries {
            let original = &resolved.bodies[&entry.def];
            assert!(
                std::ptr::eq(&**entry, original),
                "share the actual Body allocation"
            );
            assert_eq!(entry.root, original.root);
            for (id, expression) in entry.exprs.iter() {
                assert!(
                    std::ptr::eq(expression, &original.exprs[id]),
                    "every ExprId must resolve to the original arena allocation"
                );
            }
        }
        // Dropping a temporary owner must not invalidate entries retained by
        // lowering; a later source revision must not retarget their arenas.
        let first = &entries[0];
        let address = &**first as *const Body;
        let old_root = first.root;
        drop(resolved);
        db.add_module(
            "Main",
            syntax::parse(
                "module Main exposing (..)\nhelper x = 11\nmain = 12\n",
                base::FileId(0),
            ),
        );
        let current = db.resolve(module);
        assert!(!std::sync::Arc::ptr_eq(&current, &first.owner));
        assert_eq!(&**first as *const Body, address);
        assert_eq!(first.root, old_root);
        assert_eq!(first.owner.bodies.len(), body_count);

        // The negative-domain fixture's test-only mutation cannot edit the
        // source snapshot or any other entry sharing that resolved module.
        let mut edited = DefBody {
            owner: std::sync::Arc::clone(&first.owner),
            def: first.def,
            elaborated: None,
        };
        let replacement = edited.exprs.alloc(Expr::Int(99));
        edited.root = Some(replacement);
        assert_eq!(first.root, old_root);
        assert!(!std::ptr::eq(&*edited, &**first));
    }
}

#[cfg(test)]
mod borrowed_parameter_owner_tests {
    use super::*;
    use std::borrow::Borrow;

    // Works unchanged for the old Vec<Ty> and candidate Vec<&Ty> APIs.
    fn as_type<T: Borrow<Ty>>(value: &T) -> &Ty {
        value.borrow()
    }

    fn wide() -> Ty {
        Ty::Record(
            (0..96)
                .map(|i| {
                    (
                        Name::new(&format!("field{i}")),
                        Ty::Tuple(vec![Ty::app("Int", vec![]), Ty::app("String", vec![])]),
                    )
                })
                .collect(),
            None,
        )
    }

    #[test]
    fn peeled_parameters_borrow_signature_nodes_without_recursive_copies() {
        let first = wide();
        let second = Ty::app("List", vec![wide()]);
        let signature = Ty::Fun(
            Box::new(first),
            Box::new(Ty::Fun(Box::new(second), Box::new(Ty::app("Bool", vec![])))),
        );
        let Ty::Fun(first, rest) = &signature else {
            unreachable!()
        };
        let Ty::Fun(second, _) = &**rest else {
            unreachable!()
        };
        let parameters = peel_params(&signature);
        assert_eq!(parameters.len(), 2);
        assert!(
            matches!(&**first, Ty::Record(fields, None) if fields.len() == 96),
            "fixture must carry a real wide nested parameter"
        );
        assert_eq!(as_type(&parameters[0]), &**first);
        assert_eq!(as_type(&parameters[1]), &**second);
        // Both signature and peeled results remain alive. Old recursive clones
        // have equal values but distinct owners; no allocator reuse can mask it.
        assert!(
            std::ptr::eq(as_type(&parameters[0]), &**first),
            "peeling cloned the first full parameter type"
        );
        assert!(
            std::ptr::eq(as_type(&parameters[1]), &**second),
            "peeling cloned the second nested parameter type"
        );
    }

    #[test]
    fn borrowed_peeling_keeps_original_values_order_arity_and_owned_selection() {
        for signature in [
            Ty::Unit,
            Ty::var("a"),
            Ty::Fun(Box::new(wide()), Box::new(Ty::Unit)),
            Ty::Fun(
                Box::new(Ty::var("a")),
                Box::new(Ty::Fun(
                    Box::new(wide()),
                    Box::new(Ty::app("Task", vec![Ty::app("Error", vec![]), Ty::Unit])),
                )),
            ),
        ] {
            // Exact original helper is an independent value/order oracle.
            let original = |sig: &Ty| {
                let mut out = Vec::new();
                let mut current = sig;
                while let Ty::Fun(a, b) = current {
                    out.push((**a).clone());
                    current = b;
                }
                out
            };
            let expected = original(&signature);
            let actual = peel_params(&signature);
            assert_eq!(actual.len(), expected.len());
            let selected_owned: Vec<Ty> = actual.iter().map(|t| as_type(t).clone()).collect();
            assert_eq!(selected_owned, expected);
        }
    }
}
