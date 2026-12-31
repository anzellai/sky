//! The resolver (doc 05 §4-§12). Builds a module environment once (builtins →
//! imports → local decls) then walks each top-level body with a lexical scope
//! stack. Every reference becomes a `Res`; an unresolvable name becomes
//! `Res::Error` + a diagnostic and the walk continues (L7).

use crate::cst;
use crate::db::{ImportSource, SkyDb};
use crate::exports::ModuleExports;
use crate::hir::{
    Body, CaseBranch, Expr, ExprId, LetAnno, LocalDef, PatId, Pattern, TopDef, Type, TypeId,
};
use crate::ids::{CtorRef, DefKind, LocalId, Res, TypeRes};
use crate::kernel::{
    is_reserved_sky_namespace, kernel_functions, BUILTIN_CTORS, BUILTIN_TYPES, BUILTIN_VARS,
    DEFAULT_QUALIFIED_IMPORTS, KERNEL_IMPLICIT_TYPES, PRELUDE_QUALIFIERS,
};
use base::{DefId, FileId, ModuleId, Name, Span};
use diagnostics::Diagnostic;
use indexmap::IndexMap;
use std::collections::{HashMap, HashSet};
use syntax::ast::{self, AstNode};
use syntax::SyntaxKind;

/// Prelude-exposed type + constructor names a user-defined ADT/alias may NOT
/// shadow (oracle: Canonicalise audit §3.2). A user
/// `type Result a = Just a | Nothing` (or any type/ctor reusing one of these
/// names) is a hard canonicalise-time rejection — it silently shadows the
/// Prelude entry and produces confusing downstream errors. The canonical
/// stdlib modules that legitimately DEFINE these (`Sky.Core.Maybe`, …) are
/// never gated here: this diagnostic is surfaced through `check_modules`, which
/// only checks app-code modules (`check_ids`), never the trusted stdlib.
const PRELUDE_RESERVED: &[&str] = &[
    "Int", "Float", "Bool", "String", "Char", "List", "Maybe", "Result", "Task", "Error", "True",
    "False", "Just", "Nothing", "Ok", "Err",
];

/// Synthetic module id for builtin defs (Prelude types/ctors). Never collides
/// with a real module (real ids are small indices).
const BUILTIN_MOD: ModuleId = ModuleId(u32::MAX);

/// What kind of reference an unresolved name was, for the gate report.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RefKind {
    Value,
    Ctor,
    Type,
}

/// A class-(a) unresolved name: should have resolved from Sky / stdlib / Prelude
/// / kernel, but didn't. A genuine resolver gap.
#[derive(Clone, Debug)]
pub struct ClassA {
    pub qualifier: Option<String>,
    pub name: String,
    pub kind: RefKind,
    pub reason: String,
    /// The reference's source span, when the resolver had one (lowering
    /// reports its own `[E1001]` at it).
    pub span: Option<Span>,
}

/// A class-(b) reference into a Go FFI package — expected until the FFI surface
/// (doc 09 / M3) lands.
#[derive(Clone, Debug)]
pub struct ClassB {
    pub package: String,
    pub qualifier: Option<String>,
    pub name: String,
    pub kind: RefKind,
}

/// An LSP reference occurrence: an identifier span and what it resolved to,
/// tagged with the enclosing top-level def (so a `Res::Local` hover can look up
/// its type in the owning body's inference table). Populated additively for the
/// tooling layer (doc 10 §"resolve_at"); ignored by lowering + typecheck.
#[derive(Clone, Debug)]
pub struct RefOcc {
    pub span: Span,
    pub res: Res,
    pub owner: DefId,
}

/// A record-field NAME occurrence — the field-name token span, how to reach the
/// record type it names a field of (`recv`), and the field name. Hover/goto
/// resolve the record type from `owner`'s inferred body to find the field's type
/// and declaration (doc 10). Every syntactic site a field name appears at in an
/// expression or pattern is recorded, not only `recv.field`.
#[derive(Clone, Debug)]
pub struct FieldOcc {
    pub span: Span,
    pub recv: FieldRecv,
    pub field: Name,
    pub owner: DefId,
}

/// Where a [`FieldOcc`]'s record type comes from in the owner's inferred body.
#[derive(Clone, Debug)]
pub enum FieldRecv {
    /// `recv.field` — the receiver expression's type is the record.
    Access(ExprId),
    /// `{ field = … }` / `{ r | field = … }` — the record (or update) expression
    /// itself has the record type.
    Record(ExprId),
    /// `.field` accessor function — its type is `record -> field`.
    Accessor(ExprId),
    /// `{ field }` record pattern — the field binds `local`, whose type IS the
    /// field's type; `fields` are every field the pattern names.
    Pattern { local: LocalId, fields: Vec<Name> },
}

/// A type-name reference occurrence → its type constructor `DefId` (goto/hover
/// on a type name in an annotation or ctor-arg position).
#[derive(Clone, Debug)]
pub struct TypeOcc {
    pub span: Span,
    pub con: DefId,
    pub name: Name,
}

/// A local binder definition site (lambda param / let binding / case-pattern
/// binder) — the goto-def target for a `Res::Local` use.
#[derive(Clone, Debug)]
pub struct BinderDef {
    pub owner: DefId,
    pub local: LocalId,
    pub span: Span,
}

/// A bind line `p <- e` (docs/design/let-bind-lines.md §7): the span of its
/// `<-` token and the synthesised `Call(Var(BindAndThen), [\p -> rest, e])` in
/// `owner`'s body. Hover and go-to-definition on `<-` read the `andThen` the
/// type checker chose for `call`.
#[derive(Clone, Debug)]
pub struct BindOcc {
    pub owner: DefId,
    pub span: Span,
    pub call: ExprId,
}

/// A record-alias field declaration — the goto-def target for a field access,
/// and the source of the DECLARED field type hover renders.
#[derive(Clone, Debug)]
pub struct FieldDecl {
    pub field: Name,
    /// Every field name of the alias, in order. One list per alias, shared by
    /// its fields: a record of N fields holds N names, not N × N (#350 C8).
    pub siblings: std::sync::Arc<[Name]>,
    /// The field NAME token only (never the whole `name : T` node — rename edits
    /// this span, and the node span would overwrite the field's type too).
    pub span: Span,
    /// The declared field type's source span (`T` in `name : T`), if present.
    pub ty_span: Option<Span>,
    /// The record alias the field belongs to.
    pub alias: Name,
    /// Whether the alias takes type parameters (its declared field text may then
    /// name a type variable the use site instantiates).
    pub generic: bool,
}

/// The lexical class of an in-scope UNQUALIFIED name (for `scope_names`, the
/// LSP unqualified-completion index). Value covers ordinary bindings + kernel
/// functions; Ctor covers data constructors; Type covers type constructors +
/// aliases. Additive tooling data — ignored by lowering + typecheck.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScopeNameKind {
    Value,
    Ctor,
    Type,
}

/// The result of resolving one module (doc 05 §1).
///
/// `Clone`: the salsa build path memoises resolution as the `#[salsa::tracked]`
/// `skydb::resolve_query` and hands each caller an owned `Rc<ResolveResult>`
/// (cloned out of the memo, exactly like `module_exports`); the clone is what
/// lets the tracked query's `&ResolveResult` cross the `SkyDb::resolve` seam.
/// `Debug`: used by the incremental-correctness harness' projection.
#[derive(Default, Clone, Debug)]
pub struct ResolveResult {
    pub bodies: IndexMap<DefId, Body>,
    pub top_defs: Vec<TopDef>,
    pub diagnostics: Vec<Diagnostic>,
    pub class_a: Vec<ClassA>,
    pub class_b: Vec<ClassB>,
    // ---- LSP index (doc 10) — additive; empty of consequence to build/check ----
    /// Value/ctor/kernel reference occurrences, span-keyed (resolve_at).
    pub ref_occs: Vec<RefOcc>,
    /// `receiver.field` occurrences.
    pub field_occs: Vec<FieldOcc>,
    /// Type-name reference occurrences.
    pub type_occs: Vec<TypeOcc>,
    /// Local binder definition sites.
    pub binders: Vec<BinderDef>,
    /// Bind lines (`p <- e`) in `let` blocks.
    pub bind_occs: Vec<BindOcc>,
    /// Declaration id → its name-token span (value / type-con / alias / ctor).
    pub def_spans: Vec<(DefId, Span)>,
    /// Record-alias field declarations.
    pub field_decls: Vec<FieldDecl>,
    /// Import qualifier → source module (for qualified completion `M.`).
    pub qualifiers: HashMap<String, ImportSource>,
    /// Every in-scope UNQUALIFIED name (name + lexical class), snapshotted after
    /// environment building: builtins + Prelude, `exposing`-imported names, and
    /// this module's own top-level defs. Powers unqualified completion (bare `pr`
    /// offers `println`); lexical locals are NOT here (they live in `binders`).
    pub scope_names: Vec<(String, ScopeNameKind)>,
    /// Type-name resolution for THIS module: every in-scope type-reference name,
    /// both bare (`"Model"`) and qualified (`"Q.Model"`, keyed by the qualifier
    /// as written — import alias or auto-qualifier), mapped to its resolved
    /// constructor. Lets a downstream crate map a type reference to its DEFINING
    /// module (via `def_loc(con).module`) instead of re-deriving identity from
    /// syntax by bare name — the fix for same-named aliases in different modules
    /// being conflated (issue #164). Foreign (Go FFI) qualifier members are
    /// omitted (they are not Sky type constructors).
    pub type_refs: HashMap<String, TypeRes>,
    /// Every UNQUALIFIED type reference the resolver could not bind (not in
    /// scope, not kernel-implicit), with its span. The resolver accepts these
    /// leniently, because a kernel-backed type (`Dict`, `Set`) has no `.sky`
    /// declaration and an un-imported alias still resolves through the type
    /// checker's program-wide table. `ty::check` decides which of them name no
    /// type at all and reports those as `[E1001]` (`ty::undefined_types`).
    pub lenient_types: Vec<(Name, Span)>,
    /// Every QUALIFIED type reference (`"Time.Parts"`, as written) this module
    /// reported as naming no type (`[E1001]`). The type checker reads it as an
    /// error type, so it never finds a same-named declaration of another
    /// module by its bare name and reports a second, wrong error.
    pub unresolved_type_refs: HashSet<String>,
    /// Every QUALIFIED type reference (`"JsonEnc.Value"`, as written) this
    /// module resolved to a kernel type with no `.sky` declaration. The type
    /// checker never expands such a name through a same-named alias of
    /// another module found by its bare name.
    pub kernel_type_refs: HashSet<String>,
}

/// Resolve a module. Never panics; partial results + diagnostics (L7).
pub fn resolve(db: &dyn SkyDb, module: ModuleId) -> ResolveResult {
    let mut r = Resolver::new(db, module);
    r.build_env();
    r.walk_module();
    // `[E1018]`: a value defined in terms of itself (value_cycle.rs).
    let spans: HashMap<DefId, Span> = r.result.def_spans.iter().copied().collect();
    let names: HashMap<DefId, (String, Option<Span>)> = r
        .result
        .top_defs
        .iter()
        .map(|td| {
            (
                td.def,
                (td.name.as_str().to_string(), spans.get(&td.def).copied()),
            )
        })
        .collect();
    let cycles = crate::value_cycle::check(&r.result.bodies, &names);
    r.result.diagnostics.extend(cycles);
    r.result
}

// ---------------------------------------------------------------------------
// Unqualified-name precedence (doc 05 §6b) — the ambiguity rule
//
// Before this existed, every binding of an unqualified name went into one flat
// `vars` / `ctors` map with a plain `.insert()`, so a name bound by two imports
// silently resolved to whichever import came LAST in the file. Two byte-identical
// programs differing only in the ORDER of two import lines computed different
// values, with no diagnostic either way (`corpus/repro/ambiguous-exposing-all/`).
// Reordering imports is something a formatter, a merge, or an added import does
// routinely, so "last wins" turns a difference that must not matter into a
// different program — the #164 family.
//
// The fix is a PRECEDENCE LATTICE plus a use-site ambiguity error. Every binding
// records which layer it entered scope through; a name bound in several layers
// resolves to the highest one, deterministically and independently of import
// order. Only when the WINNING layer holds two DIFFERENT definitions is the name
// ambiguous — and that is reported at the USE SITE, never at the import.
// ---------------------------------------------------------------------------

/// Precedence layer of an unqualified binding. Higher wins outright, with no
/// diagnostic; a tie inside the winning layer is the ambiguity error.
///
/// The layering is what makes the rule non-breaking. A naive "bound twice =
/// error" rule rejects working programs today: `import Sky.Core.Prelude exposing
/// (..)` together with `import Sky.Core.Math exposing (..)` already binds `abs` /
/// `min` / `max` / `sqrt` twice, and real examples do exactly that. Prelude sits
/// in [`Ambient`](BindLayer::Ambient), so an explicit import shadows it silently
/// — which is both what happens today and what Elm does with its implicit
/// `Basics`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum BindLayer {
    /// Unconditional builtins (`BUILTIN_VARS` / `BUILTIN_CTORS`) and the
    /// autoloaded Prelude ([`AMBIENT_IMPORTS`]). The user did not choose these:
    /// `sky init`'s templates emit `import Sky.Core.Prelude exposing (..)`
    /// unconditionally and AGENTS.md documents the module as autoloaded, so its
    /// presence is not an authorial claim on the name and must never make an
    /// explicit import ambiguous.
    Ambient = 0,
    /// `import M exposing (..)` — a BULK claim on whatever `M` happens to export
    /// today. Two of these claiming one name is the defect this rule closes.
    Open = 1,
    /// `import M exposing (name)` — the author named this binding specifically.
    /// A more precise claim than `(..)`, so it wins over one; two explicit lists
    /// naming the same thing are equally deliberate and stay ambiguous.
    Explicit = 2,
    /// Defined in this module. Always wins — a local shadowing an import is
    /// long-standing legal Sky (doc 05 C7) and stays legal, silently.
    Local = 3,
}

/// The `Sky.Core.Basics` names every module sees with no import (v0.35.0,
/// Elm's `Basics`): the `Order` type with its constructors `LT` / `EQ` / `GT`,
/// and `compare`. See [`Resolver::bind_ambient_basics`].
pub(crate) const AMBIENT_BASICS: &[&str] = &["Order", "compare"];

/// Imports whose bindings enter at [`BindLayer::Ambient`] — see the enum.
///
/// Both spellings of the prelude are listed because `kernel::KERNEL_MODULES`
/// maps them to the SAME pseudo-module (`Basics`). Keying ambient-ness on the
/// path alone would otherwise make `import Sky.Core.Basics exposing (..)` +
/// `import Sky.Core.Math exposing (..)` ambiguous on `abs` while the
/// `Sky.Core.Prelude` spelling of the identical program compiled — the layer a
/// binding lands in must not depend on which alias of one module was written.
const AMBIENT_IMPORTS: &[&str] = &["Sky.Core.Prelude", "Sky.Core.Basics"];

/// One binding of one unqualified name, with the provenance an ambiguity error
/// needs: which layer it came in through, which module it came from, and the
/// qualifier that would disambiguate it at a use site.
#[derive(Clone)]
struct Origin {
    layer: BindLayer,
    /// The import path as written (`Std.Html.Attributes`) — what the error names.
    module: String,
    /// The qualifier a use site can write to select THIS binding (`Attr`, `Html`
    /// …). `None` when the import binds no qualifier (auto-qualifier suppressed
    /// by explicit-alias-wins, doc 05 §6), in which case the error tells the user
    /// to add an alias instead of offering a qualified form that would not
    /// compile.
    qualifier: Option<String>,
    /// Identity of the thing bound. Two origins with EQUAL keys are the same
    /// definition reached by two routes (a re-export, or a module imported twice)
    /// and are NOT ambiguous — only genuinely different definitions are.
    key: String,
    /// What `vars` / `ctors` should map the name to if this origin wins.
    res: Res,
}

/// One binding of one unqualified TYPE name.
///
/// Separate from [`Origin`] because a type binding carries a [`TypeRes`] rather
/// than a [`Res`], and because its identity needs a third state that values do
/// not have — see [`TypeKey`].
#[derive(Clone)]
struct TypeOrigin {
    layer: BindLayer,
    module: String,
    qualifier: Option<String>,
    key: TypeKey,
    res: TypeRes,
}

/// Identity of a type binding, for the "same type reached twice" test.
///
/// The extra state versus [`res_key`] is [`Opaque`](TypeKey::Opaque), and it is
/// the whole reason the type namespace was excluded from `[E1012]` when the
/// value lattice landed. Several type paths SYNTHESISE a `DefId` for a name the
/// target module does not really export, so a `DefId` comparison can report two
/// identities for one conceptual type and reject a working program — the #164
/// failure mode. Rather than compare fabricated identities, a binding whose
/// identity was fabricated says so, and an ambiguity verdict involving one is
/// never reached.
///
/// That is deliberately conservative: it trades false REJECTIONS (which break
/// working programs and get reverted) for false NEGATIVES (which leave today's
/// behaviour exactly as it is). The lenient sites are individually narrowed
/// first — see `kernel_implicit_type_def` and `chase_reexported_type` — so
/// `Opaque` is the residue, not the rule.
#[derive(Clone, PartialEq, Eq)]
enum TypeKey {
    /// A real, comparable identity: this name was found in the target module's
    /// published exports, declared locally, or is a builtin / kernel-implicit
    /// type with ONE program-wide `DefId`.
    Id(String),
    /// The identity was fabricated because nothing authoritative was available
    /// (a Go FFI type, or a re-export that could not be chased to its
    /// declaration). Never compares equal to anything, including itself, so it
    /// can neither create nor join an ambiguity.
    Opaque,
}

/// Depth-first search over alias-to-alias edges: true when `target` is
/// reachable again from `at`. On success `path` holds the chain from `target`
/// back to `target` (`Node -> Node`, `A -> B -> A`), for the `[E1016]` message.
fn alias_cycle(
    target: &str,
    at: &str,
    edges: &HashMap<&str, Vec<&str>>,
    seen: &mut HashSet<String>,
    path: &mut Vec<String>,
) -> bool {
    for next in edges.get(at).map(Vec::as_slice).unwrap_or(&[]) {
        if *next == target {
            path.push(target.to_string());
            return true;
        }
        if seen.insert((*next).to_string()) {
            path.push((*next).to_string());
            if alias_cycle(target, next, edges, seen, path) {
                return true;
            }
            path.pop();
        }
    }
    false
}

/// The ambiguity key of a kernel-implicit type binding. It is the interned
/// `BUILTIN_MOD` `DefId` itself, written exactly as a builtin type's key, so a
/// kernel pseudo-module that re-exposes a builtin (`import Sky.Core.Prelude
/// exposing (String, Int)`) is the SAME binding as the ambient builtin, not a
/// second one (C-14: that import used to be `[E1012] Ambiguous type String`).
/// `name` is listed in the kernel function table of `pseudo`. Such a member
/// stays a kernel reference under a bare qualifier, as before. Every other
/// name may resolve to the qualifier's stdlib home.
fn is_enumerated_kernel_member(pseudo: &str, name: &str) -> bool {
    crate::kernel::kernel_functions(pseudo).is_some_and(|fns| fns.contains(&name))
}

fn kernel_implicit_key(con: DefId) -> TypeKey {
    TypeKey::Id(format!("def:{}", con.0))
}

/// Identity of a resolution, for the "same definition reached twice" test.
fn res_key(r: &Res) -> String {
    match r {
        Res::Def(d) => format!("def:{}", d.0),
        Res::Kernel { module, func } => format!("kernel:{}.{}", module.as_str(), func.as_str()),
        Res::Foreign { package, name } => format!("ffi:{}.{}", package.as_str(), name.as_str()),
        Res::Ctor(c) => format!("ctor:{}", c.def.0),
        Res::Local(l) => format!("local:{}", l.0),
        Res::BindAndThen => "bind-and-then".to_string(),
        Res::Error => "error".to_string(),
    }
}

/// The import currently being processed, so the `bind_*` helpers can stamp
/// provenance without every one of them taking four more parameters.
#[derive(Clone)]
struct ImportCtx {
    module: String,
    qualifier: Option<String>,
    layer: BindLayer,
}

/// Outcome of applying the precedence lattice to one name's origins.
enum Settled {
    /// One definition wins its layer outright — bind it, say nothing.
    Winner(Res),
    /// The winning layer holds several DIFFERENT definitions.
    Ambiguous(Vec<Origin>),
}

/// Apply the lattice to one name. `None` when the name was bound once (the
/// overwhelming majority — nothing to settle, and nothing to re-insert).
fn settle_one(origins: &[Origin]) -> Option<Settled> {
    if origins.len() < 2 {
        return None;
    }
    let top = origins.iter().map(|o| o.layer).max()?;
    // Distinct DEFINITIONS in the winning layer. The same definition reached
    // twice — a re-export, a module imported under two forms, `exposing (..)`
    // plus `exposing (name)` on one module — is one binding, not a conflict.
    let mut distinct: Vec<&Origin> = Vec::new();
    for o in origins.iter().filter(|o| o.layer == top) {
        if !distinct.iter().any(|d| d.key == o.key) {
            distinct.push(o);
        }
    }
    match distinct.len() {
        0 => None,
        1 => Some(Settled::Winner(distinct[0].res.clone())),
        _ => Some(Settled::Ambiguous(distinct.into_iter().cloned().collect())),
    }
}

/// Outcome of applying the precedence lattice to one TYPE name's origins.
enum SettledType {
    Winner(TypeRes),
    Ambiguous(Vec<TypeOrigin>),
}

/// [`settle_one`] for the type namespace. Same lattice, one extra rule: an
/// [`Opaque`](TypeKey::Opaque) identity cannot be told apart from anything, so a
/// winning layer containing one is never called ambiguous — it resolves to the
/// last binding, exactly as it did before this rule existed.
fn settle_one_type(origins: &[TypeOrigin]) -> Option<SettledType> {
    if origins.len() < 2 {
        return None;
    }
    let top = origins.iter().map(|o| o.layer).max()?;
    let winning: Vec<&TypeOrigin> = origins.iter().filter(|o| o.layer == top).collect();
    // Any fabricated identity in the winning layer disqualifies the whole
    // verdict. Reporting on it would be guessing that two names we could not
    // resolve denote different types, which is precisely the guess that
    // manufactures false rejections.
    if winning.iter().any(|o| o.key == TypeKey::Opaque) {
        return winning.last().map(|o| SettledType::Winner(o.res));
    }
    let mut distinct: Vec<&TypeOrigin> = Vec::new();
    for o in &winning {
        if !distinct.iter().any(|d| d.key == o.key) {
            distinct.push(o);
        }
    }
    match distinct.len() {
        0 => None,
        1 => Some(SettledType::Winner(distinct[0].res)),
        _ => Some(SettledType::Ambiguous(
            distinct.into_iter().cloned().collect(),
        )),
    }
}

/// `[E1017]`: the constructors an IMPORTED winner hides.
///
/// The lattice lets a higher layer win silently, which is right for values
/// (`import Sky.Core.Math exposing (..)` over the Prelude's `abs`) but wrong
/// for constructors. A constructor is both a value and a pattern head, and the
/// two candidates belong to different TYPES, so the hidden one never fails
/// loudly: `import Sky.Config exposing (LogLevel(..))` made a bare `Error`
/// mean `LogLevel.Error`, and a program that meant the Prelude's `Error kind
/// info` got `type mismatch: LogLevel vs ErrorKind -> _` with no mention of the
/// import. Elm reports a constructor exposed twice as ambiguous.
///
/// Returns the winner and the DIFFERENT constructors it hides when the winner
/// came in through an import (`Open` / `Explicit`). A local definition still
/// wins silently (doc 05 C7). The `BUILTIN_CTORS` (`True`, `Just`, `Ok`, …)
/// never count as hidden: they are the Prelude's spelling of the stdlib's own
/// `Bool` / `Maybe` / `Result` constructors, which a user module cannot declare
/// (`[E1004]`), so `import Sky.Core.Maybe exposing (Maybe(..))` restates them
/// rather than hiding them.
/// Key prefix of a `BUILTIN_CTORS` binding. Distinct from every `ctor:<DefId>`
/// key, as the `DefId` form already was, so ambiguity is unchanged.
const BUILTIN_CTOR_KEY: &str = "builtin-ctor:";

fn ctor_shadow(origins: &[Origin]) -> Option<(Origin, Vec<Origin>)> {
    if origins.len() < 2 {
        return None;
    }
    let top = origins.iter().map(|o| o.layer).max()?;
    if !matches!(top, BindLayer::Open | BindLayer::Explicit) {
        return None;
    }
    let winner = origins.iter().find(|o| o.layer == top)?;
    let mut hidden: Vec<Origin> = Vec::new();
    for o in origins.iter().filter(|o| o.layer < top) {
        let builtin = o.key.starts_with(BUILTIN_CTOR_KEY);
        if builtin || o.key == winner.key || hidden.iter().any(|h| h.key == o.key) {
            continue;
        }
        hidden.push(o.clone());
    }
    if hidden.is_empty() {
        None
    } else {
        Some((winner.clone(), hidden))
    }
}

fn join_and(items: &[String]) -> String {
    join_with(items, "and")
}

fn join_or(items: &[String]) -> String {
    join_with(items, "or")
}

fn join_with(items: &[String], conj: &str) -> String {
    match items {
        [] => String::new(),
        [a] => a.clone(),
        [a, b] => format!("{a} {conj} {b}"),
        _ => {
            let (last, head) = items.split_last().unwrap();
            format!("{}, {conj} {last}", head.join(", "))
        }
    }
}

