//! `sky_ty_to_go` — the single Sky→Go type map (doc 07 §3). Total, returns
//! `GoTy`, never a string. Nominal user types (ADTs / record aliases) resolve
//! through the `TypeEnv` the lowerer builds from the program's type declarations.

use crate::ir::{GoTy, Prim};
use base::Name;
use hir::KERNEL_IMPLICIT_TYPES;
use std::collections::{HashMap, HashSet};
use ty::Ty;

/// How a nominal type name renders in Go, plus its kind (for value lowering).
#[derive(Clone, Debug)]
pub struct Nominal {
    /// The Go type name as used in a type position, e.g. `Main_Model_R`,
    /// `Main_Msg`, `Sky_Core_Error_Error`.
    pub go_name: String,
    pub kind: NominalKind,
    /// Number of Go generic type parameters (`Cfg_R[T1, …]`). 0 = non-generic
    /// (the M4 baseline for every ADT / iota + record aliases with no type
    /// vars). A parametric record alias (`type alias Cfg msg = { … }`) records
    /// its DISTINCT non-`"any"` field-type vars here (in first-appearance
    /// order) so the App use site (`Cfg Msg`) propagates `Cfg_R[Msg]` instead
    /// of erasing to the non-generic `Cfg_R`. Only `NominalKind::Record` is
    /// ever > 0 in this milestone.
    pub type_arity: usize,
    /// A phantom opaque-handle type: a single-variant iota enum whose sole
    /// constructor follows the stdlib `<Name>_OPAQUE` convention (`Route`,
    /// `Server`, `Cookie`). The Go type decl renders as `type X int` (a
    /// placeholder), but the *runtime value* is a kernel struct handle
    /// (`rt.SkyRoute`, …) produced by an FFI kernel — never an int. So at a
    /// value/type position these resolve to `any`, exactly like the other
    /// kernel-opaque handles (`Decoder`, `Value`, `Cmd`, `Sub`). Coercing the
    /// handle to the `int` alias would panic (`rt.Coerce: expected int, got
    /// rt.SkyRoute`).
    pub opaque: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NominalKind {
    Record,
    Adt,
    Iota,
}

/// The type environment the Sky→Go map consults: nominal type names + a field-set
/// index that resolves a *structural* record (what inference produces after
/// transparent alias expansion, `ty::sig::World::expand`) back to its named `_R`
/// alias — so records emit + assign as nominal Go types (the positional-ABI
/// contract, doc 08 §_fieldIndex).
///
/// determinism (L4): every `HashMap` field below is consulted lookup-only
/// (`.get()` / `.contains_key()`); their iteration order never reaches emitted Go
/// or diagnostics, so `HashMap` is sound here despite its randomized order.
#[derive(Default)]
pub struct TypeEnv {
    pub nominal: HashMap<String, Nominal>,
    /// Module-scoped nominal lookup: `(module_name, type_name) → Nominal`. Two
    /// modules can each declare a `Msg`/`Model` ADT; the flat `nominal` map
    /// collapses them (last writer wins), so a type name resolved inside module
    /// M must prefer M's own declaration. Falls back to `nominal` when M declares
    /// no such name. Only collisions differ from the flat map — a name declared
    /// in one module resolves identically either way.
    pub nominal_by_module: HashMap<(String, String), Nominal>,
    /// sorted field-name list → the record aliases' Go `_R` type names. Usually
    /// one, but two aliases can share a field-NAME set while differing in field
    /// TYPES (a user's `EnvForm {key,value:String}` vs `Std.Analytics.EventProp
    /// {key,value:PropValue}`); both are kept so the structural resolver can pick
    /// the one whose field TYPES actually match (see `select_record_candidate`),
    /// instead of the first-registered arbitrarily winning.
    pub record_fieldsets: HashMap<Vec<String>, Vec<String>>,
    /// `_R` Go name → the alias's DISTINCT non-`"any"` type-param vars, in
    /// first-appearance order across the field types. Empty for a
    /// non-parametric record alias. Used to (a) instantiate `Cfg_R[Msg]` at a
    /// structurally-resolved use site by recovering each param's concrete type
    /// from the matched record's fields, and (b) render the generic decl.
    pub record_params: HashMap<String, Vec<Name>>,
    /// `_R` Go name → the alias's field templates (Sky field name → declared
    /// Sky type, which still carries the type-param `Ty::Var`s). Used to
    /// recover concrete type args for a structurally-resolved parametric alias.
    pub record_templates: HashMap<String, Vec<(String, Ty)>>,
    /// The `_R` Go names of the record aliases a value of which this program can
    /// hold: those declared in a module the program loads (`lower.rs`,
    /// `program_type_closure`). `None` means every alias in `record_templates`
    /// counts (an env built by hand in a test). Consulted only by
    /// `wider_nominal_could_carry`: the build interns the WHOLE stdlib, so an
    /// alias in a module the program never loads would otherwise widen an open
    /// row it can never reach (doc 14 §9.8).
    pub carrier_scope: Option<HashSet<String>>,
    /// The app's single TEA Model, when detected: `(sorted full field-set, `_R`
    /// Go name)`. An unannotated `view`/`update`/`subscriptions` or a Model-taking
    /// helper infers a *subset* row over the Model (only the fields it touches);
    /// the runtime value is always the full nominal record, so a record whose
    /// field-set is a SUBSET of the Model resolves to the nominal `_R` here. One
    /// Model per app makes this unambiguous (doc 07 §3 subset-record case, the
    /// TEA disambiguator).
    pub model: Option<(Vec<String>, String)>,
    /// Memo for `go_ty`, keyed `(Ty, cur_mod)`. The record→nominal resolution
    /// (`select_record_candidate`) is the lowering's dominant cost, repeated per
    /// record OCCURRENCE; caching turns "cost × occurrences" into "cost × distinct
    /// types". Interior-mutable so a `&TypeEnv` can fill it; scoped to this env
    /// (one env per lowering), so there is no cross-program staleness. Only
    /// CONTEXT-FREE results are stored (see `go_ty`: a result whose computation hit
    /// the record cycle guard against a fieldset that predated the call is
    /// context-tainted and never cached), so a cache hit is byte-for-byte what a
    /// fresh resolution would produce. Determinism (L4): lookups only; iteration
    /// order is never emitted.
    ///
    /// Keys are hash-consed ([`GotyCache`]): a key is a [`ty::tytable::TyRef`]
    /// into one shared table, not an owned `Ty` clone. `go_ty` recurses through
    /// every sub-tree of a type and caches each one, so owned keys stored the
    /// sum of all sub-tree sizes — quadratic for an N-ary constructor arrow over
    /// large records (a `Codec.object` pipeline), and measured as the largest
    /// live structure left in lowering once the typed tables were interned.
    pub goty_cache: std::cell::RefCell<GotyCache>,
    /// The kernel types (`ty::World::kernel_types`): a bare one of these
    /// names is the kernel type, never a project type of that name.
    pub kernel_types: HashSet<String>,
}

/// The `go_ty` memo: `(type, cur_mod, declared) -> GoTy`, with the type
/// interned in a [`ty::tytable::TyTableBuilder`] so equal sub-trees share one
/// key node. Two keys are equal exactly when the types are structurally equal
/// (the same equality the owned-`Ty` key used), so hits and misses are
/// unchanged. `declared` is true for a type computed under
/// [`with_dict_keys`] (a Dict keeps its key, a Set its element): such a type
/// is kept apart, so it never reaches another site, and a declared type is
/// still resolved once per distinct type, not once per occurrence (a union
/// with N variants whose payloads hold the same large record).
pub struct GotyCache {
    /// Counted in `goty_keys`, not in the type layer's `intern`.
    keys: ty::tytable::TyTableBuilder,
    map: HashMap<GotyKey, GoTy>,
    /// Go type nodes the cached values hold, kept on insert and remove once
    /// [`Self::count_values`] turns it on (tests, #350 C8). Off, a build
    /// counts nothing; the map is never walked to count (a `TyRef`-keyed
    /// map is looked up only, `ty/tests/emission_ignores_table_numbering.rs`).
    value_nodes: Option<usize>,
}

impl GotyCache {
    /// Count the Go type nodes of the values from now on (tests, #350 C8).
    /// Call it before the cache holds anything.
    pub fn count_values(&mut self) {
        assert!(self.map.is_empty(), "count_values on a filled cache");
        self.value_nodes = Some(0);
    }

    /// How many Go type nodes the cached values hold (tests, #350 C8).
    pub fn value_nodes(&self) -> usize {
        self.value_nodes
            .expect("GotyCache::count_values was not called")
    }

    fn insert(&mut self, key: GotyKey, value: GoTy) {
        if let Some(n) = &mut self.value_nodes {
            *n += value.node_count();
        }
        if let Some(old) = self.map.insert(key, value) {
            if let Some(n) = &mut self.value_nodes {
                *n -= old.node_count();
            }
        }
    }

