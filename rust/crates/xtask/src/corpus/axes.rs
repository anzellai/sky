//! The axis space — mined from this repository's actual defect history.
//!
//! Every shipped defect listed in `.claude/AUTONOMOUS_GOAL.md` was ordinary
//! usage in a combination nobody had tried: the simple case compiles clean, one
//! axis changes, and it breaks. So the axes are not invented taxonomy — each one
//! is the dimension along which a real bug moved.
//!
//! | Axis | Introduced by | Values |
//! |---|---|---|
//! | `position` | #166 — record update inside a tuple dropped un-updated fields | where the expression sits |
//! | `carrier` | #171 — row-poly record update through `foldl`/`foldr` | the higher-order context it is reached through |
//! | `erasure` | #170/#172 — destructure on an *erased* subject | how the subject's type is erased |
//! | `nesting` | #173 — `Dict k (List Record)` | type constructor nesting |
//! | `import_shape` | #164 — same-named alias / import-alias collision | how a name enters scope |
//! | `collision` | `goty.rs` record-fieldset collision | same field NAMES, different field TYPES |
//! | `annotation` | #166's annotated-vs-unannotated split | whether the signature is written |
//! | `row` | #171 — closed vs open (row-polymorphic) records | record openness |
//! | `alias_names` / `ctor_use` | v0.27.10 — two modules' `type alias Reply`, the wrong constructor | whether two record aliases share a name, and how the constructor is used |
//! | `anon_role` / `acc_pos` / `step_site` / `anon_depth` / `list_import` | v0.27.14 — a fold's anonymous-record accumulator narrowed to the element's named record | which fold param is the anonymous record, where the accumulator sits, how the step is written, how deep the record is, and how `List` is imported |
//! | `ga_slot` / `ga_params` / `ga_site` | v0.27.16 — `Just (act "Edit" Noop)` with a generic record-alias constructor failed `go build` | which slot the call lands in, how many type parameters the alias has, and whether the call is let-bound first |
//!
//! A **stratum** is a named subset of the space that gets FULL cross, because
//! history says that triple produces bugs. Everything else is covered by a
//! pairwise covering array (`pairwise.rs`), because exhaustive cross over the
//! whole space is ~42,000 cases of mostly-redundant work.

use std::collections::BTreeMap;
use std::fmt;

/// One axis: a name and its closed value set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Axis {
    pub name: &'static str,
    pub values: &'static [&'static str],
}