struct Resolver<'a> {
    db: &'a dyn SkyDb,
    module: ModuleId,
    file: FileId,

    // module-level namespaces
    vars: IndexMap<String, Res>,
    ctors: IndexMap<String, CtorRef>,
    types: IndexMap<String, TypeRes>,
    qual_vars: HashMap<String, HashMap<String, Res>>,
    qual_ctors: HashMap<String, HashMap<String, CtorRef>>,
    qual_types: HashMap<String, HashMap<String, TypeResEntry>>,
    import_aliases: HashMap<String, ImportSource>,
    /// The exports of each bare kernel qualifier's home module (`Task` ->
    /// `Sky.Core.Task`), read on demand by [`Resolver::implicit_home_exports`].
    /// `None` when no import-free home applies.
    implicit_homes: HashMap<String, Option<std::rc::Rc<ModuleExports>>>,
    /// The kernel-backed type names each home module uses itself, read on
    /// demand by [`Resolver::home_kernel_types`].
    home_kernel_types: HashMap<ModuleId, std::rc::Rc<HashSet<String>>>,
    /// Kernel pseudo-modules imported with `exposing (..)` — a lenient fallback
    /// for bare names we can't enumerate (no static kernel-function table).
    kernel_open: Vec<String>,
    /// A Go FFI package imported with `exposing (..)` — bare unresolved names
    /// are attributed to it (class-b), not a resolver gap.
    foreign_open: Option<String>,
    /// Modules imported with `exposing (..)`: a bare name a release removed
    /// from one of them names its replacement (`removed_name_hint`).
    open_modules: Vec<String>,

    /// Provenance for every unqualified binding, parallel to `vars` / `ctors`
    /// (doc 05 §6b). Written by `bind_var` / `bind_ctor`, consumed once by
    /// `settle_precedence` at the end of `build_env`.
    var_origins: HashMap<String, Vec<Origin>>,
    ctor_origins: HashMap<String, Vec<Origin>>,
    /// Provenance for every unqualified TYPE binding, parallel to `types`.
    type_origins: HashMap<String, Vec<TypeOrigin>>,
    /// Names whose winning layer holds two or more DIFFERENT definitions. The
    /// binding in `vars` / `ctors` is left alone (so resolution stays total);
    /// the error is raised when a use site actually reads the name.
    ambiguous_vars: HashMap<String, Vec<Origin>>,
    ambiguous_ctors: HashMap<String, Vec<Origin>>,
    ambiguous_types: HashMap<String, Vec<TypeOrigin>>,
    /// The number of type parameters of each type this module declares, by
    /// its `DefId` (#353, [`Self::check_type_arity`]).
    local_type_arity: HashMap<DefId, u16>,
    /// `unique_stdlib_alias` answers by name. Each answer reads the exports of
    /// every stdlib module, and `module_exports` is not memoised, so the arity
    /// check (one call per bare kernel type name) tripled type-check time.
    stdlib_alias_cache: HashMap<String, Option<TypeRes>>,
    /// `declared_arity` of a type of another module, by its `DefId`. The
    /// answer reads that module's exports, which are not memoised.
    imported_arity_cache: HashMap<DefId, Option<u16>>,
    /// Constructor names whose imported winner hides a DIFFERENT constructor
    /// from a lower layer (`[E1017]`, see [`ctor_shadow`]). Reported at the use
    /// site, like `[E1012]`; an import that is never read stays legal.
    shadowed_ctors: HashMap<String, (Origin, Vec<Origin>)>,
    /// The import being processed, for provenance stamping. `None` outside
    /// `process_import` (builtins and local decls stamp their layer directly).
    cur_import: Option<ImportCtx>,
    /// `(name, span-start)` pairs already reported ambiguous, so one reference
    /// visited twice (or a name read in a re-walked body) reports once.
    reported_ambiguous: HashSet<(String, u32)>,

    // lexical scope
    scopes: Vec<HashMap<String, LocalId>>,
    next_local: u32,
    /// When set, `bind_local` reuses an existing same-name binding in the
    /// current scope instead of allocating a fresh id. Used when resolving a
    /// destructure pattern whose binder names were already bound by the `let`
    /// pre-pass — so the pattern's `Var` ids match the ids the body references.
    reuse_binders: bool,
    /// Names a `let` block defines AFTER a bind line, with the line that
    /// reads them (docs/design/let-bind-lines.md §2). Read only to add the
    /// "a bind line splits the block" hint to an `[E1001]`. A stack: one
    /// frame per `let` segment being resolved.
    hidden_by_bind: Vec<BindFrame>,
    /// Non-zero suppresses diagnostics/class tracking (interpolation interior,
    /// which the oracle never rejects — doc 03 §1.6).
    quiet: u32,

    /// The DefId of the top-level def whose body is currently being walked —
    /// tags LSP occurrences so a local hover can find the owning body's types.
    current_owner: Option<DefId>,

    body: Body,
    result: ResolveResult,
}

#[derive(Clone)]
enum TypeResEntry {
    /// A real (dep/local) type constructor.
    Res(TypeRes),
    /// A foreign (Go FFI) type qualifier member.
    Foreign(String),
}

/// What a type `Q.Name` names when `Q` is a bare kernel qualifier that no
/// import binds ([`Resolver::implicit_home_type`]).
enum ImplicitType {
    /// A type the qualifier's import-free home exports.
    Home(TypeRes),
    /// A kernel-backed type with no `.sky` declaration (`Dict.Dict`), or a
    /// qualifier with no import-free home: the nominal kernel type, as before.
    Fallthrough,
    /// Neither: `[E1001]`.
    Unknown,
}

impl<'a> Resolver<'a> {
    fn new(db: &'a dyn SkyDb, module: ModuleId) -> Self {
        Resolver {
            db,
            module,
            file: FileId(module.index()),
            vars: IndexMap::new(),
            ctors: IndexMap::new(),
            types: IndexMap::new(),
            qual_vars: HashMap::new(),
            qual_ctors: HashMap::new(),
            qual_types: HashMap::new(),
            import_aliases: HashMap::new(),
            implicit_homes: HashMap::new(),
            home_kernel_types: HashMap::new(),
            kernel_open: Vec::new(),
            open_modules: Vec::new(),
            foreign_open: None,
            var_origins: HashMap::new(),
            ctor_origins: HashMap::new(),
            type_origins: HashMap::new(),
            ambiguous_vars: HashMap::new(),
            ambiguous_ctors: HashMap::new(),
            shadowed_ctors: HashMap::new(),
            ambiguous_types: HashMap::new(),
            local_type_arity: HashMap::new(),
            stdlib_alias_cache: HashMap::new(),
            imported_arity_cache: HashMap::new(),
            cur_import: None,
            reported_ambiguous: HashSet::new(),
            scopes: Vec::new(),
            next_local: 0,
            reuse_binders: false,
            hidden_by_bind: Vec::new(),
            quiet: 0,
            current_owner: None,
            body: Body::default(),
            result: ResolveResult::default(),
        }
    }

    // ---- LSP occurrence recording (doc 10) — additive, no build/check effect -

    #[inline]
    fn span_of(&self, range: syntax::TextRange) -> Span {
        Span::new(self.file, u32::from(range.start()), u32::from(range.end()))
    }

    fn owner(&self) -> DefId {
        self.current_owner.unwrap_or(DefId(u32::MAX))
    }

    fn record_ref(&mut self, range: syntax::TextRange, res: Res) {
        if self.quiet > 0 {
            return;
        }
        let span = self.span_of(range);
        let owner = self.owner();
        self.result.ref_occs.push(RefOcc { span, res, owner });
    }

    fn record_field_occ(&mut self, range: syntax::TextRange, recv: FieldRecv, field: &str) {
        if self.quiet > 0 {
            return;
        }
        let span = self.span_of(range);
        let owner = self.owner();
        self.result.field_occs.push(FieldOcc {
            span,
            recv,
            field: Name::new(field),
            owner,
        });
    }

    fn record_binder(&mut self, range: syntax::TextRange, local: LocalId) {
        if self.quiet > 0 {
            return;
        }
        let span = self.span_of(range);
        let owner = self.owner();
        self.result.binders.push(BinderDef { owner, local, span });
        // A binder is also a hoverable use-site of the local it introduces.
        self.result.ref_occs.push(RefOcc {
            span,
            res: Res::Local(local),
            owner,
        });
    }

    fn record_type_occ(&mut self, range: syntax::TextRange, name: &str) {
        if self.quiet > 0 {
            return;
        }
        if let Some(tr) = self.types.get(name).copied() {
            self.result.type_occs.push(TypeOcc {
                span: self.span_of(range),
                con: tr.con,
                name: Name::new(name),
            });
        }
    }

    /// LSP: a QUALIFIED type reference (`T.User`, `Ui.Element`) → a type
    /// occurrence over its final name token, when it resolved to a real type
    /// constructor. Reads the identity `type_qual` already chose; interns nothing.
    fn record_qual_type_occ(&mut self, node: &syntax::SyntaxNode, id: TypeId, name: &str) {
        if self.quiet > 0 {
            return;
        }
        let Type::Con { con: Some(tr), .. } = &self.body.types[id] else {
            return;
        };
        let con = tr.con;
        let Some(tok) = cst::last_upper_tok(node) else {
            return;
        };
        self.result.type_occs.push(TypeOcc {
            span: self.span_of(tok.text_range()),
            con,
            name: Name::new(name),
        });
    }

    fn def(&self, module: ModuleId, name: &str, kind: DefKind) -> DefId {
        self.db.intern_def(module, &Name::new(name), kind)
    }

    // ---- unqualified binding + precedence (doc 05 §6b) -------------------

    /// Bind an unqualified VALUE name, recording which layer it entered through.
    ///
    /// The `vars.insert` is kept verbatim so that, for every name bound exactly
    /// once, this is byte-for-byte the old behaviour. `settle_precedence` only
    /// revisits names with more than one origin.
    fn bind_var(&mut self, name: String, res: Res, layer: BindLayer) {
        let origin = self.origin_of(layer, res_key(&res), res.clone());
        self.var_origins
            .entry(name.clone())
            .or_default()
            .push(origin);
        self.vars.insert(name, res);
    }

    /// Stamp the current provenance (import in flight, or this module) onto a
    /// binding at `layer`.
    fn origin_of(&self, layer: BindLayer, key: String, res: Res) -> Origin {
        match &self.cur_import {
            Some(c) => Origin {
                layer,
                module: c.module.clone(),
                qualifier: c.qualifier.clone(),
                key,
                res,
            },
            None => Origin {
                layer,
                module: self.self_module_name(),
                qualifier: None,
                key,
                res,
            },
        }
    }

    /// Bind an unqualified VALUE name at the layer of the import being processed.
    fn bind_var_imported(&mut self, name: String, res: Res) {
        let layer = self
            .cur_import
            .as_ref()
            .map(|c| c.layer)
            .unwrap_or(BindLayer::Open);
        self.bind_var(name, res, layer);
    }

    /// Bind an unqualified CONSTRUCTOR name. Same contract as [`bind_var`].
    fn bind_ctor(&mut self, name: String, ctor: CtorRef, layer: BindLayer) {
        self.bind_ctor_keyed(name, ctor, layer, "ctor:");
    }

    /// [`bind_ctor`] with the identity-key prefix chosen by the caller
    /// (`BUILTIN_CTOR_KEY` for the `BUILTIN_CTORS`, see [`ctor_shadow`]).
    fn bind_ctor_keyed(&mut self, name: String, ctor: CtorRef, layer: BindLayer, prefix: &str) {
        let origin = self.origin_of(
            layer,
            format!("{prefix}{}", ctor.def.0),
            Res::Ctor(ctor.clone()),
        );
        self.ctor_origins
            .entry(name.clone())
            .or_default()
            .push(origin);
        self.ctors.insert(name, ctor);
    }

    fn bind_ctor_imported(&mut self, name: String, ctor: CtorRef) {
        let layer = self
            .cur_import
            .as_ref()
            .map(|c| c.layer)
            .unwrap_or(BindLayer::Open);
        self.bind_ctor(name, ctor, layer);
    }

    /// Bind an unqualified TYPE name, recording which layer it entered through
    /// and how trustworthy its identity is.
    ///
    /// The `types.insert` is kept verbatim, so for every name bound exactly once
    /// this is byte-for-byte the old behaviour; `settle_precedence` only revisits
    /// names with more than one origin.
    fn bind_type(&mut self, name: String, tr: TypeRes, key: TypeKey, layer: BindLayer) {
        let (module, qualifier) = match &self.cur_import {
            Some(c) => (c.module.clone(), c.qualifier.clone()),
            None => (self.self_module_name(), None),
        };
        self.type_origins
            .entry(name.clone())
            .or_default()
            .push(TypeOrigin {
                layer,
                module,
                qualifier,
                key,
                res: tr,
            });
        self.types.insert(name, tr);
    }

    /// Bind an unqualified TYPE name at the layer of the import in flight.
    fn bind_type_imported(&mut self, name: String, tr: TypeRes, key: TypeKey) {
        let layer = self
            .cur_import
            .as_ref()
            .map(|c| c.layer)
            .unwrap_or(BindLayer::Open);
        self.bind_type(name, tr, key, layer);
    }

    /// The ONE `DefId` for a kernel-implicit type name.
    ///
    /// `Decoder` / `Value` / `Attribute` / … have no `type` declaration in any
    /// `.sky` source (`KERNEL_IMPLICIT_TYPES`), so `import M exposing (Decoder)`
    /// on a kernel pseudo-module had nothing authoritative to point at and minted
    /// `self.def(self.module, name)` — a FRESH `DefId` per importing module, and
    /// a different one per kernel module within a single import list. Two
    /// references to one conceptual `Decoder` therefore carried two identities,
    /// which is the specific fact that made a `DefId`-keyed ambiguity rule unsafe.
    ///
    /// Interning into `BUILTIN_MOD` instead gives the name ONE program-wide
    /// identity, the same way `BUILTIN_TYPES` already works — a kernel-implicit
    /// type is a property of the language, not of whoever imported it. The
    /// sentinel is the existing one, so every downstream guard that already knows
    /// `module_name(ModuleId(u32::MAX))` is not a real module keeps covering it
    /// (`ty::sig::rewrite_alias_refs` gates on `TypeAlias`; `lower`'s
    /// `pinned_union_go` gates on `index() == u32::MAX`).
    fn kernel_implicit_type_def(&self, name: &str) -> DefId {
        self.def(BUILTIN_MOD, name, DefKind::TypeCon)
    }

    /// Chase a type name that a module `exposing (…)`s but does not DECLARE.
    ///
    /// `exports::compute_exports` is computed purely from a module's own parse
    /// and never recurses (a deliberate salsa-shape choice), so a module that
    /// re-exposes an imported type publishes nothing for it and
    /// `exports.type_(name)` misses. The old code minted
    /// `self.def(exports.module, name)` — an identity belonging to the
    /// RE-EXPORTER, so the same type reached directly and through the re-export
    /// carried two identities.
    ///
    /// This reads the re-exporter's own import list (parse only — no `resolve`
    /// recursion, so no query cycle between mutually-importing modules) to find
    /// which module it got the name from, and returns THAT module's real export.
    /// Bounded by `visited` so a re-export cycle terminates.
    /// Breadth-first, and it considers EVERY import that could have supplied the
    /// name rather than the first one. A depth-first walk down the first
    /// candidate would miss the declaration whenever an unrelated
    /// `exposing (..)` import happened to be written above the real source —
    /// a miss is only a false negative here, never a false rejection, but it is
    /// avoidable and the search space is tiny.
    fn chase_reexported_type(&self, from: ModuleId, name: &str) -> Option<(DefId, u16)> {
        let mut visited: HashSet<u32> = HashSet::new();
        let mut frontier: Vec<ModuleId> = vec![from];
        visited.insert(from.index());
        // A re-export chain deeper than this is not a real program shape; the
        // bound is belt-and-braces on top of `visited`.
        for _ in 0..8 {
            let mut next: Vec<ModuleId> = Vec::new();
            for m in frontier.drain(..) {
                let tree = self.db.module_parse(m).tree();
                for imp in tree.imports() {
                    let Some(path) = imp.name().map(|n| n.text()) else {
                        continue;
                    };
                    let Some(clause) = imp.exposing().map(|e| cst::read_exposing(e.syntax()))
                    else {
                        continue;
                    };
                    let names_it = clause.all
                        || clause.items.iter().any(
                            |it| matches!(it, cst::ExposedItem::Type { name: n, .. } if n == name),
                        );
                    if !names_it {
                        continue;
                    }
                    // A kernel or Go-FFI origin is not a Sky declaration site;
                    // the caller falls back to its own handling for those.
                    let ImportSource::Dep(d) = self.db.classify_import(&path) else {
                        continue;
                    };
                    if let Some(found) = self.db.module_exports(d).type_(name) {
                        return Some(found);
                    }
                    if visited.insert(d.index()) {
                        next.push(d);
                    }
                }
            }
            if next.is_empty() {
                return None;
            }
            frontier = next;
        }
        None
    }

    fn self_module_name(&self) -> String {
        self.db.module_name(self.module).to_string()
    }

    /// Resolve every multiply-bound unqualified name by LAYER rather than by
    /// import order, and record the ones that stay genuinely ambiguous.
    ///
    /// Called once, after builtins → imports → local decls have all bound. This
    /// is what makes resolution order-independent: before it, `vars` holds
    /// whatever the last `.insert()` put there; after it, every multiply-bound
    /// name holds its highest-layer binding regardless of where the imports sat
    /// in the file. A name whose top layer holds two different definitions is
    /// left as-is in `vars` (resolution must stay total) and recorded in
    /// `ambiguous_vars`, so the error fires only if a use site reads it.
    fn settle_precedence(&mut self) {
        let mut wins: Vec<(String, Res)> = Vec::new();
        let mut ambiguous: Vec<(String, Vec<Origin>)> = Vec::new();
        for (name, origins) in &self.var_origins {
            if let Some(outcome) = settle_one(origins) {
                match outcome {
                    Settled::Winner(res) => wins.push((name.clone(), res)),
                    Settled::Ambiguous(cands) => ambiguous.push((name.clone(), cands)),
                }
            }
        }
        for (name, res) in wins {
            // Measured before landing (`SKY_AUDIT_PRECEDENCE` instrumentation,
            // since removed): across all 56 examples and 6 real apps —
            // sky-lang.org, sky-urlshortener and four downstream apps — the
            // layer winner picked here was IDENTICAL to the old last-import-wins
            // value in every case. The
            // lattice therefore changes no working program's meaning; it only
            // makes the choice independent of import order and rejects the ties.
            //
            // `IndexMap::insert` on an existing key replaces in place, so the
            // iteration order `snapshot_scope_names` publishes is unchanged.
            self.vars.insert(name, res);
        }
        self.ambiguous_vars = ambiguous.into_iter().collect();

        let mut cwins: Vec<(String, CtorRef)> = Vec::new();
        let mut cambig: Vec<(String, Vec<Origin>)> = Vec::new();
        let mut cshadow: Vec<(String, (Origin, Vec<Origin>))> = Vec::new();
        for (name, origins) in &self.ctor_origins {
            if let Some(s) = ctor_shadow(origins) {
                cshadow.push((name.clone(), s));
            }
            if let Some(outcome) = settle_one(origins) {
                match outcome {
                    Settled::Winner(Res::Ctor(c)) => cwins.push((name.clone(), c)),
                    Settled::Winner(_) => {}
                    Settled::Ambiguous(cands) => cambig.push((name.clone(), cands)),
                }
            }
        }
        for (name, c) in cwins {
            self.ctors.insert(name, c);
        }
        self.ambiguous_ctors = cambig.into_iter().collect();
        self.shadowed_ctors = cshadow.into_iter().collect();
        self.flag_prelude_named_ctors();

        // Types. Same lattice, same use-site reporting; the difference is that a
        // fabricated identity abstains instead of voting (see `TypeKey`).
        let mut twins: Vec<(String, TypeRes)> = Vec::new();
        let mut tambig: Vec<(String, Vec<TypeOrigin>)> = Vec::new();
        for (name, origins) in &self.type_origins {
            match settle_one_type(origins) {
                Some(SettledType::Winner(tr)) => twins.push((name.clone(), tr)),
                Some(SettledType::Ambiguous(cands)) => tambig.push((name.clone(), cands)),
                None => {}
            }
        }
        for (name, tr) in twins {
            self.types.insert(name, tr);
        }
        self.ambiguous_types = tambig.into_iter().collect();
    }

    /// Report an ambiguous unqualified reference at the site that reads it.
    ///
    /// At the USE site, not the import — importing two modules that both expose
    /// a name you never mention is legal and extremely common (every Sky.Live
    /// page does `import Std.Html exposing (..)` alongside `import
    /// Std.Html.Attributes exposing (..)`, and those two overlap). Elm draws the
    /// line in the same place. Reporting at the import would reject programs
    /// whose meaning is not order-dependent at all.
    fn report_ambiguous(&mut self, name: &str, cands: &[Origin], span: Option<Span>, what: &str) {
        let sources: Vec<(String, Option<String>)> = cands
            .iter()
            .map(|o| (o.module.clone(), o.qualifier.clone()))
            .collect();
        self.report_ambiguous_sources(name, &sources, span, what);
    }

    /// Same diagnostic for the TYPE namespace. A type reference is ambiguous for
    /// exactly the reason a value one is — `hir`'s `types` map and `lower`'s
    /// `nominal` map are both last-writer-wins on the bare name, so which
    /// declaration an annotation means is a function of import ORDER, and the two
    /// orders select two different Go types.
    fn report_ambiguous_type(&mut self, name: &str, cands: &[TypeOrigin], span: Option<Span>) {
        let sources: Vec<(String, Option<String>)> = cands
            .iter()
            .map(|o| (o.module.clone(), o.qualifier.clone()))
            .collect();
        self.report_ambiguous_sources(name, &sources, span, "type");
    }

    /// `[E1017]`, second face: an IMPORTED constructor that carries a
    /// Prelude-reserved name but is not the Prelude's own constructor of that
    /// name.
    ///
    /// The Prelude exposes the `Error` TYPE and binds no `Error` constructor, so
    /// there is no second origin for [`ctor_shadow`] to find. A user module
    /// cannot declare such a constructor (`[E1004]`), but a stdlib module can:
    /// `Sky.Config.LogLevel` has `Error`. After `import Sky.Config exposing
    /// (LogLevel(..))`, a bare `Error kind info`, written for the Prelude's
    /// `Error` type, silently meant `LogLevel.Error` and failed as `type
    /// mismatch: LogLevel vs ErrorKind -> _`. Everywhere else the name means the
    /// Prelude's `Error`, so a bare use of the other one must say which it is.
    fn flag_prelude_named_ctors(&mut self) {
        // The module that declares the Prelude's constructor of each reserved
        // constructor name. The others (`True`, `Just`, `Ok`, …) are
        // `BUILTIN_CTORS`, declared in no `.sky` module.
        const PRELUDE_CTOR_OWNERS: &[(&str, &str)] = &[("Error", "Sky.Core.Error")];
        for (name, owner) in PRELUDE_CTOR_OWNERS {
            if self.shadowed_ctors.contains_key(*name) || self.ambiguous_ctors.contains_key(*name) {
                continue;
            }
            let Some(origins) = self.ctor_origins.get(*name) else {
                continue;
            };
            let Some(top) = origins.iter().map(|o| o.layer).max() else {
                continue;
            };
            if !matches!(top, BindLayer::Open | BindLayer::Explicit) {
                continue;
            }
            let Some(winner) = origins.iter().find(|o| o.layer == top).cloned() else {
                continue;
            };
            let Res::Ctor(c) = &winner.res else {
                continue;
            };
            let declared_in = self
                .db
                .def_loc(c.def)
                .filter(|l| l.module != BUILTIN_MOD)
                .map(|l| self.db.module_name(l.module).to_string());
            match declared_in {
                Some(m) if m != *owner => {}
                _ => continue,
            }
            let prelude = Origin {
                layer: BindLayer::Ambient,
                module: (*owner).to_string(),
                qualifier: self.qualifier_for_module(owner),
                key: format!("prelude-ctor:{name}"),
                res: winner.res.clone(),
            };
            self.shadowed_ctors
                .insert((*name).to_string(), (winner, vec![prelude]));
        }
    }

    /// `[E1019]`: a type variable applied to type arguments (`m Int`), at the
    /// type application's own range. Once per range.
    fn report_higher_kinded(&mut self, app: &syntax::SyntaxNode, var: &str) {
        if self.quiet > 0 {
            return;
        }
        let range = cst::trimmed_range(app);
        let span = self.span_of(range);
        if !self
            .reported_ambiguous
            .insert((format!("E1019:{var}"), span.range.0))
        {
            return;
        }
        let shown = app
            .text()
            .to_string()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let diag = Diagnostic::error(
            "E1019",
            format!(
                "`{shown}` applies the type variable `{var}` to type arguments. Sky has no \
                 higher-kinded types: a type variable stands for a whole type and takes no \
                 arguments, so the checker would ignore them (`m Int -> m String` would mean \
                 `m -> m`). Write the concrete type (`List Int`, `Maybe a`), or one function \
                 per type. Before v0.35.0 this was the warning [W1019]. \
                 See docs/errors/E1019-higher-kinded-type.md"
            ),
        )
        .with_label(span, "a type variable with arguments");
        self.result.diagnostics.push(diag);
    }

    /// Bind [`AMBIENT_BASICS`] from `Sky.Core.Basics` at the ambient layer, in
    /// every module but `Sky.Core.Basics` itself, with no import (Elm's
    /// implicit `import Basics exposing (..)`). The precedence rules then give
    /// the documented result for a clash (#456):
    ///
    /// * a module that declares its own `LT` / `EQ` / `GT` (or `Order`,
    ///   `compare`) uses its own, silently: a local declaration wins (doc 05 C7);
    /// * an import that exposes a DIFFERENT `LT` hides this one, so a bare `LT`
    ///   is `[E1017]` with the qualified forms (see [`ctor_shadow`]);
    /// * two imports `exposing (..)` that both expose one are `[E1012]`.
    ///
    /// A compilation that does not carry the module (a narrow test db) binds
    /// nothing.
    fn bind_ambient_basics(&mut self) {
        const HOME: &str = "Sky.Core.Basics";
        if self.db.module_name(self.module) == HOME {
            return;
        }
        let Some(home) = self.db.module_by_name(HOME) else {
            return;
        };
        let exports = self.db.module_exports(home);
        self.cur_import = Some(ImportCtx {
            module: HOME.to_string(),
            qualifier: None,
            layer: BindLayer::Ambient,
        });
        for u in exports.unions.iter() {
            if !AMBIENT_BASICS.contains(&u.name.as_str()) {
                continue;
            }
            self.bind_type(
                u.name.as_str().to_string(),
                TypeRes {
                    con: u.def,
                    arity: u.arity,
                },
                TypeKey::Id(format!("def:{}", u.def.0)),
                BindLayer::Ambient,
            );
            for ct in &u.ctors {
                self.bind_ctor(
                    ct.name.as_str().to_string(),
                    to_ctor_ref(ct),
                    BindLayer::Ambient,
                );
            }
        }
        for (n, d) in exports.values.iter() {
            if AMBIENT_BASICS.contains(&n.as_str()) {
                self.bind_var(n.as_str().to_string(), Res::Def(*d), BindLayer::Ambient);
            }
        }
        self.cur_import = None;
    }

    /// A qualifier this module already binds to `module`, if any (`E` after
    /// `import Sky.Core.Error as E`). The shortest one, so the hint is stable.
    fn qualifier_for_module(&self, module: &str) -> Option<String> {
        let mut quals: Vec<&String> = self
            .import_aliases
            .iter()
            .filter(
                |(_, src)| matches!(src, ImportSource::Dep(d) if self.db.module_name(*d) == module),
            )
            .map(|(q, _)| q)
            .collect();
        quals.sort_by_key(|q| (q.len(), (*q).clone()));
        quals.first().map(|q| (*q).clone())
    }