    fn remove(&mut self, key: &GotyKey) {
        if let Some(old) = self.map.remove(key) {
            if let Some(n) = &mut self.value_nodes {
                *n -= old.node_count();
            }
        }
    }
}

impl Default for GotyCache {
    fn default() -> Self {
        GotyCache {
            keys: ty::tytable::TyTableBuilder::counted_by(&ty::counters::GOTY_KEY_NODES),
            map: HashMap::new(),
            value_nodes: None,
        }
    }
}

/// A [`GotyCache`] key: the interned type, `cur_mod`, and whether the type is
/// a declared one ([`with_dict_keys`]).
type GotyKey = (ty::tytable::TyRef, Option<String>, bool);

impl GotyCache {
    fn key(&mut self, t: &Ty, cur_mod: Option<&str>) -> GotyKey {
        (
            self.keys.intern(t),
            cur_mod.map(str::to_string),
            KEEP_DICT_KEYS.with(|k| k.get()),
        )
    }
}

/// Map a Sky type to its structural Go type. `cur_mod` is the module the type is
/// being lowered in (when known) — it disambiguates a nominal name declared in
/// more than one module (`Counter.Msg` vs `Main.Msg`).
pub fn sky_ty_to_go(t: &Ty, env: &TypeEnv) -> GoTy {
    sky_ty_to_go_in(t, env, None)
}

pub fn sky_ty_to_go_in(t: &Ty, env: &TypeEnv, cur_mod: Option<&str>) -> GoTy {
    let empty: HashMap<Name, GoTy> = HashMap::new();
    go_ty(t, env, cur_mod, &empty)
}

/// [`sky_ty_to_go_in`] of the type at `r` in `table`, read node by node
/// instead of rebuilt. `memo` maps a reference to its Go type; it must be used
/// with ONE table, env and `cur_mod` only (the lowerer keeps one per def).
///
/// Equal by construction to `sky_ty_to_go_in(&table.get(r), env, cur_mod)`.
/// At the top level no record is mid-resolution and there are no type params,
/// so the Go type of a function, tuple or application node is a pure function
/// of its head and its children's Go types — exactly what `go_ty_uncached`
/// computes for it — and each child is lowered here the same way. A record
/// node is rebuilt and handed to the owned path whole: its resolution (field
/// matching, the cycle guard, `go_ty`'s cache) is unchanged. A distinct type
/// costs O(1) beyond its children, so a def whose expressions have many
/// distinct types that share large tails (a `Codec` pipeline) costs the size
/// of its table, not the sum of its types' sizes.
pub fn sky_ty_ref_to_go_in(
    table: &ty::tytable::TyTable,
    r: ty::tytable::TyRef,
    env: &TypeEnv,
    cur_mod: Option<&str>,
    memo: &mut HashMap<ty::tytable::TyRef, GoTy>,
) -> GoTy {
    sky_ty_ref_to_go_with(table, r, env, cur_mod, memo, &mut HashMap::new())
}

/// [`sky_ty_ref_to_go_in`] with a second memo for the record nodes only,
/// which the caller may keep longer than `memo` (the lowerer keeps one per
/// table and module for the whole lowering, #350 C4): a record node is
/// rebuilt and resolved once there, not once per def. Same rules: one
/// table, env and `cur_mod` per memo.
pub fn sky_ty_ref_to_go_with(
    table: &ty::tytable::TyTable,
    r: ty::tytable::TyRef,
    env: &TypeEnv,
    cur_mod: Option<&str>,
    memo: &mut HashMap<ty::tytable::TyRef, GoTy>,
    records: &mut HashMap<ty::tytable::TyRef, GoTy>,
) -> GoTy {
    // A type is as deep as a curried constructor's arity (one arrow per field of
    // a record constructor): grow the stack on demand rather than overflow it.
    base::ensure_stack(|| sky_ty_ref_to_go_guarded(table, r, env, cur_mod, memo, records))
}

fn sky_ty_ref_to_go_guarded(
    table: &ty::tytable::TyTable,
    r: ty::tytable::TyRef,
    env: &TypeEnv,
    cur_mod: Option<&str>,
    memo: &mut HashMap<ty::tytable::TyRef, GoTy>,
    records: &mut HashMap<ty::tytable::TyRef, GoTy>,
) -> GoTy {
    use ty::tytable::TyView;
    if let Some(g) = memo.get(&r) {
        return g.clone();
    }
    if let Some(g) = records.get(&r) {
        return g.clone();
    }
    ty::counters::GOTY_NODES.bump();
    let empty: HashMap<Name, GoTy> = HashMap::new();
    let g = match table.view(r) {
        TyView::App(name, args) => app_to_go_with(
            name.as_str(),
            args.len(),
            &mut |i| sky_ty_ref_to_go_with(table, args[i], env, cur_mod, memo, records),
            env,
            cur_mod,
        ),
        TyView::Fun(a, b) => GoTy::Func(
            vec![sky_ty_ref_to_go_with(table, a, env, cur_mod, memo, records)],
            Box::new(sky_ty_ref_to_go_with(table, b, env, cur_mod, memo, records)),
        ),
        TyView::Tuple(xs) => GoTy::Tuple(
            xs.iter()
                .map(|x| sky_ty_ref_to_go_with(table, *x, env, cur_mod, memo, records))
                .collect(),
        ),
        TyView::Unit => GoTy::Unit,
        TyView::Var(_) | TyView::Error => GoTy::Any,
        TyView::Record(..) => {
            let g = go_ty(&table.get(r), env, cur_mod, &empty);
            records.insert(r, g.clone());
            return g;
        }
    };
    // A large Go type holds its children's: drop their large copies, so the
    // n suffixes of a curried constructor are not each kept whole
    // (`GoTy::MEMO_MAX_NODES`, #350 C8).
    if !g.memo_small() {
        for child in tyref_children(table, r) {
            if memo.get(&child).is_some_and(|c| !c.memo_small()) {
                memo.remove(&child);
            }
        }
    }
    memo.insert(r, g.clone());
    g
}

/// [`ty_children`] of the node at `r`.
fn tyref_children(table: &ty::tytable::TyTable, r: ty::tytable::TyRef) -> Vec<ty::tytable::TyRef> {
    use ty::tytable::TyView;
    match table.view(r) {
        TyView::App(_, args) => args.to_vec(),
        TyView::Fun(a, b) => vec![a, b],
        TyView::Tuple(xs) => xs.to_vec(),
        _ => Vec::new(),
    }
}

/// The direct sub-trees of a type whose Go types `go_ty_uncached` builds into
/// its Go type (a record's field types go through the record resolution).
fn ty_children(t: &Ty) -> Vec<&Ty> {
    match t {
        Ty::App(_, args) => args.iter().collect(),
        Ty::Fun(a, b) => vec![a.as_ref(), b.as_ref()],
        Ty::Tuple(xs) => xs.iter().collect(),
        _ => Vec::new(),
    }
}

/// [`sky_ty_to_go_in`] of a declared signature part (`ty::SigPart`),
/// composed from its leaves: a tuple or an application gets its Go type from
/// its head and its parts' Go types, as `go_ty_uncached` computes it at the
/// top level (no record mid-resolution, no type params), and each leaf is
/// mapped by `leaf` (the lowerer memoises it per leaf and module). Equal by
/// construction to `sky_ty_to_go_in(&part.ty(), env, cur_mod)`, without
/// rebuilding a split part (#350 C4).
pub fn sig_part_to_go(
    part: &ty::SigPart,
    env: &TypeEnv,
    cur_mod: Option<&str>,
    leaf: &mut dyn FnMut(&std::sync::Arc<Ty>) -> GoTy,
) -> GoTy {
    base::ensure_stack(|| match part {
        ty::SigPart::Shared(t) => leaf(t),
        ty::SigPart::Tuple(xs) => {
            ty::counters::GOTY_NODES.bump();
            GoTy::Tuple(
                xs.iter()
                    .map(|x| sig_part_to_go(x, env, cur_mod, leaf))
                    .collect(),
            )
        }
        ty::SigPart::App(name, args) => {
            ty::counters::GOTY_NODES.bump();
            app_to_go_with(
                name.as_str(),
                args.len(),
                &mut |i| sig_part_to_go(&args[i], env, cur_mod, leaf),
                env,
                cur_mod,
            )
        }
    })
}

/// Map a Sky type to Go, resolving the given type-param `Ty::Var`s to a
/// caller-supplied target `GoTy` (a Go generic `GoTy::TyVar("T1")` when emitting
/// a parametric alias's decl; the concrete instantiation `GoTy::Named("Msg")`
/// when typing a record literal at a `Cfg_R[Msg]` slot). Vars NOT in the map
/// still erase to `any` (the generic-erase floor). Sharing this single core with
/// the plain map guarantees the decl form and every use-site form agree exactly.
pub fn sky_ty_to_go_params(
    t: &Ty,
    env: &TypeEnv,
    cur_mod: Option<&str>,
    params: &HashMap<Name, GoTy>,
) -> GoTy {
    go_ty(t, env, cur_mod, params)
}

/// Memoizing front for [`go_ty_uncached`]. `go_ty` is a pure function of
/// `(Ty, this env, cur_mod)` when `params` is empty — EXCEPT that the record
/// cycle guard (`select_record_candidate`, line ~537) returns the anonymous
/// struct fallback for ANY record whose field-name set is already resolving
/// higher on the stack. That makes a result CONTEXT-DEPENDENT whenever its
/// computation reaches such a guarded fieldset: the same `Ty` resolves to a
/// nominal when the ancestor is not resolving, and to the anon-struct fallback
/// when it is. Serving a context-tainted result at a later, empty-context site
/// would emit different Go (a soundness break for mutually / self-nested record
/// aliases — precisely the class the guard exists for).
///
/// So a result is cached ONLY when its whole computation is context-free: it hit
/// the guard against no fieldset that PREDATED this call. `RESOLVING_FIELDSETS`
/// is a stack, so "predated" is exactly "at a stack index below this call's entry
/// depth". A self-recursive record still caches (its guard hit is against its OWN
/// fieldset, pushed within this subtree — intrinsic to the type, not the
/// context). `MIN_GUARD_HIT` carries the shallowest guard-hit index seen since
/// the last reset; each cacheable call isolates its subtree, then propagates the
/// min upward so an ancestor sees a child's taint too.
///
/// A record type appearing at N context-free sites — as a value, a `List`
/// element, a field of another record — is thus resolved once instead of N times,
/// and every excluded (guarded / parametric / context-tainted) case runs exactly
/// as before, so the emitted Go stays byte-for-byte identical. See
/// `TypeEnv::goty_cache`.
fn go_ty(t: &Ty, env: &TypeEnv, cur_mod: Option<&str>, params: &HashMap<Name, GoTy>) -> GoTy {
    ty::counters::GOTY_NODES.bump();
    // A type is as deep as a curried constructor's arity; grow the stack on
    // demand rather than overflow it.
    base::ensure_stack(|| go_ty_guarded(t, env, cur_mod, params))
}

/// [`go_ty`] for comparing two field types while a record is resolved: a Set's
/// element (kept only for a declared type, see [`with_dict_keys`]) is `any`
/// here, as at every other site, so a declared type resolves a record to the
/// same nominal as the Go type it renders.
fn cmp_go_ty(t: &Ty, env: &TypeEnv, cur_mod: Option<&str>, params: &HashMap<Name, GoTy>) -> GoTy {
    fn strip(g: &GoTy) -> GoTy {
        base::ensure_stack(|| match g {
            GoTy::Named(n, _) if n == crate::ir::SET_DECLARED => GoTy::Any,
            GoTy::Named(n, args) => GoTy::Named(n.clone(), args.iter().map(strip).collect()),
            GoTy::Slice(e) => GoTy::Slice(Box::new(strip(e))),
            GoTy::Map(k, v) => GoTy::Map(Box::new(strip(k)), Box::new(strip(v))),
            GoTy::Func(ps, r) => GoTy::Func(ps.iter().map(strip).collect(), Box::new(strip(r))),
            GoTy::Tuple(xs) => GoTy::Tuple(xs.iter().map(strip).collect()),
            GoTy::Struct(fs) => {
                GoTy::Struct(fs.iter().map(|(n, t)| (n.clone(), strip(t))).collect())
            }
            other => other.clone(),
        })
    }
    let g = go_ty(t, env, cur_mod, params);
    if KEEP_DICT_KEYS.with(|k| k.get()) {
        strip(&g)
    } else {
        g
    }
}

/// Run `f` with each `Dict k v` lowered to `GoTy::Map(<k's Go type>, V)`, and
/// each `Set a` to `GoTy::Named(ir::SET_DECLARED, [a])`.
///
/// A Dict's Go type is `rt.SkyDict[V]` whatever its key, so the lowerer keeps
/// the key pinned to `Str` (see the `Dict` arm of `app_to_go_with`). The key
/// type is needed in one place: the declared type of a record field or a
/// custom type's payload field (`ir::declared_ty`), which tells `Codec.auto`
/// how to read a Dict's keys back. `codegen::render_ty` ignores the key, so a
/// type computed here renders the same Go type. The memo keeps the types
/// computed here under keys of their own ([`GotyCache`]), so no key-kept type
/// reaches any other site.
pub fn with_dict_keys<R>(f: impl FnOnce() -> R) -> R {
    let saved = KEEP_DICT_KEYS.with(|k| k.replace(true));
    let out = f();
    KEEP_DICT_KEYS.with(|k| k.set(saved));
    out
}

fn go_ty_guarded(
    t: &Ty,
    env: &TypeEnv,
    cur_mod: Option<&str>,
    params: &HashMap<Name, GoTy>,
) -> GoTy {
    // A parametric record's Go type depends on `params`; never cache those. Guard
    // hits inside still propagate to `MIN_GUARD_HIT`, so an ancestor that DOES
    // cache correctly sees this subtree's context dependence.
    if !params.is_empty() {
        return go_ty_uncached(t, env, cur_mod, params);
    }
    // This exact record's field-name set already mid-resolution → the guard will
    // fire; the anon-struct fallback is context-specific, never served/stored.
    if let Ty::Record(fields, _) = t {
        let mut fs: Vec<String> = fields.iter().map(|(n, _)| n.as_str().to_string()).collect();
        fs.sort();
        if RESOLVING_FIELDSETS.with(|s| s.borrow().contains(&fs)) {
            return go_ty_uncached(t, env, cur_mod, params);
        }
    }
    let key = env.goty_cache.borrow_mut().key(t, cur_mod);
    if let Some(hit) = env.goty_cache.borrow().map.get(&key).cloned() {
        return hit;
    }
    // Isolate this subtree's guard hits, compute, then decide cacheability and
    // fold our min back into the parent's.
    let depth = RESOLVING_FIELDSETS.with(|s| s.borrow().len());
    let saved = MIN_GUARD_HIT.with(|m| m.replace(usize::MAX));
    let result = go_ty_uncached(t, env, cur_mod, params);
    let subtree_min = MIN_GUARD_HIT.with(|m| m.get());
    MIN_GUARD_HIT.with(|m| m.set(saved.min(subtree_min)));
    // Context-free ⇔ no guard hit against a fieldset that predated this call.
    if subtree_min >= depth {
        let mut cache = env.goty_cache.borrow_mut();
        // A large Go type holds its children's: drop their large copies, so
        // the n suffixes of a curried constructor are not each kept whole
        // (`GoTy::MEMO_MAX_NODES`, #350 C8).
        if !result.memo_small() {
            for child in ty_children(t) {
                let ck = cache.key(child, cur_mod);
                if cache.map.get(&ck).is_some_and(|g| !g.memo_small()) {
                    cache.remove(&ck);
                }
            }
        }
        cache.insert(key, result.clone());
    }
    result
}

fn go_ty_uncached(
    t: &Ty,
    env: &TypeEnv,
    cur_mod: Option<&str>,
    params: &HashMap<Name, GoTy>,
) -> GoTy {
    match t {
        Ty::App(name, args) => app_to_go(name.as_str(), args, env, cur_mod, params),
        // Unknown Sky function values preserve one strict application stage
        // per arrow. Direct declarations still use their source binder group.
        Ty::Fun(a, b) => GoTy::Func(
            vec![go_ty(a, env, cur_mod, params)],
            Box::new(go_ty(b, env, cur_mod, params)),
        ),
        // Tuple element types are kept for TYPING (pattern binds) AND for
        // typed-tuple codegen: `render_goty` / codegen
        // `render_ty` now render each element to its concrete Go type, so a
        // `(String, Int)` tuple emits `rt.T2[string, int]`. A `GoTy::Any`
        // element (floor / type-var, e.g. Ty::Var below) stays `any` — partial
        // typing like `rt.T2[Model_R, any]`. The runtime reflection paths
        // (`Basics_fst/snd`, `Dict_fromList`, `Dict_fromListT/TA`) were hardened
        // (route through `AsTuple2`/`AsTuple3`) so these distinct nominal
        // instantiations flow soundly instead of panicking on the `.(SkyTuple2)`
        // assertion.
        Ty::Tuple(xs) => GoTy::Tuple(xs.iter().map(|x| go_ty(x, env, cur_mod, params)).collect()),
        Ty::Unit => GoTy::Unit,
        // A type-param var resolves to its caller-supplied target (a Go generic
        // `T1` for a parametric alias's decl, or the concrete instantiation at a
        // use site); a var NOT in the map → generic erase to `any` (doc 07 §6
        // class 8).
        Ty::Var(n) => params.get(n).cloned().unwrap_or(GoTy::Any),
        Ty::Record(fields, ext) => {
            // resolve to a nominal `_R` alias when the field-name set matches one.
            let mut names: Vec<String> =
                fields.iter().map(|(n, _)| n.as_str().to_string()).collect();
            names.sort();
            // An OPEN row (`ext = Some(ρ)`) names only the fields the code read;
            // the value at run time may be a WIDER record. Resolving it to an
            // alias whose field set is exactly these names is sound only when
            // no other nominal record could carry it: if one could (a user
            // `Note { body }` against the stdlib `Request { body, cookies, … }`),
            // the wider value would cross the Go boundary as the alias and lose
            // every other field. Then the row is ambiguous and takes the
            // reflective (`any`) path below, which keeps the whole value.
            let exact = env.record_fieldsets.get(&names).filter(|cands| {
                ext.is_none()
                    || !cands
                        .iter()
                        .any(|c| wider_nominal_could_carry(fields, &names, c, env, cur_mod, params))
            });
            if let Some(candidates) = exact {
                // Among aliases sharing this field-NAME set, pick the one whose
                // field TYPES match this record (a user `EnvForm {…value:String}`
                // must not resolve to `Std.Analytics.EventProp {…value:PropValue}`).
                if let Some(go_name) =
                    select_record_candidate(candidates, fields, env, cur_mod, params)
                {
                    // A parametric alias resolved STRUCTURALLY (a record literal /
                    // unannotated value whose inferred closed record matches the
                    // alias's field set): the Go type is generic, so a bare
                    // `Cfg_R` (no type args) would not compile. Recover each type
                    // arg by matching the alias's field templates against this
                    // record's concrete field types. On full recovery emit the
                    // instantiation `Cfg_R[Msg]`; if any arg can't be recovered,
                    // fall through to the anonymous-struct form (safe — never a
                    // dangling generic reference).
                    match instantiate_structural(go_name, fields, env, cur_mod, params) {
                        Some(gt) => return gt,
                        None => {
                            if env
                                .record_params
                                .get(go_name)
                                .map(|p| p.is_empty())
                                .unwrap_or(true)
                            {
                                return GoTy::Named(go_name.clone(), vec![]);
                            }
                            // parametric but unrecoverable → fall through to anon struct
                        }
                    }
                }
            }
            // subset→nominal: an anonymous record whose fields are all present in
            // the app's single TEA Model resolves to the nominal Model `_R`. This
            // is what the runtime actually passes — unannotated `view model` /
            // `viewHistory model` infer a subset row; both sides must land on the
            // nominal `_R` so the boundary coercion elides instead of asserting one
            // subset struct against a different one (the `rt.Coerce` render panic).
            if let Some((model_fields, model_go)) = &env.model {
                // Only an OPEN row is a subset VIEW of a wider value. A closed
                // record with fewer fields is its own type: HM unifies a closed
                // record only with the same field set, so its run-time value
                // has exactly these fields and is never the Model (a Msg
                // payload `Resized { cols : Int, rows : Int }` beside a Model
                // with `cols` and `rows` was typed as the Model and its value
                // failed `rt.Coerce[Model_R]`, v0.34.4).
                if ext.is_some()
                    && !names.is_empty()
                    && names.len() < model_fields.len()
                    && names.iter().all(|n| model_fields.binary_search(n).is_ok())
                    // NAME-subset is not enough: a `ClinicRow { clinic : Clinic, … }`
                    // of which only `.clinic` was accessed lowers to the subset row
                    // `{ clinic | ρ }`, whose ONE field name `clinic` is ALSO a Model
                    // field (`clinic : Maybe Clinic`). Resolving it to the Model then
                    // renders `r.clinic` as `Maybe Clinic` and `r.clinic.field` as a
                    // static access on a `SkyMaybe` — `go build` rejects it (the
                    // 2026-09-20 `record_update`-adjacent nested-record-lambda bug).
                    // So also require the subset's field TYPES to match the Model's;
                    // a mismatch means the row is a subset of some OTHER nominal, and
                    // it falls through to the safe reflective (`any`) path below.
                    && model_subset_resolves(fields, &names, model_go, env, cur_mod, params)
                    // The same field-loss hazard as the exact-match path above:
                    // a wider record that is not the Model must not cross the Go
                    // boundary as the Model.
                    && !wider_nominal_could_carry(fields, &names, model_go, env, cur_mod, params)
                {
                    return GoTy::Named(model_go.clone(), vec![]);
                }
            }
            // NOTE on OPEN records (`ext = Some(ρ)`): most open rows are NOT
            // row-polymorphic in a way that needs erasure — they are subset rows
            // over a nominal (resolved above via `record_fieldsets` / the Model
            // subset check) or a locally-consumed record whose extra fields are
            // simply dropped at the coercion boundary. Blanket-erasing every open
            // record to `any` here regresses those (multi-nominal composite apps
            // whose subset rows match no single Model). The ONE case that needs
            // `any` — a genuinely row-polymorphic function whose row var flows
            // from a PARAMETER into the RESULT (`bump r = { r | age = … }`) — is
            // detected structurally in `lower_def` (via the shared row-var name
            // across param+result) and erased there, keeping this map total +
            // baseline-identical for every other record.
            // #173 facet #3: a genuinely OPEN record (`ext = Some(ρ)`, an
            // unresolved row var) that reached here matched no nominal / Model
            // above, so it is a SUBSET view of a fuller record — the runtime value
            // carries fields beyond the ones named here. Lowering it to a CLOSED
            // anon struct physically DROPS those fields when the full value is
            // coerced in (`Dict k (List Record)` where the record is
            // field-accessed → `name` lost; also every foldl/foldr accumulator or
            // container that stores such a record and reads it back). Box as `any`
            // instead — field access routes through the reflective `rt.Field` path
            // (the documented irreducible floor: sound, recovers safely), and the
            // FULL runtime value is preserved. This trades static typedness for the
            // guarantee that no Sky program can ever silently lose record fields
            // ("if it compiles it works" — the coerce-floor widening this causes is
            // re-blessed as a justified correctness cost). A CLOSED record
            // (`ext = None`) keeps its precise anon struct — unchanged; the
            // row-poly param→result case is already erased in `lower_def`.
            if ext.is_some() {
                return GoTy::Any;
            }
            // else: anonymous Go struct. Field names Go-exported (capitalised).
            // Go anonymous-struct field ORDER is part of the type's identity, so
            // every `Ty::Record` for the same field-set MUST lower to the SAME
            // field order — otherwise two structurally-identical records (e.g. an
            // annotation's decl-order fields vs a checker-normalised result type)
            // render as distinct Go types and `go build` rejects the assignment
            // (`struct{Name;Age;Active}` vs `struct{Active;Age;Name}`). Sort by the
            // Go field name — the single canonical order shared with
            // `lower_record`'s all-`any` fallback + record-literal keyed
            // construction (keyed-literal order is field-name independent) + the
            // oracle's observed output. Matches the `_fieldIndex` non-regression
            // rule (field enumeration sorted before any order-dependent emission).
            let mut go_fields: Vec<(base::Name, GoTy)> = fields
                .iter()
                .map(|(n, ft)| {
                    (
                        base::Name::new(&cap(n.as_str())),
                        go_ty(ft, env, cur_mod, params),
                    )
                })
                .collect();
            go_fields.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
            GoTy::Struct(go_fields)
        }
        Ty::Error => GoTy::Any,
    }
}

/// Recover the concrete Go type args for a parametric record alias resolved
/// structurally. For each declared type-param var, find (by unification against
/// the alias's field templates) the concrete Sky type this record binds it to,
/// then lower that to Go. Returns `None` if the alias has no params (caller
/// handles the non-generic case) or if any param stays unbound.
/// Among the record aliases that share a field-NAME set, choose the one whose
/// declared field TYPES are compatible with the concrete record `fields`. Two
/// aliases with the same field names but different field types (e.g. a user's
/// `EnvForm {key, value : String}` and `Std.Analytics.EventProp {key, value :
/// PropValue}`, which is pulled in transitively by `Std.Live`) would otherwise
/// collide, and the first-registered would win — mis-typing the other's params
/// and emitting a `go build` failure (`sky check` passes but the Go doesn't).
///
/// A `Ty::Var` template slot is a WILDCARD (parametric alias — the concrete arg
/// is recovered afterwards by `instantiate_structural`), so this never regresses
/// the `Cfg msg` structural path.
///
/// # Why a *guess* is not allowed here
///
/// This used to end in `.or_else(|| candidates.first())`, and short-circuited to
/// `candidates.first()` whenever there was exactly one candidate — both without
/// any type check. Either path could hand back a nominal the record's own field
/// types CONTRADICT, and the lowerer then emitted a coercion into that nominal's
/// field types. That is the `{ key, value }` defect:
///
/// ```elm
/// type alias Kv = { key : String, value : String }
/// mk : String -> String -> Kv
/// mk k v = { key = k, value = v }        -- compiles; panics at runtime
/// ```
///
/// `Std.Analytics.EventProp = { key : String, value : PropValue }` is in every
/// compilation (no import needed), so it shares the `[key, value]` name key. The
/// lowerer's typed table is deliberately NOT seeded from annotations
/// (`Typer::body_types` vs `body_types_annotated` — codegen byte-stability), so
/// a constructor's param-valued fields read back as unsolved `Ty::Var`s. Neither
/// candidate then compared equal, the fallback picked the stdlib one by
/// registration order, and `value` was coerced into an ADT slot:
/// `rt.Coerce: expected rt.SkyADT, got string`.
///
/// The contract now: **resolve only to a nominal the field types actually
/// support, and only when they single one out.** Three tiers per candidate —
///
/// * `Mismatch` — a field's concrete type definitely differs from the template's.
///   The candidate is not viable at all; it can never be the right nominal.
/// * `Unknown` — the field's concrete type carries no information (it erases to
///   `any`, or is an unresolved `number`/`comparable` super). It neither
///   confirms nor refutes.
/// * otherwise the field matches (or the template slot is a parametric wildcard).
///
/// A candidate with any `Mismatch` is dropped. Among the survivors, one with no
/// `Unknown` at all is a determined match and wins (ties there are Go-shape
/// identical, so the first is taken — exactly the old `find` behaviour). If only
/// `Unknown`-bearing survivors remain, a LONE one still resolves — that is the
/// ordinary structural→nominal path every example depends on — but two or more
/// are genuinely indistinguishable, and `None` is returned so the record keeps
/// its structural form instead of being guessed onto one of them.
/// Does `t` contain anything the checker has not pinned down — a free type var,
/// an unresolved super (`number` / `comparable` / …), or an error node — at ANY
/// depth?
///
/// A type carrying one of these cannot refute a candidate alias: `Maybe t0`
/// against a declared `Maybe String` is under-determined, not contradictory. A
/// var that the caller HAS bound (a parametric alias instantiation) is resolved
/// and does not count.
fn has_unresolved(t: &Ty, params: &HashMap<Name, GoTy>) -> bool {
    // One level per level of the tree it walks: grow the stack on demand.
    base::ensure_stack(|| {
        match t {
            Ty::Var(n) => !params.contains_key(n),
            Ty::Error => true,
            Ty::App(n, args) => {
                matches!(
                    n.as_str(),
                    "number" | "comparable" | "appendable" | "compappend"
                ) || args.iter().any(|a| has_unresolved(a, params))
            }
            Ty::Fun(a, b) => has_unresolved(a, params) || has_unresolved(b, params),
            Ty::Tuple(xs) => xs.iter().any(|x| has_unresolved(x, params)),
            // An OPEN row is itself missing information about the rest of the record.
            Ty::Record(fs, ext) => {
                ext.is_some() || fs.iter().any(|(_, ft)| has_unresolved(ft, params))
            }
            Ty::Unit => false,
        }
    })
}

thread_local! {
    /// Set while [`with_dict_keys`] runs: a `Dict k v` then lowers to
    /// `GoTy::Map(<k's Go type>, V)` instead of `GoTy::Map(Str, V)`, and a
    /// `Set a` to `GoTy::Named(ir::SET_DECLARED, [a])` instead of `GoTy::Any`.
    static KEEP_DICT_KEYS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };

    /// Field-NAME sets currently being resolved on the stack. A nested record
    /// alias whose field template shares this record's field-name set makes the
    /// `fit` closure's `go_ty(tmpl)` re-enter `select_record_candidate` for the
    /// SAME set — an unbounded codegen recursion (stack overflow) that a
    /// well-typed program reached (`type alias Inner = {value:Int}; type alias
    /// Outer = {value:Inner}`). Guarding it terminates the cycle.
    static RESOLVING_FIELDSETS: std::cell::RefCell<Vec<Vec<String>>> =
        const { std::cell::RefCell::new(Vec::new()) };

    /// The shallowest `RESOLVING_FIELDSETS` stack index at which the cycle guard
    /// has fired since the last reset — `usize::MAX` if it has not. `go_ty`'s memo
    /// reads it to decide whether a result depended on a fieldset that predated
    /// the call (a context-tainted result must not be cached). See `go_ty`.
    static MIN_GUARD_HIT: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
}

/// Decide whether a NAME-subset of the Model may safely resolve to the nominal
/// Model. Two guards, either of which vetoes the resolution:
///
///  1. A definite field-TYPE contradiction against the Model's declared field
///     (mirrors `select_record_candidate_inner`'s refutation rule — a parametric
///     / `any` template slot and an unresolved concrete field never refute).
///
///  2. AMBIGUITY: another record nominal's field set ALSO contains every one of
///     these names. Then the row could be a subset of that OTHER type instead —
///     e.g. `{ clinic | ρ }`, the row a `\r -> r.clinic.…` lambda over a
///     `List ClinicRow` infers, whose sole field name `clinic` belongs to BOTH
///     the Model (`clinic : Maybe Clinic`) AND `ClinicRow` (`clinic : Clinic`).
///     Guessing the Model there rendered `r.clinic` as `Maybe Clinic` and
///     `r.clinic.field` as a static access on a `SkyMaybe`, which `go build`
///     rejects (2026-09-20 nested-record-lambda bug). When the field type is
///     still a flex var (the usual case for such a lambda) guard (1) cannot
///     refute, so this NAME-ambiguity guard is what keeps it off the Model.
///     An ambiguous row falls through to the safe reflective (`any`) path.
///
/// A view/update helper's Model subset (`{ activity, rows, … }`) names fields no
/// other nominal collects, so it stays unambiguous and still resolves to the
/// Model — the coercion-eliding case the resolution exists for is preserved.
/// A `Maybe T` lowered to its Go carrier `rt.SkyMaybe[…]`.
fn is_sky_maybe(g: &GoTy) -> bool {
    matches!(g, GoTy::Named(n, _) if n == "rt.SkyMaybe")
}