impl Axis {
    pub const fn new(name: &'static str, values: &'static [&'static str]) -> Axis {
        Axis { name, values }
    }
}

// ---------------------------------------------------------------------------
// The axes
// ---------------------------------------------------------------------------

/// Where the expression under test sits. #166 moved along exactly this axis:
/// `{ r | a = 7 }` was correct bare and dropped fields inside a tuple.
pub const POSITION: Axis = Axis::new(
    "position",
    &[
        "bare",
        "in_tuple",
        "in_list",
        "in_record_field",
        "in_lambda",
        "in_let",
    ],
);

/// The higher-order context the expression is reached through. #171 moved along
/// this axis: correct directly, dropped fields through `foldl`/`foldr`.
pub const CARRIER: Axis = Axis::new("carrier", &["direct", "via_foldl", "via_foldr", "via_map"]);

/// Whether the enclosing definition carries a type annotation. #166's fix landed
/// for annotated params first; the unannotated edge is where it lingered.
pub const ANNOTATION: Axis = Axis::new("annotation", &["annotated", "unannotated"]);

/// Record openness. #171 was specifically a ROW-POLYMORPHIC update.
pub const ROW: Axis = Axis::new("row", &["closed", "open_subset"]);

/// How the subject's type is erased before it is destructured. #170/#172 moved
/// along this axis — the same destructure is fine on a typed subject and breaks
/// on an `any`-typed one.
pub const ERASURE: Axis = Axis::new(
    "erasure",
    &[
        "direct",
        "via_foldr",
        "via_let",
        "via_fst_snd",
        "via_tuple_destructure",
    ],
);

/// Type-constructor nesting. #173 was three defects in `Dict k (List Record)`.
pub const OUTER: Axis = Axis::new("outer", &["dict", "list", "maybe", "result"]);
pub const INNER: Axis = Axis::new("inner", &["none", "list", "maybe"]);
pub const ELEM: Axis = Axis::new("elem", &["int", "string", "record"]);

/// How a name enters scope. #164 was an import-alias collision — and the
/// qualifier heuristic that "fixed" it regressed a real app because the alias
/// was not the last path segment.
pub const IMPORT_SHAPE: Axis = Axis::new(
    "import_shape",
    &[
        "plain",
        "aliased",
        "alias_not_last_segment",
        "exposing_list",
        "exposing_all",
    ],
);

/// Name-collision shape. The `goty.rs` fieldset collision needed REAL stdlib
/// names in scope, which is why the generator draws from the real symbol table.
pub const COLLISION: Axis = Axis::new(
    "collision",
    &["none", "same_names_diff_types", "subset", "shadows_stdlib"],
);

/// **How the record is CONSTRUCTED.**
///
/// Added after a probe found a live `CoerceFailure` this corpus had missed. The
/// original `fieldset_collision` stratum built its records as inline literals in
/// a `let`, and every case passed. Building the *same* record inside an
/// annotated constructor function — `mk : String -> String -> Kv` — panics at
/// runtime while `sky build` reports "Types OK".
///
/// The axis exists because the defect lives in the CONSTRUCTION SITE, not in the
/// read: the constructor's parameters are coerced to the colliding nominal
/// type's field types. An inline literal carries its types with it and never
/// takes that path.
///
/// This is the mandate's thesis demonstrated on itself — "the simple case
/// compiles clean, one axis changes, and it breaks" — including the part where
/// the axis nobody thought of is the one that finds the bug.
pub const CONSTRUCTION: Axis = Axis::new("construction", &["inline", "via_ctor_fn"]);

/// Which record the case's fieldset collides WITH.
///
/// v2 §3.1: *"a generated hostile module graph that collides against fictional
/// stdlib names cannot reproduce #164 or the fieldset collision, both of which
/// required real stdlib names in scope."* That was right, and the first cut of
/// this generator ignored it — colliding two LOCAL aliases against each other
/// found nothing, while colliding against the real
/// `Std.Analytics.EventProp = { key : String, value : PropValue }` reproduces a
/// live runtime panic.
///
/// `stdlib_eventprop` is not an invented name: it is the field-name set of a
/// record that is in scope in every compilation, taken from the real stdlib.
pub const COLLIDER: Axis = Axis::new("collider", &["local", "stdlib_eventprop"]);

// ---------------------------------------------------------------------------
// Family S axes (v2 §3.1)
// ---------------------------------------------------------------------------

/// **Which stdlib module** the case exercises.
///
/// Not a taxonomy: each value is a real module under `sky-stdlib/`, and
/// `stdlib::SURFACES` is checked against the filesystem by
/// `stdlib::tests::every_surface_names_a_real_stdlib_module`. Before Family S
/// the entire Layer-1 corpus imported two modules; this axis is the mechanism
/// by which "the standard library" becomes something the corpus can be said to
/// cover at all.
pub const SURFACE: Axis = Axis::new(
    "surface",
    &[
        "string",
        "list",
        "dict",
        "set",
        "maybe",
        "result",
        "char",
        "encoding",
        "crypto",
        "math",
        "basics",
        "tostring",
        "path",
        "error",
        "decimal",
        "money",
        "csv",
        "regex",
        "json",
        "bytes",
        "jwt",
        "codec",
        "markdown",
        "compression",
        "secret",
        "origin",
        "image",
        "tuple",
        "array",
        "sign",
        "kx",
        "hybrid",
        "kdf",
        "noise",
        "cpace",
        "qr",
        "process",
        "watch",
        "sync",
        "ailocal",
        "aifailure",
        "aieval",
        "aistore",
        "airegistry",
        "aitrain",
        "aiserve",
        "aigooglecloud",
        "aidevice",
        "aiscrub",
        "aidataset",
        "aisynthetic",
        "aipipeline",
        "canvas",
        "terminal",
        "xml",
        "zip",
        "office",
        "imagecanvas",
        "deadline",
        "breaker",
        "i18n",
        "audit",
        "totp",
        "passkey",
    ],
);

/// **The edge class of the input.**
///
/// The mandate's *"many use cases"*, made mechanical. `nominal` is the happy
/// path that always worked — it is the axis's NEUTRAL value, and the baseline
/// the witness gate builds each case against. The other four are where surfaces
/// break: the empty collection / string, the identity or clamp boundary, a
/// multi-byte code point where the type is `String`, and the failure branch of
/// anything returning `Result` / `Maybe`.
///
/// Not every surface has a case in every class — there is no unicode edge for
/// `Sky.Core.Math`. Those points are dropped by [`admissible`] rather than
/// padded, so the manifest counts cases that assert something.
pub const EDGE: Axis = Axis::new(
    "edge",
    &["nominal", "empty", "boundary", "unicode", "failure"],
);

/// **The KEY TYPE of the `Dict` under test** (anzellai/sky#174).
///
/// A `Dict k v` is a Go `map[string]V`, so every key is stringified on the way
/// in. The lookup-shaped operations stringify the probe too and therefore agree
/// for ANY key type; only the iteration-shaped ones let a key leave the runtime
/// again. That makes the key type an axis of BEHAVIOUR, and the `surface` axis
/// — which has one value, `dict` — cannot cross it.
///
/// `string` is the neutral: a `String` key decodes to itself and sorts
/// lexically, i.e. byte-for-byte what a `map[string]V` always did. That is
/// exactly why every `String`-keyed assertion in `dict_battery` passed straight
/// through #174.
///
/// The five values are the five kinds `rt.decodeTaggedDictKey` can decode.
/// Composite keys (tuple / list / record / ADT) are absent because `%v` is not
/// injective for them — they are a REJECTION (`[E2008]`), and the reject matrix
/// owns that case.
pub const DICT_KEY: Axis = Axis::new("dict_key", &["string", "int", "float", "char", "bool"]);

/// **How the `Dict` operation is REACHED.**
///
/// The third axis, and the one that was still broken after the first #174 fix.
/// That fix recovered the key type from OUTSIDE the key through two STATIC
/// channels — the compiler's call-site routing and the callback's declared
/// first parameter. A key-polymorphic helper (`f : Dict k v -> …`) has neither:
/// the lowering erases `k` to `any`, so there is nothing to route on and nothing
/// to sniff, and `Dict.keys` through one still panicked. It took a second fix
/// (a self-describing kind tag on the key itself) to close it.
///
/// So `direct` and `poly_helper` were repaired by different mechanisms on
/// different days, and a corpus that only ever calls `Dict.keys` directly would
/// have read green in between. `poly_value` adds the second hop and the
/// first-class-value application, the two shapes the fix's own commit message
/// records that neither dictionary-passing nor monomorphisation would close.
pub const DICT_ACCESS: Axis = Axis::new("dict_access", &["direct", "poly_helper", "poly_value"]);

/// **What competes with the imported name.**
///
/// The replacement for the older `import_shape` stratum's `collision` axis,
/// which `witness.rs` records as **inert**: its non-`none` values add a local
/// binding that collides with nothing, so no case ever creates the conflict
/// #164 was about. These values do collide, and against REAL stdlib names:
///
/// * `none` — the imported symbol, uncontested.
/// * `local_shadow` — a local top-level definition with the same bare name.
///   The qualified read must still reach the module.
/// * `cross_stdlib` — two real stdlib modules that both export `length`
///   (`Sky.Core.String` and `Sky.Core.List`), both in scope.
/// * `ambiguous_exposing_all` — two modules that both `exposing (..)` the SAME
///   name at the SAME type, referenced unqualified. **This one is a live
///   defect**, found by this stratum: the program compiles clean and the value
///   it computes depends on IMPORT ORDER. See `gen::blocked_reason`.
pub const SHADOW: Axis = Axis::new(
    "shadow",
    &[
        "none",
        "local_shadow",
        "cross_stdlib",
        "ambiguous_exposing_all",
    ],
);

// ---------------------------------------------------------------------------
// v0.27.0 downstream round-3 axes: four "type-checks, then `go build` or the
// checker fails" defects a downstream project found. Each axis is the
// dimension its defect moved along.
// ---------------------------------------------------------------------------

/// **Where an `as` binding sits around a nested constructor pattern.** The
/// Sky.Spa split writes a server arm as `DoOpen ((Ok req) as spaArg0_)`: the
/// plain form built, the `as` form read `.Tag` off the erased payload (`go
/// build`: `_subj.Fields[0].Tag undefined (type any …)`).
pub const AS_BINDER: Axis = Axis::new("as_binder", &["plain", "as_inner", "as_outer"]);

/// **What the nested pattern matches** inside the union's payload.
pub const NESTED_PAYLOAD: Axis = Axis::new("nested_payload", &["result", "maybe", "adt", "tuple"]);

/// **How the union is represented.** `bag` adds a constructor whose field type
/// names a type two stdlib modules both define (`Kx.SecretKey` /
/// `Sign.SecretKey`; `adt_equality` uses `Kx.PublicKey` / `Sign.PublicKey`,
/// because `==` refuses a type that can hold a secret key, E2018), which keeps
/// the union on the `rt.SkyADT` bag with `any` payload fields; `sealed` has
/// only unambiguous field types. The defect needed the bag.
pub const UNION_REP: Axis = Axis::new("union_rep", &["bag", "sealed"]);

/// **Which two constructor values `==` compares** (v0.27.7). With
/// `type T = A | B | C Int | D Int` sealed, `A == B` was True: the runtime
/// compared the two field-less variant structs field by field and never looked
/// at the constructor, and `C 1 == D 1` was True for the same reason.
pub const EQ_PAIR: Axis = Axis::new(
    "eq_pair",
    &[
        "nullary_diff",
        "nullary_same",
        "fields_same",
        "fields_diff_payload",
        "fields_diff_ctor",
        "nullary_vs_fields",
    ],
);

/// **Where the two compared values sit** (v0.27.7): the constructor must be
/// compared at any depth, not only at the top.
pub const EQ_CARRIER: Axis = Axis::new(
    "eq_carrier",
    &["bare", "in_record", "in_list", "in_maybe", "in_tuple"],
);

/// **Whether two modules' record aliases share a name** (v0.27.10). Two
/// modules each declaring `type alias Reply` (different fields) type-checked,
/// but every use of `Reply` as a constructor in one module built the OTHER
/// module's record: the lowering found a record-alias constructor by its bare
/// name, in a last-writer-wins table. `distinct` (the second alias has another
/// name) is the shape that always worked.
pub const ALIAS_NAMES: Axis = Axis::new("alias_names", &["distinct", "same"]);

/// **How the record-alias constructor is used** (v0.27.10): applied in full,
/// or passed as a value (`Decode.map2 Reply …`, the reported shape).
pub const CTOR_USE: Axis = Axis::new("ctor_use", &["applied", "value"]);

/// **Which param of a two-param fold step is the ANONYMOUS record**
/// (v0.27.14). A list combinator closure pins the param at the list element to
/// the list's own Go element type. The pin went to the first `struct{…}` param
/// whatever its position, so with a list of NAMED records (`it : Item`, not a
/// `struct{…}`) and an anonymous accumulator, the ACCUMULATOR was narrowed to
/// `Item`: `sky check` passed and `go build` failed on the accumulator's own
/// fields. `elem` (the element is the anonymous record, the accumulator a named
/// one) is the shape that always worked.
pub const ANON_ROLE: Axis = Axis::new("anon_role", &["acc", "elem"]);

/// **Where the accumulator sits in the step** (v0.27.14): `second` is
/// `List.foldl (\it acc -> …)`, `first` a local fold `(b -> a -> b)` written
/// `\acc it -> …`.
pub const ACC_POS: Axis = Axis::new("acc_pos", &["first", "second"]);

/// **How the step function reaches the fold** (v0.27.14): a lambda written at
/// the call (the reported shape), or a let-bound lambda passed by name.
pub const STEP_SITE: Axis = Axis::new("step_site", &["inline", "let_bound"]);

/// **How deep the anonymous record is** (v0.27.14): flat, or holding a nested
/// anonymous record that the step reads and rebuilds.
pub const ANON_DEPTH: Axis = Axis::new("anon_depth", &["flat", "nested"]);

/// **How `List` reaches the module** (v0.27.14): through the Prelude's
/// autoload, or an explicit `import Sky.Core.List as List`. The two lower
/// `List.foldl` differently (the kernel entry against the stdlib's own Sky
/// definition), and only the explicit import reached the faulty pin in the
/// reported program.
pub const LIST_IMPORT: Axis = Axis::new("list_import", &["autoloaded", "explicit"]);

/// **Which slot a call to a generic record-alias constructor lands in**
/// (v0.27.16). A polymorphic def returning a parametric record alias (`act :
/// String -> msg -> Act msg`) has an erased Go return, `Act_R[any]`, because a
/// def's type variables erase (doc 14 R12), while the slot is monomorphised from
/// the checked type, `Act_R[Sig]`. `just` / `ok` / `err` lowered their argument
/// at `any` and never narrowed it: `sky check` passed and `go build` failed.
/// `list` is the shape that always built; the rest are its neighbours (a user
/// ADT with a type parameter, a tuple, a record field, a function argument).
pub const GA_SLOT: Axis = Axis::new(
    "ga_slot",
    &["just", "ok", "err", "adt", "tuple", "field", "arg", "list"],
);

/// **How many type parameters the alias has** (v0.27.16): `one` is `Act msg =
/// { label : String, onPress : msg }`, `two` is `Duo a b = { first : a, second
/// : b }`, instantiated at two different types.
pub const GA_PARAMS: Axis = Axis::new("ga_params", &["one", "two"]);

/// **Where the call is written** (v0.27.16): `inline` at the slot (the reported
/// shape), or bound by an unannotated `let` first and passed by name.
pub const GA_SITE: Axis = Axis::new("ga_site", &["inline", "let_bound"]);

/// **How many local functions of one `let` call each other** (v0.29.0). A
/// SELF-recursive local always built (`var f T; f = func…`, #162); two
/// functions that call each other type-checked, then failed `go build` with
/// `undefined: piece_6`: the first closure named the second before its `:=`.
pub const LETREC_GROUP: Axis = Axis::new("letrec_group", &["self", "two", "three"]);

/// **A plain binding beside the recursive group.** `before`: a value the group
/// reads, written AFTER the group in source; `after`: a value that calls the
/// group, written BEFORE it. Each is a forward reference the emission order
/// must resolve around the group.
pub const LETREC_DEP: Axis = Axis::new("letrec_dep", &["none", "before", "after"]);

/// **Where the recursive `let` sits.** `tail_loop` is the `else` branch of a
/// tail-recursive function, whose `let` takes the TCO path (`lower_tail_stmts`).
pub const LETREC_SITE: Axis = Axis::new(
    "letrec_site",
    &["in_def", "in_case_branch", "in_lambda", "tail_loop"],
);

/// **Where a `let`-bound tail loop sits** (v0.34.4). A local function whose
/// every self-call is a saturated tail call is a `for {}` loop, as a top-level
/// one is. Before v0.34.4 it was one Go call (and one `rt.RecGuard`) per
/// step, so a few million steps ended in RecursionLimit. `in_def`: the `let`
/// of a top-level def; `nested`: inside another local function; `in_lambda`:
/// inside a lambda; `tail_loop`: the `else` of a top-level tail loop, whose
/// own params the local loop reads.
pub const LTL_SITE: Axis = Axis::new("ltl_site", &["in_def", "nested", "in_lambda", "tail_loop"]);

/// **What the local loop reads from outside it** (v0.34.4). `outer`: the base
/// case adds a parameter of the enclosing function, which the closure
/// captures (a frozen copy when the enclosing function is itself a loop).
pub const LTL_CAPTURE: Axis = Axis::new("ltl_capture", &["none", "outer"]);

/// **Whether the functions carry annotations** (v0.34.4). `bare` leaves the
/// numbers generic, so the local loop takes numeric evidence parameters that
/// each tail jump reassigns.
pub const LTL_ANNOT: Axis = Axis::new("ltl_annot", &["annotated", "bare"]);

/// **Which slot a record literal of FUNCTIONS lands in** (v0.29.6). The
/// literal builds a parametric record alias whose fields are functions
/// (`Wiring model = { restore : String -> Maybe model, persist : model ->
/// String }`). Inside a record update (`{ cfg | wiring = Just { restore = r,
/// persist = p } }`) the literal was built as the all-`any` struct
/// `struct{ Persist any; Restore any }` and handed to `rt.Just[Main_Wiring_R[any]]`:
/// `sky check` passed and `go build` failed. The other slots are its
/// neighbours: the other builtin containers, a user ADT, a tuple, a record
/// field, a list literal and a cons.
pub const GFR_SLOT: Axis = Axis::new(
    "gfr_slot",
    &["just", "ok", "err", "adt", "tuple", "field", "list", "cons"],
);

/// **Where the literal is written** (v0.29.6): `poly_def` is the body of a
/// polymorphic def returning the slot (`model` is a type variable),
/// `poly_update` is a record update of a polymorphic holder (the reported
/// shape), `concrete` is a def at `Wiring Int`.
pub const GFR_SITE: Axis = Axis::new("gfr_site", &["poly_def", "poly_update", "concrete"]);

/// **Whether the def that builds the literal is annotated** (v0.29.6). The
/// lowerer's typed table is not seeded from annotations, so both forms reach
/// the lowering with different inferred types (doc 13 D3).
pub const GFR_ANNOT: Axis = Axis::new("gfr_annot", &["annotated", "unannotated"]);

/// **Which type a bind line chains** (v0.32.0, #342). A bind line `p <- e`
/// in a `let` block chooses its `andThen` from the type of `e`: the Task,
/// Result and Maybe heads are kernel-implicit (a fixed table), the JSON
/// `Decoder` is a declared opaque type whose module exposes `andThen`.
pub const LB_MONAD: Axis = Axis::new("lb_monad", &["task", "result", "maybe", "decoder"]);

/// **The pattern on the left of `<-`** (v0.32.0): a name, a tuple, a record
/// or `_`. Each is the parameter of the continuation lambda the bind line
/// becomes, so each lowers to a different destructure.
pub const LB_PATTERN: Axis = Axis::new("lb_pattern", &["name", "tuple", "record", "wild"]);

/// **Where the bind line sits among the lines of the block** (v0.32.0). The
/// line splits the block into segments: `first` leaves every `=` line in the
/// continuation, `middle` splits them, `last` makes the `in` body the whole
/// continuation.
pub const LB_POSITION: Axis = Axis::new("lb_position", &["first", "middle", "last"]);

/// **Whether the def that holds the block is annotated** (v0.32.0). The
/// `andThen` is chosen from the inferred type of `e`; the annotation is a
/// second source of that type (doc 13 D3).
pub const LB_ANNOT: Axis = Axis::new("lb_annot", &["annotated", "unannotated"]);

/// **How a Task-returning function reaches a `Task.andThen` chain.** A
/// parameter `f : Int -> Task Error ()` called in a middle link whose result
/// the next link ignores (`\_ -> …`) was typed `SkyTask[E, any]` by inference
/// while `f` returns `SkyTask[E, struct{}]`: `go build` rejected the return.
pub const TASK_CALLEE: Axis = Axis::new(
    "task_callee",
    &["param", "record_field", "let_fn", "lambda_arg"],
);

/// **Which slot the call lands in.** Each is a place a typed Task meets an
/// `any`-instantiated slot: a lambda's return, a list literal, an `onError`
/// receiver, an `if` branch.
pub const TASK_LINK: Axis = Axis::new(
    "task_link",
    &["middle", "in_sequence", "on_error", "in_branch"],
);

/// **The callee's Task result type.**
pub const TASK_RESULT: Axis = Axis::new("task_result", &["unit", "int"]);

/// **The shape of a let binding that is used polymorphically.** A function,
/// a lambda right-hand side, a closure over an outer value (the downstream
/// `field name decoder` helper) and a syntactic value (`[]`) are the four
/// forms let-generalisation covers.
pub const LET_BINDING: Axis = Axis::new("let_binding", &["function", "lambda", "closure", "value"]);

/// **How many types the binding is used at.** `one_type` is the form that
/// always type-checked (and must keep its typed emission); `two_types` was
/// rejected `[E2001]` before let-generalisation.
pub const LET_USES: Axis = Axis::new("let_uses", &["one_type", "two_types"]);

/// **Where the `let` sits.**
pub const LET_SITE: Axis = Axis::new("let_site", &["in_def", "in_case_branch", "in_lambda"]);

/// **How the module of a qualified value is named.** `Shape.origin.x` was
/// read as the undefined name `Shape.origin.x`. `last_segment` is the
/// auto-qualifier a non-aliased `import Std.App` binds (doc 05 §6: the last
/// path segment, never the full path).
pub const QUAL_PATH: Axis = Axis::new("qual_path", &["alias", "last_segment", "short_alias"]);

/// **Where the `Module.value.field` access is used.**
pub const QUAL_USE: Axis = Axis::new(
    "qual_use",
    &["arg", "operand", "pipeline", "in_lambda", "bool_field"],
);

// ---------------------------------------------------------------------------
// Assignments
// ---------------------------------------------------------------------------

/// A point in the axis space: axis name -> chosen value. `BTreeMap` so the
/// rendering (and therefore every generated id) is deterministic.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Assignment(pub BTreeMap<&'static str, &'static str>);

impl Assignment {
    pub fn new() -> Assignment {
        Assignment(BTreeMap::new())
    }