    /// `[E1017]` at a bare constructor reference that an import binds over a
    /// DIFFERENT constructor (see [`ctor_shadow`]). Reported once per site, at
    /// the use, never at the import: an import whose clashing constructor is
    /// never written stays legal.
    fn report_shadowed_ctor(
        &mut self,
        name: &str,
        winner: &Origin,
        hidden: &[Origin],
        span: Option<Span>,
    ) {
        if self.quiet > 0 {
            return;
        }
        let key = span.map(|sp| sp.range.0).unwrap_or(u32::MAX);
        if !self.reported_ambiguous.insert((name.to_string(), key)) {
            return;
        }
        let all: Vec<&Origin> = std::iter::once(winner).chain(hidden.iter()).collect();
        let mods: Vec<String> = all
            .iter()
            .map(|o| {
                if o.key.starts_with("prelude-ctor:") {
                    format!("`{}` (the Prelude's `{name}`)", o.module)
                } else {
                    format!("`{}`", o.module)
                }
            })
            .collect();
        let forms: Vec<String> = all
            .iter()
            .map(|o| {
                match o
                    .qualifier
                    .clone()
                    .or_else(|| self.qualifier_for_module(&o.module))
                {
                    Some(q) => format!("`{q}.{name}` for the one from `{}`", o.module),
                    None => format!(
                        "`X.{name}` for the one from `{m}` (after `import {m} as X`)",
                        m = o.module
                    ),
                }
            })
            .collect();
        let diag = Diagnostic::error(
            "E1017",
            format!(
                "The constructor `{name}` here could mean the `{name}` from {}. The import of \
                 `{}` puts its `{name}` in front of the other, so this reference would silently \
                 mean `{}.{name}`, and a program that meant the other one fails later with an \
                 error that never names the import. Sky rejects it instead of picking one. \
                 Qualify the reference: write {}. An import whose `{name}` is never written \
                 unqualified needs no change.",
                join_or(&mods),
                winner.module,
                winner.module,
                join_or(&forms),
            ),
        );
        let diag = match span {
            Some(sp) => diag.with_label(sp, format!("this `{name}` has {} meanings", all.len())),
            None => diag,
        };
        self.result.diagnostics.push(diag);
    }