fn model_subset_resolves(
    fields: &[(Name, Ty)],
    names: &[String],
    model_go: &str,
    env: &TypeEnv,
    cur_mod: Option<&str>,
    params: &HashMap<Name, GoTy>,
) -> bool {
    // (1) field-type refutation against the Model's own templates.
    if let Some(templates) = env.record_templates.get(model_go) {
        let tmpl: HashMap<&str, &Ty> = templates.iter().map(|(n, t)| (n.as_str(), t)).collect();
        for (fname, ct) in fields {
            let Some(t) = tmpl.get(fname.as_str()) else {
                continue;
            };
            if matches!(t, Ty::Var(_)) {
                continue;
            }
            let tg = cmp_go_ty(t, env, cur_mod, params);
            if tg == GoTy::Any {
                continue;
            }
            if has_unresolved(ct, params) || cmp_go_ty(ct, env, cur_mod, params) == GoTy::Any {
                continue;
            }
            if cmp_go_ty(ct, env, cur_mod, params) != tg {
                return false;
            }
        }
    }
    // (2) name-ambiguity WITH a type difference: another record nominal collects
    // all these names AND types at least one of them DIFFERENTLY from the Model.
    // A shared name that has the SAME Go type in both is not ambiguous — the row
    // resolves to the Model with the identical Go type either way, so those stay
    // on the Model (no needless widening). Only a shared name whose Model type
    // (`Maybe Clinic`) differs from the other nominal's (`Clinic`) makes the
    // resolution a genuine coin-flip; there the row goes to the safe reflective
    // path so a `ClinicRow` never renders as the Model.
    if let Some(model_tmpls) = env.record_templates.get(model_go) {
        let model_by: HashMap<&str, &Ty> =
            model_tmpls.iter().map(|(n, t)| (n.as_str(), t)).collect();
        for (go_name, templates) in &env.record_templates {
            if go_name == model_go {
                continue;
            }
            let other_by: HashMap<&str, &Ty> =
                templates.iter().map(|(n, t)| (n.as_str(), t)).collect();
            if !names.iter().all(|n| other_by.contains_key(n.as_str())) {
                continue;
            }
            // The specific unsoundness: the Model WRAPS a shared field in a
            // `Maybe` (`clinic : Maybe Clinic`) while the other nominal holds it
            // bare (`clinic : Clinic`). Resolving the row to the Model then types
            // `r.clinic` as `SkyMaybe[Clinic]`, and a nested `r.clinic.field`
            // becomes a static access on a `SkyMaybe` — invalid Go. A field the
            // two share with the SAME Go type is not a hazard (either resolution
            // renders it identically), so only the wrap/unwrap mismatch vetoes.
            let wrap_mismatch =
                names.iter().any(
                    |n| match (model_by.get(n.as_str()), other_by.get(n.as_str())) {
                        (Some(mt), Some(ot)) => {
                            let mg = go_ty(mt, env, cur_mod, params);
                            let og = go_ty(ot, env, cur_mod, params);
                            is_sky_maybe(&mg) && !is_sky_maybe(&og) && mg != og
                        }
                        _ => false,
                    },
                );
            if wrap_mismatch {
                return false;
            }
        }
    }
    true
}