    pub fn with(mut self, axis: Axis, value: &'static str) -> Assignment {
        debug_assert!(
            axis.values.contains(&value),
            "value {value:?} is not in axis {:?}",
            axis.name
        );
        self.0.insert(axis.name, value);
        self
    }

    pub fn get(&self, axis: Axis) -> &'static str {
        self.0.get(axis.name).copied().unwrap_or_else(|| {
            panic!(
                "assignment has no value for axis {:?} (have: {:?})",
                axis.name,
                self.0.keys().collect::<Vec<_>>()
            )
        })
    }

    /// The **distance-1 neighbourhood**: every assignment differing from this one
    /// in exactly one axis. This is the mechanical definition of "the NEIGHBOURS
    /// of a past issue become cases too" — the mandate's rule, made computable.
    #[cfg(test)]
    pub fn neighbourhood(&self, axes: &[Axis]) -> Vec<Assignment> {
        let mut out = Vec::new();
        for axis in axes {
            if !self.0.contains_key(axis.name) {
                continue;
            }
            let current = self.get(*axis);
            for &v in axis.values {
                if v == current {
                    continue;
                }
                out.push(self.clone().with(*axis, v));
            }
        }
        out.sort();
        out.dedup();
        out
    }

    /// A stable, human-legible slug for the case id.
    pub fn slug(&self) -> String {
        self.0.values().copied().collect::<Vec<_>>().join("-")
    }
}