    fn report_ambiguous_sources(
        &mut self,
        name: &str,
        cands: &[(String, Option<String>)],
        span: Option<Span>,
        what: &str,
    ) {
        if self.quiet > 0 {
            return;
        }
        if let Some(sp) = span {
            if !self
                .reported_ambiguous
                .insert((name.to_string(), sp.range.0))
            {
                return;
            }
        } else if !self.reported_ambiguous.insert((name.to_string(), u32::MAX)) {
            return;
        }
        let mods: Vec<String> = cands.iter().map(|(m, _)| format!("`{m}`")).collect();
        let quals: Vec<String> = cands
            .iter()
            .filter_map(|(_, q)| q.as_ref().map(|q| format!("`{q}.{name}`")))
            .collect();
        let fix = if quals.len() == cands.len() && !quals.is_empty() {
            format!("Qualify the reference — write {} — or narrow one import's `exposing (…)` list so only one of them binds `{name}`.", join_or(&quals))
        } else {
            format!(
                "Qualify the reference (give the imports aliases with `import M as X` if they do \
                 not already have one), or narrow one import's `exposing (…)` list so only one of \
                 them binds `{name}`."
            )
        };
        // E-5: when a candidate is a name its stdlib module did not export in the
        // previous release, say so. The user's program did not change; a new
        // stdlib export made the reference ambiguous, and the message must not
        // leave them looking for their own mistake.
        let (new_cands, old_cands): (Vec<_>, Vec<_>) = cands
            .iter()
            .partition(|(m, _)| crate::stdlib_history::is_new_import_member(m, name));
        let why_new = if new_cands.is_empty() {
            String::new()
        } else {
            // Group the new exports by the release they are new since (the
            // newest snapshot that lacked them), oldest first.
            let mut groups: Vec<(&'static crate::stdlib_history::Snapshot, Vec<String>)> =
                Vec::new();
            for (m, _) in &new_cands {
                let Some(snap) = crate::stdlib_history::import_member_new_since(m, name) else {
                    continue;
                };
                let text = format!("`{m}.{name}`");
                match groups.iter_mut().find(|(s, _)| s.release == snap.release) {
                    Some((_, v)) => v.push(text),
                    None => groups.push((snap, vec![text])),
                }
            }
            groups.sort_by_key(|(s, _)| {
                crate::stdlib_history::SNAPSHOTS
                    .iter()
                    .position(|x| x.release == s.release)
            });
            // The one-line fixes that keep the meaning the name had before the
            // upgrade: qualify it, or import it by name from the module that
            // already exported it (an `exposing (name)` import outranks an
            // `exposing (..)` one, so the new export stops competing).
            let keep = match old_cands.as_slice() {
                [(m, q)] => {
                    let qualified = match q {
                        Some(q) => format!("write `{q}.{name}`"),
                        None => format!("write `import {m} as X` and `X.{name}`"),
                    };
                    format!(
                        " To keep the meaning it had before, {qualified}, or import it by name: \
                         `import {m} exposing ({name})`."
                    )
                }
                _ => String::new(),
            };
            let said: Vec<String> = groups
                .iter()
                .map(|(snap, new_in)| {
                    let prev = snap.release;
                    format!(
                        " {} {} new since Sky {prev}, so a program that compiled with {prev} can \
                         meet this error with no change of its own.",
                        join_and(new_in),
                        if new_in.len() == 1 { "is" } else { "are" },
                    )
                })
                .collect();
            format!("{}{keep}", said.concat())
        };
        let see = {
            let mut links: Vec<&str> = Vec::new();
            for (m, _) in &new_cands {
                if let Some(s) = crate::stdlib_history::import_member_new_since(m, name) {
                    if !links.contains(&s.migration) {
                        links.push(s.migration);
                    }
                }
            }
            if links.is_empty() {
                String::new()
            } else {
                format!(" See {}", links.join(" and "))
            }
        };
        let mut diag = Diagnostic::error(
            "E1012",
            format!(
                "Ambiguous {what} `{name}` — it is brought into scope by {}, and this reference \
                 does not say which one it means. Sky rejects this instead of picking one, \
                 because the winner would otherwise depend on the ORDER of your import lines: \
                 swapping two imports would silently change what this program computes.{why_new} \
                 {fix}{see}",
                join_and(&mods)
            ),
        );
        if let Some(sp) = span {
            diag = diag.with_label(sp, format!("bound by {} imports", cands.len()));
        }
        self.result.diagnostics.push(diag);
    }

    // ---- environment building (doc 05 §5, §10) --------------------------

    fn build_env(&mut self) {
        // 1. unconditional builtins
        for (name, m, f) in BUILTIN_VARS {
            self.bind_var(
                (*name).to_string(),
                Res::Kernel {
                    module: Name::new(m),
                    func: Name::new(f),
                },
                BindLayer::Ambient,
            );
        }
        for (name, arity) in BUILTIN_TYPES {
            let con = self.def(BUILTIN_MOD, name, DefKind::TypeCon);
            // AMBIENT, for the same reason the Prelude's values are: the user did
            // not choose `List` / `Result` / `Error`, so their presence is not an
            // authorial claim on the name and must never make an explicit import
            // of a same-named type ambiguous.
            self.bind_type(
                (*name).to_string(),
                TypeRes { con, arity: *arity },
                TypeKey::Id(format!("def:{}", con.0)),
                BindLayer::Ambient,
            );
        }
        for (cn, ty, index, arity) in BUILTIN_CTORS {
            let type_ = self.def(BUILTIN_MOD, ty, DefKind::TypeCon);
            let d = self.def(BUILTIN_MOD, cn, DefKind::Ctor);
            self.bind_ctor_keyed(
                (*cn).to_string(),
                CtorRef {
                    def: d,
                    type_,
                    index: *index,
                    arity: *arity,
                },
                BindLayer::Ambient,
                BUILTIN_CTOR_KEY,
            );
        }
        // 1b. The Prelude names that are Sky source (v0.35.0, Elm's `Basics`):
        //     `Order(..)` and `compare`, from `Sky.Core.Basics`.
        self.bind_ambient_basics();
        for (qual, funcs) in PRELUDE_QUALIFIERS {
            let m = self.qual_vars.entry((*qual).to_string()).or_default();
            for f in *funcs {
                m.insert(
                    (*f).to_string(),
                    Res::Kernel {
                        module: Name::new(qual),
                        func: Name::new(f),
                    },
                );
            }
        }

        // 2. imports
        let tree = self.db.module_parse(self.module).tree();
        let imports: Vec<ast::Import> = tree.imports().collect();
        let claims = explicit_alias_claims(&imports);
        for imp in &imports {
            self.process_import(imp, &claims);
        }
        // 2b. default qualified imports (Elm's implicit `import Tuple`). After
        //     every real import, so any import binding the same qualifier wins.
        self.bind_default_qualifiers();

        // 3. local declarations (after imports → local shadows import, C7)
        self.register_locals(&tree);
        // 4. settle every multiply-bound unqualified name by LAYER instead of by
        //    import order, and record what stays ambiguous (doc 05 §6b). Must run
        //    after ALL three binding phases and before `snapshot_scope_names`.
        self.settle_precedence();
        // 5. every name in this module's own `exposing (…)` must exist.
        self.check_own_exposing(&tree);
        // LSP: publish import qualifiers so `M.` completion can enumerate the
        // target module's exports.
        self.result.qualifiers = self.import_aliases.clone();
        // #164: publish this module's type-name resolution so a downstream crate
        // can key type aliases by their DEFINING module (`def_loc`) rather than
        // by bare name. Bare names (own decls + `exposing`-imports) come from
        // `types`; qualified refs (import aliases + auto-qualifiers) from
        // `qual_types`, flattened to `"Qual.Name"` keys. Foreign qualifier
        // members are dropped — they name Go FFI types, not Sky constructors.
        {
            let mut trefs: HashMap<String, TypeRes> =
                HashMap::with_capacity(self.types.len() + self.qual_types.len());
            for (n, tr) in &self.types {
                trefs.insert(n.clone(), *tr);
            }
            for (q, inner) in &self.qual_types {
                for (n, entry) in inner {
                    if let TypeResEntry::Res(tr) = entry {
                        trefs.insert(format!("{q}.{n}"), *tr);
                    }
                }
            }
            self.result.type_refs = trefs;
        }
        // LSP: publish the in-scope unqualified names so bare-identifier
        // completion can offer Prelude + `exposing`-imported names, not just
        // locals + this module's top defs + qualifiers.
        self.snapshot_scope_names();
    }

    /// `[E1015]`: every item in this module's own `exposing (…)` clause must
    /// name something the module has.
    ///
    /// Before this check a module could list a value it does not define, and
    /// `exports::compute_exports` still published it. An importer's `M.x` then
    /// resolved to a `DefId` with no declaration behind it: the checker gave it
    /// a fresh type variable (fixed by whatever the use site needed), lowering
    /// found no def and emitted `nil`, and the program panicked
    /// (`NilDereference`) the first time the call ran. The failure is now
    /// reported at its cause, the dangling export.
    ///
    /// What counts as "has":
    /// * a value (`decode`) — a top-level value declaration in THIS module.
    ///   Sky has no value re-exports: an imported value has no definition here
    ///   for lowering to emit.
    /// * a type (`Foo`) — a local union or alias, or a type the module has in
    ///   scope from an import (a re-exported type; importers chase it to its
    ///   real definition, see `chase_reexported_type`).
    /// * constructors (`T(..)`, `T(A, B)`) — a local alias has none to publish,
    ///   and each constructor listed for a local union must be one of its own.
    fn check_own_exposing(&mut self, tree: &ast::SourceFile) {
        let Some(list) = tree.module_header().and_then(|h| cst::header_exposing(&h)) else {
            return;
        };
        if cst::read_exposing(&list).all {
            return;
        }
        let mut local_values: HashSet<String> = HashSet::new();
        let mut local_unions: HashMap<String, Vec<String>> = HashMap::new();
        let mut local_aliases: HashSet<String> = HashSet::new();
        for decl in tree.decls() {
            match decl {
                ast::Decl::Value(v) => {
                    if let Some(n) = v.name() {
                        if n.kind() == SyntaxKind::LowerIdent {
                            local_values.insert(n.text().to_string());
                        }
                    }
                }
                ast::Decl::Union(u) => {
                    if let Some(t) = u.name() {
                        let ctors = u
                            .variants()
                            .iter()
                            .filter_map(|var| var.name().map(|c| c.text().to_string()))
                            .collect();
                        local_unions.insert(t.text().to_string(), ctors);
                    }
                }
                ast::Decl::Alias(a) => {
                    if let Some(t) = a.name() {
                        local_aliases.insert(t.text().to_string());
                    }
                }
                ast::Decl::TypeAnno(_) => {}
            }
        }
        let module_name = self.self_module_name();
        let report = |this: &mut Self, range: syntax::TextRange, msg: String, label: &str| {
            let diag = Diagnostic::error("E1015", msg).with_label(this.span_of(range), label);
            this.result.diagnostics.push(diag);
        };
        for item in list.children() {
            match item.kind() {
                SyntaxKind::ExposedValue => {
                    let Some(tok) = cst::first_lower_tok(&item) else {
                        continue;
                    };
                    let v = tok.text().to_string();
                    if !local_values.contains(&v) {
                        report(
                            self,
                            tok.text_range(),
                            format!(
                                "module `{module_name}` exposes `{v}`, but does not define it. \
                                 Define `{v}` in `{module_name}`, or remove it from the \
                                 `exposing` list."
                            ),
                            "exposed here, but never defined",
                        );
                    }
                }
                SyntaxKind::ExposedType => {
                    let Some(tok) = cst::first_upper_tok(&item) else {
                        continue;
                    };
                    let name = tok.text().to_string();
                    let ctor_list = item
                        .children()
                        .find(|k| k.kind() == SyntaxKind::ExposedCtorList);
                    let is_local =
                        local_unions.contains_key(&name) || local_aliases.contains(&name);
                    let in_scope = is_local
                        || self.types.contains_key(&name)
                        || KERNEL_IMPLICIT_TYPES.contains(&name.as_str());
                    if !in_scope {
                        report(
                            self,
                            tok.text_range(),
                            format!(
                                "module `{module_name}` exposes the type `{name}`, but does \
                                 not define or import it. Define `{name}` in \
                                 `{module_name}`, or remove it from the `exposing` list."
                            ),
                            "exposed here, but never defined",
                        );
                        continue;
                    }
                    let Some(cl) = ctor_list else {
                        continue;
                    };
                    // `T(..)` on an IMPORTED type is a type re-export whose
                    // constructors are not re-published (an importer that names
                    // one gets [E1001] at the use). It opens no hole, and the
                    // Sky.Spa split emits it for a union `Shared` now owns, so
                    // it is not rejected here. Only a LOCAL non-union (an alias)
                    // claiming constructors is.
                    if !is_local {
                        continue;
                    }
                    let Some(ctors) = local_unions.get(&name).cloned() else {
                        report(
                            self,
                            tok.text_range(),
                            format!(
                                "module `{module_name}` exposes constructors of `{name}`, but \
                                 `{name}` is not a union type defined in `{module_name}`, so \
                                 it has no constructors to expose. Write `{name}` without \
                                 `(..)`."
                            ),
                            "no constructors defined here",
                        );
                        continue;
                    };
                    for ct in cl
                        .descendants_with_tokens()
                        .filter_map(|e| e.into_token())
                        .filter(|t| t.kind() == SyntaxKind::UpperIdent)
                    {
                        let cn = ct.text().to_string();
                        if !ctors.contains(&cn) {
                            let known: Vec<String> =
                                ctors.iter().map(|c| format!("`{c}`")).collect();
                            report(
                                self,
                                ct.text_range(),
                                format!(
                                    "module `{module_name}` exposes `{name}({cn})`, but `{cn}` \
                                     is not a constructor of `{name}`. Its constructors are \
                                     {}.",
                                    join_and(&known)
                                ),
                                "not a constructor of this type",
                            );
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// Snapshot the module-level unqualified namespaces (`vars` / `ctors` /
    /// `types`) into `result.scope_names` for unqualified completion. Called
    /// once, after `build_env` fully populates them (builtins → imports →
    /// local decls); lexical locals never enter these maps, so this is a stable
    /// module-scope set. Read-only over the maps — no effect on resolution.
    fn snapshot_scope_names(&mut self) {
        let mut out: Vec<(String, ScopeNameKind)> = Vec::new();
        for k in self.vars.keys() {
            out.push((k.clone(), ScopeNameKind::Value));
        }
        for k in self.ctors.keys() {
            out.push((k.clone(), ScopeNameKind::Ctor));
        }
        for k in self.types.keys() {
            out.push((k.clone(), ScopeNameKind::Type));
        }
        self.result.scope_names = out;
    }

    fn process_import(&mut self, imp: &ast::Import, claims: &HashMap<String, String>) {
        let Some(path) = imp.name().map(|n| n.text()) else {
            return;
        };
        let alias = imp.alias().map(|t| t.text().to_string());
        let source = self.db.classify_import(&path);
        let qual = effective_qualifier(claims, &path, &alias);

        // ---- unknown Sky module (the `ImportSource::Foreign` fallback hole) ----
        //
        // `classify_import` resolves parsed dep > kernel pseudo > **Foreign**, and
        // that last arm is a total fallback: ANY unrecognised import path becomes a
        // Go-FFI package reference, which resolves leniently to `nil`. For a real
        // Go package that leniency is the documented class-(b) contract. For a path
        // in a RESERVED Sky namespace it is a soundness hole, because no Go-FFI
        // package can ever live under `Std.` / `Sky.`.
        //
        // Measured, not reasoned: on this branch `import Std.NoSuchModule as Nope`
        // followed by `Nope.answer` printed "Names resolved", "Types OK", emitted
        // Go, passed `go build`, and panicked at run time with
        // `rt.AsInt: expected numeric value, got <nil>`. `sky check ≡ sky build`
        // and "no runtime panic from well-typed Sky" were both false for it.
        //
        // The *call* path already rejected this (lower.rs's "unknown Sky module"
        // error), which is exactly why the hole was invisible: the one shape anyone
        // had tried was the one that was covered. Three shapes reached the same
        // `Foreign` fallback with no check at all — a bare value reference, a type
        // reference (`Nope.Thing`), and an import that is never used. Anchoring the
        // check at the IMPORT closes all four with one rule, before any of them can
        // pick a different downstream path, and reports the import line the user
        // must actually fix rather than a use site far below it.
        if let ImportSource::Foreign(pkg) = &source {
            if crate::kernel::is_reserved_sky_namespace(pkg) && self.quiet == 0 {
                let span = imp.name().map(|n| self.span_of(n.syntax().text_range()));
                let mut diag = Diagnostic::error(
                    "E1001",
                    format!(
                        "unknown Sky module `{pkg}` — no such module is in this \
                         compilation. Check the spelling of the import: Sky stdlib \
                         modules live under `Std.*` and `Sky.Core.*` / `Sky.Http.*` \
                         (e.g. `Sky.Core.List`, `Std.Db`). This is not a Go-FFI \
                         package; `sky install` cannot fetch it."
                    ),
                );
                if let Some(sp) = span {
                    diag = diag.with_label(sp, "no such module");
                }
                self.result.diagnostics.push(diag);
                self.result.class_a.push(ClassA {
                    qualifier: None,
                    name: pkg.clone(),
                    kind: RefKind::Value,
                    reason: "unknown Sky module".to_string(),
                    span,
                });
            }
        }

        // ---- qualifier binding ----
        if let Some(q) = &qual {
            self.import_aliases.insert(q.clone(), source.clone());
            match &source {
                ImportSource::Dep(dep) => {
                    let exports = self.db.module_exports(*dep);
                    self.bind_qual_from_exports(q, &exports);
                }
                ImportSource::Kernel(_) | ImportSource::Foreign(_) => {}
            }
        }
        // C-15: the FULL module path is a qualifier too, as in Elm: after
        // `import Page.B`, `Page.B.Model` and `Page.B.label` name the same things
        // as the auto-qualifier's `B.Model` / `B.label`. Only without an explicit
        // `as` alias (Elm: an alias replaces the path), and only for a parsed Sky
        // module, whose exports are the whole meaning of the qualifier. A path
        // already bound as a qualifier is left alone.
        if alias.is_none() && path.contains('.') && qual.as_deref() != Some(path.as_str()) {
            if let ImportSource::Dep(dep) = &source {
                if !self.import_aliases.contains_key(&path) {
                    self.import_aliases.insert(path.clone(), source.clone());
                    let exports = self.db.module_exports(*dep);
                    self.bind_qual_from_exports(&path, &exports);
                }
            }
        }

        // ---- exposing binding (still happens even if the qualifier was
        // suppressed by explicit-alias-wins — C1) ----
        let clause = imp.exposing().map(|e| cst::read_exposing(e.syntax()));
        // Anchor a "not exposed" error at the `exposing (...)` clause (falling
        // back to the module name), so [E1011] renders a line + caret + excerpt.
        let exposing_span = imp
            .exposing()
            .map(|e| self.span_of(e.syntax().text_range()))
            .or_else(|| imp.name().map(|n| self.span_of(n.syntax().text_range())));

        // Provenance for everything this import is about to bind (doc 05 §6b).
        // The layer is a property of the IMPORT, not of the individual name:
        // `Sky.Core.Prelude` is ambient however it is written, `exposing (..)` is
        // a bulk claim, and a named `exposing (…)` list is a specific one.
        self.cur_import = Some(ImportCtx {
            module: path.clone(),
            qualifier: qual.clone(),
            layer: if AMBIENT_IMPORTS.contains(&path.as_str()) {
                BindLayer::Ambient
            } else if clause.as_ref().map(|c| c.all).unwrap_or(false) {
                BindLayer::Open
            } else {
                BindLayer::Explicit
            },
        });

        match (&source, clause) {
            (ImportSource::Dep(dep), Some(c)) => {
                let exports = self.db.module_exports(*dep);
                self.bind_exposing_dep(&c, &exports, &path, exposing_span);
            }
            (ImportSource::Kernel(pseudo), Some(c)) => {
                if c.all {
                    // `import M exposing (..)` on a kernel module binds exactly the
                    // module's known kernel functions (oracle: kernelVarsFor +
                    // addExposed, Module.hs:700-703) — NOT "anything". This closes
                    // the soundness hole where a bare undefined name (e.g. under the
                    // ubiquitous `import Sky.Core.Prelude exposing (..)` → `Basics`)
                    // silently resolved to a bogus `rt.<Mod>_<name>` kernel ref and
                    // only failed at `go build`. An unknown bare name now falls
                    // through `resolve_var` to `Res::Error` + `[E1001]`.
                    match kernel_functions(pseudo) {
                        Some(funcs) => {
                            let funcs: Vec<&'static str> = funcs.to_vec();
                            for f in funcs {
                                self.bind_var_imported(
                                    f.to_string(),
                                    Res::Kernel {
                                        module: Name::new(pseudo),
                                        func: Name::new(f),
                                    },
                                );
                            }
                        }
                        // No static enumeration for this pseudo — keep the lenient
                        // fallback (defensive; no such pseudo is imported
                        // `exposing (..)` in the corpus, so this never fires there).
                        None => self.kernel_open.push(pseudo.clone()),
                    }
                } else {
                    self.bind_exposing_kernel(pseudo, &c, exposing_span);
                }
            }
            (ImportSource::Foreign(pkg), Some(c)) => {
                if c.all {
                    self.foreign_open = Some(pkg.clone());
                } else {
                    self.bind_exposing_foreign(pkg, &c);
                }
            }
            (_, None) => {}
        }
        self.cur_import = None;
    }

    /// Bind each [`DEFAULT_QUALIFIED_IMPORTS`] qualifier that no import of this
    /// module bound, as if the module had `import <path> as <qualifier>`. It
    /// binds a qualifier only, never an unqualified name. A compilation that
    /// does not carry the module (a narrow test db) binds nothing.
    fn bind_default_qualifiers(&mut self) {
        let own = self.db.module_name(self.module).to_string();
        for (qual, path) in DEFAULT_QUALIFIED_IMPORTS {
            if own == *path || self.import_aliases.contains_key(*qual) {
                continue;
            }
            let source = self.db.classify_import(path);
            if let ImportSource::Dep(dep) = &source {
                self.import_aliases
                    .insert((*qual).to_string(), source.clone());
                let exports = self.db.module_exports(*dep);
                self.bind_qual_from_exports(qual, &exports);
            }
        }
    }

    /// The exports of the stdlib home of the bare kernel qualifier `qual`
    /// (`hir::implicit_qualifier_homes`), when no import of this module binds
    /// `qual` and this module is not itself one of its homes. Cached per
    /// qualifier; a compilation that does not carry the home yields `None`.
    fn implicit_home_exports(&mut self, qual: &str) -> Option<std::rc::Rc<ModuleExports>> {
        if self.import_aliases.contains_key(qual) {
            return None;
        }
        if let Some(cached) = self.implicit_homes.get(qual) {
            return cached.clone();
        }
        let own = self.db.module_name(self.module).to_string();
        let homes = crate::kernel::implicit_qualifier_homes(qual);
        let found = if homes.iter().any(|h| *h == own) {
            None
        } else {
            homes
                .iter()
                .find_map(|p| match self.db.classify_import(p) {
                    ImportSource::Dep(dep) if dep != self.module => Some(dep),
                    _ => None,
                })
                .map(|dep| self.db.module_exports(dep))
        };
        self.implicit_homes.insert(qual.to_string(), found.clone());
        found
    }

    /// What the type `qual.name` names when `qual` is a bare kernel qualifier
    /// that no import binds. The qualifier's import-free home
    /// (`hir::implicit_qualifier_homes`) decides, as for a value:
    ///
    /// * a type the home exports is that type (`Process.Command`);
    /// * a type the home itself uses with no declaration and no import is a
    ///   kernel-backed type (`Dict.Dict`, `Cmd.Cmd`, `JsonEnc.Value`), and so
    ///   is the builtin type named like the home (`Task.Task`,
    ///   `Maybe.Maybe`); both stay the nominal kernel type;
    /// * any other name is `[E1001]`. `Time.Parts` with no import used to be
    ///   accepted and named `Std.Time`'s record, while the import-free `Time`
    ///   is `Sky.Core.Time`; `Time.NoSuchType` was accepted too.
    ///
    /// A qualifier with no import-free home in this compilation (or this
    /// module is the home) falls through to the old nominal kernel type.
    fn implicit_home_type(&mut self, qual: &str, name: &str) -> ImplicitType {
        if self.db.kernel_pseudo(qual).is_none() {
            return ImplicitType::Fallthrough;
        }
        let Some(ex) = self.implicit_home_exports(qual) else {
            return ImplicitType::Fallthrough;
        };
        if let Some((con, arity)) = ex.type_(name) {
            return ImplicitType::Home(TypeRes { con, arity });
        }
        if ex.lists_undeclared_type(name) || self.stdlib_kernel_type(ex.module, name) {
            return ImplicitType::Fallthrough;
        }
        ImplicitType::Unknown
    }

    /// The unqualified type names the module `home` uses in its own source
    /// that it neither declares nor imports, builtins left out: the
    /// kernel-backed types it relies on (`Dict` in `Sky.Core.Dict`, `Cmd` in
    /// `Std.Cmd`). Read from the parse and the exports of its imports, never
    /// from `resolve`, so resolution does not re-enter itself (the same reads
    /// `chase_reexported_type` makes through a dependency's imports). Cached.
    fn home_kernel_types(&mut self, home: ModuleId) -> std::rc::Rc<HashSet<String>> {
        if let Some(c) = self.home_kernel_types.get(&home) {
            return c.clone();
        }
        let tree = self.db.module_parse(home).tree();
        let mut declared: HashSet<String> = HashSet::new();
        for decl in tree.decls() {
            match decl {
                ast::Decl::Union(u) => {
                    if let Some(n) = u.name() {
                        declared.insert(n.text().to_string());
                    }
                }
                ast::Decl::Alias(a) => {
                    if let Some(n) = a.name() {
                        declared.insert(n.text().to_string());
                    }
                }
                _ => {}
            }
        }
        // Types an import of the home binds unqualified.
        let mut explicit: HashSet<String> = HashSet::new();
        let mut open: Vec<std::rc::Rc<ModuleExports>> = Vec::new();
        for imp in tree.imports() {
            let Some(clause) = imp.exposing().map(|e| cst::read_exposing(e.syntax())) else {
                continue;
            };
            for it in &clause.items {
                if let cst::ExposedItem::Type { name, .. } = it {
                    explicit.insert(name.clone());
                }
            }
            if clause.all {
                if let Some(path) = imp.name().map(|n| n.text()) {
                    if let ImportSource::Dep(dep) = self.db.classify_import(&path) {
                        open.push(self.db.module_exports(dep));
                    }
                }
            }
        }
        let mut out: HashSet<String> = HashSet::new();
        for node in tree.syntax().descendants() {
            if node.kind() != SyntaxKind::TypeCon {
                continue;
            }
            let Some(n) = cst::first_upper(&node) else {
                continue;
            };
            if declared.contains(&n)
                || explicit.contains(&n)
                || BUILTIN_TYPES.iter().any(|(b, _)| *b == n)
                || open
                    .iter()
                    .any(|e| e.type_(&n).is_some() || e.lists_undeclared_type(&n))
            {
                continue;
            }
            out.insert(n);
        }
        let out = std::rc::Rc::new(out);
        self.home_kernel_types.insert(home, out.clone());
        out
    }

    /// True when `name` is a kernel-backed type of the STDLIB module `dep`
    /// (no `.sky` declaration): a type `dep` itself uses with no declaration
    /// and no import (`Dict` in `Sky.Core.Dict`), or the builtin type named
    /// like the module's last segment (`Task` in `Sky.Core.Task`). False for
    /// a module outside the reserved stdlib namespaces.
    ///
    /// Only the import-free path uses it. Under an import, the whole stdlib is
    /// still exempt (`type_qual`): `import Std.Ui as Ui` then `Ui.Html` is
    /// accepted and means `Std.Html`'s `Html`, which example 64 relies on.
    fn stdlib_kernel_type(&mut self, dep: ModuleId, name: &str) -> bool {
        let path = self.db.module_name(dep).to_string();
        if !is_reserved_sky_namespace(&path) {
            return false;
        }
        let last = path.rsplit('.').next().unwrap_or(&path);
        (name == last && BUILTIN_TYPES.iter().any(|(n, _)| *n == name))
            || self.home_kernel_types(dep).contains(name)
    }

    /// The detail of the `[E1001]` for a type `name` that the imported STDLIB
    /// module `dep` neither exports nor uses as a kernel type (`Ui.Html` under
    /// `import Std.Ui as Ui`). It names the stdlib modules that export a type
    /// `name`, from their real exports. (v0.32.1 accepted such a name with a
    /// warning; v0.32.2 refuses it, `docs/migration/v0.32.md`.)
    fn unexported_stdlib_type_detail(&self, dep: ModuleId, name: &str) -> String {
        let module = self.db.module_name(dep).to_string();
        let mut homes: Vec<String> = self
            .db
            .module_ids()
            .into_iter()
            .filter(|m| *m != self.module && *m != dep)
            .filter(|m| is_reserved_sky_namespace(self.db.module_name(*m)))
            .filter(|m| self.db.module_exports(*m).type_(name).is_some())
            .map(|m| self.db.module_name(m).to_string())
            .collect();
        homes.sort();
        homes.dedup();
        let mut base = format!("module `{module}` does not export a type `{name}`");
        if !homes.is_empty() {
            let uses: Vec<String> = homes
                .iter()
                .map(|h| {
                    let last = h.rsplit('.').next().unwrap_or(h);
                    format!("`{last}.{name}` from `{h}`")
                })
                .collect();
            base.push_str(&format!(": use {}", uses.join(" or ")));
        }
        base
    }

    /// The detail of the `[E1001]` for a type `qual.name` that the imported
    /// USER or package module `dep` does not export. A kernel-implicit name
    /// (`Error`, `Cmd`) needs no qualifier; a name close to an exported type
    /// gets a did-you-mean; a type of exactly one stdlib module names it.
    fn unexported_user_type_detail(&self, dep: ModuleId, qual: &str, name: &str) -> String {
        let module = self.db.module_name(dep).to_string();
        let ex = self.db.module_exports(dep);
        let mut base = format!("module `{module}` does not export a type `{name}`");
        if KERNEL_IMPLICIT_TYPES.contains(&name) || BUILTIN_TYPES.iter().any(|(n, _)| *n == name) {
            base.push_str(&format!(
                " (`{name}` is a built-in type: write `{name}` with no qualifier)"
            ));
            return base;
        }
        let mut best: Option<(usize, String)> = None;
        for cand in ex
            .unions
            .iter()
            .map(|u| u.name.as_str().to_string())
            .chain(ex.aliases.iter().map(|a| a.name.as_str().to_string()))
        {
            let d = levenshtein(name, &cand);
            if d > 2 {
                continue;
            }
            let better = match &best {
                None => true,
                Some((bd, bc)) => d < *bd || (d == *bd && cand < *bc),
            };
            if better {
                best = Some((d, cand));
            }
        }
        if let Some((_, c)) = best {
            base.push_str(&format!(" (did you mean `{qual}.{c}`?)"));
            return base;
        }
        let mut homes: Vec<String> = self
            .db
            .module_ids()
            .into_iter()
            .filter(|m| *m != self.module && *m != dep)
            .filter(|m| self.db.module_exports(*m).type_(name).is_some())
            .map(|m| self.db.module_name(m).to_string())
            .filter(|p| is_reserved_sky_namespace(p))
            .collect();
        homes.sort();
        homes.dedup();
        if let [h] = homes.as_slice() {
            base.push_str(&format!(" (`{name}` is a type of `{h}`: import `{h}`)"));
        }
        base
    }

    /// `[E1001]` for a type `qual.name` the import-free home of `qual` does
    /// not have. When another stdlib module written `qual` exports the type
    /// (`Time.Parts`: `Std.Time`), the message names the import that binds
    /// it; otherwise the closest type of the home, if any.
    fn report_unknown_home_type(&mut self, qual: &str, name: &str, span: Option<Span>) {
        if self.quiet > 0 {
            return;
        }
        let hint = match self.missing_import_hint(qual, |e| e.type_(name).is_some()) {
            Some(module) => format!(". `{name}` is in `{module}`: add `import {module} as {qual}`"),
            None => {
                let ex = self.implicit_home_exports(qual);
                let mut known: Vec<String> = ex
                    .iter()
                    .flat_map(|e| {
                        e.unions
                            .iter()
                            .map(|u| u.name.as_str().to_string())
                            .chain(e.aliases.iter().map(|a| a.name.as_str().to_string()))
                            .collect::<Vec<_>>()
                    })
                    .collect();
                if let Some(e) = &ex {
                    known.extend(self.home_kernel_types(e.module).iter().cloned());
                }
                known.sort();
                let refs: Vec<&str> = known.iter().map(|s| s.as_str()).collect();
                Self::closest_member(name, &refs)
                    .map(|m| format!(" (did you mean `{qual}.{m}`?)"))
                    .unwrap_or_default()
            }
        };
        self.result
            .unresolved_type_refs
            .insert(format!("{qual}.{name}"));
        let mut diag = Diagnostic::error("E1001", format!("`{qual}` has no type `{name}`{hint}"));
        if let Some(sp) = span {
            diag = diag.with_label(sp, "no such type");
        }
        self.result.diagnostics.push(diag);
        self.result.class_a.push(ClassA {
            qualifier: Some(qual.to_string()),
            name: name.to_string(),
            kind: RefKind::Type,
            reason: "unknown module type".to_string(),
            span,
        });
    }

    fn bind_qual_from_exports(&mut self, q: &str, exports: &ModuleExports) {
        let v = self.qual_vars.entry(q.to_string()).or_default();
        for (name, def) in &exports.values {
            v.insert(name.as_str().to_string(), Res::Def(*def));
        }
        let c = self.qual_ctors.entry(q.to_string()).or_default();
        for u in &exports.unions {
            for ct in &u.ctors {
                c.insert(ct.name.as_str().to_string(), to_ctor_ref(ct));
            }
        }
        let t = self.qual_types.entry(q.to_string()).or_default();
        for u in &exports.unions {
            t.insert(
                u.name.as_str().to_string(),
                TypeResEntry::Res(TypeRes {
                    con: u.def,
                    arity: u.arity,
                }),
            );
        }
        for a in &exports.aliases {
            t.insert(
                a.name.as_str().to_string(),
                TypeResEntry::Res(TypeRes {
                    con: a.def,
                    arity: a.arity,
                }),
            );
        }
    }

    fn bind_exposing_dep(
        &mut self,
        c: &cst::ExposingClause,
        exports: &ModuleExports,
        module_name: &str,
        span: Option<Span>,
    ) {
        if c.all {
            if !self.open_modules.iter().any(|m| m == module_name) {
                self.open_modules.push(module_name.to_string());
            }
            let values: Vec<(String, DefId)> = exports
                .values
                .iter()
                .map(|(n, d)| (n.as_str().to_string(), *d))
                .collect();
            for (name, def) in values {
                self.bind_var_imported(name, Res::Def(def));
            }
            for u in &exports.unions.clone() {
                self.bind_type_imported(
                    u.name.as_str().to_string(),
                    TypeRes {
                        con: u.def,
                        arity: u.arity,
                    },
                    TypeKey::Id(format!("def:{}", u.def.0)),
                );
                for ct in &u.ctors {
                    self.bind_ctor_imported(ct.name.as_str().to_string(), to_ctor_ref(ct));
                }
            }
            for a in &exports.aliases.clone() {
                self.bind_type_imported(
                    a.name.as_str().to_string(),
                    TypeRes {
                        con: a.def,
                        arity: a.arity,
                    },
                    TypeKey::Id(format!("def:{}", a.def.0)),
                );
            }
            return;
        }
        for it in &c.items {
            match it {
                cst::ExposedItem::Value(v) => {
                    // Elm semantics: a value the source module does not expose
                    // cannot be imported. `module_exports` already publishes
                    // every explicitly-exposed name (including re-exports), so a
                    // miss here means `v` is private (or undeclared) in
                    // `module_name`. Report [E1011]; still bind a recovery def so
                    // the rest of resolution doesn't cascade into a flood of
                    // "undefined name" errors for `v`'s use sites.
                    let res = match exports.value(v) {
                        Some(def) => Res::Def(def),
                        None => {
                            let msg = if exports.lists_undeclared_value(v) {
                                format!(
                                    "module `{module_name}` does not expose `{v}`. It lists \
                                     `{v}` in its `exposing` clause, but does not define it."
                                )
                            } else {
                                match crate::stdlib_history::removed_name_hint(&module_name, v) {
                                    Some(h) => format!(
                                        "module `{module_name}` does not expose `{v}`: it was \
                                         removed, {h}."
                                    ),
                                    None => format!("module `{module_name}` does not expose `{v}`"),
                                }
                            };
                            let mut diag = Diagnostic::error("E1011", msg);
                            if let Some(sp) = span {
                                diag = diag.with_label(sp, "not exposed by the module");
                            }
                            self.result.diagnostics.push(diag);
                            Res::Def(self.def(exports.module, v, DefKind::Value))
                        }
                    };
                    self.bind_var_imported(v.clone(), res);
                }
                cst::ExposedItem::Type { name, ctors } => {
                    // Identity, in descending order of authority:
                    //   1. the module really exports it            → its DefId
                    //   2. it re-exports it from somewhere         → chase, real DefId
                    //   3. it is a kernel-implicit language type   → the ONE builtin DefId
                    //   4. nothing authoritative                   → fabricate, and say so
                    // Only (4) is lenient now. It keeps the recovery binding the
                    // old code produced — resolution must stay total — but marks
                    // the identity `Opaque` so it can never be compared against
                    // another binding and reported ambiguous.
                    let (tr, key) = if let Some((def, arity)) = exports.type_(name) {
                        (
                            TypeRes { con: def, arity },
                            TypeKey::Id(format!("def:{}", def.0)),
                        )
                    } else if let Some((def, arity)) =
                        self.chase_reexported_type(exports.module, name)
                    {
                        (
                            TypeRes { con: def, arity },
                            TypeKey::Id(format!("def:{}", def.0)),
                        )
                    } else if KERNEL_IMPLICIT_TYPES.contains(&name.as_str()) {
                        let con = self.kernel_implicit_type_def(name);
                        (TypeRes { con, arity: 0 }, kernel_implicit_key(con))
                    } else {
                        // Nothing authoritative. A type the source module does
                        // not even LIST is a missing export, the type analogue of
                        // the value [E1011] above (it used to bind silently). A
                        // listed-but-undeclared one is a kernel / Go re-export,
                        // or a dangling export the source reports as [E1015].
                        // A STDLIB module is exempt: its kernel-backed types
                        // (`Sky.Core.Dict exposing (Dict)`) live in the type
                        // checker's kernel registry, not in the module's source.
                        if !exports.lists_undeclared_type(name)
                            && !is_reserved_sky_namespace(module_name)
                        {
                            let mut diag = Diagnostic::error(
                                "E1011",
                                format!("module `{module_name}` does not expose the type `{name}`"),
                            );
                            if let Some(sp) = span {
                                diag = diag.with_label(sp, "not exposed by the module");
                            }
                            self.result.diagnostics.push(diag);
                        }
                        let con = self.def(exports.module, name, DefKind::TypeCon);
                        (TypeRes { con, arity: 0 }, TypeKey::Opaque)
                    };
                    self.bind_type_imported(name.clone(), tr, key);
                    // record-alias constructor value
                    if let Some(def) = exports.value(name) {
                        self.bind_var_imported(name.clone(), Res::Def(def));
                    }
                    match ctors {
                        cst::CtorExposure::None => {}
                        // Collected before binding because `bind_ctor_imported`
                        // takes `&mut self` while `exports` is borrowed here.
                        cst::CtorExposure::All | cst::CtorExposure::Some(_) => {
                            let wanted = match ctors {
                                cst::CtorExposure::Some(list) => Some(list),
                                _ => None,
                            };
                            let source_union =
                                exports.unions.iter().find(|u| u.name.as_str() == name);
                            let picked: Vec<(String, CtorRef)> = source_union
                                .map(|u| {
                                    u.ctors
                                        .iter()
                                        .filter(|ct| {
                                            wanted.is_none_or(|l| {
                                                l.iter().any(|x| x == ct.name.as_str())
                                            })
                                        })
                                        .map(|ct| (ct.name.as_str().to_string(), to_ctor_ref(ct)))
                                        .collect()
                                })
                                .unwrap_or_default();
                            // `exposing (T(..))` / `T(ctor)` asked for constructors, but the
                            // source union publishes NONE — the module exposed the type
                            // OPAQUELY (`exposing (T)`, not `T(..)`), so its constructors are
                            // private. Binding nothing here is a silent trap: a bare use of
                            // one of those constructors then resolves to an unrelated,
                            // same-named constructor elsewhere in scope (e.g. `Std.Ui`'s
                            // `Custom`), and the type error that follows is the CONSEQUENCE.
                            // Report the CAUSE with its own code (E1013) so `build.rs` hoists
                            // it AHEAD of that consequential type error, exactly as it does the
                            // E1012 ambiguity — otherwise the type gate masks it.
                            if picked.is_empty() {
                                if let Some(u) = source_union {
                                    if u.ctors.is_empty() {
                                        let hint = crate::stdlib_history::opaque_handle_hint(
                                            module_name,
                                            name,
                                        )
                                        .map(|h| format!(". {h}"))
                                        .unwrap_or_default();
                                        let mut diag = Diagnostic::error(
                                            "E1013",
                                            format!(
                                                "module `{module_name}` exposes the type \
                                                 `{name}` but not its constructors{hint}"
                                            ),
                                        );
                                        if let Some(sp) = span {
                                            diag = diag.with_label(
                                                sp,
                                                "opaque type — its constructors are private \
                                                 to the module; use the module's own API",
                                            );
                                        }
                                        self.result.diagnostics.push(diag);
                                    }
                                }
                            }
                            for (n, c) in picked {
                                self.bind_ctor_imported(n, c);
                            }
                        }
                    }
                }
                cst::ExposedItem::Operator => {}
            }
        }
    }

    fn bind_exposing_kernel(
        &mut self,
        pseudo: &str,
        c: &cst::ExposingClause,
        exposing_span: Option<Span>,
    ) {
        for it in &c.items {
            match it {
                cst::ExposedItem::Value(v) if crate::ffi::is_ffi_plumbing_elsewhere(pseudo, v) => {
                    // `import Webview exposing (kernel)`: not a member of
                    // `Webview`, so nothing is bound (see `hir::FFI_PLUMBING`).
                    self.report_ffi_plumbing_elsewhere(v, pseudo, v, exposing_span);
                }
                cst::ExposedItem::Value(v) => {
                    self.bind_var_imported(
                        v.clone(),
                        Res::Kernel {
                            module: Name::new(pseudo),
                            func: Name::new(v),
                        },
                    );
                }
                cst::ExposedItem::Type { name, .. } => {
                    // A type exposed by a KERNEL pseudo-module has no `.sky`
                    // declaration to point at. It used to mint a fresh DefId in
                    // the IMPORTING module, so `Decoder` meant a different
                    // identity in every module that imported it — and two kernel
                    // modules in one import list produced two `Decoder`s. One
                    // program-wide identity instead (see
                    // `kernel_implicit_type_def`).
                    let con = self.kernel_implicit_type_def(name);
                    self.bind_type_imported(
                        name.clone(),
                        TypeRes { con, arity: 0 },
                        kernel_implicit_key(con),
                    );
                }
                cst::ExposedItem::Operator => {}
            }
        }
    }

    fn bind_exposing_foreign(&mut self, pkg: &str, c: &cst::ExposingClause) {
        for it in &c.items {
            match it {
                cst::ExposedItem::Value(v) => {
                    self.bind_var_imported(
                        v.clone(),
                        Res::Foreign {
                            package: Name::new(pkg),
                            name: Name::new(v),
                        },
                    );
                }
                cst::ExposedItem::Type { name, .. } => {
                    self.qual_types
                        .entry(name.clone())
                        .or_default()
                        .insert(name.clone(), TypeResEntry::Foreign(pkg.to_string()));
                    // also make the bare type resolvable leniently as foreign.
                    // A Go FFI type's identity is its (package, name) pair, which
                    // is not a Sky `DefId` and cannot be compared against one, so
                    // the binding is `Opaque`: a bare name that might be a Go type
                    // never joins an ambiguity verdict. Documented false negative
                    // — the alternative is guessing that a Go `Client` and a Sky
                    // `Client` are different, which is how #164 broke a real app.
                    let con = self.def(self.module, name, DefKind::TypeCon);
                    self.bind_type_imported(
                        name.clone(),
                        TypeRes { con, arity: 0 },
                        TypeKey::Opaque,
                    );
                }
                cst::ExposedItem::Operator => {}
            }
        }
    }

    fn register_locals(&mut self, tree: &ast::SourceFile) {
        // Top-level value names already registered in THIS module. A second
        // `foo = …` for the same `foo` is a redefinition the oracle rejects (at
        // `go build`: "x redeclared in this block"); Sky has no multi-clause
        // function definitions, so a repeat is always an error. Reject at
        // check-time (`sky check ≡ sky build`). A `foo : T` annotation is a
        // separate `Decl::TypeAnno` (never a `Decl::Value`), so it never
        // trips this.
        let mut seen_values: HashSet<String> = HashSet::new();
        // A constructor names one variant of one type in a module. Two types
        // that share a constructor name used to bind the name twice: the
        // later binding won for patterns and the earlier one for some
        // expressions, which surfaced as a confusing type mismatch or as a
        // Go build error, never as the naming error it is.
        let mut seen_ctors: HashMap<String, String> = HashMap::new();
        for decl in tree.decls() {
            match decl {
                ast::Decl::Value(v) => {
                    if let Some(n) = v.name() {
                        if n.kind() == SyntaxKind::LowerIdent {
                            let nm = n.text().to_string();
                            if !seen_values.insert(nm.clone()) {
                                self.result.diagnostics.push(
                                    Diagnostic::error(
                                        "E1002",
                                        format!(
                                            "`{nm}` is defined more than once at the top level"
                                        ),
                                    )
                                    .with_label(self.span_of(n.text_range()), "redefined here"),
                                );
                            }
                            let d = self.def(self.module, n.text(), DefKind::Value);
                            self.bind_var(n.text().to_string(), Res::Def(d), BindLayer::Local);
                            // LSP: a value's goto-def target is its name span. A
                            // `foo : T` annotation + `foo = …` value share one
                            // DefId; keep the first span seen (the annotation).
                            let span = self.span_of(n.text_range());
                            if !self.result.def_spans.iter().any(|(id, _)| *id == d) {
                                self.result.def_spans.push((d, span));
                            }
                        }
                    }
                }
                ast::Decl::Union(u) => {
                    let Some(tn) = u.name().map(|t| t.text().to_string()) else {
                        continue;
                    };
                    if PRELUDE_RESERVED.contains(&tn.as_str()) {
                        self.report_prelude_shadow("Type", &tn, u.name().map(|t| t.text_range()));
                    }
                    let arity = cst::decl_type_vars(u.syntax()).len() as u16;
                    let type_ = self.def(self.module, &tn, DefKind::TypeCon);
                    self.local_type_arity.insert(type_, arity);
                    self.bind_type(
                        tn.clone(),
                        TypeRes { con: type_, arity },
                        TypeKey::Id(format!("def:{}", type_.0)),
                        BindLayer::Local,
                    );
                    if let Some(t) = u.name() {
                        self.result
                            .def_spans
                            .push((type_, self.span_of(t.text_range())));
                    }
                    for (i, var) in u.variants().iter().enumerate() {
                        let Some(cn) = var.name().map(|t| t.text().to_string()) else {
                            continue;
                        };
                        if PRELUDE_RESERVED.contains(&cn.as_str()) {
                            self.report_prelude_shadow(
                                "Constructor",
                                &cn,
                                var.name().map(|t| t.text_range()),
                            );
                        }
                        if let Some(first) = seen_ctors.get(&cn) {
                            let msg = if first == &tn {
                                format!("`{cn}` is a constructor of `{tn}` more than once")
                            } else {
                                format!(
                                    "`{cn}` is a constructor of both `{first}` and `{tn}`; a module defines each constructor name once"
                                )
                            };
                            let mut diag = Diagnostic::error("E1002", msg);
                            if let Some(t) = var.name() {
                                diag =
                                    diag.with_label(self.span_of(t.text_range()), "redefined here");
                            }
                            self.result.diagnostics.push(diag);
                        } else {
                            seen_ctors.insert(cn.clone(), tn.clone());
                        }
                        let cargs = cst::child_types(var.syntax()).len() as u16;
                        let d = self.def(self.module, &cn, DefKind::Ctor);
                        if let Some(t) = var.name() {
                            self.result
                                .def_spans
                                .push((d, self.span_of(t.text_range())));
                        }
                        self.bind_ctor(
                            cn,
                            CtorRef {
                                def: d,
                                type_,
                                index: i as u16,
                                arity: cargs,
                            },
                            BindLayer::Local,
                        );
                    }
                }
                ast::Decl::Alias(a) => {
                    let Some(an) = a.name().map(|t| t.text().to_string()) else {
                        continue;
                    };
                    if PRELUDE_RESERVED.contains(&an.as_str()) {
                        self.report_prelude_shadow("Type", &an, a.name().map(|t| t.text_range()));
                    }
                    let arity = cst::decl_type_vars(a.syntax()).len() as u16;
                    let is_record = a
                        .ty()
                        .map(|t| matches!(t, ast::Type::Record(_)))
                        .unwrap_or(false);
                    let con = self.def(self.module, &an, DefKind::TypeAlias);
                    self.local_type_arity.insert(con, arity);
                    self.bind_type(
                        an.clone(),
                        TypeRes { con, arity },
                        TypeKey::Id(format!("def:{}", con.0)),
                        BindLayer::Local,
                    );
                    if let Some(t) = a.name() {
                        self.result
                            .def_spans
                            .push((con, self.span_of(t.text_range())));
                    }
                    // LSP: record each record-alias field's declaration span so a
                    // field access can goto-def into the alias body.
                    if is_record {
                        if let Some(ast::Type::Record(r)) = a.ty() {
                            let field_names: std::sync::Arc<[Name]> = r
                                .syntax()
                                .children()
                                .filter(|c| c.kind() == SyntaxKind::TypeRecordField)
                                .filter_map(|f| cst::first_lower(&f).map(|n| Name::new(&n)))
                                .collect();
                            for f in r
                                .syntax()
                                .children()
                                .filter(|c| c.kind() == SyntaxKind::TypeRecordField)
                            {
                                if let Some(tok) = cst::first_lower_tok(&f) {
                                    let ty_span = f
                                        .children()
                                        .find(|c| ast::Type::can_cast(c.kind()))
                                        .map(|t| self.span_of(cst::trimmed_range(&t)));
                                    self.result.field_decls.push(FieldDecl {
                                        field: Name::new(tok.text()),
                                        siblings: field_names.clone(),
                                        span: self.span_of(tok.text_range()),
                                        ty_span,
                                        alias: Name::new(&an),
                                        generic: arity > 0,
                                    });
                                }
                            }
                        }
                        let d = self.def(self.module, &an, DefKind::Value);
                        self.bind_var(an, Res::Def(d), BindLayer::Local);
                    }
                }
                ast::Decl::TypeAnno(_) => {}
            }
        }
    }

    // ---- walking (doc 05 §4) --------------------------------------------

    /// `[E1016]`: a `type alias` that refers to itself, directly or through
    /// other aliases of this module (C-13). An alias is expanded, never named,
    /// so a recursive one has no finite expansion: the checker reports a
    /// confusing `record vs Node` mismatch or accepts it, and the Go it emits
    /// is an `invalid recursive type` that `go build` rejects. Elm refuses the
    /// same declaration and points at a `type` wrapper, which gives the
    /// recursion a name to stop at. A cycle cannot cross modules: that would
    /// need an import cycle, which `[E1010]` already refuses, so one module's
    /// aliases suffice.
    /// `[E1004]`: a declared type or constructor reuses a Prelude-exposed name.
    /// The diagnostic carries the declaration's span (C-16: it used to have
    /// none, so the CLI printed a location-less block and the user had to find
    /// the `type Error` among every module by hand).
    fn report_prelude_shadow(&mut self, what: &str, name: &str, at: Option<syntax::TextRange>) {
        let mut diag = Diagnostic::error(
            "E1004",
            format!("{what} `{name}` shadows a Prelude-exposed name — pick a different name"),
        );
        if let Some(r) = at {
            diag = diag.with_label(self.span_of(r), "shadows a Prelude name");
        }
        self.result.diagnostics.push(diag);
    }

    fn check_recursive_aliases(&mut self) {
        let tree = self.db.module_parse(self.module).tree();
        // (alias name, name span, unqualified type names its body mentions)
        let mut aliases: Vec<(String, Span, Vec<String>)> = Vec::new();
        for decl in tree.decls() {
            let ast::Decl::Alias(a) = decl else { continue };
            let (Some(name_tok), Some(body)) = (a.name(), a.ty()) else {
                continue;
            };
            let refs: Vec<String> = body
                .syntax()
                .descendants()
                .filter(|n| n.kind() == SyntaxKind::TypeCon)
                .filter_map(|n| {
                    let (qual, last) = cst::dotted_parts(&n);
                    qual.is_empty().then_some(last)
                })
                .collect();
            aliases.push((
                name_tok.text().to_string(),
                self.span_of(name_tok.text_range()),
                refs,
            ));
        }
        let edges: HashMap<&str, Vec<&str>> = aliases
            .iter()
            .map(|(n, _, refs)| {
                let local: Vec<&str> = refs
                    .iter()
                    .map(String::as_str)
                    .filter(|r| aliases.iter().any(|(m, _, _)| m == r))
                    .collect();
                (n.as_str(), local)
            })
            .collect();
        let mut found: Vec<(String, Span, Vec<String>)> = Vec::new();
        for (name, span, _) in &aliases {
            let mut path: Vec<String> = vec![name.clone()];
            let mut seen: HashSet<String> = HashSet::new();
            if alias_cycle(name, name, &edges, &mut seen, &mut path) {
                found.push((name.clone(), *span, path));
            }
        }
        for (name, span, path) in found {
            let via = if path.len() > 2 {
                format!(" through {}", path.join(" -> "))
            } else {
                String::new()
            };
            self.result.diagnostics.push(
                Diagnostic::error(
                    "E1016",
                    format!(
                        "The type alias `{name}` refers to itself{via}. A type alias is only \
                         another name for its body, so a recursive one never ends. Make it a \
                         custom type instead, which gives the recursion a name to stop at: \
                         `type {name} = {name} {{ … }}`, and wrap and unwrap the record with \
                         the `{name}` constructor. See docs/migration/v0.27.md#recursive-type-alias"
                    ),
                )
                .with_label(span, "this type alias refers to itself"),
            );
        }
    }

    fn walk_module(&mut self) {
        self.check_recursive_aliases();
        let tree = self.db.module_parse(self.module).tree();
        for decl in tree.decls() {
            match decl {
                ast::Decl::Value(v) => self.walk_value(&v),
                ast::Decl::TypeAnno(a) => {
                    if let Some(t) = a.ty() {
                        self.body = Body::default();
                        let tid = self.resolve_type(&t);
                        self.body.anno = Some(tid);
                        self.finish_body(decl_name(&ast::Decl::TypeAnno(a.clone())));
                    }
                }
                ast::Decl::Union(u) => {
                    self.body = Body::default();
                    for var in u.variants() {
                        for at in cst::child_types(var.syntax()) {
                            let _ = self.resolve_type(&at);
                        }
                    }
                    self.finish_body(u.name().map(|t| t.text().to_string()));
                }
                ast::Decl::Alias(a) => {
                    self.body = Body::default();
                    if let Some(t) = a.ty() {
                        let tid = self.resolve_type(&t);
                        self.body.anno = Some(tid);
                    }
                    self.finish_body(a.name().map(|t| t.text().to_string()));
                }
            }
        }
    }

    fn walk_value(&mut self, v: &ast::ValueDecl) {
        self.body = Body::default();
        self.scopes.clear();
        self.next_local = 0;
        // LSP: tag occurrences in this body with the value's DefId (same intern
        // key register_locals used) so a local hover finds the body's types.
        self.current_owner = v
            .name()
            .filter(|n| n.kind() == SyntaxKind::LowerIdent)
            .map(|n| self.def(self.module, n.text(), DefKind::Value));
        self.push_scope();
        let mut params = Vec::new();
        if let Some(pl) = v.params() {
            self.check_linear_group(pl.params());
            for p in pl.params() {
                params.push(self.resolve_pattern(&p));
            }
        }
        self.body.params = params;
        if let Some(b) = v.body() {
            let root = self.resolve_expr(&b);
            self.body.root = Some(root);
        }
        self.pop_scope();
        let name = v.name().map(|t| t.text().to_string());
        self.finish_body(name);
    }

    fn finish_body(&mut self, name: Option<String>) {
        let body = std::mem::take(&mut self.body);
        if let Some(n) = name {
            // a top-level value/type def key; kind picked coarsely for the map.
            let d = self.def(self.module, &n, DefKind::Value);
            self.result.top_defs.push(TopDef {
                def: d,
                name: Name::new(&n),
                span: Span::new(self.file, 0, 0),
            });
            self.result.bodies.insert(d, body);
        }
    }

    // ---- scopes ---------------------------------------------------------

    fn push_scope(&mut self) {
        self.scopes.push(HashMap::new());
    }
    fn pop_scope(&mut self) {
        self.scopes.pop();
    }
    fn fresh_local(&mut self) -> LocalId {
        let id = LocalId(self.next_local);
        self.next_local += 1;
        id
    }
    fn bind_local(&mut self, name: &str) -> LocalId {
        if self.reuse_binders {
            if let Some(scope) = self.scopes.last() {
                if let Some(&id) = scope.get(name) {
                    return id;
                }
            }
        }
        let id = self.fresh_local();
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name.to_string(), id);
        }
        id
    }
    fn lookup_local(&self, name: &str) -> Option<LocalId> {
        for scope in self.scopes.iter().rev() {
            if let Some(&id) = scope.get(name) {
                return Some(id);
            }
        }
        None
    }

    // ---- expression resolution ------------------------------------------

    /// Thin span-recording wrapper: resolve the expression, then stamp the
    /// returned `ExprId` with its CST source range in `body.expr_spans`. Kept
    /// separate from `resolve_expr_inner` so every recursive sub-expression
    /// (the inner dispatches back through this wrapper) is stamped too. The
    /// side-table is read only by the type-checker for diagnostic positions;
    /// the lowerer ignores it, so this is codegen-neutral.
    fn resolve_expr(&mut self, e: &ast::Expr) -> ExprId {
        let r = e.syntax().text_range();
        let id = base::ensure_stack(|| self.resolve_expr_inner(e));
        self.body.expr_spans.insert(id, self.span_of(r));
        id
    }

    fn resolve_expr_inner(&mut self, e: &ast::Expr) -> ExprId {
        match e {
            ast::Expr::Literal(l) => {
                let hir = if let Some(int) = l.int_literal() {
                    // An integer literal too large for the target Go `int`/`int64`
                    // (e.g. a 29-digit literal) is truncated silently by the
                    // Haskell oracle and lowers here to a node that panics at
                    // runtime as a classified `TypeMismatch`. Reject it at CHECK
                    // time (`sky check ≡ sky build` → "if it compiles it works")
                    // instead of shipping a program that "compiles" but crashes.
                    // The `quiet` gate mirrors interpolation-interior handling —
                    // the oracle never rejects there (doc 03 §1.6).
                    match int {
                        ast::IntLiteral::InRange(v) => Expr::Int(v),
                        ast::IntLiteral::OutOfRange { text, range } => {
                            if self.quiet == 0 {
                                let span = self.span_of(range);
                                self.result.diagnostics.push(
                                    Diagnostic::error(
                                        "E1005",
                                        format!(
                                            "Integer literal `{text}` is out of range \
                                             for `Int` (valid range is {} to {})",
                                            i64::MIN,
                                            i64::MAX
                                        ),
                                    )
                                    .with_label(span, "value does not fit in a 64-bit Int"),
                                );
                            }
                            Expr::Error
                        }
                    }
                } else if let Some(f) = l.as_float() {
                    Expr::Float(f)
                } else if let Some(b) = l.as_bool() {
                    Expr::Bool(b)
                } else if let Some(s) = l.as_string() {
                    // char token is single-quoted → distinct type (`Char`).
                    if l.is_char() {
                        Expr::Chr(s.into_boxed_str())
                    } else {
                        Expr::Str(s.into_boxed_str())
                    }
                } else {
                    Expr::Error
                };
                self.body.expr(hir)
            }
            ast::Expr::Multiline(m) => {
                // Reconstruct the string value from `StringChunk` tokens (raw
                // bytes, incl. the `"""` delimiters + literal text) interleaved
                // with `Interpolation` nodes (`{{expr}}` — stringified + `++`).
                // Pre-fix bug: this emitted `Expr::Str("")`, so every multiline
                // string (SQL `CREATE TABLE …`, HTML templates) lowered to empty.
                enum Seg {
                    Lit(String),
                    Ex(ExprId),
                }
                let mut segs: Vec<Seg> = Vec::new();
                let mut cur = String::new();
                self.quiet += 1;
                for ch in m.syntax().children_with_tokens() {
                    if let Some(t) = ch.as_token() {
                        if t.kind() == SyntaxKind::StringChunk {
                            cur.push_str(t.text());
                        }
                    } else if let Some(nd) = ch.as_node() {
                        if nd.kind() == SyntaxKind::Interpolation {
                            if !cur.is_empty() {
                                segs.push(Seg::Lit(std::mem::take(&mut cur)));
                            }
                            let mut eid = None;
                            for ie in cst::child_exprs(nd) {
                                eid = Some(self.resolve_expr(&ie));
                            }
                            if let Some(id) = eid {
                                segs.push(Seg::Ex(id));
                            }
                        }
                    }
                }
                self.quiet -= 1;
                if !cur.is_empty() {
                    segs.push(Seg::Lit(cur));
                }
                // Strip the `"""` delimiters off the first/last literal segments
                // and decode `\{{` → `{{` (the only multiline escape, doc 04 §9).
                let lit_idxs: Vec<usize> = segs
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| matches!(s, Seg::Lit(_)))
                    .map(|(i, _)| i)
                    .collect();
                if let Some(&first) = lit_idxs.first() {
                    if let Seg::Lit(s) = &mut segs[first] {
                        if let Some(rest) = s.strip_prefix("\"\"\"") {
                            *s = rest.to_string();
                        }
                    }
                }
                if let Some(&last) = lit_idxs.last() {
                    if let Seg::Lit(s) = &mut segs[last] {
                        if let Some(rest) = s.strip_suffix("\"\"\"") {
                            *s = rest.to_string();
                        }
                    }
                }
                for s in &mut segs {
                    if let Seg::Lit(t) = s {
                        *t = decode_multiline_escapes(t);
                    }
                }
                // Build the value: pure-literal → `Expr::Str`; else fold with
                // `++`. An interpolation `{{expr}}` splices the expr's value
                // directly — Sky does NOT auto-`toString` (the docs' examples use
                // `{{String.fromInt n}}`), so the expr is expected to be a
                // `String` and concatenates as-is; a non-String is a genuine type
                // error, same as the oracle.
                let build_seg = |this: &mut Self, s: Seg| -> ExprId {
                    match s {
                        Seg::Lit(t) => this.body.expr(Expr::Str(t.into_boxed_str())),
                        Seg::Ex(id) => id,
                    }
                };
                if segs.is_empty() {
                    self.body.expr(Expr::Str(String::new().into_boxed_str()))
                } else {
                    let mut it = segs.into_iter();
                    let first = it.next().unwrap();
                    let mut acc = build_seg(self, first);
                    for s in it {
                        let rhs = build_seg(self, s);
                        let res = op_kernel("++").expect("++ is a Sky operator");
                        acc = self.body.expr(Expr::Binop {
                            op: Name::new("++"),
                            res,
                            lhs: acc,
                            rhs,
                        });
                    }
                    acc
                }
            }
            ast::Expr::Ref(r) => {
                let name = r.name().map(|t| t.text().to_string()).unwrap_or_default();
                let span = r.name().map(|t| self.span_of(t.text_range()));
                let res = self.resolve_var(&name, span);
                if let Some(t) = r.name() {
                    self.record_ref(t.text_range(), res.clone());
                }
                self.body.expr(Expr::Var(res))
            }
            ast::Expr::QualRef(q) => {
                let (qual, name) = cst::dotted_parts(q.syntax());
                let span = Some(self.span_of(cst::trimmed_range(q.syntax())));
                let res = self.resolve_qual_var(&qual, &name, span);
                self.record_ref(q.syntax().text_range(), res.clone());
                self.body.expr(Expr::Var(res))
            }
            ast::Expr::Accessor(a) => {
                let f = cst::first_lower(a.syntax()).unwrap_or_default();
                let id = self.body.expr(Expr::Accessor(Name::new(&f)));
                if let Some(tok) = cst::first_lower_tok(a.syntax()) {
                    self.record_field_occ(tok.text_range(), FieldRecv::Accessor(id), &f);
                }
                id
            }
            ast::Expr::FieldAccess(fa) => {
                let base = cst::child_exprs(fa.syntax());
                let base_id = match base.first() {
                    Some(b) => self.resolve_expr(b),
                    None => self.body.expr(Expr::Error),
                };
                let field = cst::first_lower(fa.syntax()).unwrap_or_default();
                // LSP: record the field-name span → (receiver expr, field). The
                // last LowerIdent token of the field-access node is the field.
                if self.quiet == 0 {
                    if let Some(tok) = fa
                        .syntax()
                        .children_with_tokens()
                        .filter_map(|e| e.into_token())
                        .filter(|t| t.kind() == SyntaxKind::LowerIdent)
                        .last()
                    {
                        let owner = self.owner();
                        self.result.field_occs.push(FieldOcc {
                            span: self.span_of(tok.text_range()),
                            recv: FieldRecv::Access(base_id),
                            field: Name::new(&field),
                            owner,
                        });
                    }
                }
                self.body.expr(Expr::Access(base_id, Name::new(&field)))
            }
            ast::Expr::List(l) => {
                let ids = l.elements().map(|e| self.resolve_expr(&e)).collect();
                self.body.expr(Expr::List(ids))
            }
            ast::Expr::Tuple(t) => {
                let ids = cst::child_exprs(t.syntax())
                    .iter()
                    .map(|e| self.resolve_expr(e))
                    .collect();
                self.body.expr(Expr::Tuple(ids))
            }
            ast::Expr::Unit(_) => self.body.expr(Expr::Unit),
            ast::Expr::Record(rec) => {
                let mut fields = Vec::new();
                let mut toks = Vec::new();
                for f in rec.fields() {
                    let name = f.name().map(|t| t.text().to_string()).unwrap_or_default();
                    if let Some(t) = f.name() {
                        toks.push((t.text_range(), name.clone()));
                    }
                    let val = match f.value() {
                        Some(v) => self.resolve_expr(&v),
                        None => self.body.expr(Expr::Error),
                    };
                    fields.push((Name::new(&name), val));
                }
                let id = self.body.expr(Expr::Record(fields));
                for (r, name) in toks {
                    self.record_field_occ(r, FieldRecv::Record(id), &name);
                }
                id
            }
            ast::Expr::RecordUpdate(ru) => {
                // The base is the ident(.ident)* run BEFORE the `|`: a bare
                // local (`{ x | … }`) or a QUALIFIED path (`{ App.webDefaults |
                // … }`). Collect those ident tokens; a leading UpperIdent means
                // the base is qualified and must resolve through the qualifier
                // (`resolve_qual_var`), not by taking the final segment as a
                // local (which would bind the wrong `webDefaults`, or nothing).
                let base_toks: Vec<_> = ru
                    .syntax()
                    .children_with_tokens()
                    .filter_map(|e| e.into_token())
                    .take_while(|t| t.kind() != SyntaxKind::Pipe)
                    .filter(|t| matches!(t.kind(), SyntaxKind::UpperIdent | SyntaxKind::LowerIdent))
                    .collect();
                let span = Some(self.span_of(ru.syntax().text_range()));
                let has_qual = base_toks.iter().any(|t| t.kind() == SyntaxKind::UpperIdent);
                let res = if has_qual {
                    let names: Vec<String> =
                        base_toks.iter().map(|t| t.text().to_string()).collect();
                    let (qual, name) = match names.split_last() {
                        Some((last, rest)) if !rest.is_empty() => (rest.join("."), last.clone()),
                        Some((last, _)) => (String::new(), last.clone()),
                        None => (String::new(), String::new()),
                    };
                    self.resolve_qual_var(&qual, &name, span)
                } else {
                    let base_name = base_toks
                        .first()
                        .map(|t| t.text().to_string())
                        .unwrap_or_default();
                    self.resolve_var(&base_name, span)
                };
                // LSP go-to-def: record the ref over the base token run (for a
                // qualified base, the whole `App.webDefaults` span; for a bare
                // base, the single ident — identical to the pre-fix behaviour).
                if let (Some(first), Some(last)) = (base_toks.first(), base_toks.last()) {
                    let range = first.text_range().cover(last.text_range());
                    self.record_ref(range, res.clone());
                }
                let base_id = self.body.expr(Expr::Var(res));
                let mut fields = Vec::new();
                let mut toks = Vec::new();
                for f in ru.fields() {
                    let name = f.name().map(|t| t.text().to_string()).unwrap_or_default();
                    if let Some(t) = f.name() {
                        toks.push((t.text_range(), name.clone()));
                    }
                    let val = match f.value() {
                        Some(v) => self.resolve_expr(&v),
                        None => self.body.expr(Expr::Error),
                    };
                    fields.push((Name::new(&name), val));
                }
                let id = self.body.expr(Expr::Update {
                    base: base_id,
                    fields,
                });
                for (r, name) in toks {
                    self.record_field_occ(r, FieldRecv::Record(id), &name);
                }
                id
            }
            ast::Expr::Paren(p) => match cst::child_exprs(p.syntax()).first() {
                Some(inner) => self.resolve_expr(inner),
                None => self.body.expr(Expr::Error),
            },
            ast::Expr::OpSection(s) => {
                // `(op)` is `\a b -> a op b`: two fresh locals (no source name,
                // so nothing in scope can shadow or capture them) and the
                // binary operator over them. Typing and lowering are then the
                // ones of a lambda and a binop (`(::) : a -> List a -> List a`,
                // `(+) : number -> number -> number`).
                let op_tok = s.op();
                let op = op_tok
                    .as_ref()
                    .map(|t| t.text().to_string())
                    .unwrap_or_default();
                let Some(res) = op_kernel(&op) else {
                    if self.quiet == 0 {
                        let mut diag = Diagnostic::error(
                            "E1014",
                            format!("unknown operator `{op}`{}", unknown_op_hint(&op)),
                        );
                        if let Some(t) = &op_tok {
                            diag =
                                diag.with_label(self.span_of(t.text_range()), "not a Sky operator");
                        }
                        self.result.diagnostics.push(diag);
                    }
                    return self.body.expr(Expr::Error);
                };
                let a = self.fresh_local();
                let b = self.fresh_local();
                let pa = self.body.pat(Pattern::Var(a));
                let pb = self.body.pat(Pattern::Var(b));
                let lhs = self.body.expr(Expr::Var(Res::Local(a)));
                let rhs = self.body.expr(Expr::Var(Res::Local(b)));
                let body = self.body.expr(Expr::Binop {
                    op: Name::new(&op),
                    res,
                    lhs,
                    rhs,
                });
                self.body.expr(Expr::Lambda {
                    params: vec![pa, pb],
                    body,
                })
            }
            ast::Expr::Negate(n) => {
                let inner = match cst::child_exprs(n.syntax()).first() {
                    Some(e) => self.resolve_expr(e),
                    None => self.body.expr(Expr::Error),
                };
                self.body.expr(Expr::Negate(inner))
            }
            ast::Expr::Bin(b) => {
                let lhs = match b.lhs() {
                    Some(e) => self.resolve_expr(&e),
                    None => self.body.expr(Expr::Error),
                };
                let rhs = match b.rhs() {
                    Some(e) => self.resolve_expr(&e),
                    None => self.body.expr(Expr::Error),
                };
                let op_tok = b.op();
                let op = op_tok
                    .as_ref()
                    .map(|t| t.text().to_string())
                    .unwrap_or_default();
                let Some(res) = op_kernel(&op) else {
                    // An operator Sky does not define (`!=`, `===`, `<>`, `and` …)
                    // is a NAMING error, reported where it is written. It used to
                    // resolve to `identity` and lower to an arithmetic `rt.Add`, so
                    // `s != ""` type-checked, built, and panicked at run time.
                    if self.quiet == 0 {
                        let mut diag = Diagnostic::error(
                            "E1014",
                            format!("unknown operator `{op}`{}", unknown_op_hint(&op)),
                        );
                        if let Some(t) = &op_tok {
                            diag =
                                diag.with_label(self.span_of(t.text_range()), "not a Sky operator");
                        }
                        self.result.diagnostics.push(diag);
                    }
                    return self.body.expr(Expr::Error);
                };
                self.body.expr(Expr::Binop {
                    op: Name::new(&op),
                    res,
                    lhs,
                    rhs,
                })
            }
            ast::Expr::Call(c) => {
                let parts = c.parts();
                let (callee, args) = match parts.split_first() {
                    Some((f, a)) => (
                        self.resolve_expr(f),
                        a.iter().map(|e| self.resolve_expr(e)).collect(),
                    ),
                    None => (self.body.expr(Expr::Error), Vec::new()),
                };
                self.body.expr(Expr::Call(callee, args))
            }
            ast::Expr::Lambda(l) => {
                self.push_scope();
                let mut params = Vec::new();
                if let Some(pl) = l.params() {
                    self.check_linear_group(pl.params());
                    for p in pl.params() {
                        params.push(self.resolve_pattern(&p));
                    }
                }
                let body = match l.body() {
                    Some(b) => self.resolve_expr(&b),
                    None => self.body.expr(Expr::Error),
                };
                self.pop_scope();
                self.body.expr(Expr::Lambda { params, body })
            }
            ast::Expr::If(i) => {
                let parts = i.parts();
                let mut ids: Vec<ExprId> = parts.iter().map(|e| self.resolve_expr(e)).collect();
                // [cond, then, else] — fold to a 1-arm If; nested else-if is a
                // nested IfExpr already handled recursively.
                let els = ids.pop().unwrap_or_else(|| self.body.expr(Expr::Error));
                let arms = match (ids.first(), ids.get(1)) {
                    (Some(&c), Some(&t)) => vec![(c, t)],
                    _ => Vec::new(),
                };
                self.body.expr(Expr::If { arms, els })
            }
            ast::Expr::Let(l) => self.resolve_let(l),
            ast::Expr::Case(c) => self.resolve_case(c),
        }
    }

    /// A `let` block. Its lines split at each bind line `p <- e` into
    /// segments (docs/design/let-bind-lines.md §2):
    ///
    /// `Let { seg1, Call(Var(BindAndThen), [Lambda([p], Let { seg2, … body }), e]) }`
    ///
    /// Each segment is one recursive group, as a whole `let` with no bind
    /// line is. `e` sees its own segment and the outer scope, never `p` or a
    /// later segment.
    fn resolve_let(&mut self, l: &ast::LetExpr) -> ExprId {
        self.check_let_duplicates(l);
        let mut segments: Vec<Vec<syntax::SyntaxNode>> = vec![Vec::new()];
        let mut binds: Vec<ast::BindBinding> = Vec::new();
        for child in l.syntax().children() {
            match child.kind() {
                SyntaxKind::LetBinding | SyntaxKind::DestructureBinding => {
                    if let Some(seg) = segments.last_mut() {
                        seg.push(child);
                    }
                }
                SyntaxKind::BindBinding => {
                    if let Some(b) = ast::BindBinding::cast(child) {
                        binds.push(b);
                        segments.push(Vec::new());
                    }
                }
                _ => {}
            }
        }
        // The names each segment and each bind pattern defines, for the
        // "a bind line splits the block" hint.
        let seg_names: Vec<Vec<String>> = segments.iter().map(|s| let_line_names(s)).collect();
        let bind_names: Vec<Vec<String>> = binds
            .iter()
            .map(|b| {
                let mut acc = Vec::new();
                if let Some(p) = b.pattern() {
                    collect_pattern_binders(&p, &mut acc);
                }
                acc
            })
            .collect();
        let plan = LetPlan {
            segments,
            binds,
            seg_names,
            bind_names,
        };
        self.resolve_let_from(l, &plan, 0)
    }

    /// One `let` block defines each name once (issue #563). A second
    /// definition of a name, by an `=` line, a destructure or a bind line,
    /// used to hide the first for the WHOLE segment (forward references), so
    /// an earlier line silently read the later value. Elm refuses it; so does
    /// Sky, with `[E1002]` labelling both definitions. An annotation line
    /// (`x : Int`) is not a definition. A destructure pattern that binds a
    /// name twice is the pattern linearity error `[E1003]`. A name in an inner
    /// `let` (or a lambda, a `case` arm) that shadows an outer one is a
    /// different scope and stays legal.
    fn check_let_duplicates(&mut self, l: &ast::LetExpr) {
        if self.quiet > 0 {
            return;
        }
        let mut seen: HashMap<String, syntax::TextRange> = HashMap::new();
        for child in l.syntax().children() {
            // A bind line's pattern is visible only below it, and its `e` sees
            // only the lines above, so rebinding a name with `<-` reads the way
            // it runs (`n <- m` then `n <- Just (n + 1)`): never a duplicate.
            // It still counts as the definition a later `=` line repeats.
            let is_bind = child.kind() == SyntaxKind::BindBinding;
            let defined: Vec<(String, syntax::TextRange)> = match child.kind() {
                SyntaxKind::LetBinding => match ast::LetBinding::cast(child) {
                    Some(b) if b.body().is_some() => b
                        .name()
                        .map(|n| vec![(n.text().to_string(), n.text_range())])
                        .unwrap_or_default(),
                    _ => Vec::new(),
                },
                SyntaxKind::DestructureBinding => match cst::child_pats(&child).first() {
                    Some(p) => {
                        self.check_linear_group(std::iter::once(p.clone()));
                        pattern_binder_ranges(p)
                    }
                    None => Vec::new(),
                },
                SyntaxKind::BindBinding => ast::BindBinding::cast(child)
                    .and_then(|b| b.pattern())
                    .map(|p| pattern_binder_ranges(&p))
                    .unwrap_or_default(),
                _ => Vec::new(),
            };
            for (name, range) in defined {
                if is_bind {
                    seen.insert(name, range);
                    continue;
                }
                match seen.get(&name) {
                    Some(first) => {
                        let first = *first;
                        self.result.diagnostics.push(
                            Diagnostic::error(
                                "E1002",
                                format!("`{name}` is defined more than once in this `let`"),
                            )
                            .with_label(self.span_of(range), "defined again here")
                            .with_label(self.span_of(first), "first defined here"),
                        );
                    }
                    None => {
                        seen.insert(name, range);
                    }
                }
            }
        }
    }

    /// Segment `i` of a split `let` and everything after it.
    fn resolve_let_from(&mut self, l: &ast::LetExpr, plan: &LetPlan, i: usize) -> ExprId {
        self.push_scope();
        // A line of segment `i` cannot see a name of a later segment or of a
        // later bind pattern: the first bind line after it hides them.
        // Each hidden name maps to the bind line directly above its
        // definition: a line that reads it is valid once moved below that
        // bind line.
        let hidden: HashMap<String, String> = {
            let mut m = HashMap::new();
            if i < plan.binds.len() {
                for (j, names) in plan.bind_names.iter().enumerate().skip(i) {
                    let label = bind_label(&plan.binds[j]);
                    for n in names {
                        m.entry(n.clone()).or_insert_with(|| label.clone());
                    }
                }
                for (j, names) in plan.seg_names.iter().enumerate().skip(i + 1) {
                    let label = bind_label(&plan.binds[j - 1]);
                    for n in names {
                        m.entry(n.clone()).or_insert_with(|| label.clone());
                    }
                }
            }
            m
        };
        self.hidden_by_bind.push(BindFrame {
            hidden: hidden.clone(),
            user: None,
            bound_by: None,
        });
        let defs = self.resolve_let_lines(&plan.segments[i]);
        self.hidden_by_bind.pop();
        let body = match plan.binds.get(i) {
            Some(b) => {
                // `e`: its own pattern is not in scope either.
                let own = bind_label(b);
                let mut hidden = hidden;
                for n in &plan.bind_names[i] {
                    hidden.remove(n);
                }
                self.hidden_by_bind.push(BindFrame {
                    hidden,
                    user: None,
                    bound_by: Some(own),
                });
                let e = match b.expr() {
                    Some(e) => self.resolve_expr(&e),
                    None => self.body.expr(Expr::Error),
                };
                self.hidden_by_bind.pop();
                self.push_scope();
                let pat = match b.pattern() {
                    Some(p) => {
                        self.check_linear_group(std::iter::once(p.clone()));
                        self.resolve_pattern(&p)
                    }
                    None => self.body.pat(Pattern::Error),
                };
                let cont = self.resolve_let_from(l, plan, i + 1);
                self.pop_scope();
                // The Lambda and the Call are synthesised: no span. The
                // placeholder carries the `<-` token, so a diagnostic about
                // the choice of `andThen` points at the bind line.
                let lam = self.body.expr(Expr::Lambda {
                    params: vec![pat],
                    body: cont,
                });
                let head = self.body.expr(Expr::Var(Res::BindAndThen));
                let larrow = b.larrow().map(|t| self.span_of(t.text_range()));
                if let Some(sp) = larrow {
                    self.body.expr_spans.insert(head, sp);
                }
                let call = self.body.expr(Expr::Call(head, vec![lam, e]));
                if let (Some(span), 0) = (larrow, self.quiet) {
                    let owner = self.owner();
                    self.result.bind_occs.push(BindOcc { owner, span, call });
                }
                call
            }
            None => match l.body() {
                Some(b) => self.resolve_expr(&b),
                None => self.body.expr(Expr::Error),
            },
        };
        self.pop_scope();
        // A continuation with no `=` lines is the body itself, not an empty
        // `Let`. The block's own `Let` always stays: `resolve_expr` gives it
        // the span of the `let` expression.
        if i > 0 && defs.is_empty() {
            return body;
        }
        self.body.expr(Expr::Let { defs, body })
    }

    /// The `=` lines of one `let` segment: one recursive group, every binder
    /// bound before any body resolves (forward references, mutual recursion).
    fn resolve_let_lines(&mut self, lines: &[syntax::SyntaxNode]) -> Vec<LocalDef> {
        let bindings: Vec<ast::LetBinding> = lines
            .iter()
            .filter_map(|c| ast::LetBinding::cast(c.clone()))
            .collect();
        let destruct_nodes: Vec<syntax::SyntaxNode> = lines
            .iter()
            .filter(|c| c.kind() == SyntaxKind::DestructureBinding)
            .cloned()
            .collect();

        // pre-pass: bind all group binder names (forward references, C6). The
        // real LocalId is captured here (aligned to `bindings`) so `binders`
        // carries the actual binding id — body references resolve to it.
        let mut binder_ids: Vec<Option<LocalId>> = Vec::with_capacity(bindings.len());
        for b in &bindings {
            match b.name() {
                Some(n) => {
                    let id = self.bind_local(n.text());
                    self.record_binder(n.text_range(), id);
                    binder_ids.push(Some(id));
                }
                None => binder_ids.push(None),
            }
        }
        for d in &destruct_nodes {
            if let Some(p) = cst::child_pats(d).first() {
                self.bind_pattern_names(p);
            }
        }

        // resolve pass — walk let children in SOURCE order so a destructure
        // (`(gMin, gMax) = …`) whose binders a later binding captures inside a
        // closure is emitted before that binding (Go rejects a closure that
        // captures a not-yet-declared var — examples 26/37).
        let mut defs = Vec::new();
        let mut binding_ix = 0usize;
        // An annotation-only binding (`n : Int`) waits here for the define of
        // the same name that follows it.
        let mut pending_anno: Option<(Name, LetAnno)> = None;
        for child in lines.iter().cloned() {
            match child.kind() {
                SyntaxKind::LetBinding => {
                    let Some(b) = ast::LetBinding::cast(child) else {
                        continue;
                    };
                    let i = binding_ix;
                    binding_ix += 1;
                    if let (Some(frame), Some(n)) = (self.hidden_by_bind.last_mut(), b.name()) {
                        frame.user = Some(n.text().to_string());
                    }
                    let binders = match (b.name(), binder_ids.get(i).copied().flatten()) {
                        (Some(n), Some(id)) => vec![(Name::new(n.text()), id)],
                        _ => Vec::new(),
                    };
                    let params_node = b
                        .syntax()
                        .children()
                        .find(|c| c.kind() == SyntaxKind::ParamList);
                    let has_body = b.body().is_some();
                    let anno = if has_body {
                        match (pending_anno.take(), b.name()) {
                            (Some((n, a)), Some(name)) if n.as_str() == name.text() => Some(a),
                            _ => None,
                        }
                    } else {
                        None
                    };
                    if let Some(pl) = params_node {
                        self.push_scope();
                        let mut params = Vec::new();
                        let plist = ast::ParamList::cast(pl)
                            .map(|pl| pl.params().collect::<Vec<_>>())
                            .unwrap_or_default();
                        self.check_linear_group(plist.iter().cloned());
                        for p in plist {
                            params.push(self.resolve_pattern(&p));
                        }
                        let body = match b.body() {
                            Some(e) => self.resolve_expr(&e),
                            None => self.body.expr(Expr::Error),
                        };
                        self.pop_scope();
                        defs.push(LocalDef {
                            binders,
                            pat: None,
                            params,
                            body,
                            anno,
                        });
                    } else if has_body {
                        let body = self.resolve_expr(&b.body().unwrap());
                        defs.push(LocalDef {
                            binders,
                            pat: None,
                            params: Vec::new(),
                            body,
                            anno,
                        });
                    } else {
                        // annotation-only binding: resolve its type and keep it
                        // for the define of the same name that follows.
                        if let Some(t) = b.syntax().children().find_map(ast::Type::cast) {
                            let ty = self.resolve_type(&t);
                            let span = self.span_of(t.syntax().text_range());
                            if let Some(name) = b.name() {
                                pending_anno = Some((Name::new(name.text()), LetAnno { ty, span }));
                            }
                        }
                    }
                }
                SyntaxKind::DestructureBinding => {
                    // The pre-pass already bound this destructure's binder names
                    // for forward references; reuse those ids so the pattern's
                    // `Var` ids match what sibling bindings + body point to.
                    if let (Some(frame), Some(p)) = (
                        self.hidden_by_bind.last_mut(),
                        cst::child_pats(&child).first(),
                    ) {
                        frame.user = Some(normalise_ws(&p.syntax().text().to_string()));
                    }
                    self.reuse_binders = true;
                    let pat = cst::child_pats(&child)
                        .first()
                        .map(|p| self.resolve_pattern(p));
                    self.reuse_binders = false;
                    let val = cst::child_exprs(&child)
                        .first()
                        .map(|e| self.resolve_expr(e))
                        .unwrap_or_else(|| self.body.expr(Expr::Error));
                    defs.push(LocalDef {
                        binders: Vec::new(),
                        pat,
                        params: Vec::new(),
                        body: val,
                        anno: None,
                    });
                }
                _ => {}
            }
        }

        defs
    }

    fn resolve_case(&mut self, c: &ast::CaseExpr) -> ExprId {
        let subject = match c.subject() {
            Some(s) => self.resolve_expr(&s),
            None => self.body.expr(Expr::Error),
        };
        let mut branches = Vec::new();
        for arm in c.arms() {
            self.push_scope();
            let pat = match arm.pattern() {
                Some(p) => {
                    self.check_linear_group(std::iter::once(p.clone()));
                    self.resolve_pattern(&p)
                }
                None => self.body.pat(Pattern::Error),
            };
            let body = match arm.body() {
                Some(b) => self.resolve_expr(&b),
                None => self.body.expr(Expr::Error),
            };
            self.pop_scope();
            branches.push(CaseBranch { pat, body });
        }
        self.body.expr(Expr::Case { subject, branches })
    }

    // ---- pattern resolution ---------------------------------------------

    /// Linearity gate for a set of patterns bound TOGETHER in one scope
    /// (a function/lambda parameter list, or a single `case`-arm / `let`
    /// destructure pattern). Sky patterns are linear: the same variable may not
    /// be bound twice in one group — `f x x = …` and `case p of (a, a) -> …`
    /// both fail the oracle (at `go build`: "x redeclared" / "no new variables
    /// on left side of :="). We reject at check-time instead — `sky check ≡ sky
    /// build`, and rejecting BEFORE emit keeps a program that Go would refuse
    /// from ever reaching codegen. Only INTRA-group duplicates are flagged;
    /// shadowing across nested scopes (a lambda re-using an outer name) is legal
    /// and untouched. `_` is not a binder and never collides.
    fn check_linear_group(&mut self, pats: impl Iterator<Item = ast::Pattern>) {
        if self.quiet > 0 {
            return;
        }
        let mut acc: Vec<String> = Vec::new();
        for p in pats {
            collect_pattern_binders(&p, &mut acc);
        }
        let mut seen: HashSet<String> = HashSet::new();
        let mut reported: HashSet<String> = HashSet::new();
        for name in &acc {
            if !seen.insert(name.clone()) && reported.insert(name.clone()) {
                self.result.diagnostics.push(Diagnostic::error(
                    "E1003",
                    format!("Variable `{name}` is bound more than once in the same pattern"),
                ));
            }
        }
    }

    /// Register the variable binders of a pattern (used by the `let` pre-pass;
    /// does not resolve ctor heads).
    fn bind_pattern_names(&mut self, p: &ast::Pattern) {
        match p {
            ast::Pattern::Var(v) => {
                if let Some(n) = cst::first_lower(v.syntax()) {
                    self.bind_local(&n);
                }
            }
            ast::Pattern::Alias(a) => {
                let kids = cst::child_pats(a.syntax());
                if let Some(inner) = kids.first() {
                    self.bind_pattern_names(inner);
                }
                if let Some(n) = cst::lower_idents(a.syntax()).last() {
                    self.bind_local(n);
                }
            }
            ast::Pattern::Ctor(c) => {
                for a in cst::child_pats(c.syntax()) {
                    self.bind_pattern_names(&a);
                }
            }
            ast::Pattern::CtorQual(c) => {
                for a in cst::child_pats(c.syntax()) {
                    self.bind_pattern_names(&a);
                }
            }
            ast::Pattern::Tuple(t) => {
                for a in cst::child_pats(t.syntax()) {
                    self.bind_pattern_names(&a);
                }
            }
            ast::Pattern::List(t) => {
                for a in cst::child_pats(t.syntax()) {
                    self.bind_pattern_names(&a);
                }
            }
            ast::Pattern::Cons(t) => {
                for a in cst::child_pats(t.syntax()) {
                    self.bind_pattern_names(&a);
                }
            }
            ast::Pattern::Paren(t) => {
                for a in cst::child_pats(t.syntax()) {
                    self.bind_pattern_names(&a);
                }
            }
            ast::Pattern::Record(r) => {
                for f in cst::lower_idents(r.syntax()) {
                    self.bind_local(&f);
                }
            }
            _ => {}
        }
    }

    /// Thin span-recording wrapper for patterns — mirrors `resolve_expr`.
    fn resolve_pattern(&mut self, p: &ast::Pattern) -> PatId {
        let r = p.syntax().text_range();
        let id = self.resolve_pattern_inner(p);
        self.body.pat_spans.insert(id, self.span_of(r));
        id
    }

    fn resolve_pattern_inner(&mut self, p: &ast::Pattern) -> PatId {
        match p {
            ast::Pattern::Wildcard(_) => self.body.pat(Pattern::Anything),
            ast::Pattern::Var(v) => {
                let n = cst::first_lower(v.syntax()).unwrap_or_default();
                let id = self.bind_local(&n);
                // Record the LowerIdent TOKEN range, not the node range (which
                // includes leading whitespace) — else rename/goto edit the space
                // and corrupt source (`pick maybeVal` → `pickmv`).
                let span = cst::first_lower_tok(v.syntax())
                    .map(|t| t.text_range())
                    .unwrap_or_else(|| v.syntax().text_range());
                self.record_binder(span, id);
                self.body.pat(Pattern::Var(id))
            }
            ast::Pattern::Unit(_) => self.body.pat(Pattern::Unit),
            ast::Pattern::Int(i) => {
                let val = i
                    .syntax()
                    .text()
                    .to_string()
                    .trim()
                    .parse::<i64>()
                    .unwrap_or(0);
                self.body.pat(Pattern::Int(val))
            }
            ast::Pattern::Float(fp) => {
                // Float literal patterns are unsupported — float equality is
                // unreliable, so the oracle rejects them at canonicalisation
                // ("Float patterns not supported"). Emit a clean [E1006] here so
                // accept/reject parity holds AND the program never reaches
                // codegen: a silently recovered-as-wildcard float pattern
                // otherwise HM-checks and then emits go-build-broken Go (an
                // unused `_subj` / non-exhaustive lowering) — a check≢build hole.
                // Still recover as `Anything` to suppress cascade diagnostics.
                let span = self.span_of(cst::sig_range(fp.syntax()));
                self.result.diagnostics.push(
                    Diagnostic::error(
                        "E1006",
                        "Float patterns are not supported — float equality is \
                         unreliable. Match on an `Int` (e.g. via `round`/`floor`) \
                         or use an `if` guard instead.",
                    )
                    .with_label(span, "float literal pattern"),
                );
                self.body.pat(Pattern::Anything)
            }
            ast::Pattern::Str(s) => {
                // Pre-fix bug: this emitted an EMPTY string, so every string
                // `case` pattern compiled to `subj == ""` — `case cmd of "add"
                // -> …` matched only the empty command.
                self.body.pat(Pattern::Str(s.value().into_boxed_str()))
            }
            ast::Pattern::Char(c) => self.body.pat(Pattern::Chr(c.value().into_boxed_str())),
            ast::Pattern::Bool(b) => {
                let val = cst::first_token_is_true(b.syntax());
                self.body.pat(Pattern::Bool(val))
            }
            ast::Pattern::Negate(n) => {
                // A negative-literal pattern (`case n of -1 -> …`). The prior stub
                // hardcoded `Int(0)`, so EVERY negative pattern lowered to
                // `_subj == 0` — a silent miscompile (`-1`/`-5` never matched, and
                // `0` wrongly matched them). Parse the negated literal from the
                // node text; a negated FLOAT is still a float pattern and routes to
                // the same unsupported-[E1006] path as a plain float literal.
                let text: String = n
                    .syntax()
                    .text()
                    .to_string()
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .collect();
                if text.contains('.') || text.contains('e') || text.contains('E') {
                    let span = self.span_of(cst::sig_range(n.syntax()));
                    self.result.diagnostics.push(
                        Diagnostic::error(
                            "E1006",
                            "Float patterns are not supported — float equality is \
                             unreliable. Match on an `Int` (e.g. via `round`/`floor`) \
                             or use an `if` guard instead.",
                        )
                        .with_label(span, "float literal pattern"),
                    );
                    self.body.pat(Pattern::Anything)
                } else if let Ok(val) = text.parse::<i64>() {
                    self.body.pat(Pattern::Int(val))
                } else {
                    // `-<non-literal>` is not a valid pattern; recover as wildcard.
                    self.body.pat(Pattern::Anything)
                }
            }
            ast::Pattern::Record(r) => {
                let mut binders = Vec::new();
                let names: Vec<Name> = cst::lower_idents(r.syntax())
                    .iter()
                    .map(|n| Name::new(n))
                    .collect();
                for tok in cst::lower_toks(r.syntax()) {
                    let f = tok.text().to_string();
                    let id = self.bind_local(&f);
                    // Each `{ field }` name is both a binder (goto target of its
                    // uses) and a record-field occurrence (hover: the field).
                    self.record_binder(tok.text_range(), id);
                    self.record_field_occ(
                        tok.text_range(),
                        FieldRecv::Pattern {
                            local: id,
                            fields: names.clone(),
                        },
                        &f,
                    );
                    binders.push((Name::new(&f), id));
                }
                self.body.pat(Pattern::Record(binders))
            }
            ast::Pattern::Alias(a) => {
                let kids = cst::child_pats(a.syntax());
                let inner = match kids.first() {
                    Some(p) => self.resolve_pattern(p),
                    None => self.body.pat(Pattern::Anything),
                };
                let alias = cst::lower_idents(a.syntax())
                    .last()
                    .cloned()
                    .unwrap_or_default();
                let id = self.bind_local(&alias);
                self.body.pat(Pattern::Alias(inner, id))
            }
            ast::Pattern::Tuple(t) => {
                let ids = cst::child_pats(t.syntax())
                    .iter()
                    .map(|p| self.resolve_pattern(p))
                    .collect();
                self.body.pat(Pattern::Tuple(ids))
            }
            ast::Pattern::List(t) => {
                let ids = cst::child_pats(t.syntax())
                    .iter()
                    .map(|p| self.resolve_pattern(p))
                    .collect();
                self.body.pat(Pattern::List(ids))
            }
            ast::Pattern::Cons(t) => {
                let kids = cst::child_pats(t.syntax());
                let head = kids
                    .first()
                    .map(|p| self.resolve_pattern(p))
                    .unwrap_or_else(|| self.body.pat(Pattern::Anything));
                let tail = kids
                    .get(1)
                    .map(|p| self.resolve_pattern(p))
                    .unwrap_or_else(|| self.body.pat(Pattern::Anything));
                self.body.pat(Pattern::Cons(head, tail))
            }
            ast::Pattern::Paren(t) => match cst::child_pats(t.syntax()).first() {
                Some(p) => self.resolve_pattern(p),
                None => self.body.pat(Pattern::Unit),
            },
            ast::Pattern::Ctor(c) => {
                let name = cst::first_upper(c.syntax()).unwrap_or_default();
                let args = cst::child_pats(c.syntax())
                    .iter()
                    .map(|p| self.resolve_pattern(p))
                    .collect();
                // An unqualified pattern head that names no constructor is
                // `[E1001]` (v0.33.0), in every pattern position: a `case` arm,
                // a `let` destructure, a lambda or function parameter and a bind
                // line. It used to resolve to nothing in silence, and only the
                // exhaustiveness check (`[E3001]`) caught `LT -> …`, with a
                // message about missing branches instead of the name.
                //
                // An AMBIGUOUS one is a different matter: a pattern head that
                // could be either module's constructor selects a different branch
                // depending on import order, so it is reported here for the same
                // reason the expression position is (doc 05 §6b).
                if let Some(cands) = self.ambiguous_ctors.get(&name).cloned() {
                    let sp = cst::first_upper_tok(c.syntax()).map(|t| self.span_of(t.text_range()));
                    self.report_ambiguous(&name, &cands, sp, "constructor");
                } else if let Some((winner, hidden)) = self.shadowed_ctors.get(&name).cloned() {
                    // `[E1017]`: a bare head an import binds over a different
                    // constructor. A qualified head (`Config.Error`) is the
                    // `CtorQual` arm below and never reaches here.
                    let sp = cst::first_upper_tok(c.syntax()).map(|t| self.span_of(t.text_range()));
                    self.report_shadowed_ctor(&name, &winner, &hidden, sp);
                }
                let ctor = self.ctors.get(&name).cloned();
                if ctor.is_none() && self.kernel_open.is_empty() && self.foreign_open.is_none() {
                    let sp = cst::first_upper_tok(c.syntax()).map(|t| self.span_of(t.text_range()));
                    self.report_unknown_pattern_ctor(&name, sp);
                }
                // Record the ctor NAME token as a use-site so hover / goto-def /
                // find-references / rename / semantic-tokens all treat a pattern
                // constructor exactly like an expression one — without this,
                // rename silently skips the pattern occurrence → uncompilable file.
                if let (Some(cr), Some(tok)) = (&ctor, cst::first_upper_tok(c.syntax())) {
                    self.record_ref(tok.text_range(), Res::Ctor(cr.clone()));
                }
                self.body.pat(Pattern::Ctor {
                    ctor,
                    name: Name::new(&name),
                    args,
                })
            }
            ast::Pattern::CtorQual(c) => {
                let (qual, name) = cst::dotted_parts(c.syntax());
                let args = cst::child_pats(c.syntax())
                    .iter()
                    .map(|p| self.resolve_pattern(p))
                    .collect();
                // The qualified head `M.Ctor` (not its arguments): the span a
                // naming error points at.
                let head_span = cst::first_upper_tok(c.syntax())
                    .zip(cst::last_upper_tok(c.syntax()))
                    .map(|(first, last)| {
                        self.span_of(syntax::TextRange::new(
                            first.text_range().start(),
                            last.text_range().end(),
                        ))
                    });
                let ctor = self.resolve_qual_ctor(&qual, &name, head_span);
                if let (Some(cr), Some(tok)) = (&ctor, cst::last_upper_tok(c.syntax())) {
                    self.record_ref(tok.text_range(), Res::Ctor(cr.clone()));
                }
                self.body.pat(Pattern::Ctor {
                    ctor,
                    name: Name::new(&name),
                    args,
                })
            }
        }
    }

    // ---- type resolution ------------------------------------------------

    fn resolve_type(&mut self, t: &ast::Type) -> TypeId {
        let id = self.resolve_type_node(t);
        // #353: a type constructor applied to its own number of type
        // arguments. The head of an application is checked here, once.
        let head_bare = match t {
            ast::Type::Con(_) => Some(true),
            ast::Type::Qual(_) => Some(false),
            ast::Type::App(app) => match cst::child_types(app.syntax()).first() {
                Some(ast::Type::Con(_)) => Some(true),
                Some(ast::Type::Qual(_)) => Some(false),
                _ => None,
            },
            _ => None,
        };
        if let Some(bare) = head_bare {
            self.check_type_arity(id, t.syntax(), bare);
        }
        id
    }

    /// `[E2007]` for a type constructor applied to more or fewer type
    /// arguments than it takes (`Server.Request Int`, `Point Int`, a bare
    /// `Box` of `type Box a`). Before v0.32.2 the extra argument was dropped
    /// and a missing one was a fresh type. The type becomes an error type, so
    /// the type checker reports nothing more about it.
    ///
    /// The arity is the declaration's: a type of this module or an import, a
    /// stdlib type behind a qualifier, and a bare kernel-implicit name that
    /// exactly one stdlib module declares as an alias (`Request`, `Response`
    /// of `Sky.Http.Server`). A kernel type with no `.sky` declaration
    /// (`Dict`, `Task`) is the type checker's.
    fn check_type_arity(&mut self, id: TypeId, node: &syntax::SyntaxNode, bare: bool) {
        let (tr, name, given) = match &self.body.types[id] {
            Type::Con {
                con: Some(tr),
                name,
                args,
            } => (*tr, name.as_str().to_string(), args.len()),
            Type::Con {
                con: None,
                name,
                args,
            } if bare && KERNEL_IMPLICIT_TYPES.contains(&name.as_str()) => {
                let name = name.as_str().to_string();
                let given = args.len();
                match self.unique_stdlib_alias(&name) {
                    Some(tr) => (tr, name, given),
                    None => return,
                }
            }
            _ => return,
        };
        let Some(takes) = self.declared_arity(tr.con, &name) else {
            return;
        };
        let takes = takes as usize;
        if given == takes {
            return;
        }
        self.body.types[id] = Type::Error;
        if self.quiet > 0 {
            return;
        }
        let range = cst::trimmed_range(node);
        let written = node
            .text()
            .to_string()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let plural = |n: usize| {
            if n == 1 {
                "type argument"
            } else {
                "type arguments"
            }
        };
        let msg = format!(
            "The type `{name}` takes {takes} {}, but `{written}` gives it {given}.",
            plural(takes)
        );
        let label = if given > takes {
            "too many type arguments"
        } else {
            "too few type arguments"
        };
        let diag = Diagnostic::error("E2007", msg).with_label(self.span_of(range), label);
        self.result.diagnostics.push(diag);
    }

    /// The number of type parameters the declaration of the type `con`
    /// (named `name`) takes, when one is known: a type of this module, an
    /// export of the module that declares it, or a builtin (`Maybe`,
    /// `Result`). `None` for an identity with no declaration (a kernel or Go
    /// type, whose binding carries a placeholder arity).
    fn declared_arity(&mut self, con: DefId, name: &str) -> Option<u16> {
        if let Some(a) = self.local_type_arity.get(&con) {
            return Some(*a);
        }
        let loc = self.db.def_loc(con)?;
        if loc.module == BUILTIN_MOD {
            return BUILTIN_TYPES
                .iter()
                .find(|(n, _)| *n == name && loc.name.as_str() == name)
                .map(|(_, a)| *a);
        }
        if loc.module == self.module {
            return None;
        }
        if let Some(hit) = self.imported_arity_cache.get(&con) {
            return *hit;
        }
        let answer = match self.db.module_exports(loc.module).type_(loc.name.as_str()) {
            Some((def, a)) if def == con => Some(a),
            _ => None,
        };
        self.imported_arity_cache.insert(con, answer);
        answer
    }

    fn resolve_type_node(&mut self, t: &ast::Type) -> TypeId {
        match t {
            ast::Type::Var(v) => {
                let n = cst::first_lower(v.syntax()).unwrap_or_default();
                self.body.ty(Type::Var(Name::new(&n)))
            }
            ast::Type::Con(c) => {
                let name = cst::first_upper(c.syntax()).unwrap_or_default();
                let range = type_con_range(c.syntax());
                self.record_type_occ(range, &name);
                self.type_con_at(&name, Vec::new(), Some(self.span_of(range)))
            }
            ast::Type::Qual(q) => {
                let (qual, name) = cst::dotted_parts(q.syntax());
                let span = Some(self.span_of(cst::trimmed_range(q.syntax())));
                let id = self.type_qual(&qual, &name, Vec::new(), span);
                self.record_qual_type_occ(q.syntax(), id, &name);
                id
            }
            ast::Type::App(app) => {
                let parts = cst::child_types(app.syntax());
                let Some((head, rest)) = parts.split_first() else {
                    return self.body.ty(Type::Error);
                };
                let args: Vec<TypeId> = rest.iter().map(|a| self.resolve_type(a)).collect();
                match head {
                    ast::Type::Con(c) => {
                        let name = cst::first_upper(c.syntax()).unwrap_or_default();
                        let range = type_con_range(c.syntax());
                        self.record_type_occ(range, &name);
                        self.type_con_at(&name, args, Some(self.span_of(range)))
                    }
                    ast::Type::Qual(q) => {
                        let (qual, name) = cst::dotted_parts(q.syntax());
                        let span = Some(self.span_of(cst::trimmed_range(q.syntax())));
                        let id = self.type_qual(&qual, &name, args, span);
                        self.record_qual_type_occ(q.syntax(), id, &name);
                        id
                    }
                    ast::Type::Var(v) => {
                        // `m a`: a type variable applied to arguments (a
                        // higher-kinded type, which Sky does not have). The
                        // checker would ignore the arguments (`m Int -> m
                        // String` would mean `m -> m`), so it is the error
                        // `[E1019]` (v0.35.0; the warning `[W1019]` in
                        // v0.34.5). It still resolves to a nameless
                        // constructor, so resolution stays total.
                        let n = cst::first_lower(v.syntax()).unwrap_or_default();
                        self.report_higher_kinded(app.syntax(), &n);
                        self.body.ty(Type::Con {
                            con: None,
                            name: Name::new(&n),
                            args,
                        })
                    }
                    other => self.resolve_type(other),
                }
            }
            ast::Type::Fun(f) => {
                let kids = cst::child_types(f.syntax());
                let from = kids
                    .first()
                    .map(|t| self.resolve_type(t))
                    .unwrap_or_else(|| self.body.ty(Type::Error));
                let to = kids
                    .get(1)
                    .map(|t| self.resolve_type(t))
                    .unwrap_or_else(|| self.body.ty(Type::Error));
                self.body.ty(Type::Lambda(from, to))
            }
            ast::Type::Tuple(t) => {
                let ids = cst::child_types(t.syntax())
                    .iter()
                    .map(|x| self.resolve_type(x))
                    .collect();
                self.body.ty(Type::Tuple(ids))
            }
            ast::Type::Unit(_) => self.body.ty(Type::Unit),
            ast::Type::Paren(p) => match cst::child_types(p.syntax()).first() {
                Some(inner) => self.resolve_type(inner),
                None => self.body.ty(Type::Unit),
            },
            ast::Type::Record(r) => {
                let mut fields = Vec::new();
                for field in r
                    .syntax()
                    .children()
                    .filter(|c| c.kind() == SyntaxKind::TypeRecordField)
                {
                    let fname = cst::first_lower(&field).unwrap_or_default();
                    let fty = cst::child_types(&field)
                        .first()
                        .map(|t| self.resolve_type(t))
                        .unwrap_or_else(|| self.body.ty(Type::Error));
                    fields.push((Name::new(&fname), fty));
                }
                let row = r
                    .syntax()
                    .children()
                    .find(|c| c.kind() == SyntaxKind::RowVar)
                    .and_then(|rv| cst::first_lower(&rv))
                    .map(|n| Name::new(&n));
                self.body.ty(Type::Record(fields, row))
            }
        }
    }

    fn type_con_at(&mut self, name: &str, args: Vec<TypeId>, span: Option<Span>) -> TypeId {
        // Reported HERE — at the annotation that fails to say which module it
        // means — never at the import, for the same reason values are: importing
        // two modules that both export a type name you never write is legal and
        // common. The binding in `types` is still used so resolution stays total;
        // `project::build` halts on the diagnostic before lowering runs.
        if let Some(cands) = self.ambiguous_types.get(name).cloned() {
            self.report_ambiguous_type(name, &cands, span);
        }
        if let Some(tr) = self.types.get(name) {
            return self.body.ty(Type::Con {
                con: Some(*tr),
                name: Name::new(name),
                args,
            });
        }
        if KERNEL_IMPLICIT_TYPES.contains(&name) {
            return self.body.ty(Type::Con {
                con: None,
                name: Name::new(name),
                args,
            });
        }
        // An unqualified type constructor not in scope is NOT a name-resolver
        // gap: the Sky canonicaliser leaves it nominal and the type checker
        // resolves it against the kernel type registry (`Dict`, `Set`, …) and
        // the cross-module type-home map (doc 05 §8, §12 — types are not in the
        // recovery table). Resolve leniently, no diagnostic; the oracle agrees.
        // (A bare uppercase type is a kernel/local type, never an FFI type —
        // those only ever appear qualified, so no foreign attribution here.)
        // Recorded so the checker can report a name that is declared nowhere.
        if let Some(sp) = span {
            if self.quiet == 0 {
                self.result.lenient_types.push((Name::new(name), sp));
            }
        }
        self.body.ty(Type::Con {
            con: None,
            name: Name::new(name),
            args,
        })
    }

    /// A qualified type `qual.name` that names a kernel type with no `.sky`
    /// declaration (`JsonEnc.Value`, `Dict.Dict`, a kernel-implicit name). It
    /// is published (`ResolveResult::kernel_type_refs`), so the type checker
    /// never expands it through a same-named alias found by its bare name.
    /// The module the qualifier `qual` names: its import, else its
    /// import-free kernel home (`Task` → `Sky.Core.Task`).
    fn qual_module(&self, qual: &str) -> Option<ModuleId> {
        match self.import_aliases.get(qual) {
            Some(ImportSource::Dep(d)) => Some(*d),
            Some(ImportSource::Kernel(path)) => self.db.module_by_name(path),
            Some(ImportSource::Foreign(_)) => None,
            None => crate::kernel::implicit_qualifier_homes(qual)
                .iter()
                .find_map(|h| self.db.module_by_name(h)),
        }
    }

    /// The one stdlib type ALIAS named `name`, when exactly one stdlib module
    /// exports an alias of that name (`Request` → `Sky.Http.Server.Request`).
    fn unique_stdlib_alias(&mut self, name: &str) -> Option<TypeRes> {
        if let Some(hit) = self.stdlib_alias_cache.get(name) {
            return *hit;
        }
        let answer = self.unique_stdlib_alias_uncached(name);
        self.stdlib_alias_cache.insert(name.to_string(), answer);
        answer
    }

    fn unique_stdlib_alias_uncached(&self, name: &str) -> Option<TypeRes> {
        let mut found: Vec<TypeRes> = Vec::new();
        for m in self.db.module_ids() {
            if m == self.module || !is_reserved_sky_namespace(self.db.module_name(m)) {
                continue;
            }
            let ex = self.db.module_exports(m);
            if !ex.aliases.iter().any(|a| a.name.as_str() == name) {
                continue;
            }
            if let Some((con, arity)) = ex.type_(name) {
                if !found.iter().any(|f| f.con == con) {
                    found.push(TypeRes { con, arity });
                }
            }
        }
        match found.as_slice() {
            [tr] => Some(*tr),
            _ => None,
        }
    }

    fn kernel_qual_type(&mut self, qual: &str, name: &str, args: Vec<TypeId>) -> TypeId {
        // A kernel-implicit name that exactly one stdlib module declares as a
        // type ALIAS (`Request`, `Response`: records of `Sky.Http.Server`) is
        // that alias, the type the bare name expands to in the stdlib's own
        // signatures (`App.withRequest : (Request -> …)`). As an opaque kernel
        // type, `App.Request` in an app's annotation stopped matching the
        // record `withRequest` passes in v0.32.1 (`record vs Request`).
        // Only where the qualifier's module itself uses the bare name in its
        // own source (`Std.App`'s signatures name `Request`): `Http.Request`
        // under the HTTP client module, which never names it, is unchanged.
        let uses_it = self
            .qual_module(qual)
            .is_some_and(|m| self.home_kernel_types(m).contains(name));
        if KERNEL_IMPLICIT_TYPES.contains(&name) && uses_it {
            if let Some(tr) = self.unique_stdlib_alias(name) {
                if self.quiet == 0 {
                    self.result.type_refs.insert(format!("{qual}.{name}"), tr);
                }
                return self.body.ty(Type::Con {
                    con: Some(tr),
                    name: Name::new(name),
                    args,
                });
            }
        }
        if self.quiet == 0 {
            self.result
                .kernel_type_refs
                .insert(format!("{qual}.{name}"));
        }
        self.body.ty(Type::Con {
            con: None,
            name: Name::new(name),
            args,
        })
    }

    fn type_qual(
        &mut self,
        qual: &str,
        name: &str,
        args: Vec<TypeId>,
        span: Option<Span>,
    ) -> TypeId {
        let qentry = self.qual_types.get(qual).and_then(|m| m.get(name)).cloned();
        if let Some(entry) = qentry {
            {
                match entry {
                    TypeResEntry::Res(tr) => {
                        return self.body.ty(Type::Con {
                            con: Some(tr),
                            name: Name::new(name),
                            args,
                        })
                    }
                    TypeResEntry::Foreign(pkg) => {
                        self.track_class_b(
                            pkg.clone(),
                            Some(qual.to_string()),
                            name,
                            RefKind::Type,
                        );
                        return self.body.ty(Type::Foreign {
                            package: Name::new(&pkg),
                            name: Name::new(name),
                            args,
                        });
                    }
                }
            }
        }
        // A bare kernel qualifier no import binds (`Time.Parts` with no
        // `import … as Time`): the qualifier's import-free home decides, as for
        // a value (`resolve_qual_var`).
        if !self.import_aliases.contains_key(qual) {
            match self.implicit_home_type(qual, name) {
                ImplicitType::Home(tr) => {
                    if self.quiet == 0 {
                        self.result.type_refs.insert(format!("{qual}.{name}"), tr);
                    }
                    return self.body.ty(Type::Con {
                        con: Some(tr),
                        name: Name::new(name),
                        args,
                    });
                }
                ImplicitType::Unknown => {
                    self.report_unknown_home_type(qual, name, span);
                    return self.body.ty(Type::Error);
                }
                ImplicitType::Fallthrough => {}
            }
        }
        // kernel-qualified type (e.g. Json decoders' types) — lenient kernel.
        // Not when an import binds the qualifier to a Sky module (`import
        // Lib.Db as Db`): that module decides, below, as it does for any other
        // qualifier, so `Db.Missing` is an error.
        if self.db.kernel_pseudo(qual).is_some()
            && !matches!(self.import_aliases.get(qual), Some(ImportSource::Dep(_)))
        {
            return self.kernel_qual_type(qual, name, args);
        }
        match self.import_aliases.get(qual).cloned() {
            Some(ImportSource::Foreign(pkg)) => {
                self.track_class_b(pkg.clone(), Some(qual.to_string()), name, RefKind::Type);
                self.body.ty(Type::Foreign {
                    package: Name::new(&pkg),
                    name: Name::new(name),
                    args,
                })
            }
            Some(ImportSource::Kernel(_)) => self.kernel_qual_type(qual, name, args),
            Some(ImportSource::Dep(dep)) => {
                let exports = self.db.module_exports(dep);
                let con = exports
                    .type_(name)
                    .or_else(|| self.chase_reexported_type(dep, name))
                    .map(|(def, arity)| TypeRes { con: def, arity });
                // `M.Foo` where `M` neither declares nor lists `Foo` names no
                // type at all. It used to resolve leniently to a bare nominal
                // `Foo` with no diagnostic, so an annotation could mention a type
                // that does not exist. A type `M` LISTS without declaring is a
                // re-export (of a kernel / Go type the chase cannot follow) or a
                // dangling export `M` itself reports as [E1015]; both stay
                // lenient here so the cause is reported once, at the clause.
                if let Some(tr) = con {
                    if self.quiet == 0 {
                        self.result.type_refs.insert(format!("{qual}.{name}"), tr);
                    }
                    return self.body.ty(Type::Con {
                        con: Some(tr),
                        name: Name::new(name),
                        args,
                    });
                }
                let stdlib = is_reserved_sky_namespace(self.db.module_name(dep));
                if exports.lists_undeclared_type(name)
                    || (stdlib && self.stdlib_kernel_type(dep, name))
                {
                    // A kernel-backed type of a STDLIB module (`Dict.Dict`
                    // under `import Sky.Core.Dict as D`): it lives in the type
                    // checker's kernel registry, not in the module's source.
                    return self.kernel_qual_type(qual, name, args);
                }
                if stdlib {
                    // A kernel-implicit name under a STDLIB import (`App.Route`,
                    // `Codec.Value`) is the kernel type the bare name denotes,
                    // with no warning, as in v0.32.0. It is published as a
                    // kernel type, so the type checker never reads it as a
                    // same-named type of this module.
                    if KERNEL_IMPLICIT_TYPES.contains(&name) {
                        return self.kernel_qual_type(qual, name, args);
                    }
                    // Any other type the imported STDLIB module neither exports
                    // nor uses as a kernel type (`Ui.Html` under `import Std.Ui
                    // as Ui`) is `[E1001]`, like an unknown type of a user
                    // module. The message names the stdlib module that exports
                    // it. (v0.32.1 accepted it with a warning.)
                    if self.quiet == 0 {
                        self.result
                            .unresolved_type_refs
                            .insert(format!("{qual}.{name}"));
                    }
                    let detail = self.unexported_stdlib_type_detail(dep, name);
                    self.track_class_a_detail(
                        Some(qual.to_string()),
                        name,
                        RefKind::Type,
                        "type not exported by module",
                        span,
                        Some(detail),
                    );
                    return self.body.ty(Type::Error);
                }
                // A USER or package module: the type must be one it exports.
                // A kernel-implicit name (`L.Error`, `L.Cmd`) is no exception:
                // the module does not export it, and the bare name is the
                // kernel type.
                if self.quiet == 0 {
                    self.result
                        .unresolved_type_refs
                        .insert(format!("{qual}.{name}"));
                }
                let detail = self.unexported_user_type_detail(dep, qual, name);
                self.track_class_a_detail(
                    Some(qual.to_string()),
                    name,
                    RefKind::Type,
                    "type not exported by module",
                    span,
                    Some(detail),
                );
                self.body.ty(Type::Error)
            }
            // A qualifier that names no import, no kernel module and no Go
            // package. Every legitimate qualifier is handled above, so `Nope.Foo`
            // names no type at all. It used to resolve leniently to a bare
            // nominal `Foo` with no diagnostic; it is now the same unknown-name
            // error an unknown value qualifier gets.
            None => {
                if self.quiet == 0 {
                    self.result
                        .unresolved_type_refs
                        .insert(format!("{qual}.{name}"));
                }
                let hint = self.did_you_mean(qual);
                let import = self.missing_import_hint(qual, |e| e.type_(name).is_some());
                self.track_class_a_full(
                    Some(qual.to_string()),
                    name,
                    RefKind::Type,
                    &format!(
                        "unknown qualifier{}",
                        hint.map(|h| format!(" (did you mean `{h}`?)"))
                            .unwrap_or_default()
                    ),
                    span,
                    None,
                    import,
                );
                self.body.ty(Type::Error)
            }
        }
    }

    // ---- name resolution primitives (doc 05 §4, §9) ---------------------

    fn resolve_var(&mut self, name: &str, span: Option<Span>) -> Res {
        if let Some(id) = self.lookup_local(name) {
            return Res::Local(id);
        }
        // Ambiguity is reported HERE — at the reference that fails to say which
        // module it means — not at the import (doc 05 §6b). The binding recorded
        // in `ctors` / `vars` is still returned so the rest of resolution stays
        // total; the build halts on the diagnostic before lowering ever runs.
        if let Some(cands) = self.ambiguous_ctors.get(name).cloned() {
            self.report_ambiguous(name, &cands, span, "constructor");
        } else if let Some((winner, hidden)) = self.shadowed_ctors.get(name).cloned() {
            self.report_shadowed_ctor(name, &winner, &hidden, span);
        }
        if let Some(c) = self.ctors.get(name) {
            return Res::Ctor(c.clone());
        }
        if let Some(cands) = self.ambiguous_vars.get(name).cloned() {
            self.report_ambiguous(name, &cands, span, "name");
        }
        if let Some(r) = self.vars.get(name).cloned() {
            if let Res::Foreign { package, .. } = &r {
                self.track_class_b(package.as_str().to_string(), None, name, RefKind::Value);
            }
            return r;
        }
        // lenient kernel-exposing-all fallback
        if let Some(pseudo) = self.kernel_open.first().cloned() {
            // `import Webview exposing (..)` does not make `kernel` a member of
            // `Webview` (see `hir::FFI_PLUMBING`).
            if crate::ffi::is_ffi_plumbing_elsewhere(&pseudo, name) {
                self.report_ffi_plumbing_elsewhere(name, &pseudo, name, span);
                return Res::Error;
            }
            return Res::Kernel {
                module: Name::new(&pseudo),
                func: Name::new(name),
            };
        }
        if let Some(pkg) = self.foreign_open.clone() {
            self.track_class_b(pkg.clone(), None, name, RefKind::Value);
            return Res::Foreign {
                package: Name::new(&pkg),
                name: Name::new(name),
            };
        }
        // A name a release removed from a module imported `exposing (..)`
        // (`import Std.Money exposing (..)` then `setRate`): name the
        // replacement, as the qualified and explicit forms do.
        let removed = self.open_modules.iter().find_map(|m| {
            crate::stdlib_history::removed_name_hint(m, name)
                .map(|h| format!("name was removed from `{m}`: {h}"))
        });
        self.track_class_a_detail(None, name, RefKind::Value, "undefined name", span, removed);
        Res::Error
    }

    fn resolve_qual_var(&mut self, qual: &str, name: &str, span: Option<Span>) -> Res {
        if let Some(c) = self.qual_ctors.get(qual).and_then(|m| m.get(name)) {
            return Res::Ctor(c.clone());
        }
        if let Some(r) = self.qual_vars.get(qual).and_then(|m| m.get(name)) {
            return r.clone();
        }
        // Explicit Go-FFI alias in THIS module wins over the ambient kernel
        // pseudo-module (CLAUDE.md "explicit alias wins"): `import
        // Github.Com.Google.Uuid as Uuid` makes `Uuid.newString` a Foreign FFI
        // ref even though `Uuid` is ALSO a kernel pseudo (`Uuid.v4`/`v7`). Only
        // the Foreign source is short-circuited here — Dep / Kernel imports keep
        // their existing precedence (kernel_pseudo fallback below), so this
        // cannot regress a stdlib-module qualifier that happens to shadow a
        // kernel pseudo.
        if let Some(ImportSource::Foreign(pkg)) = self.import_aliases.get(qual).cloned() {
            self.track_class_b(pkg.clone(), Some(qual.to_string()), name, RefKind::Value);
            return Res::Foreign {
                package: Name::new(&pkg),
                name: Name::new(name),
            };
        }
        if let Some(pseudo) = self.db.kernel_pseudo(qual) {
            let pseudo = pseudo.to_string();
            // A member the kernel table does not list, exported by the
            // qualifier's stdlib home (a pure-Sky helper such as
            // `Task.bestEffort`): the home's own definition, as an import of
            // the home would bind it.
            if !is_enumerated_kernel_member(&pseudo, name) {
                if let Some(ex) = self.implicit_home_exports(qual) {
                    if let Some(def) = ex.value(name) {
                        return Res::Def(def);
                    }
                    if let Some((_, ct)) = ex.ctor(name) {
                        return Res::Ctor(to_ctor_ref(ct));
                    }
                }
            }
            if let Some(err) = self.reject_unknown_kernel_member(&pseudo, qual, name, span) {
                return err;
            }
            return Res::Kernel {
                module: Name::new(&pseudo),
                func: Name::new(name),
            };
        }
        match self.import_aliases.get(qual).cloned() {
            Some(ImportSource::Kernel(pseudo)) => {
                if let Some(err) = self.reject_unknown_kernel_member(&pseudo, qual, name, span) {
                    err
                } else {
                    Res::Kernel {
                        module: Name::new(&pseudo),
                        func: Name::new(name),
                    }
                }
            }
            Some(ImportSource::Foreign(pkg)) => {
                self.track_class_b(pkg.clone(), Some(qual.to_string()), name, RefKind::Value);
                Res::Foreign {
                    package: Name::new(&pkg),
                    name: Name::new(name),
                }
            }
            Some(ImportSource::Dep(dep)) => {
                let exports = self.db.module_exports(dep);
                if let Some(def) = exports.value(name) {
                    Res::Def(def)
                } else if let Some((u, ct)) = exports.ctor(name) {
                    let _ = u;
                    Res::Ctor(to_ctor_ref(ct))
                } else if exports.lists_undeclared_value(name) {
                    // A dangling export: `M` lists `name` in `exposing (…)` but
                    // never defines it. Never a fresh type variable (which is
                    // how this used to reach lowering as a `nil`): an unknown
                    // name at the use site, naming the dangling export as the
                    // cause. `M` also reports [E1015] at its clause.
                    let dep_name = self.db.module_name(dep).to_string();
                    self.track_class_a_detail(
                        Some(qual.to_string()),
                        name,
                        RefKind::Value,
                        "name listed in the module's exposing clause but not defined",
                        span,
                        Some(format!(
                            "module `{dep_name}` lists `{name}` in its `exposing` clause, \
                             but does not define it"
                        )),
                    );
                    Res::Error
                } else if let Some(ty) = hidden_ctor_type(self.db.module_parse(dep), name) {
                    // A constructor of a type the module exports opaquely (or
                    // not at all): name the reason at the use site.
                    let dep_name = self.db.module_name(dep).to_string();
                    let how = if exports.type_(&ty).is_some() {
                        format!(
                            "type `{ty}` is exported by `{dep_name}` without its constructors \
                             (an opaque type), so `{name}` cannot be matched or built outside it"
                        )
                    } else {
                        format!("constructor of `{ty}`, which `{dep_name}` does not export")
                    };
                    let how = match crate::stdlib_history::opaque_handle_hint(&dep_name, name) {
                        Some(h) => format!("{how}. {h}"),
                        None => how,
                    };
                    self.track_class_a_detail(
                        Some(qual.to_string()),
                        name,
                        RefKind::Ctor,
                        "constructor not exported by module",
                        span,
                        Some(how),
                    );
                    Res::Error
                } else {
                    let dep_name = self.db.module_name(dep).to_string();
                    self.track_class_a_detail(
                        Some(qual.to_string()),
                        name,
                        RefKind::Value,
                        "name not exported by module",
                        span,
                        crate::stdlib_history::removed_name_hint(&dep_name, name)
                            .map(|h| format!("name was removed from `{dep_name}`: {h}")),
                    );
                    Res::Error
                }
            }
            None => {
                let hint = self.did_you_mean(qual);
                let import = self.missing_import_hint(qual, |e| {
                    e.value(name).is_some() || e.ctor(name).is_some()
                });
                self.track_class_a_full(
                    Some(qual.to_string()),
                    name,
                    RefKind::Value,
                    &format!(
                        "unknown qualifier{}",
                        hint.map(|h| format!(" (did you mean `{h}`?)"))
                            .unwrap_or_default()
                    ),
                    span,
                    None,
                    import,
                );
                Res::Error
            }
        }
    }

    fn resolve_qual_ctor(&mut self, qual: &str, name: &str, span: Option<Span>) -> Option<CtorRef> {
        if let Some(c) = self.qual_ctors.get(qual).and_then(|m| m.get(name)) {
            return Some(c.clone());
        }
        // qualified ctor via a Dep whose ctor wasn't bound under the qualifier
        if let Some(ImportSource::Dep(dep)) = self.import_aliases.get(qual).cloned() {
            let exports = self.db.module_exports(dep);
            if let Some((_, ct)) = exports.ctor(name) {
                return Some(to_ctor_ref(ct));
            }
            // A constructor the module declares but does not export: its type
            // is exported by name alone (opaque), or not at all. Say so, at the
            // user's pattern, rather than a bare "undefined".
            if let Some(ty) = hidden_ctor_type(self.db.module_parse(dep), name) {
                let dep_name = self.db.module_name(dep).to_string();
                let how = if exports.type_(&ty).is_some() {
                    format!(
                        "type `{ty}` is exported by `{dep_name}` without its constructors \
                         (an opaque type), so `{name}` cannot be matched or built outside it"
                    )
                } else {
                    format!("constructor of `{ty}`, which `{dep_name}` does not export")
                };
                let how = match crate::stdlib_history::opaque_handle_hint(&dep_name, name) {
                    Some(h) => format!("{how}. {h}"),
                    None => how,
                };
                self.track_class_a_detail(
                    Some(qual.to_string()),
                    name,
                    RefKind::Ctor,
                    "constructor not exported by module",
                    span,
                    Some(how),
                );
                return None;
            }
        }
        if let Some(ImportSource::Foreign(pkg)) = self.import_aliases.get(qual).cloned() {
            self.track_class_b(pkg, Some(qual.to_string()), name, RefKind::Ctor);
            return None;
        }
        if self.db.kernel_pseudo(qual).is_some() {
            // A constructor of the qualifier's stdlib home (`Task.Loop`).
            if let Some(ex) = self.implicit_home_exports(qual) {
                if let Some((_, ct)) = ex.ctor(name) {
                    return Some(to_ctor_ref(ct));
                }
            }
            return None; // kernel ctor, resolved leniently (no CtorRef needed)
        }
        self.track_class_a(
            Some(qual.to_string()),
            name,
            RefKind::Ctor,
            "unknown qualified constructor",
            span,
        );
        None
    }

    // ---- diagnostics + tracking -----------------------------------------

    fn track_class_a(
        &mut self,
        qualifier: Option<String>,
        name: &str,
        kind: RefKind,
        reason: &str,
        span: Option<Span>,
    ) {
        self.track_class_a_detail(qualifier, name, kind, reason, span, None);
    }

    /// [`Self::track_class_a`] with an optional user-facing `detail` appended
    /// to the message (e.g. naming a dangling export as the cause).
    fn track_class_a_detail(
        &mut self,
        qualifier: Option<String>,
        name: &str,
        kind: RefKind,
        reason: &str,
        span: Option<Span>,
        detail: Option<String>,
    ) {
        self.track_class_a_full(qualifier, name, kind, reason, span, detail, None);
    }

    /// [`Self::track_class_a_detail`] with an optional `import` (a module
    /// path) the message tells the user to add under the qualifier.
    #[allow(clippy::too_many_arguments)]
    fn track_class_a_full(
        &mut self,
        qualifier: Option<String>,
        name: &str,
        kind: RefKind,
        reason: &str,
        span: Option<Span>,
        detail: Option<String>,
        import: Option<String>,
    ) {
        if self.quiet > 0 {
            return;
        }
        let full = match &qualifier {
            Some(q) => format!("{q}.{name}"),
            None => name.to_string(),
        };
        // Attach the reference's source span so the renderer shows the line +
        // caret + excerpt (the E2001 path already does). `reason` stays on the
        // structured `class_a` entry — it was a redundant parenthetical in the
        // user-facing message.
        let mut msg = match detail {
            Some(d) => format!("Undefined name: {full}. The {d}."),
            None => format!("Undefined name: {full}"),
        };
        // `Q.x` with no import named `Q`: the one stdlib module written `Q`
        // that exports `x`.
        if let (Some(q), Some(module)) = (&qualifier, &import) {
            msg.push_str(&format!(". Add `import {module} as {q}`."));
        }
        // The name is defined in this `let` block, after a bind line.
        if qualifier.is_none() {
            if let Some((frame, label)) = self
                .hidden_by_bind
                .iter()
                .rev()
                .find_map(|frame| frame.hidden.get(name).map(|l| (frame, l)))
            {
                let hint = match (&frame.bound_by, &frame.user) {
                    // `x <- f c` with `c` defined below: the expression after
                    // `<-` sees only the lines above it.
                    (Some(own), _) => format!(
                        "the expression after `<-` sees only the lines above it: \
                         move the definition of `{name}` above `{own} <- …`"
                    ),
                    (None, Some(user)) => {
                        format!("a bind line splits the block: move `{user}` below `{label} <- …`")
                    }
                    (None, None) => {
                        format!("a bind line splits the block: move this line below `{label} <- …`")
                    }
                };
                msg.push_str(&format!(". Hint: {hint}"));
            }
        }
        let mut diag = Diagnostic::error("E1001", msg);
        if let Some(sp) = span {
            diag = diag.with_label(sp, "not defined");
        }
        self.result.diagnostics.push(diag);
        self.result.class_a.push(ClassA {
            qualifier,
            name: name.to_string(),
            kind,
            reason: reason.to_string(),
            span,
        });
    }

    fn track_class_b(
        &mut self,
        package: String,
        qualifier: Option<String>,
        name: &str,
        kind: RefKind,
    ) {
        if self.quiet > 0 {
            return;
        }
        self.result.class_b.push(ClassB {
            package,
            qualifier,
            name: name.to_string(),
            kind,
        });
    }

    /// The stdlib module to import as `qual` for a qualified name the
    /// module has no import for: the ONE stdlib module (`Sky.*` / `Std.*`)
    /// written `qual` (its last segment, or its last two run together, as
    /// `DbDecode` for `Std.Db.Decode`) whose exports satisfy `has`. `None`
    /// when none or several do.
    fn missing_import_hint(
        &self,
        qual: &str,
        has: impl Fn(&crate::exports::ModuleExports) -> bool,
    ) -> Option<String> {
        let mut found: Option<String> = None;
        for mid in self.db.module_ids() {
            if mid == self.module {
                continue;
            }
            let path = self.db.module_name(mid);
            if !(path.starts_with("Sky.") || path.starts_with("Std.")) {
                continue;
            }
            let segs: Vec<&str> = path.split('.').collect();
            let last = segs[segs.len() - 1];
            let two = (segs.len() >= 3).then(|| format!("{}{}", segs[segs.len() - 2], last));
            if last != qual && two.as_deref() != Some(qual) {
                continue;
            }
            if !has(&self.db.module_exports(mid)) {
                continue;
            }
            if found.is_some() {
                return None;
            }
            found = Some(path.to_string());
        }
        found
    }

    /// The tail of the `[E1001] `Q` has no member `name`` message for a bare
    /// kernel qualifier. When another stdlib module written `Q` exports
    /// `name` (`Time.zones`: `Std.Time`, while the import-free `Time` is
    /// `Sky.Core.Time`), name the import that binds it. The bare qualifier
    /// never silently picks that module. Otherwise the closest member, if any.
    fn unknown_member_hint(&self, qual: &str, name: &str, closest: Option<String>) -> String {
        // The home itself never matches: a home export resolves before this
        // (`Resolver::implicit_home_exports`).
        let import =
            self.missing_import_hint(qual, |e| e.value(name).is_some() || e.ctor(name).is_some());
        match import {
            Some(module) => format!(". `{name}` is in `{module}`: add `import {module} as {qual}`"),
            None => closest
                .map(|m| format!(" (did you mean `{qual}.{m}`?)"))
                .unwrap_or_default(),
        }
    }

    /// `[E1001]` for an unqualified pattern head `name` that no constructor in
    /// scope answers. The hint names the closest constructor in scope (edit
    /// distance 1 for a name of up to 3 letters, else 2; ties broken by the
    /// smaller name, so the hint does not depend on map order).
    fn report_unknown_pattern_ctor(&mut self, name: &str, span: Option<Span>) {
        let detail = {
            let limit = if name.chars().count() <= 3 { 1 } else { 2 };
            let mut best: Option<(usize, &str)> = None;
            for cand in self.ctors.keys() {
                let d = levenshtein(name, cand);
                if d > limit {
                    continue;
                }
                let better = match best {
                    None => true,
                    Some((bd, bc)) => d < bd || (d == bd && cand.as_str() < bc),
                };
                if better {
                    best = Some((d, cand.as_str()));
                }
            }
            Some(match best {
                Some((_, c)) => format!("constructor is not defined (did you mean `{c}`?)"),
                None => "constructor is not defined. Import the module that defines it \
                         with `exposing (Type(..))`, or declare it with `type`"
                    .to_string(),
            })
        };
        self.track_class_a_detail(
            None,
            name,
            RefKind::Ctor,
            "undefined constructor in a pattern",
            span,
            detail,
        );
    }

    fn did_you_mean(&self, qual: &str) -> Option<String> {
        let mut best: Option<(usize, String)> = None;
        let candidates = self
            .import_aliases
            .keys()
            .cloned()
            .chain(self.qual_vars.keys().cloned())
            .chain(self.qual_ctors.keys().cloned());
        for cand in candidates {
            let d = levenshtein(qual, &cand);
            if d > 2 {
                continue;
            }
            // Deterministic selection (L4): the candidate sets are `HashMap`s, so
            // their key-iteration order varies run-to-run. A strict `d < *bd`
            // tie-break lets whichever tied candidate is visited FIRST win — i.e.
            // the suggestion depended on hash-iteration order (the fuzzer caught
            // `Std.Cmd` suggesting `Sub` on one run and `Set` on the next). Break
            // ties by the lexicographically smallest name so the suggestion is a
            // pure function of the input, independent of iteration order.
            let better = match &best {
                None => true,
                Some((bd, bc)) => d < *bd || (d == *bd && cand < *bc),
            };
            if better {
                best = Some((d, cand));
            }
        }
        best.map(|(_, c)| c)
    }

    /// Validate a qualified reference `qual.name` that resolves to kernel
    /// pseudo-module `pseudo` against the pseudo's known member set. Returns
    /// `Some(Res::Error)` — after emitting a naming diagnostic — when `name` is
    /// NOT a member, closing the hole where ANY `Mod.fn` minted an UNVALIDATED
    /// `Res::Kernel` (`fresh_flex` type, `rt.<Mod>_<fn>` lowering) that only
    /// `project::abi_guard` caught at codegen `[E4005]`. Returns `None` when the
    /// member is known (the caller proceeds to `Res::Kernel`) OR when the pseudo
    /// has no static enumeration (`kernel_functions` is `None` — the
    /// `.sky`-migrated bare aliases whose members resolve via `qual_vars`, e.g.
    /// `Live`/`Jobs`; the `kernel-members` gate's assertion 4 covers those).
    ///
    /// Zero-false-positive contract: `KERNEL_FUNCTIONS[pseudo]` is a proven
    /// SUPERSET of every runtime-backed member (the `xtask kernel-members` gate),
    /// so this reject fires ONLY for a member with no runtime symbol at all —
    /// exactly the codegen `[E4005]` cases, now reported at type-check time.
    fn reject_unknown_kernel_member(
        &mut self,
        pseudo: &str,
        qual: &str,
        name: &str,
        span: Option<Span>,
    ) -> Option<Res> {
        // `Sky.Ffi` plumbing is a member of `Ffi` and of no other pseudo. The
        // lenient branch below used to let `Webview.kernel` through, and
        // lowering bound it like `Ffi.kernel` (see `hir::FFI_PLUMBING`).
        if crate::ffi::is_ffi_plumbing_elsewhere(pseudo, name) {
            self.report_ffi_plumbing_elsewhere(&format!("{qual}.{name}"), pseudo, name, span);
            return Some(Res::Error);
        }
        let Some(funcs) = crate::kernel::kernel_functions(pseudo) else {
            // No ENUMERATED kernel members for this pseudo. Two sub-cases:
            //   * A `.sky`-migrated kernel module (`Std.Live`/`Std.Jobs`/
            //     `Std.Tui`): its members are real `Res::Def`s, so its COMPLETE
            //     exposed surface is already in `qual_vars` (+ `qual_ctors` for
            //     its types), eagerly populated by `bind_qual_from_exports`. An
            //     unknown member of such a module is a genuine error — reject it
            //     HERE, at name resolution, rather than let it fall through to a
            //     codegen `[E4005]`. This closes the migrated-module half of the
            //     "reject unknown kernel members at type-check" contract.
            //   * A true wildcard kernel pseudo with no static enumeration and no
            //     Sky surface: stay LENIENT (return None) — this is the
            //     `sky_wildcard_any_soundness` mechanism and must not be
            //     destabilised.
            let known = self
                .qual_vars
                .get(qual)
                .map(|m| m.keys().cloned().collect::<Vec<_>>())
                .filter(|ks| !ks.is_empty());
            let has_surface =
                known.is_some() || self.qual_ctors.get(qual).is_some_and(|m| !m.is_empty());
            if !has_surface {
                return None; // lenient wildcard pseudo — leave resolution alone
            }
            if self
                .qual_ctors
                .get(qual)
                .is_some_and(|m| m.contains_key(name))
            {
                return None; // a type/ctor of the module, resolved elsewhere
            }
            if self.quiet == 0 {
                let members = known.unwrap_or_default();
                let refs: Vec<&str> = members.iter().map(|s| s.as_str()).collect();
                let hint = self.unknown_member_hint(qual, name, Self::closest_member(name, &refs));
                let mut diag =
                    Diagnostic::error("E1001", format!("`{qual}` has no member `{name}`{hint}"));
                if let Some(sp) = span {
                    diag = diag.with_label(sp, "no such member");
                }
                self.result.diagnostics.push(diag);
                self.result.class_a.push(ClassA {
                    qualifier: Some(qual.to_string()),
                    name: name.to_string(),
                    kind: RefKind::Value,
                    reason: "unknown module member".to_string(),
                    span,
                });
            }
            return Some(Res::Error);
        };
        if funcs.contains(&name) {
            return None;
        }
        if self.quiet == 0 {
            // A member a release removed names its replacement and guide
            // (`Http.allowMetadata`, v0.33.0), as a `.sky` module's does.
            let removed = crate::kernel::KERNEL_MODULES
                .iter()
                .filter(|(_, k)| *k == pseudo)
                .find_map(|(m, _)| crate::stdlib_history::removed_name_hint(m, name));
            let hint = match removed {
                Some(h) => format!(": the name was removed: {h}"),
                None => self.unknown_member_hint(qual, name, Self::closest_member(name, funcs)),
            };
            let mut diag =
                Diagnostic::error("E1001", format!("`{qual}` has no member `{name}`{hint}"));
            if let Some(sp) = span {
                diag = diag.with_label(sp, "no such kernel member");
            }
            self.result.diagnostics.push(diag);
            self.result.class_a.push(ClassA {
                qualifier: Some(qual.to_string()),
                name: name.to_string(),
                kind: RefKind::Value,
                reason: "unknown kernel member".to_string(),
                span,
            });
        }
        Some(Res::Error)
    }

    /// `[E1011]` for a `Sky.Ffi` plumbing member (`kernel`, `call`, `callPure`,
    /// `callTask`) reached through the kernel pseudo-module `pseudo`, which is
    /// not `Ffi`. `shown` is the reference as written (`Webview.kernel`).
    ///
    /// Reported in every module, the stdlib and granted modules included: a
    /// grant opens `Sky.Ffi`, never the same member under another name.
    fn report_ffi_plumbing_elsewhere(
        &mut self,
        shown: &str,
        pseudo: &str,
        name: &str,
        span: Option<Span>,
    ) {
        if self.quiet != 0 {
            return;
        }
        let mut diag = Diagnostic::error(
            "E1011",
            format!(
                "`{shown}` is not a member of `{pseudo}`. `{name}` belongs to `Sky.Ffi`, \
                 which binds a runtime kernel or a Go binding by name with a type the \
                 checker cannot know. It is not exposed through any other module, and \
                 `Sky.Ffi` itself is not exposed to application code."
            ),
        );
        diag.suggestion = Some(
            "call the typed stdlib function that wraps the kernel, or for Go code \
             `sky add <go/module>` and `import` the binding: its pinned signature \
             returns `Result Error a`. see docs/migration/v0.27.md#sky-ffi-is-stdlib-only"
                .to_string(),
        );
        if let Some(sp) = span {
            diag = diag.with_label(sp, "not a member");
        }
        self.result.diagnostics.push(diag);
    }

    /// The closest known member name to `name` within edit-distance 2, ties
    /// broken lexicographically (determinism, mirroring `did_you_mean`).
    fn closest_member(name: &str, funcs: &[&str]) -> Option<String> {
        let mut best: Option<(usize, String)> = None;
        for cand in funcs {
            let d = levenshtein(name, cand);
            if d > 2 {
                continue;
            }
            let better = match &best {
                None => true,
                Some((bd, bc)) => d < *bd || (d == *bd && *cand < bc.as_str()),
            };
            if better {
                best = Some((d, cand.to_string()));
            }
        }
        best.map(|(_, c)| c)
    }
}

// ---- free helpers --------------------------------------------------------

/// Collect the variable-binder names introduced by a pattern (recursing through
/// tuples / lists / cons / ctor args / parens / aliases / records). `_`
/// (wildcard) and literal patterns introduce no binder. Used by the linearity
/// gate; mirrors the binder set `bind_pattern_names` registers.
/// One `let` segment being resolved, for the `[E1001]` split hint: the
/// names defined after a bind line, each with the bind line directly above
/// its definition; the `=` line being resolved (its name or pattern), and,
/// while resolving the expression of a bind line, that line's pattern.
struct BindFrame {
    hidden: HashMap<String, String>,
    user: Option<String>,
    bound_by: Option<String>,
}

/// A `let` block split at its bind lines: `segments[i]` is the `=` lines
/// before `binds[i]` (the last segment has no bind line after it).
struct LetPlan {
    segments: Vec<Vec<syntax::SyntaxNode>>,
    binds: Vec<ast::BindBinding>,
    seg_names: Vec<Vec<String>>,
    bind_names: Vec<Vec<String>>,
}

/// The pattern of a bind line as the hint quotes it (`( a, b )`).
fn bind_label(b: &ast::BindBinding) -> String {
    b.pattern()
        .map(|p| normalise_ws(&p.syntax().text().to_string()))
        .unwrap_or_default()
}

/// Source text on one line, runs of white space as one space.
fn normalise_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The names the `=` lines of one `let` segment define.
fn let_line_names(lines: &[syntax::SyntaxNode]) -> Vec<String> {
    let mut acc = Vec::new();
    for line in lines {
        match line.kind() {
            SyntaxKind::LetBinding => {
                if let Some(n) = ast::LetBinding::cast(line.clone()).and_then(|b| b.name()) {
                    acc.push(n.text().to_string());
                }
            }
            SyntaxKind::DestructureBinding => {
                if let Some(p) = cst::child_pats(line).first() {
                    collect_pattern_binders(p, &mut acc);
                }
            }
            _ => {}
        }
    }
    acc
}

/// The binders of a pattern, each once (a repeat inside one pattern is the
/// linearity error `[E1003]`), with the range of its name token: the first
/// `LowerIdent` token of that text not yet taken, else the whole pattern.
fn pattern_binder_ranges(p: &ast::Pattern) -> Vec<(String, syntax::TextRange)> {
    let mut names = Vec::new();
    collect_pattern_binders(p, &mut names);
    let tokens: Vec<syntax::SyntaxToken> = p
        .syntax()
        .descendants_with_tokens()
        .filter_map(|e| e.into_token())
        .filter(|t| t.kind() == SyntaxKind::LowerIdent)
        .collect();
    let mut taken: HashSet<usize> = HashSet::new();
    let mut out: Vec<(String, syntax::TextRange)> = Vec::new();
    for n in names {
        if out.iter().any(|(m, _)| *m == n) {
            continue;
        }
        let range = tokens
            .iter()
            .enumerate()
            .find(|(i, t)| !taken.contains(i) && t.text() == n)
            .map(|(i, t)| {
                taken.insert(i);
                t.text_range()
            })
            .unwrap_or_else(|| p.syntax().text_range());
        out.push((n, range));
    }
    out
}

fn collect_pattern_binders(p: &ast::Pattern, acc: &mut Vec<String>) {
    match p {
        ast::Pattern::Var(v) => {
            if let Some(n) = cst::first_lower(v.syntax()) {
                acc.push(n);
            }
        }
        ast::Pattern::Alias(a) => {
            for k in cst::child_pats(a.syntax()) {
                collect_pattern_binders(&k, acc);
            }
            if let Some(n) = cst::lower_idents(a.syntax()).last() {
                acc.push(n.clone());
            }
        }
        ast::Pattern::Record(r) => {
            for f in cst::lower_idents(r.syntax()) {
                acc.push(f);
            }
        }
        ast::Pattern::Tuple(t) => {
            for k in cst::child_pats(t.syntax()) {
                collect_pattern_binders(&k, acc);
            }
        }
        ast::Pattern::List(t) => {
            for k in cst::child_pats(t.syntax()) {
                collect_pattern_binders(&k, acc);
            }
        }
        ast::Pattern::Cons(t) => {
            for k in cst::child_pats(t.syntax()) {
                collect_pattern_binders(&k, acc);
            }
        }
        ast::Pattern::Paren(t) => {
            for k in cst::child_pats(t.syntax()) {
                collect_pattern_binders(&k, acc);
            }
        }
        ast::Pattern::Ctor(c) => {
            for k in cst::child_pats(c.syntax()) {
                collect_pattern_binders(&k, acc);
            }
        }
        ast::Pattern::CtorQual(c) => {
            for k in cst::child_pats(c.syntax()) {
                collect_pattern_binders(&k, acc);
            }
        }
        _ => {}
    }
}

/// The union type in `parse` that declares constructor `name`, if any. Used to
/// explain a qualified constructor the module declares but does not export.
fn hidden_ctor_type(parse: &syntax::Parse, name: &str) -> Option<String> {
    parse.tree().decls().find_map(|d| match d {
        ast::Decl::Union(u) => {
            let declares = u
                .variants()
                .iter()
                .any(|v| cst::first_upper(v.syntax()).as_deref() == Some(name));
            if declares {
                u.name().map(|n| n.text().to_string())
            } else {
                None
            }
        }
        _ => None,
    })
}

fn to_ctor_ref(ct: &crate::exports::ExportedCtor) -> CtorRef {
    CtorRef {
        def: ct.def,
        type_: ct.type_,
        index: ct.index,
        arity: ct.arity,
    }
}

/// The source range of a `TypeCon`'s NAME — the `UpperIdent` token, not the
/// enclosing node.
///
/// A `TypeCon` node's `text_range()` starts at the node's first token, which
/// includes the leading whitespace trivia the parser attached to it. Using the
/// node range makes `Shape` in `pick : Shape` span `" Shape"`, one column too
/// far left, which the editor then renders as a squiggle sitting under the
/// space — visible on `[E1012]`'s type-namespace arm, and on every hover /
/// goto-def / rename hit-range recorded by `record_type_occ` (hovering the
/// space before a type name resolved the type). Falls back to the node range
/// only when the node carries no `UpperIdent` at all, which the callers'
/// `first_upper` already treats as a malformed-parse case.
fn type_con_range(n: &syntax::SyntaxNode) -> syntax::TextRange {
    cst::first_upper_tok(n).map_or_else(|| n.text_range(), |t| t.text_range())
}

fn decl_name(d: &ast::Decl) -> Option<String> {
    match d {
        ast::Decl::TypeAnno(a) => a.name().map(|t| t.text().to_string()),
        _ => None,
    }
}

/// Decode the escapes of a multiline (triple-quoted) string literal segment
/// (doc 04 §9): `\\` collapses to a single backslash and `\{{` yields a literal
/// `{{`; every OTHER `\X` is preserved verbatim (so regex `\d+` and paths
/// `\test` survive). Left-to-right so `\\{{` is `\` + a live `{{`, not `\` +
/// escaped braces. (A plain `.replace("\\{{", "{{")` missed the `\\` collapse.)
fn decode_multiline_escapes(s: &str) -> String {
    let cs: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < cs.len() {
        if cs[i] == '\\' && i + 1 < cs.len() && cs[i + 1] == '\\' {
            out.push('\\');
            i += 2;
        } else if cs[i] == '\\' && i + 2 < cs.len() && cs[i + 1] == '{' && cs[i + 2] == '{' {
            out.push('{');
            out.push('{');
            i += 3;
        } else {
            out.push(cs[i]);
            i += 1;
        }
    }
    out
}

/// The kernel reference an operator desugars to (doc 03 §5.2), or `None` for a
/// token Sky does not define as an operator (reported as `[E1014]`).
fn op_kernel(op: &str) -> Option<Res> {
    let func = match op {
        "+" => "add",
        "-" => "sub",
        "*" => "mul",
        "/" => "fdiv",
        "//" => "idiv",
        "%" => "mod",
        "^" => "pow",
        "++" => "append",
        "::" => "cons",
        "==" => "eq",
        "/=" => "neq",
        "<" => "lt",
        ">" => "gt",
        "<=" => "le",
        ">=" => "ge",
        "&&" => "and",
        "||" => "or",
        "|>" => "apR",
        "<|" => "apL",
        ">>" => "composeL",
        "<<" => "composeR",
        _ => return None,
    };
    let module = if op == "::" { "List" } else { "Basics" };
    Some(Res::Kernel {
        module: Name::new(module),
        func: Name::new(func),
    })
}

/// A suggestion for an operator spelled the way another language spells it.
fn unknown_op_hint(op: &str) -> &'static str {
    match op {
        "!=" | "!==" | "<>" => " — Sky writes \"not equal\" as `/=`",
        "===" => " — Sky writes equality as `==`",
        "and" | "&" => " — Sky writes \"and\" as `&&`",
        "or" | "|" => " — Sky writes \"or\" as `||`",
        "!" => " — Sky writes negation as `not x`",
        "+=" | "-=" | "*=" => " — Sky has no assignment operators; build a new value (`x + 1`)",
        _ => " — Sky has no custom operators",
    }
}

/// Explicit `import M as X` claims: alias `X` → canonical path `M`
/// (Module.hs:950). Used by `effective_qualifier`.
fn explicit_alias_claims(imports: &[ast::Import]) -> HashMap<String, String> {
    let mut claims = HashMap::new();
    for imp in imports {
        if let (Some(alias), Some(path)) = (imp.alias(), imp.name()) {
            claims.insert(alias.text().to_string(), path.text());
        }
    }
    claims
}

/// `effectiveQualifier` (Module.hs:976, doc 05 §6): explicit alias always binds;
/// a bare import's last segment is suppressed iff a *different* module's explicit
/// alias already claims it.
fn effective_qualifier(
    claims: &HashMap<String, String>,
    path: &str,
    alias: &Option<String>,
) -> Option<String> {
    if let Some(a) = alias {
        return Some(a.clone());
    }
    let last = path.rsplit('.').next().unwrap_or(path).to_string();
    match claims.get(&last) {
        Some(claimed) if claimed != path => None, // suppressed; explicit wins
        _ => Some(last),
    }
}

fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            cur[j + 1] = (prev[j + 1] + 1).min(cur[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

#[cfg(test)]
mod tests {
    use super::decode_multiline_escapes;

    #[test]
    fn multiline_escapes_collapse_backslash_keep_others() {
        // `\\` collapses; `\{{` yields literal `{{`; every other `\X` verbatim.
        assert_eq!(decode_multiline_escapes(r"a\\b"), r"a\b");
        assert_eq!(
            decode_multiline_escapes(r"regex \d+ path\test"),
            r"regex \d+ path\test"
        );
        assert_eq!(decode_multiline_escapes(r"\{{literal}}"), "{{literal}}");
        // `\\{{` is `\` + a live `{{` (left-to-right), not `\` + escaped braces.
        assert_eq!(decode_multiline_escapes(r"\\{{"), r"\{{");
        // trailing single backslash preserved
        assert_eq!(decode_multiline_escapes(r"end\"), r"end\");
        assert_eq!(decode_multiline_escapes("plain"), "plain");
    }
}