/// Could a nominal record OTHER than `target_go` flow into an open row with
/// field names `names` and carry fields `target_go` does not have? True when
/// some other record alias collects every name in the row, holds at least one
/// field outside `target_go`, and types no shared field differently from the
/// row (a field whose type contradicts the row could not have flowed in).
/// Converting such a value to `target_go` at the Go boundary drops the extra
/// fields, so resolving the row to `target_go` would be a silent wrong answer.
/// Only aliases in `env.carrier_scope` count: a value of an alias whose module
/// the program does not load cannot exist at run time.
fn wider_nominal_could_carry(
    fields: &[(Name, Ty)],
    names: &[String],
    target_go: &str,
    env: &TypeEnv,
    cur_mod: Option<&str>,
    params: &HashMap<Name, GoTy>,
) -> bool {
    let target: Vec<&str> = env
        .record_templates
        .get(target_go)
        .map(|t| t.iter().map(|(n, _)| n.as_str()).collect())
        .unwrap_or_else(|| names.iter().map(|n| n.as_str()).collect());
    let row: HashMap<&str, &Ty> = fields.iter().map(|(n, t)| (n.as_str(), t)).collect();
    env.record_templates.iter().any(|(go_name, templates)| {
        if go_name == target_go {
            return false;
        }
        // A record alias from a module the program never loads has no value
        // in this program, so it cannot flow into the row.
        if env
            .carrier_scope
            .as_ref()
            .is_some_and(|scope| !scope.contains(go_name))
        {
            return false;
        }
        let other: HashMap<&str, &Ty> = templates.iter().map(|(n, t)| (n.as_str(), t)).collect();
        if !names.iter().all(|n| other.contains_key(n.as_str())) {
            return false;
        }
        if templates.iter().all(|(n, _)| target.contains(&n.as_str())) {
            return false; // nothing outside the target to lose
        }
        // A field typed differently in the other record refutes it.
        !names.iter().any(|n| {
            let (Some(ot), Some(rt)) = (other.get(n.as_str()), row.get(n.as_str())) else {
                return false;
            };
            if matches!(ot, Ty::Var(_)) || has_unresolved(rt, params) {
                return false;
            }
            let og = cmp_go_ty(ot, env, cur_mod, params);
            let rg = cmp_go_ty(rt, env, cur_mod, params);
            og != GoTy::Any && rg != GoTy::Any && og != rg
        })
    })
}