impl fmt::Display for Assignment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s: Vec<String> = self.0.iter().map(|(k, v)| format!("{k}={v}")).collect();
        write!(f, "{}", s.join(" "))
    }
}

// ---------------------------------------------------------------------------
// Strata
// ---------------------------------------------------------------------------

/// A named region of the axis space that gets FULL cross, because this
/// repository's history says this combination produces bugs.
///
/// `coordinate` is the issue the stratum was mined from. It is what makes the
/// distance-1 neighbourhood expansion meaningful: the pinned coordinate is the
/// bug's own axis assignment, and its neighbours are the combinations that were
/// never tried.
#[derive(Clone, Copy, Debug)]
pub struct Stratum {
    pub name: &'static str,
    pub axes: &'static [Axis],
    pub coordinate: Option<&'static str>,
    /// Forbidden from batching (v2 §3.2) — one compilation unit each.
    pub isolated: bool,
}

/// Every stratum. `isolated: true` marks the four families v2 §3.2 forbids from
/// batching, because their verdict depends on whole-compilation state:
/// `record_fieldsets` is built over the whole compilation
/// (`lower/src/lower.rs:246-266`) and the TEA-Model heuristic picks the first
/// `(Record, Cmd _)` candidate in `(module, name)` order (`:267-278`), which
/// `goty.rs:186-196` then resolves every strict-subset record to.
pub const STRATA: &[Stratum] = &[
    Stratum {
        name: "record_update",
        axes: &[POSITION, ANNOTATION, ROW, CARRIER],
        coordinate: Some("anzellai/sky#166"),
        isolated: false,
    },
    Stratum {
        name: "destructure",
        axes: &[ERASURE, POSITION],
        coordinate: Some("anzellai/sky#170"),
        isolated: false,
    },
    Stratum {
        name: "type_nesting",
        axes: &[OUTER, INNER, ELEM],
        coordinate: Some("anzellai/sky#173"),
        isolated: false,
    },
    Stratum {
        name: "import_shape",
        axes: &[IMPORT_SHAPE, COLLISION],
        coordinate: Some("anzellai/sky#164"),
        isolated: true,
    },
    Stratum {
        name: "fieldset_collision",
        axes: &[COLLISION, ERASURE],
        coordinate: Some("goty.rs record-fieldset collision"),
        isolated: true,
    },
    Stratum {
        name: "fieldset_ctor",
        axes: &[CONSTRUCTION, COLLIDER],
        coordinate: Some("goty.rs fieldset collision — construction site"),
        isolated: true,
    },
    // ---- Family S (v2 §3.1) ----------------------------------------------
    Stratum {
        name: "stdlib_edge",
        axes: &[SURFACE, EDGE],
        coordinate: Some("mandate: stdlib behaviour at its edge classes"),
        isolated: false,
    },
    Stratum {
        name: "stdlib_import",
        axes: &[IMPORT_SHAPE, SHADOW],
        // Same defect as `import_shape`, but colliding against REAL stdlib
        // names rather than the local ones that made that stratum's collision
        // axis inert.
        coordinate: Some("anzellai/sky#164 — against real stdlib names"),
        // v2 §3.2 family 3: whole-program name resolution IS the subject.
        isolated: true,
    },
    Stratum {
        name: "dict_key_crossing",
        axes: &[DICT_KEY, DICT_ACCESS],
        coordinate: Some("anzellai/sky#174 — key TYPE x iteration OPERATION"),
        // A plain single-module value case: nothing here depends on a
        // neighbour, so batching is safe and the `N_iso` ceiling is untouched.
        isolated: false,
    },
    // ---- v0.27.0 downstream round 3 --------------------------------------
    Stratum {
        name: "as_pattern_nesting",
        axes: &[AS_BINDER, NESTED_PAYLOAD, UNION_REP],
        coordinate: Some("v0.27.0 downstream: `as` over a nested ctor pattern"),
        isolated: false,
    },
    Stratum {
        name: "task_slot",
        axes: &[TASK_CALLEE, TASK_LINK, TASK_RESULT],
        coordinate: Some("v0.27.0 downstream: Task-returning param in an andThen chain"),
        isolated: false,
    },
    Stratum {
        name: "let_polymorphism",
        axes: &[LET_BINDING, LET_USES, LET_SITE],
        coordinate: Some("v0.27.0 downstream: let-bound function used at two types"),
        isolated: false,
    },
    Stratum {
        name: "qualified_field",
        axes: &[QUAL_PATH, QUAL_USE],
        coordinate: Some("v0.27.0 downstream: `Module.value.field`"),
        isolated: false,
    },
    // ---- v0.27.7 ------------------------------------------------------------
    Stratum {
        name: "adt_equality",
        axes: &[EQ_PAIR, EQ_CARRIER, UNION_REP],
        coordinate: Some("v0.27.7: `A == B` True for two nullary ctors of a sealed type"),
        isolated: false,
    },
    // ---- v0.27.10 -----------------------------------------------------------
    Stratum {
        name: "alias_ctor_collision",
        axes: &[ALIAS_NAMES, CTOR_USE],
        coordinate: Some("v0.27.10: same-named record-alias constructors across modules"),
        // Two modules declare the colliding name: the module graph IS the
        // subject (v2 §3.2 family 3), so it cannot share a compilation unit.
        isolated: true,
    },
    // ---- v0.27.14 -----------------------------------------------------------
    Stratum {
        name: "lambda_record_param",
        axes: &[ANON_ROLE, ACC_POS, STEP_SITE, ANON_DEPTH, LIST_IMPORT],
        coordinate: Some("v0.27.14: a fold's anonymous-record accumulator narrowed to the element"),
        // One module, one fold: nothing here depends on a neighbour.
        isolated: false,
    },
    // ---- v0.27.16 -----------------------------------------------------------
    Stratum {
        name: "generic_alias_slot",
        axes: &[GA_SLOT, GA_PARAMS, GA_SITE],
        coordinate: Some(
            "v0.27.16: `Just (act \"Edit\" Noop)` with `act : String -> msg -> Act msg`",
        ),
        // One module: the alias, its constructor and the slot are all local.
        isolated: false,
    },
    // ---- v0.29.0 ------------------------------------------------------------
    Stratum {
        name: "let_mutual_recursion",
        axes: &[LETREC_GROUP, LETREC_DEP, LETREC_SITE],
        coordinate: Some("v0.29.0: two local functions of one `let` that call each other"),
        // One module, one `let`: nothing here depends on a neighbour.
        isolated: false,
    },
    // ---- v0.34.4 ------------------------------------------------------------
    Stratum {
        name: "let_tail_loop",
        axes: &[LTL_SITE, LTL_CAPTURE, LTL_ANNOT],
        coordinate: Some(
            "v0.34.4: `let go i acc = … go (i - 1) (acc + 1)` of 10000000 steps ended in RecursionLimit",
        ),
        // One module, one `let`: nothing here depends on a neighbour.
        isolated: false,
    },
    // ---- v0.29.6 ------------------------------------------------------------
    Stratum {
        name: "generic_fn_record_slot",
        axes: &[GFR_SLOT, GFR_SITE, GFR_ANNOT],
        coordinate: Some(
            "v0.29.6: `{ cfg | wiring = Just { restore = r, persist = p } }` with a parametric record of functions",
        ),
        // One module: the alias, the slot and the literal are all local.
        isolated: false,
    },
    // ---- v0.32.0 ------------------------------------------------------------
    Stratum {
        name: "let_bind",
        axes: &[LB_MONAD, LB_PATTERN, LB_POSITION, LB_ANNOT],
        coordinate: Some("v0.32.0: `state <- Sync.get ref` between `=` lines of one `let` (#342)"),
        // One module, one `let`: nothing here depends on a neighbour.
        isolated: false,
    },
];

/// Whether a point in a stratum's cross is a real case.
///
/// Most strata have none — every point in their cross is meaningful, and that
/// is what makes a full cross the right shape for them. Family S is the
/// exception in two places, and in both the alternative would be a case that
/// asserts nothing (`Sky.Core.Math` has no unicode edge) or a case whose
/// expected value this generator does not independently know (a local
/// definition competing with an explicitly-exposed import is a language-policy
/// question, and guessing at it would be exactly the change-detector this
/// corpus refuses to be).
///
/// A dropped point is not a silent skip: it never appears in the manifest, so
/// the coverage claim is over the cases that exist rather than over a cross
/// that was padded to look complete.
pub fn admissible(stratum: &str, a: &Assignment) -> bool {
    match stratum {
        // The surface must have something to assert in that edge class.
        "stdlib_edge" => !super::stdlib::battery(a.get(SURFACE), a.get(EDGE)).is_empty(),
        "stdlib_import" => match a.get(SHADOW) {
            // `local_shadow` needs the import NOT to also bind the bare name.
            "local_shadow" => !matches!(a.get(IMPORT_SHAPE), "exposing_list" | "exposing_all"),
            // The ambiguity only arises when BOTH imports bind the bare name,
            // which only `exposing (..)` on both does. At every other shape the
            // reference is qualified and there is nothing to be ambiguous
            // about, so a case there would assert nothing.
            "ambiguous_exposing_all" => a.get(IMPORT_SHAPE) == "exposing_all",
            _ => true,
        },
        _ => true,
    }
}