fn select_record_candidate<'a>(
    candidates: &'a [String],
    fields: &[(Name, Ty)],
    env: &TypeEnv,
    cur_mod: Option<&str>,
    params: &HashMap<Name, GoTy>,
) -> Option<&'a String> {
    // Cycle guard (see RESOLVING_FIELDSETS): a re-entry for a field-name set
    // already being resolved higher on the stack refuses to resolve — `go_ty`
    // then falls back to the anonymous struct (structurally correct, no crash),
    // and the refusal also correctly REFUTES the self-nesting candidate at the
    // outer level (its template resolves to a non-matching type). Without this a
    // program that passed `sky check` aborts the compiler with a stack overflow.
    let key: Vec<String> = {
        let mut k: Vec<String> = fields.iter().map(|(n, _)| n.as_str().to_string()).collect();
        k.sort();
        k
    };
    // A hit means this result depends on the ancestor at `idx` being mid-resolve;
    // record the shallowest such index so `go_ty`'s memo can refuse to cache a
    // context-tainted result. `idx` is the ancestor's stack position (an entry
    // pushed BELOW a `go_ty` call's entry depth is one that predated it).
    if let Some(idx) = RESOLVING_FIELDSETS.with(|s| s.borrow().iter().position(|k| k == &key)) {
        MIN_GUARD_HIT.with(|m| m.set(m.get().min(idx)));
        return None;
    }
    RESOLVING_FIELDSETS.with(|s| s.borrow_mut().push(key.clone()));
    let result = select_record_candidate_inner(candidates, fields, env, cur_mod, params);
    RESOLVING_FIELDSETS.with(|s| {
        s.borrow_mut().pop();
    });
    result
}

fn select_record_candidate_inner<'a>(
    candidates: &'a [String],
    fields: &[(Name, Ty)],
    env: &TypeEnv,
    cur_mod: Option<&str>,
    params: &HashMap<Name, GoTy>,
) -> Option<&'a String> {
    let concrete: HashMap<&str, &Ty> = fields.iter().map(|(n, t)| (n.as_str(), t)).collect();

    // Does this concrete field type carry no usable information — anywhere?
    //
    // The check must be RECURSIVE, not just top-level. `Codec.auto { note =
    // Nothing }` infers the field as `Maybe t0` where the alias declares
    // `Maybe String`; `items = []` infers `List t0` against `List Int`. Those
    // lower to different Go types, but they do not CONTRADICT the template —
    // they are simply not resolved yet. Treating them as refutations refused the
    // alias, erased the record, and `Codec.auto` then saw a bare `interface{}`.
    let uninformative = |ct: &Ty| -> bool {
        has_unresolved(ct, params) || cmp_go_ty(ct, env, cur_mod, params) == GoTy::Any
    };

    // (viable, unknown_count) — `None` when the candidate is refuted outright.
    let fit = |go_name: &str| -> Option<usize> {
        // No registered template → nothing to compare against, so nothing can be
        // refuted either. Count it as wholly undetermined rather than dropping
        // it: a lone such candidate still resolves (the pre-existing behaviour),
        // while two of them are correctly reported as indistinguishable.
        let Some(templates) = env.record_templates.get(go_name) else {
            return Some(1);
        };
        let mut unknown = 0usize;
        for (fname, tmpl) in templates {
            let Some(ct) = concrete.get(fname.as_str()) else {
                return None; // template field absent from the record → not this alias
            };
            // parametric slot → wildcard (resolved later by instantiate_structural)
            if matches!(tmpl, Ty::Var(_)) {
                continue;
            }
            let tg = cmp_go_ty(tmpl, env, cur_mod, params);
            // an `any`-typed template slot cannot refute anything
            if tg == GoTy::Any {
                continue;
            }
            if uninformative(ct) {
                unknown += 1;
                continue;
            }
            if cmp_go_ty(ct, env, cur_mod, params) != tg {
                return None; // definite contradiction
            }
        }
        Some(unknown)
    };

    let viable: Vec<(&String, usize)> = candidates
        .iter()
        .filter_map(|c| fit(c).map(|u| (c, u)))
        .collect();

    // A determined match — every field confirmed — wins outright.
    if let Some((c, _)) = viable.iter().find(|(_, u)| *u == 0) {
        return Some(c);
    }
    // Otherwise only partially-determined survivors remain. One is the ordinary
    // structural→nominal case; several are indistinguishable and must not be
    // guessed between.
    match viable.as_slice() {
        [(c, _)] => Some(c),
        // Several survivors that are the SAME Sky type: two modules each
        // declaring `type alias Wiring model = { restore : String -> Maybe
        // model, persist : model -> String }`. Sky record aliases are
        // structural, so these are one type, and their Go structs have one
        // shape. Refusing them left an under-determined literal (a record of
        // functions whose param is still a variable) as an anonymous struct,
        // while a record DECLARATION naming the alias resolved to the first
        // candidate (`Lib_Wiring_R[T1]`): `rt.Just[struct{…}]` then went into
        // a `rt.SkyMaybe[Lib_Wiring_R[any]]` field and `go build` failed
        // (v0.29.6). Take the first, as the determined-tie rule above does.
        [(c, _), rest @ ..] if rest.iter().all(|(o, _)| same_record_alias(c, o, env)) => Some(c),
        _ => None,
    }
}

/// Whether the parameterised record aliases `a` and `b` declare the same
/// record: the same number of type parameters and, after renaming `b`'s parameters to `a`'s
/// positionally, the same field types.
fn same_record_alias(a: &str, b: &str, env: &TypeEnv) -> bool {
    let (Some(ta), Some(tb)) = (env.record_templates.get(a), env.record_templates.get(b)) else {
        return false;
    };
    let pa = env.record_params.get(a).cloned().unwrap_or_default();
    let pb = env.record_params.get(b).cloned().unwrap_or_default();
    // Only PARAMETERISED twins. A non-parameterised record that reaches here
    // has fields the checker left unsolved (`any` from a decoder), and its
    // structural form is cheaper than narrowing each field into a nominal the
    // program never names (`Std.Ai.Provider` vs `Std.Ai.Eval`, coerce-floor).
    if pa.is_empty() || pa.len() != pb.len() || ta.len() != tb.len() {
        return false;
    }
    let rename: HashMap<&Name, &Name> = pb.iter().zip(pa.iter()).collect();
    ta.iter().all(|(n, t)| {
        tb.iter()
            .find(|(m, _)| m == n)
            .is_some_and(|(_, u)| *t == rename_vars(u, &rename))
    })
}