/// The pinned coordinate for each stratum — the axis assignment of the ORIGINAL
/// defect. Distance-1 expansion runs from these points. The tests check that
/// each pin sits inside its stratum's cross and that its neighbours do.
#[cfg(test)]
pub fn pinned_coordinate(stratum: &str) -> Option<Assignment> {
    match stratum {
        // #166: `{ r | a = 7 }` inside a TUPLE, on an ANNOTATED function, over a
        // CLOSED record, reached DIRECTly.
        "record_update" => Some(
            Assignment::new()
                .with(POSITION, "in_tuple")
                .with(ANNOTATION, "annotated")
                .with(ROW, "closed")
                .with(CARRIER, "direct"),
        ),
        // #170/#172: destructure on an erased subject, reached through foldr.
        "destructure" => Some(
            Assignment::new()
                .with(ERASURE, "via_foldr")
                .with(POSITION, "in_let"),
        ),
        // #173: Dict k (List Record).
        "type_nesting" => Some(
            Assignment::new()
                .with(OUTER, "dict")
                .with(INNER, "list")
                .with(ELEM, "record"),
        ),
        // #164: an alias that is not the last path segment, colliding.
        "import_shape" => Some(
            Assignment::new()
                .with(IMPORT_SHAPE, "alias_not_last_segment")
                .with(COLLISION, "shadows_stdlib"),
        ),
        // goty: same field names, different field types, reached via fst/snd.
        "fieldset_collision" => Some(
            Assignment::new()
                .with(COLLISION, "same_names_diff_types")
                .with(ERASURE, "via_fst_snd"),
        ),
        // The coordinate of the LIVE defect this corpus found: a `{ key, value }`
        // record built through an annotated constructor function, colliding with
        // the real `Std.Analytics.EventProp`.
        "fieldset_ctor" => Some(
            Assignment::new()
                .with(CONSTRUCTION, "via_ctor_fn")
                .with(COLLIDER, "stdlib_eventprop"),
        ),
        // Family S has no single historical coordinate — it is aimed at a
        // SURFACE, not at one past bug. The pin is the point that most nearly
        // is one: `String` at its unicode edge, the byte-vs-rune class.
        "stdlib_edge" => Some(
            Assignment::new()
                .with(SURFACE, "string")
                .with(EDGE, "unicode"),
        ),
        // #164's own coordinate: an alias that is not the last path segment,
        // with a real competing name in scope.
        "stdlib_import" => Some(
            Assignment::new()
                .with(IMPORT_SHAPE, "alias_not_last_segment")
                .with(SHADOW, "local_shadow"),
        ),
        // #174's own coordinate, and it is a coordinate the corpus did not have
        // a case at: an `Int` key reached DIRECTly. `Dict.foldl` over one
        // panicked. The distance-1 neighbourhood — every other key type at
        // `direct`, and `Int` at both polymorphic access shapes — is the rest of
        // the reported + unreported surface, and the full cross covers it.
        "dict_key_crossing" => Some(
            Assignment::new()
                .with(DICT_KEY, "int")
                .with(DICT_ACCESS, "direct"),
        ),
        // v0.27.0 round 3: the downstream reproductions' own coordinates.
        "as_pattern_nesting" => Some(
            Assignment::new()
                .with(AS_BINDER, "as_inner")
                .with(NESTED_PAYLOAD, "result")
                .with(UNION_REP, "bag"),
        ),
        "task_slot" => Some(
            Assignment::new()
                .with(TASK_CALLEE, "param")
                .with(TASK_LINK, "middle")
                .with(TASK_RESULT, "unit"),
        ),
        "let_polymorphism" => Some(
            Assignment::new()
                .with(LET_BINDING, "closure")
                .with(LET_USES, "two_types")
                .with(LET_SITE, "in_def"),
        ),
        "qualified_field" => Some(
            Assignment::new()
                .with(QUAL_PATH, "alias")
                .with(QUAL_USE, "arg"),
        ),
        // v0.27.7: the reported reproduction, `A == B` on a sealed type.
        "adt_equality" => Some(
            Assignment::new()
                .with(EQ_PAIR, "nullary_diff")
                .with(EQ_CARRIER, "bare")
                .with(UNION_REP, "sealed"),
        ),
        // v0.27.10: the reported reproduction, `Decode.mapN Reply` in two
        // modules that each declare `type alias Reply`.
        "alias_ctor_collision" => Some(
            Assignment::new()
                .with(ALIAS_NAMES, "same")
                .with(CTOR_USE, "value"),
        ),
        // v0.27.14: the reported reproduction, `List.foldl (\it acc -> …)`
        // over named records into an anonymous record.
        "lambda_record_param" => Some(
            Assignment::new()
                .with(ANON_ROLE, "acc")
                .with(ACC_POS, "second")
                .with(STEP_SITE, "inline")
                .with(ANON_DEPTH, "flat")
                .with(LIST_IMPORT, "explicit"),
        ),
        // v0.27.16: the reported reproduction, `Just (Lib.action "Edit" Noop)`.
        "generic_alias_slot" => Some(
            Assignment::new()
                .with(GA_SLOT, "just")
                .with(GA_PARAMS, "one")
                .with(GA_SITE, "inline"),
        ),
        // v0.29.0: the reported reproduction, `follow` and `piece` in a `let`.
        "let_mutual_recursion" => Some(
            Assignment::new()
                .with(LETREC_GROUP, "two")
                .with(LETREC_DEP, "none")
                .with(LETREC_SITE, "in_def"),
        ),
        // v0.34.4: the reported reproduction, an unannotated `go` in a `let`.
        "let_tail_loop" => Some(
            Assignment::new()
                .with(LTL_SITE, "in_def")
                .with(LTL_CAPTURE, "none")
                .with(LTL_ANNOT, "bare"),
        ),
        // v0.29.6: the reported reproduction, `{ cfg | wiring = Just { … } }`.
        "generic_fn_record_slot" => Some(
            Assignment::new()
                .with(GFR_SLOT, "just")
                .with(GFR_SITE, "poly_update")
                .with(GFR_ANNOT, "annotated"),
        ),
        // v0.32.0: the design example, a Task bind line between `=` lines.
        "let_bind" => Some(
            Assignment::new()
                .with(LB_MONAD, "task")
                .with(LB_PATTERN, "name")
                .with(LB_POSITION, "middle")
                .with(LB_ANNOT, "annotated"),
        ),
        _ => None,
    }
}

/// The full cross of a stratum's axes, minus the points [`admissible`] rejects.
pub fn full_cross(s: &Stratum) -> Vec<Assignment> {
    let mut acc = vec![Assignment::new()];
    for axis in s.axes {
        let mut next = Vec::new();
        for a in &acc {
            for &v in axis.values {
                next.push(a.clone().with(*axis, v));
            }
        }
        acc = next;
    }
    acc.retain(|a| admissible(s.name, a));
    acc
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The cross is the product of the axis sizes, minus exactly the points
    /// [`admissible`] rejects — never fewer (a case silently lost) and never
    /// more (a point counted twice).
    #[test]
    fn full_cross_is_the_product_minus_the_inadmissible_points() {
        for s in STRATA {
            let product: usize = s.axes.iter().map(|a| a.values.len()).product();
            let mut all = vec![Assignment::new()];
            for axis in s.axes {
                let mut next = Vec::new();
                for a in &all {
                    for &v in axis.values {
                        next.push(a.clone().with(*axis, v));
                    }
                }
                all = next;
            }
            assert_eq!(all.len(), product, "stratum {} unfiltered cross", s.name);
            let dropped = all.iter().filter(|a| !admissible(s.name, a)).count();
            assert_eq!(
                full_cross(s).len(),
                product - dropped,
                "stratum {} full cross size ({} point(s) inadmissible)",
                s.name,
                dropped
            );
        }
    }

    /// Every stratum's cross is non-empty. A stratum whose every point is
    /// inadmissible contributes nothing while still appearing in the table —
    /// coverage that reads as present and is not.
    #[test]
    fn every_stratum_contributes_at_least_one_case() {
        for s in STRATA {
            assert!(
                !full_cross(s).is_empty(),
                "stratum {} produces no admissible cases",
                s.name
            );
        }
    }

    #[test]
    fn every_stratum_has_a_pinned_coordinate_inside_its_own_cross() {
        for s in STRATA {
            let pin = pinned_coordinate(s.name)
                .unwrap_or_else(|| panic!("stratum {} has no pinned coordinate", s.name));
            let cross = full_cross(s);
            assert!(
                cross.contains(&pin),
                "stratum {}'s pinned coordinate {pin} is not a point in its own axis space",
                s.name
            );
        }
    }

    #[test]
    fn distance_1_neighbourhood_differs_in_exactly_one_axis() {
        for s in STRATA {
            let pin = pinned_coordinate(s.name).unwrap();
            for n in pin.neighbourhood(s.axes) {
                let differing = s.axes.iter().filter(|a| pin.get(**a) != n.get(**a)).count();
                assert_eq!(
                    differing, 1,
                    "neighbour {n} of {pin} differs in {differing} axes, not 1"
                );
            }
        }
    }

    #[test]
    fn neighbourhood_size_is_sum_of_axis_sizes_minus_one() {
        for s in STRATA {
            let pin = pinned_coordinate(s.name).unwrap();
            let expected: usize = s.axes.iter().map(|a| a.values.len() - 1).sum();
            assert_eq!(
                pin.neighbourhood(s.axes).len(),
                expected,
                "stratum {} neighbourhood size",
                s.name
            );
        }
    }

    /// Every pinned coordinate is itself an ADMISSIBLE point. A pin that the
    /// filter drops would leave the stratum without the coordinate its
    /// neighbourhood expansion runs from — the mandate's *"its NEIGHBOURS
    /// become cases too"* with no centre.
    #[test]
    fn every_pinned_coordinate_is_admissible() {
        for s in STRATA {
            let pin = pinned_coordinate(s.name).unwrap();
            assert!(
                admissible(s.name, &pin),
                "stratum {}'s pinned coordinate {pin} is not admissible",
                s.name
            );
        }
    }
}