/// `t` with each type variable in `rename` replaced by its target.
fn rename_vars(t: &Ty, rename: &HashMap<&Name, &Name>) -> Ty {
    base::ensure_stack(|| match t {
        Ty::Var(n) => Ty::Var(
            rename
                .get(n)
                .map(|m| (*m).clone())
                .unwrap_or_else(|| n.clone()),
        ),
        Ty::Fun(a, b) => Ty::Fun(
            Box::new(rename_vars(a, rename)),
            Box::new(rename_vars(b, rename)),
        ),
        Ty::App(n, xs) => Ty::App(
            n.clone(),
            xs.iter().map(|x| rename_vars(x, rename)).collect(),
        ),
        Ty::Record(fs, ext) => Ty::Record(
            fs.iter()
                .map(|(n, x)| (n.clone(), rename_vars(x, rename)))
                .collect(),
            ext.clone(),
        ),
        Ty::Tuple(xs) => Ty::Tuple(xs.iter().map(|x| rename_vars(x, rename)).collect()),
        Ty::Unit => Ty::Unit,
        Ty::Error => Ty::Error,
    })
}

fn instantiate_structural(
    go_name: &str,
    rec_fields: &[(Name, Ty)],
    env: &TypeEnv,
    cur_mod: Option<&str>,
    params: &HashMap<Name, GoTy>,
) -> Option<GoTy> {
    let param_vars = env.record_params.get(go_name)?;
    if param_vars.is_empty() {
        return None;
    }
    let templates = env.record_templates.get(go_name)?;
    // field name → concrete inferred type
    let concrete: HashMap<&str, &Ty> = rec_fields.iter().map(|(n, t)| (n.as_str(), t)).collect();
    let mut bound: HashMap<Name, Ty> = HashMap::new();
    for (fname, tmpl) in templates {
        if let Some(ct) = concrete.get(fname.as_str()) {
            unify_param(tmpl, ct, param_vars, &mut bound);
        }
    }
    let mut args = Vec::with_capacity(param_vars.len());
    for pv in param_vars {
        match bound.get(pv) {
            Some(bt) => args.push(go_ty(bt, env, cur_mod, params)),
            // A param the templates USE but no concrete field bound: the field
            // that mentions it is itself under-determined (an unsolved var where
            // the template has `String -> Maybe model`), because the lowerer's
            // typed table is not annotation-seeded. The candidate already
            // survived `select_record_candidate`, so nothing CONTRADICTS the
            // alias; the param is simply unknown, which is exactly what a
            // `Ty::Var` erases to everywhere else (`any`). Giving up here built a
            // record of functions as an anonymous `struct{ F any; … }` while
            // every slot expecting it is `Alias_R[any]`: `sky check` passed and
            // `go build` failed inside `rt.Just[Alias_R[any]](…)` (v0.29.6), and
            // every other slot paid a reflective `rt.Coerce` back into the alias.
            None if templates.iter().any(|(_, t)| ty_mentions_var(t, pv)) => args.push(GoTy::Any),
            // A phantom param (no field mentions it): nothing fixes it, so keep
            // the structural form rather than invent an instantiation.
            None => return None,
        }
    }
    Some(GoTy::Named(go_name.to_string(), args))
}

/// Does the alias field template `t` mention the type variable `v`?
fn ty_mentions_var(t: &Ty, v: &Name) -> bool {
    base::ensure_stack(|| match t {
        Ty::Var(n) => n == v,
        Ty::App(_, xs) | Ty::Tuple(xs) => xs.iter().any(|x| ty_mentions_var(x, v)),
        Ty::Fun(a, b) => ty_mentions_var(a, v) || ty_mentions_var(b, v),
        Ty::Record(fs, _) => fs.iter().any(|(_, x)| ty_mentions_var(x, v)),
        Ty::Unit | Ty::Error => false,
    })
}

/// Structural unification of an alias field TEMPLATE against the concrete
/// inferred field type, binding any template `Ty::Var` that is one of the
/// alias's type params. First binding wins (deterministic).
fn unify_param(tmpl: &Ty, concrete: &Ty, param_vars: &[Name], bound: &mut HashMap<Name, Ty>) {
    // One level per level of the tree it walks: grow the stack on demand.
    base::ensure_stack(|| match (tmpl, concrete) {
        (Ty::Var(v), c) if param_vars.contains(v) => {
            bound.entry(v.clone()).or_insert_with(|| c.clone());
        }
        (Ty::App(_, ta), Ty::App(_, ca)) => {
            for (a, b) in ta.iter().zip(ca.iter()) {
                unify_param(a, b, param_vars, bound);
            }
        }
        (Ty::Fun(a1, b1), Ty::Fun(a2, b2)) => {
            unify_param(a1, a2, param_vars, bound);
            unify_param(b1, b2, param_vars, bound);
        }
        (Ty::Tuple(xs), Ty::Tuple(ys)) => {
            for (a, b) in xs.iter().zip(ys.iter()) {
                unify_param(a, b, param_vars, bound);
            }
        }
        (Ty::Record(fs1, _), Ty::Record(fs2, _)) => {
            let m: HashMap<&str, &Ty> = fs2.iter().map(|(n, t)| (n.as_str(), t)).collect();
            for (n, t) in fs1 {
                if let Some(c) = m.get(n.as_str()) {
                    unify_param(t, c, param_vars, bound);
                }
            }
        }
        _ => {}
    })
}

fn app_to_go(
    name: &str,
    args: &[Ty],
    env: &TypeEnv,
    cur_mod: Option<&str>,
    params: &HashMap<Name, GoTy>,
) -> GoTy {
    app_to_go_with(
        name,
        args.len(),
        &mut |i| go_ty(&args[i], env, cur_mod, params),
        env,
        cur_mod,
    )
}

/// [`app_to_go`] over an application of `n_args` arguments whose Go types
/// `go_arg(i)` yields on demand. The arguments are only ever lowered, never
/// inspected, so the same decision serves an owned `Ty` and a table node
/// ([`sky_ty_ref_to_go_in`]).
fn app_to_go_with(
    name: &str,
    n_args: usize,
    go_arg: &mut dyn FnMut(usize) -> GoTy,
    env: &TypeEnv,
    cur_mod: Option<&str>,
) -> GoTy {
    // KERNEL-OPAQUE HANDLES WIN OVER EVERY NOMINAL LOOKUP, qualified or not.
    //
    // These names denote a runtime handle (a `JsonDecoder`, a JSON `Value`, a
    // command queue), not a modelled Go struct, so their Go type is `any` NO
    // MATTER which module's declaration a name resolves to. That has to be
    // decided BEFORE the qualified fast path below, because `Std.Config` really
    // does declare `type Decoder a = Decoder` (`sky-stdlib/Std/Config.sky:54`)
    // — a phantom whose Go form is a single-variant iota enum, `= int`.
    //
    // Once the checker started module-qualifying unions, references to that
    // phantom arrived as `Std.Config.Decoder`, hit `nominal_by_module` here, and
    // resolved to `Std_Config_Decoder` — so a real kernel decoder handle was
    // narrowed with `rt.Coerce[Std_Config_Decoder]`, i.e. coerced to an `int`.
    // `apps/relay` (which imports `Std.Config` for its typed decoders) caught it
    // as a +15 widening on the `coerce-floor` gate. The bare-name arms further
    // down had always covered this; hoisting them closes the qualified hole too.
    //
    // A QUALIFIED name that a Sky module declares as a data-carrying union
    // (`Adt`) is not a kernel handle: it is that module's own type, and every
    // other site (a constructor, a pattern) already emits it as the module's
    // nominal. `Std.Xml.Decode` declares `type Decoder a = Decoder__Internal
    // (…)` (v0.29.0); erasing its annotation to `any` while its pattern
    // emitted `Std_Xml_Decode_Decoder` passed `sky check` and failed `go
    // build`. A phantom (`Std.Config.Decoder`, a nullary iota) keeps the
    // handle rule.
    if matches!(ty::nominal::base(name), "Decoder" | "Value" | "Cmd" | "Sub") {
        let declared_adt = name.rsplit_once('.').and_then(|(qual, tail)| {
            env.nominal_by_module
                .get(&(qual.to_string(), tail.to_string()))
                .filter(|n| n.kind == NominalKind::Adt && !n.opaque)
        });
        match declared_adt {
            Some(n) => return GoTy::Named(n.go_name.clone(), vec![]),
            None => return GoTy::Any,
        }
    }
    // A Go FFI type (`GoHttp.Client`, keyed `go@Net.Http.Client` by the
    // checker) is Go-opaque: the FFI boundary hands it over as `any`, the same
    // wildcard the checker gives a Go-opaque type in a pinned signature
    // (`ty::ffi_sig`). It never resolves to a Sky nominal: the bare-name path
    // below preferred the CURRENT module's same-named type, so an app's own
    // `Client` record became the Go slot's type and the Go value panicked at
    // `rt.Coerce` (v0.27.0).
    if ty::nominal::is_go_type(name) {
        return GoTy::Any;
    }
    // A qualified reference (`Counter.Msg`) carries its declaring module in the
    // name — resolve it to THAT module's nominal directly, bypassing the
    // `cur_mod` disambiguation (which would wrongly pick a same-module `Msg`).
    // Falls through to the bare final segment when the qualified name isn't a
    // known user nominal (kernel/FFI qualified types like `Json.Value`), so those
    // keep their existing bare-name resolution below.
    let bare = if let Some((qual, tail)) = name.rsplit_once('.') {
        if let Some(n) = env
            .nominal_by_module
            .get(&(qual.to_string(), tail.to_string()))
        {
            if n.opaque {
                return GoTy::Any;
            }
            // Parametric record alias referenced qualified (`Counter.Cfg Msg`):
            // propagate the type args (see the bare-name path below).
            if n.kind == NominalKind::Record && n.type_arity > 0 && n.type_arity == n_args {
                return GoTy::Named(n.go_name.clone(), (0..n_args).map(&mut *go_arg).collect());
            }
            return GoTy::Named(n.go_name.clone(), vec![]);
        }
        tail
    } else {
        name
    };
    match (bare, n_args) {
        ("Int", 0) => GoTy::Bare(Prim::Int),
        ("Float", 0) => GoTy::Bare(Prim::Float),
        ("String", 0) => GoTy::Bare(Prim::Str),
        ("Bool", 0) => GoTy::Bare(Prim::Bool),
        ("Char", 0) => GoTy::Bare(Prim::Rune),
        ("Bytes", 0) => GoTy::Bare(Prim::Bytes),
        // numeric-flex default → int (Sky's `number` defaults to Int).
        ("number", 0) => GoTy::Bare(Prim::Int),
        ("comparable" | "appendable" | "compappend", 0) => GoTy::Any,
        ("List", 1) => GoTy::Slice(Box::new(go_arg(0))),
        ("Maybe", 1) => GoTy::Named("rt.SkyMaybe".into(), vec![go_arg(0)]),
        ("Result", 2) => {
            let a = go_arg(0);
            GoTy::Named("rt.SkyResult".into(), vec![a, go_arg(1)])
        }
        ("Task", 2) => {
            let a = go_arg(0);
            GoTy::Named("rt.SkyTask".into(), vec![a, go_arg(1)])
        }
        // A Sky `Dict k v` is ALWAYS the runtime's persistent `rt.SkyDict[V]`
        // (runtime-go/rt/dict_persistent.go), keyed by the runtime's encoded
        // string key (`rt.encodeDictKey`; an `Int`-keyed dict stores key
        // "\x01i0"). `GoTy::Map(Str, V)` keeps the key as `string` so every
        // dict-shaped match below reads the same; codegen renders it
        // `rt.SkyDict[V]`, and narrowing goes through `rt.AsMapT[V]`, which
        // returns one (O(1) for a `SkyDict[V]`). Rendering the key as `goty(k)`
        // would never match that runtime shape, so it stays pinned to `string`.
        ("Dict", 2) => {
            // The key is kept only for a declared type (`with_dict_keys`).
            let key = if KEEP_DICT_KEYS.with(|k| k.get()) {
                go_arg(0)
            } else {
                GoTy::Bare(Prim::Str)
            };
            GoTy::Map(Box::new(key), Box::new(go_arg(1)))
        }
        // A Sky `Set a` is the runtime's SkySet, held as `any`. A declared
        // type (`with_dict_keys`) keeps its element, so `Codec.auto` reads the
        // Set back (`ir::SET_DECLARED`); every other site gets `any`, below.
        // A bare `Set` is the kernel type unless a declaration of the program
        // answers the name (the `_` arm below decides it the same way).
        ("Set", 1)
            if KEEP_DICT_KEYS.with(|k| k.get())
                && (env.kernel_types.contains("Set") || !env.nominal.contains_key("Set")) =>
        {
            GoTy::Named(crate::ir::SET_DECLARED.into(), vec![go_arg(0)])
        }
        // `Cmd` / `Sub` / `Decoder` / `Value` are handled by the kernel-opaque
        // pre-check at the top of this function, which fires for the qualified
        // form as well. Kept unreachable-but-listed would be a lie; they are
        // simply gone from this table. See that pre-check for the reasoning.
        _ => {
            // Prefer the current module's own declaration of `name` when it has
            // one (disambiguates a `Msg`/`Model` declared in several modules);
            // fall back to the flat map otherwise.
            //
            // EXCEPT a bare KERNEL-IMPLICIT type name (`Route`, `Session`,
            // `Response`, `Handler`, … — hir::KERNEL_IMPLICIT_TYPES). Such a name,
            // arriving here bare, is a FOREIGN kernel handle, never the CURRENT
            // module's same-named LOCAL type (a local reference is rewritten to
            // its qualified key upstream and takes the qualified fast-path). The
            // cur_mod preference would wrongly capture that local, binding a
            // kernel handle (e.g. `rt.liveRoute`) to the local nominal and
            // mis-narrowing it at runtime — the cross-module collision class. For
            // a kernel-implicit name use ONLY the flat map: it resolves a DECLARED
            // same-named type correctly (`Sky.Core.Error.Error`) and finds nothing
            // for a truly-undeclared one, which erases to `any` below — exactly
            // right for an opaque kernel handle.
            // A bare KERNEL type (`Set`, which no stdlib module declares) is
            // the kernel handle in every module. The checker writes a project
            // type as its qualified key or as its record, so a bare kernel
            // name never denotes the project's same-named alias or union: a
            // `type alias Set = { zz : Int }` took `Set.fromList`'s value and
            // the build panicked with `CoerceFailure ... rt.SkySet`.
            let nominal = if env.kernel_types.contains(bare) {
                None
            } else if KERNEL_IMPLICIT_TYPES.contains(&bare) {
                env.nominal.get(bare)
            } else {
                cur_mod
                    .and_then(|m| {
                        env.nominal_by_module
                            .get(&(m.to_string(), bare.to_string()))
                    })
                    .or_else(|| env.nominal.get(bare))
            };
            if let Some(n) = nominal {
                // Phantom opaque-handle types (`Route`/`Server`/`Cookie`):
                // the runtime value is a kernel struct handle, not the `int`
                // the placeholder decl aliases. Resolve to `any` so lists of
                // them emit `[]any` and FFI-return elements aren't coerced to
                // `int` (which panics at runtime).
                if n.opaque {
                    return GoTy::Any;
                }
                // A PARAMETRIC record alias (`type alias Cfg msg = { … }`) is
                // emitted as a Go generic struct `Cfg_R[T1, …]` (Phase 2 of the
                // typed-Go ceiling), so an application `Cfg Msg` must propagate
                // its type args → `Cfg_R[Msg]`. The decl + ctor + every use site
                // share `sky_ty_to_go_params`, so the instantiations agree. A
                // floor arg (FFI-return / type-var) lowers to `any` here, giving
                // the correct partial `Cfg_R[any]`. Guard on an exact arity
                // match; a mismatch (shouldn't happen for a well-typed program)
                // falls through to the erased bare name.
                if n.kind == NominalKind::Record && n.type_arity > 0 && n.type_arity == n_args {
                    return GoTy::Named(n.go_name.clone(), (0..n_args).map(&mut *go_arg).collect());
                }
                // Other user nominal types stay NON-generic in the M4 runtime
                // representation: sealed ADT → `rt.SkyADT` bag (`Fields []any`),
                // iota enum → `int`, non-parametric record → a plain struct. A
                // parametric ADT application (`ShouldRetry msg` / `Event msg`)
                // renders as the bare Go name — its payloads flow as `any` (the
                // generic-erase floor, doc 07 §6 class 8); the arg types'
                // reachability is driven by the variant use sites in
                // `emit_type_decl`, so dropping them here is safe.
                // ADT/non-parametric args intentionally erased: `go_arg` unused.
                GoTy::Named(n.go_name.clone(), vec![])
            } else {
                // Unknown nominal (FFI type, unmodelled) → erase to any.
                GoTy::Any
            }
        }
    }
}

fn cap(s: &str) -> String {
    let mut cs = s.chars();
    match cs.next() {
        Some(c) => c.to_uppercase().collect::<String>() + cs.as_str(),
        None => String::new(),
    }
}
