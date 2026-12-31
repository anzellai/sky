# 07 — Lowering & the Typed Go-IR

The `lower` crate turns **typed Sky** (name-resolved HIR + the `infer` type
table) into a **typed Go-IR** — a Rust data structure where *every node already
carries its Go type*. Codegen ([`08`](08-go-codegen.md)) then walks that IR and
prints Go without re-deriving a single type.

This doc is the concrete design of law **L9 — a typed lowering IR; coercion is
the exception**. It is also where **L4** (deterministic fresh-name generation),
**L3** (interned ids drive iteration order), and the TCO/DCE memory story live.

> **Implementation status.** The typed IR is
> **partly built**: `rust/crates/lower/src/ir.rs` does carry a structural `GoTy`
> on every `GoExpr` (the L9 spine is real, and it is why the corpus builds+runs).
> But the target's stronger claims below — *"coercion is the exception"*, *"no
> `Raw(String)`"*, *"no widen-to-`any`"*, structural Go-generics on record
> aliases, and sealed-interface ADT emission that deletes residual coerce classes
> 1/2/3/4/6/8 — describe the **destination**, not the current milestone. What the
> code does today:
>
> - **A `Widen` node exists** (`ir.rs`, `GoExprKind::Widen`) and codegen renders
>   it as `any(x)` (`rust/crates/codegen/src/lib.rs`). So `Coerce` is *not* the
>   only narrowing/widening node yet.
> - **User ADTs are erased, not structurally generic.** `sky_ty_to_go`
>   (`rust/crates/lower/src/goty.rs`) emits user nominal types **non-generic**: a
>   sealed ADT becomes a `rt.SkyADT` bag (`type X = rt.SkyADT`, `{Fields []any}`,
>   codegen `emit_type`), an iota enum becomes `int`, a parametric record alias
>   becomes a plain struct whose type-var fields are erased to `any`. A parametric
>   application like `Cfg Msg` renders as the bare Go name with its args dropped —
>   the file calls this the *"generic-erase floor, doc 07 §6 class 8"* in a code
>   comment. The `Cfg_R[Msg]` structural-generic emission in §3 below is target.
> - **Tuples erase to `rt.T2[any,any]`** (`goty.rs` / codegen `render_tuple_ty`) —
>   the runtime's reflection paths standardise on the `any`-element shape — rather
>   than the `rt.T2[A,B]` structural form §1/§6 describe.
> - **Names are `String`, not interned `GoName`/`TyParamId`.** `GoTy::Named(String, …)`
>   and `GoTy::TyVar(String)` in `ir.rs`; the interned-`GoName`/`Name` listing
>   in §1 is target.
>
> **§4 and §5 are NOT target — they describe what the code does today**, and
> both were rewritten after the previous text (which described a
> monomorphiser that has never existed, and an auto-TCO HIR pass that has never
> existed) caused the same wrong architectural conclusion three times. §5.1 in
> particular states a *policy*, not a gap: there is no monomorphiser, and there
> is not going to be one.
>
> This interim erase-based representation is **verified to build+run+match** the
> Haskell oracle across the corpus (including `13-skyshop`, 76k FFI symbols), so
> it is a working simplification, not a bug — but the residual-`any` surface it
> carries is exactly what the structural typed IR below is designed to remove, and
> that removal is remaining work ([`12`](12-migration-and-milestones.md)). Read the
> rest of this doc as the target design; the §6 "Fate under the typed IR" column
> is target-state, not a description of current emission.

## The scar this fixes

In the Haskell backend the Go IR carries **types as `String`s**. Look at the
node definitions in `src/Sky/Generate/Go/Ir.hs:13-36`: `GoSliceLit !String`,
`GoStructLit !String`, `GoGenericCall !String [String]`, `GoTypeAssert !GoExpr
!String`, `GoFuncDecl._gf_returnType :: !String`. The type of every value is a
free-form string produced by `typeToGo :: T.Type -> String`
(`src/Sky/Generate/Go/Type.hs:39`) — and once it is a string, nothing
downstream can reason about it structurally. Three consequences, all scars:

1. **Type-directed lowering had to be bolted on.** Because the IR node did not
   know its own type, the solver was retrofitted to publish a *side table* of
   per-source-region types (`Solve.lookupSolvedRegion`, snapshotted into
   `LowerCtx._lc_solved`, `src/Sky/Build/LowerCtx.hs:87`), and the lowerer
   threads an "expected type for this slot" through a 15-field `LowerCtx`
   (`_lc_lambdaGoTypes`, `_lc_enclosingTypeParams`, `_lc_ffiTypedWrapperParams`,
   …). The type is *reconstructed at emit time* instead of *carried by the node*.

2. **Monomorphisation degraded to a string rewrite.** `substTypeParamsInString`
   (`src/Sky/Build/Monomorphise.hs:481`) walks emitted Go *type strings* token by
   token replacing `T1`→`int`. A structural substitution
   (`substTVarsInGoTypeStructural`, `src/Sky/Generate/Go/Type.hs:290`) was later
   added over a *half-migrated* `GoType` ADT (`Go/Type.hs:237`) that now coexists
   with the String IR — a migration frozen mid-flight.

3. **`rt.Coerce`/`any` became a pervasive surface.** When a slot's type is a
   string you cannot cheaply prove "these two types are already equal", so the
   safe default is to wrap. The result is documented in
   `docs/history/v0.17/rt-coerce-residual-surface.md`: **8 safety classes, 200–700 coerce
   sites per UI-heavy example**. A real emitted line from
   `examples/07-todo-cli/sky-out/main.go:864` reads:

   ```go
   rt.TaskCoerceT[Sky_Core_Error_Error, struct{}](rt.Task_map(func(_ any) any {
       … _ = rt.AnyTaskRun(rt.Db_exec(any(conn).(*rt.SkyDb), …, []any{todoTitle})) … },
       /* PROOF: FFI: SkyTask[any,any] → SkyTask[E,A] (typed instantiation) */
       rt.TaskCoerceT[any, any](rt.Db_exec(any(conn).(*rt.SkyDb), …))))
   ```

   Nested `TaskCoerceT[any, any]` wraps with `/* PROOF */` comments are the
   *symptom* of a lowerer that lost the type and is defensively re-narrowing.

The rewrite makes the type non-optional: `GoTy` is a field of every IR node, set
once at lowering from the `infer` result, never re-derived. A coercion is then a
**distinct, explicit IR node** the lowerer emits *only* when it can prove the
source and target Go types genuinely differ — which, as the residual-surface
analysis shows, is a small, enumerable set.

## Position in the query graph

`lower` never reads a global; it asks the db. But it is **not** a set of
per-def salsa queries, and the granularity below is whole-program, not
per-def — the previously-drawn graph (`typed_hir` → `mono_instances` →
`go_items` + `reachable`) has no counterpart in the code. `grep -rn salsa
rust/crates/lower/src/` returns a single passing mention in a comment; the
crate declares no queries at all.

The real shape is **one tracked query, at the whole-program floor**:

```mermaid
flowchart LR
    RES["resolve(ModuleId)\n(skydb:181)"] --> GP
    INFER["infer(DefId)\n(skydb:304)"] --> GP["go_program(entry, config)\n#[salsa::tracked(no_eq)] — skydb:434"]
    GP --> LP["lower::lower_program_cfg(entry, cfg)\n(lower.rs:212) — eager, whole program"]
    LP --> CODEGEN["codegen: renders the Go-IR"]
```

`go_program` (`rust/crates/skydb/src/lib.rs:434`) is memoised and keyed on
`(entry, config)`; the source and inference edges are captured through the
`db.ty_db()` reads the lowerer performs while executing. So re-demanding with
unchanged inputs is a cache hit, and any `SourceFile` edit that transitively
reaches a lowered def re-executes it.

**Re-executes all of it.** There is no per-def or per-module lowering
granularity to fall back to: `lower_program_cfg` walks from `main` and lowers
the whole reachable program in one call (§5.2). Editing one def does not rerun
"that def and its module"; it reruns the lowering of the program.

`resolve` (`skydb:181`) and `infer` (`skydb:304`) *are* the finer-grained
tracked queries, and they are what keeps the re-execution cheap — the type
world above `go_program` is still memoised per module and per def.

## 1. The typed Go-IR (`GoTy` + `GoExpr` + `GoStmt` + `GoItem`)

The center of the crate. Contrast with `Ir.hs`: **there are no `String` type
fields**. Types are the `GoTy` enum, names are interned `Name`s (L3), and every
expression is `(node, GoTy)`.

```rust
/// Structural Go type — the ONLY representation of a Go type in the IR.
/// Supersedes `typeToGo :: T.Type -> String` (Go/Type.hs:39) and the
/// half-migrated `GoType` ADT (Go/Type.hs:237). Rendered to source once,
/// in codegen (08), never parsed back.
#[derive(Clone, PartialEq, Eq, Hash)]
pub enum GoTy {
    Bare(Prim),                       // int | string | bool | float64 | rune | []byte
    Unit,                             // struct{}   (Sky's `()`)
    Any,                              // any        — the JUSTIFIED wildcard (see §6)
    Func(Vec<GoTy>, Box<GoTy>),       // func(A, B, …) R   (N-ary; no curry chain)
    Named(GoName, Vec<GoTy>),         // Module_Name  or  rt.SkyList[T] etc.
    Struct(Vec<(Name, GoTy)>),        // anonymous struct{ … } (fields in _fieldIndex order)
    Tuple(Vec<GoTy>),                 // rt.T2[A,B] / rt.T3[…] / rt.SkyTupleN (arity ≥ 4)
    TyVar(TyParamId),                 // T1, T2 — a Go generic type parameter, interned
    // NOTE: no `Raw(String)` escape hatch. `Go/Type.hs:237`'s `GoRaw` is the
    // seam through which untyped strings leaked; the rewrite forbids it. Any
    // shape the constructors can't model is a design gap to be fixed, logged,
    // never string-patched.
}

/// `GoName` is an interned, already-mangled Go identifier (L3). Mangling
/// (module prefix, reserved-name rewrite — see 08 §reserved) happens once at
/// interning time so no emit path re-mangles.
pub struct GoName(Name);

pub struct GoExpr {
    pub kind: GoExprKind,
    pub ty:   GoTy,          // ← the invariant: every expression knows its type
}

pub enum GoExprKind {
    Ident(GoName),
    Qualified(GoName, Name),                 // pkg.name
    IntLit(i64), FloatLit(f64), StrLit(Text), RuneLit(char), BoolLit(bool), Nil,
    Call(Box<GoExpr>, Vec<GoExpr>),
    GenericCall(GoName, Vec<GoTy>, Vec<GoExpr>),  // f[T1,T2](a,b) — type args are GoTy, not String
    Selector(Box<GoExpr>, Name),
    Index(Box<GoExpr>, Box<GoExpr>),
    SliceLit(GoTy, Vec<GoExpr>),             // []T{…} — element type is structural
    MapLit(GoTy, GoTy, Vec<(GoExpr, GoExpr)>),
    StructLit(GoName, Vec<(Name, GoExpr)>),
    FuncLit(Vec<GoParam>, GoTy, Vec<GoStmt>),
    Binary(BinOp, Box<GoExpr>, Box<GoExpr>),
    Unary(UnOp, Box<GoExpr>),
    Block(Vec<GoStmt>, Box<GoExpr>),         // typed IIFE; ty field is the return type
    /// The ONLY narrowing node. `from`/`to` are both known; codegen picks the
    /// exact runtime helper (Coerce / AsListT / MaybeCoerce / …) or, when
    /// `from == to`, emits nothing (the coercion elides — see §6, cf.
    /// `coerceToFieldType` in the Haskell backend).
    Coerce { inner: Box<GoExpr>, from: GoTy, to: GoTy, reason: CoerceReason },
}

pub enum GoStmt {
    Expr(GoExpr),
    Short(GoName, GoExpr),                    // name := expr
    Assign(GoName, GoExpr),
    Var(GoName, GoTy, Option<GoExpr>),
    Return(Option<GoExpr>),
    If(GoExpr, Vec<GoStmt>, Vec<GoStmt>),
    Switch(GoExpr, Vec<(GoExpr, Vec<GoStmt>)>, Option<Vec<GoStmt>>),
    TypeSwitch(GoName, GoExpr, Vec<(GoTy, Vec<GoStmt>)>, Option<Vec<GoStmt>>),
    ForRange(GoName, GoExpr, Vec<GoStmt>),
    Loop(Vec<GoStmt>),                        // for { … } — the TCO target (§4)
    Continue,
    Comment(Text), Blank,
}

pub enum GoItem {
    Func(GoFuncDecl),
    Method(GoName, GoTy, GoFuncDecl),
    Type(GoName, GoTypeDef),                  // struct / iota-enum / alias / sealed iface
    Var(GoName, GoTy, Option<GoExpr>),
    Const(GoName, GoTy, GoExpr),
}

pub struct GoFuncDecl {
    pub name:        GoName,
    pub type_params: Vec<(TyParamId, GoTy)>,  // [(T1, any), (E, error)] — constraints are GoTy
    pub params:      Vec<GoParam>,
    pub ret:         GoTy,
    pub body:        Vec<GoStmt>,
}
```

`CoerceReason` is a small enum (`FfiReturn`, `WireDecode`, `TeaDispatch`,
`PrimitiveJoin`, `GenericErase`) that turns the Haskell backend's freeform
`/* PROOF: … */` comment string into typed data (L7). Codegen renders it as the
comment; a CI lint asserts no `CoerceReason` outside the §6 allowlist reaches
emission — the mechanised version of "the residual surface is enumerated".

## 2. Type-directed lowering

Lowering is a fold over the typed HIR carrying an `expected: GoTy` for the
current slot (the honest, structural version of `LowerCtx`'s "expected type"
thread). At each node the lowerer:

1. reads the node's Sky type from the per-expression table `infer` returns —
   the `HashMap<ExprId, Ty>` of `Infer::infer_def_typed`
   (`rust/crates/ty/src/infer.rs:206-214`). Earlier text here called this "the
   `infer` region map" and showed `db.region_ty(e.region)`; there is no
   `region_ty` and no `Region` key (06 "The per-region type table"),
2. maps it to `GoTy` via `sky_ty_to_go` (§3), producing the node's **actual** type,
3. lowers children with *their* expected `GoTy` (record-field type, call-arg
   param type, list-element type — computed from the parent's `GoTy`),
4. reconciles actual vs expected by **inserting a `Coerce` node iff they
   differ** — otherwise the child value flows through unwrapped.

```rust
fn lower_expr(db, cx: &LowerCx, e: &hir::Expr, expected: &GoTy) -> GoExpr {
    let sky_ty = cx.types[&e_id];                 // HashMap<ExprId, Ty> from infer_def_typed
    let actual = sky_ty_to_go(db, cx, &sky_ty);
    let node = match &e.kind {
        hir::ExprKind::List(items) => {
            let elem = actual.elem_ty();           // structural: []T -> T
            let lowered = items.iter().map(|it| lower_expr(db, cx, it, &elem)).collect();
            GoExprKind::SliceLit(elem, lowered)
        }
        hir::ExprKind::Record(fields) => {         // fields walked in _fieldIndex order (08)
            /* each field lowered with its declared field GoTy as `expected` */
        }
        hir::ExprKind::Call(f, args) => {
            let param_tys = actual_param_tys(db, cx, f);  // structural, from callee sig
            /* each arg lowered with its param GoTy as `expected` */
        }
        /* … */
    };
    coerce_if_needed(GoExpr { kind: node, ty: actual }, expected)
}

/// The whole point of L9. Because both types are structural, "already equal" is
/// a cheap `==` (L3 interned) and the coercion vanishes. Contrast the Haskell
/// `coerceToFieldType`, which had to string-compare rendered Go and often lost.
fn coerce_if_needed(x: GoExpr, expected: &GoTy) -> GoExpr {
    if &x.ty == expected || *expected == GoTy::Any {
        return x;                                   // no wrap — the common case
    }
    let reason = classify_coercion(&x.ty, expected); // §6; panics via bug!() if unjustified
    GoExpr { ty: expected.clone(),
             kind: GoExprKind::Coerce { from: x.ty.clone(), to: expected.clone(),
                                        inner: Box::new(x), reason } }
}
```

Because the "expected type" is a real `GoTy` threaded structurally, the
subset-record synth-var gymnastics (the Haskell `_skysynth_<alias>_<var>` TVar
minting) and the `_lc_enclosingTypeParams` scope set both disappear: a generic
parameter in scope is simply a `GoTy::TyVar(id)` that unifies by `==`.

## 3. `sky_ty_to_go` and Go-generics on parametric record aliases

`sky_ty_to_go` is the single Sky→Go type map (replacing `typeToGo` +
`mapSkyTypeToGo` + `goNamedType`, `Go/Type.hs:39/1018/88`). It is total and
returns `GoTy`, never a string.

A parametric record alias emits a Go-generic struct **from its type scheme**,
cleanly — no alias-chain workaround:

```elm
type alias Cfg msg = { onSubmit : msg, label : String }
```

```rust
// scheme: Cfg has one type param `msg`. Emit:
//   type Cfg_R[T1 any] struct { OnSubmit T1; Label string }
GoItem::Type(cfg_r, GoTypeDef::Struct {
    type_params: vec![(t1, GoTy::Any)],
    fields: vec![(onSubmit, GoTy::TyVar(t1)), (label, GoTy::Bare(Prim::Str))],  // _fieldIndex order
})
```

An instantiation at `msg = Msg` is `GoTy::Named(cfg_r, vec![GoTy::Named(msg,
[])])` → renders `Cfg_R[Msg]`. Because the instantiation is structural, a
callback field keeps its typed callee parameter (`func(Msg) …`, never
`func(any) any`) and cross-alias passing needs no coercion — the two `GoTy`s are
`==`. This is the clean form of what CLAUDE.md calls "Go generics on parametric
record aliases", with the subset-record case falling out of ordinary
`GoTy::TyVar` unification rather than synthesised TVars.

**Per reference, not per expression.** The lowerer asks for an expression's or
a local's type by its reference into the def's `TyTable` (`BodyTypes::expr_ref`)
and maps it once per distinct reference (`Ctx::goty_ref`, memo per `Ctx`: one
def, one table, one env, one module). `sky_ty_ref_to_go_with` walks the table
node by node: a function, tuple or application node gets its Go type from its
head and its children's Go types, as `go_ty_uncached` computes at the top level,
where no record is mid-resolution; a record node is rebuilt and resolved by the
owned path, so record resolution and its cycle guard are unchanged. `app_to_go`
takes its arguments as a lazy callback shared by both paths. A def whose
expressions have many distinct types sharing large tails (a `Codec` pipeline)
therefore costs the size of its table, not the sum of its types.
`lower/tests/goty_ref.rs` compares the two paths on every node of a table of
D1/D2 shapes.

### 3.1 One type table, and Go types derived from it (#350 C4)

A build lowers one-shot (`LowerConfig::one_shot`, set from `Until::Emit` only):
every def's body types are read into ONE table, so a type that N defs share,
the app's `Model` first, is one node of it (doc 06, cause 5). Every lowering a
build runs takes that path: `sky build` and `sky check` of a project, of each
Sky.Spa leg (a child `sky build` / `sky check`), of a desktop shell (a child
`sky build`) and of a `sky test` entry (`build_project`). An iOS or Android
shell lowers nothing: it is a native project (Swift through `build-app.sh`,
Java through `aapt2` / `javac` / `d8`) that loads the app's URL, and the Sky
client it shows is the Sky.Spa frontend leg. The
memo path (`Until::EmitKeep`, `front_half_loaded`) has no caller in the CLI or
the test runner (`every_build_lowering_is_one_shot`), and the memory gate
checks at run time that each leg lowers once, one-shot (`lower::lowerings`).

The lowerer keeps Go types, never a second set of Sky types:

* **`GoMemo`** (`lower/retained_types.rs`), one per lowering, memoises the Go
  type of each record node of a body table per module
  (`sky_ty_ref_to_go_with`'s `records` map), of each materialised signature
  leaf per module, and of each def's parameter and result slot per module.
  The other nodes of a body table are mapped per def, as before, and dropped
  with the def. A record node of the one table is rebuilt and resolved once
  per module, not once per def.
* **Def type sources.** `def_param_tys` / `def_result_tys` hold a `TySrc` per
  slot: a part of the def's signature spine, a reference into the def's body
  table, or a small type the lowerer builds (a row-polymorphic `any`, a
  numeric shape applied, an erased row-polymorphic lambda). No owned type is
  rebuilt from a body table to be kept (`body_rebuild_retained` is zero on the
  memory gate's apps). Shape questions (`is_fun`, the head name, a bare
  variable) read the source without a rebuild; a reader that needs the type
  rebuilds it for one use. Two sources compare by their types, whichever
  holds them (F12).
* **Spine parts.** A signature part is split at a tuple and an application
  (`ty::SigPart`): `( Model, { outK : String } )` is a tuple of two leaves,
  and the `Model` leaf is the one materialised node all signatures share.
  `goty::sig_part_to_go` composes the part's Go type from its leaves'.
* **One copy of a large Go type (#350 C8).** A memo value is an owned Go
  type, and a curried constructor of a record of N fields is N nested
  functions, each a node of the table, so a memo that kept every node's Go
  type held N²/2 Go type nodes. When the per-def node memo or
  `TypeEnv::goty_cache` keeps a Go type of more than
  `GoTy::MEMO_MAX_NODES` (64) nodes, it drops the large Go types of that
  node's direct children: the parent's copy holds them. A child reached again
  by itself is mapped again, to the same value
  (`lower/tests/goty_memo_linear.rs`).
* **Caller and callee module.** A slot's Go type is keyed by module: a call
  types the callee's parameters and result in the CALLEE's module, and a
  reference to a zero-parameter def is typed in the CALLER's module, as before
  (F11, `two_modules_declaring_msg_lower_by_module`).

These maps are not a second type table. Their keys are references into the one
table (or spine leaves of the one declaration store) and their values are Go
types, which the lowering produced from those references at the top level,
where the Go type is a pure function of the Sky type, the env and the module.
They hold no Sky type that another pass reads or that could disagree with the
table: a hit is the value a fresh `goty` returns. The memo lowering (one table
per def, the LSP and the tests) emits the same Go
(`one_shot_lowering_ignores_intake_order_on_every_example`,
`spa_split_legs_lower_the_same_in_memo_and_one_shot_mode`).

Structs (data records), sealed-interface ADTs, and iota enums are all chosen
here from the alias/union classification (the Rust port of `classifyAlias`,
`Go/Record.hs:458`, and `shouldEmitSealedIface`). **Sealed-interface ADT
emission is designed in from day one** — see §6, it is the lever that deletes
residual classes 1/3/6.

### 3.2 The Sky.Spa split's wire model (#350 C7, C8)

The split (`project::spa_split::generate_with`) runs before either leg is
lowered, on the parent's checked program. Its own data grows with the app, so
it holds the parts that every branch shares once:

* **One resolved Model field list.** A whole-model branch carries every Model
  field. `build_wire` resolves the Model's fields (codec and surface per
  field) once, at the first whole-model branch (`ModelWireCache`), and each
  wire record holds them as a shared prefix (`WireFields`: the shared
  `Arc<[ModelFieldTy]>`, then the branch's own fields). Before, each such
  branch kept its own resolved copy: branches × fields. The passes that
  collect a set from the wire fields read the shared prefix once
  (`wire_fields_once`).
* **The hold-free relation as bits.** `spa_partition::hold_free_table` keeps
  the constructor heads once and, per hold, one bit per input
  (`HoldFreeTable`), not a `Vec` of every `(hold, input)` pair. The pair list
  (`hold_free_pairs`) stays as the reference; `spa_hold_free_table.rs`
  compares the two.
* **The `Spa.withHoldFree` list is grouped and written last.** The list in
  the client's `main` has one string per group of holds with the same inputs,
  `"<Hold> … | <Input> …"` (`HoldFreeTable::entries`, #350 C8). It had one
  string per pair (holds × inputs: 11626 strings, 225 KB, at N = 320 in the
  memory gate's app), which the frontend leg parsed, resolved, checked and
  lowered, so the leg grew faster than the app; the grouped list there is 9
  strings, 9.5 KB. The client allows every listed input during every listed
  hold (`spaSched.setHoldFree`), which is the same table:
  `spa_hold_free_table.rs` reads the entries as the client does
  (`spa_partition::hold_free_allowed`) and compares the pairs with
  `hold_free_pairs`. `gen_frontend` writes the first entry only, every text
  pass that follows (each parses the module) reads that form, and the whole
  list goes in as the file is written, after the parse check
  (`expand_hold_free`).
* A generated module is rewritten in place, so each text pass drops the text
  before it, and `syntax::parse` lays the tokens out once on a clean parse.

The memory gate asserts the split's peak grows linearly
(`spa_split_front_end_memory`, `BYTES_ASSERTED`).

## 4. Auto-TCO

Same *strategy* as the Haskell `Sky.Build.TailCallOpt`, but **not** the same
placement. There is **no HIR→HIR normalisation pass and no `typed_hir` query**:
auto-TCO is applied **inline, during Go-IR construction**, in the single place
that decides a definition's return shape — `lower_def`,
`rust/crates/lower/src/lower.rs:2138-2152`. The Go-IR comes out loop-shaped
because the lowerer emitted it that way, not because an earlier pass rewrote the
HIR. Codegen still stays dumb, which was the property that mattered.

- `Ctx::is_tail_recursive(root, cur_def, arity)`
  (`lower.rs:4790`, documented against the oracle's
  `Sky.Build.TailCallOpt.isTailRecursive`) — a self-reference exists AND every
  self-reference is a saturated call in tail position with matching arity
  (tail-position propagators = `Case`/`If`/`Let` bodies).
- When it holds, `lower_def` installs a `TcoCtx { def, arity, params }` on the
  lowering context (`lower.rs:2140`), lowers the body through
  `lower_tail_stmts`, clears the context (`lower.rs:2150`) and wraps the result
  in `GoStmt::Loop` (`lower.rs:2151`). Each tail self-call becomes *param
  reassignments + `Continue`* — the rewrite lives in `Ctx::tco_tail_call`
  (`lower.rs:5087`), which reads the installed `TcoCtx` and bails when the
  callee is not the current def or the arity does not match. Reassignment uses
  fresh temporaries drawn from the L4 deterministic counter to avoid the
  read-before-write hazard.
- The optimisation is **gated on `body.is_empty()`** (`lower.rs:2138`) — a def
  whose params destructure has already pushed statements, and those would have
  to be re-run per iteration. Such a def falls through to the ordinary
  `GoStmt::Return` path.

**`let`-bound functions (v0.34.4).** A local function takes the same loop.
`lower_local_fn` (`lower.rs`, the `TcoTarget::Local` branch) runs the same
`is_tail_recursive` test with the target `TcoTarget::Local(lid)`: a
`Res::Local` self-call in place of a `Res::Def` one (`is_self_call`). When it
holds and the params are simple, the closure body is `lower_tail_stmts` inside
`GoStmt::Loop`, under a `TcoCtx` whose numeric evidence is the local's own
(`NumericBinder::Local(lid)`, the hidden params `lower_numeric_local` adds), so
a tail jump reassigns them as a top-level jump reassigns the `Top` ones. The
enclosing def's `TcoCtx` is saved and restored around it: the enclosing loop's
params are frozen copies inside the closure (`freeze_closure_context` runs on
it), and closures made inside the local loop freeze the local loop's params
(`freeze_closure_scope`). With no self-call left in the body, the recursion
depth pass (`rec_depth.rs`) gives the closure no depth twin.

**Mutual tail calls between `let` functions (v0.34.5, #467).** A `let` group
of two or more functions whose every reference to a member is a saturated tail
call (simple params, one Go result type) is lowered by `lower_tail_group`
(`lower/tail_group.rs`) to ONE dispatch closure, `func(tag int, <every
member's evidence and params>) R { for { if tag == 0 { … } else … } }`, and
each member to a closure that calls it with its own tag and zero values for
the other members' slots. `try_tail_jump` matches the callee against the
`TcoCtx::group` members: it reassigns that member's evidence and params from
temporaries, sets the tag and continues. No member calls a member closure, so
`rec_depth.rs` finds no cycle and adds no depth twin. A group that fails the
gate keeps the old lowering (each member a closure with its depth twin).
Top-level mutual recursion is not a loop: its members are separate Go
functions with separate HIR bodies. Gates:
`tco_tests::let_bound_mutual_tail_recursion_emits_one_loop`, its negative twin
and `tests/conformance/tests/LetTailLoopConformanceTest.sky` (10,000,000
steps).
Gates: `tco_tests::let_bound_tail_recursion_emits_a_loop`, the corpus stratum
`let_tail_loop` (4 sites x 2 captures x 2 annotations, 10,000,000 steps each)
and `tests/conformance/tests/LetTailLoopConformanceTest.sky`.

Because the transform is inline rather than a pass, `self.tco` is a lowering
context field (`lower.rs:1902`), set and cleared around exactly one body. The
in-crate tests are `mod tco_tests` (`lower.rs:7277`).

The pure-Sky CPS-rewritten list ops (`map`/`filter`/`foldr`/… per CLAUDE.md)
are stdlib source, not compiler passes — they land as ordinary tail-recursive
defs that this pass turns into loops. Result: constant Go stack, the arena/no-GC
memory story of L3 continued into the runtime.

### 4.1 `let` groups: forward references and local recursion (v0.29.0)

A `let` is forward-referencing (doc 05 §4): every binder is in scope in every
right-hand side. Go is declare-before-use, so every `let` form (an expression
`let`, a tail `let` on the TCO path, `main`'s `let`) emits its bindings through
one function, `lower_let_defs`, in the order `order_let_defs` returns:

- The acyclic part is a stable Kahn sort, one def per group, so a `let` with no
  cycle keeps its source order byte for byte.
- What is left is split into strongly connected components (Tarjan), emitted
  dependencies first.
- A SELF-recursive local function is a one-def group: `var f T` then `f =
  func…` (#162).
- A group of two or more MUTUALLY recursive local functions declares every
  member first (`var follow_1 func(int) int`, `var piece_2 func(int) int`) and
  assigns the closures after. Before v0.29.0 each member took `:=` and the
  first closure named the second before its declaration (`undefined:
  piece_2`). Assigning a closure runs nothing, so the assignment order is free.
- A cycle through a plain VALUE (`a = f 1; f n = … a …`) is not a function
  group and keeps the source-order emission: it fails `go build`. It needs a
  checker rule (Elm's "bad recursion"), not a lowering. The same cycle at the
  top level builds and deadlocks in the CAF lock at run time.

Gate: the corpus stratum `let_mutual_recursion` (group size x a plain binding
before or after the group x four sites, one of them the TCO `else` branch) and
the pinned repro `corpus/repro/let-mutual-recursion.sky`.

## 5. There is no monomorphiser — and DCE is a demand worklist

### 5.1 No monomorphisation. This is policy, not a gap.

**The Rust compiler does not monomorphise, has never monomorphised, and is not
going to.** There is no `mono_instances` worklist, no `subst_tyvars`, no
structural `GoTy` mangle, no per-call-site specialisation. The whole mechanism is
absent:

```bash
$ grep -rn 'mono_instances\|subst_tyvars' rust/crates
$                                    # no matches, and none are expected
```

The policy is stated at the site that would most obviously have wanted the
escape hatch — `Ctx::func_shape_eta` (`rust/crates/lower/src/lower.rs:2823`),
whose doc comment (`lower.rs:2804`) reads:

> The ABI stays fully erased: **one emit per definition, no monomorphisation,
> no binary growth.**

Sky's Go ABI is **erased** (§ the status banner above, and §3): a user ADT is an
`rt.SkyADT` bag, a parametric record alias is a struct with `any`-erased type-var
fields, a tuple is `rt.T2[any,any]`. Erasure is what makes one emit per
definition sufficient. A monomorphiser would have to un-erase that ABI first, and
would buy binary growth proportional to the instance count for it.

**When a value's Go shape does not match its slot, the lever is eta-expansion at
the statically-known shape — not specialisation.** `func_shape_eta`
(`lower.rs:2823`), `kernel_value_eta` (`lower.rs:3349`) and `lower_ctor_value`
(`lower.rs:3363`) all emit a closure *at the target shape* whose params narrow
inward and whose result widens back. Both `from` and `to` are concrete `GoTy`s at
that point, so the adaptation the compiler can already prove is emitted directly
and the `rt.Coerce` — with its `reflect.MakeFunc` thunk paying a reflect dispatch
per element — disappears. `func_shape_eta` returns `None` (leaving the runtime
coerce in place) in **four** cases: the source is not itself a Go func; the
arities differ; the source expression is a call rather than a literal, ident or
selector (`lower.rs:2807-2822`); or a param/result narrowing would REBUILD a
slice or map, trading an O(1) reflect box for an O(n) copy
(`lower.rs:2832-2847`). Full catalogue:
[`14-runtime-narrowing-taxonomy.md`](14-runtime-narrowing-taxonomy.md) §5.1.

> **Why this section is written this way.** The removed text described the
> monomorphiser in the present tense with no aspirational marker, and **the same
> wrong architectural conclusion was reached from it three separate times**.
> Twice an optimisation was filed as "irreducible — would require monomorphising
> every call site", and both times it was closed instead by eta-expansion at a
> statically-known shape, one emit per definition, no binary growth:
> `docs/perf/runs/hof-dispatch-20260815/` (**1.36× throughput**, ranges
> non-overlapping) and `docs/perf/runs/typed-destructure-20260815/` (**1.34×
> throughput**, ranges non-overlapping). Before concluding that anything here
> needs monomorphisation, check whether the shape is statically known at the
> emit site — it usually is, and then the answer is an eta-expansion.
>
> `docs/history/compiler/sky-compiler-architecture.md` §5.3 retracted the same
> claim on 2026-08-15 ("Both halves were wrong, and together they are why this
> category was filed as irreducible"). That retraction landed in the *legacy*
> reference while this — the **primary** one — still described the
> monomorphiser as real, which is how the conclusion came back a third time.

### 5.2 DCE — a demand-driven worklist inside `lower_program_cfg`

DCE is real, but it is **not** the salsa `reachable(project)` query the previous
text described, and there is no `Dce` module, no `Ref` ADT, and no
`go_items`-consults-a-reachability-set step. Nothing named `Dce`, `reachable`,
`expandCtorClosure` or `sideEffectRoots` exists in `rust/crates`.

What exists is simpler: lowering **only ever lowers what it reaches**, and
reachability is discovered as a side effect of lowering
(`rust/crates/lower/src/lower.rs:611-685`).

- **One root**: `main` in the entry module (`lower.rs:592-613`). Not a root list
  — a single `DefId`. A program with no `main` returns an empty `LowerOutput`.
- The worklist is `Vec<DefId>` seeded with that root; each `lower_def` records
  the defs its body referenced in `Ctx::discovered`, which are pushed onto the
  worklist if not already `seen` (`lower.rs:671-675`). Unreached defs are never
  lowered, so they are never emitted — DCE by construction rather than by a
  subsequent filter.
- A **kernel-alias** def is skipped rather than emitted (`lower.rs:625-629`): it
  is inlined at the call site, and only a value-reference needs a wrapper.
- **Type declarations** get a second, separate BFS: `Ctx::used_types` accumulates
  Go type names actually mentioned in emitted code, and a walk over those emits
  only the reachable type decls (`lower.rs:687` onward).

Determinism (L4) is preserved differently than the old text claimed. `discovered`
is an ordered `Vec`; the two set drains are order-*independent* because they only
union into another set (`lower.rs:666-670`); `used_go_types` is sorted before it
drives emission; `ffi_used` is a `BTreeSet`. So the randomised `HashSet`
iteration order never reaches the output.

The incrementality claim was also aspirational: this runs eagerly inside
`lower_program_cfg`, once per program, and is not a tracked query. The LSP does
not get "unused" diagnostics out of it.

## 6. The central goal — coercion is the exception, enumerated

The typed IR makes `Coerce` a node the lowerer must *justify*. Every insertion
site is one of a small allowlist — **nine sites, all in `lower.rs`**, each
stamping a `CoerceReason` (`ir.rs:71-91`) that renders as a `/* … */` comment.
The full catalogue, with each site's line and its floor classification, is
[`14-runtime-narrowing-taxonomy.md`](14-runtime-narrowing-taxonomy.md) §3.

> **There is no `classify_coercion`.** An earlier version of this paragraph said
> the allowlist was enforced by a `classify_coercion` that "returns the
> `CoerceReason` and `bug!()`s on anything else". No such function exists
> (`grep -rn classify_coercion rust/crates` returns nothing). The allowlist is
> enforced by there being only nine construction sites, which
> `grep -rn 'CoerceReason::' rust/crates/lower/src/lower.rs` enumerates — not by
> a runtime check.
>
> **The reason is inferred from the shape, and is often wrong about the origin.**
> `coerce_if_needed` stamps `FfiReturn` on *any* `any → T` narrowing
> (`lower.rs:2736-2740`), so a kernel return and a string-concat operand carry
> `/* FFI return */` too. `WireDecode` and `TeaDispatch` are never stamped by the
> lowerer at all. Do not census origins by the comment; see doc 14 §3.1.

Mapping the 8 documented residual classes
(`docs/history/v0.17/rt-coerce-residual-surface.md`) onto the rewrite:

| # | Haskell residual class | Sites (26-ui) | Fate under the typed IR |
|---|---|---|---|
| 1 | Sealed-iface ctor narrowing | 80+ | **Deleted for APP-module ADTs**, where sealed-iface emission (Haskell #677, deferred) is the default: a ctor already returns the interface type, so `from == to`, no wrap. **NOT deleted for stdlib ADTs** — `should_seal_prefix` (`lower.rs:1774-1778`) excludes every `Sky_Core_*` / `Std_*` / `Sky_Http_*` union, so `Std_Ui_Element` and `Std_Ui_Attribute` stay on the `rt.SkyADT` bag and every payload read narrows. That is the largest open bucket; doc 14 §4.5. |
| 2 | Parametric record-alias | 63+ | **Deleted** for typed paths — `Cfg_R[Msg]` flows structurally (§3). Survives *only* at a genuine `any` source (JSON/DB row) as reason `WireDecode`. |
| 3 | Typed list narrowing `AsListT[T]` | 458+ (dominant) | **Deleted** for typed literals — `SliceLit(GoTy, …)` is born typed. Survives only wrapping a genuinely-`any` runtime slice (`WireDecode`). |
| 4 | Container Maybe/Result/Task | 15+ | **Deleted** for typed paths — containers are `Named("rt.SkyMaybe",[T])`; the payload type is carried, not re-narrowed. |
| 5 | Primitive narrowing | 6 | **Irreducible floor.** HM-structural ↔ Go-nominal join. Kept as `PrimitiveJoin`; caught by the panic floor (08). |
| 6 | Tuple narrowing | 57+ | **Deleted** for typed tuples — `Tuple(vec![A,B])` renders `rt.T2[A,B]` directly. |
| 7 | Map/Dict narrowing | 5+ | Survives only at genuine `any` source (`WireDecode`). |
| 8 | Generic-param erasure | 3+ | **Deleted for parametric RECORD ALIASES** — `Cfg_R[Msg]` carries its args and a `GoTy::TyVar(id)` in scope unifies by `==`. **NOT deleted for top-level DEFS.** All three `GoFuncDecl` construction sites hard-code `type_params: Vec::new()` (`lower.rs:2252`, `:2263`, `:2422`), so no Sky def has ever carried a `GoTy::TyVar`: a polymorphic def's `List a` param erases to `[]any` and every typed caller widens it element-by-element at R1. Doc 14 §3 **R12**. |

What remains is a **floor plus a residue**, and the two are not the same thing.
The floor is values that enter Sky as genuine `any` — a **Go FFI return**, a
**gob/JSON wire decode**, a **TEA `reflect.MakeFunc` dispatch**. The residue is
closeable narrowings that have not been closed: the stdlib-ADT payload reads
(row 1 above), the kernel-return narrowing, and the string-concat operand. The
authority on which is which is
[`14-runtime-narrowing-taxonomy.md`](14-runtime-narrowing-taxonomy.md) §4, and
its §1 test is what separates them: **both shapes known at emit time →
closeable; a shape that exists only at run time → floor.** The
reproducibility + soundness gates (L4/L6, tested in
[`11`](11-testing-and-verification.md)) assert the coerce-site count on the
corpus stays at the floor and never regresses toward the Haskell surface.

## What this crate hands to codegen

A `Vec<GoItem>` per module in which **every `GoExpr` carries a `GoTy`, every type
argument is a `GoTy`, every name is an interned already-mangled `GoName`, and
every `Coerce` is justified**. Codegen ([`08`](08-go-codegen.md)) never asks "what
type is this?" — it only renders. That separation is L9 realised: the *lowering*
owns types; the *codegen* owns bytes.

### The Go it hands over must be cheap to compile (v0.25.18)

The shape of the IR also sets what `go tool compile` pays. Two shapes cost the
Go compiler far more than their size, because Go inlines every directly-called
closure and copies nested bodies once per enclosing level:

- **Tail `if` / `case` / `let`.** Each lowers to a typed IIFE
  (`GoExprKind::Block`). In tail position, `return func() T { … }()` nested one
  closure per `else if` or per inner `case`. The last lowering step,
  `shape::flatten_tail_blocks` (`rust/crates/lower/src/shape.rs`), splices such
  a block into the enclosing body as statements (a `GoStmt::Scope` when it
  declares locals) whenever its type is the enclosing result type. An IIFE in
  any other position, or of another type, stays.
- **Curried function values of arity ≥ 3.** A record constructor handed to
  `Codec.object`, or a boxed multi-argument function, was one `func(any) any`
  per parameter, each capturing all the parameters before it (O(n²) for the
  compiler). `Ctx::curried_any` emits one flat closure over an argument slice
  instead, `rt.CurryN(n, func(_ps []any) any { … })`
  (`runtime-go/rt/curry.go`). Arity 1 and 2 keep the nest.

On a 22k-line Sky.Spa app these took the compile of package `main` from 5.6 GB
to 2.2 GB (go1.26.1), and the embedded console's package from 4.8 GB to 0.5 GB,
which also let the console build with inlining on again.
`rust/crates/sky/tests/go_compile_shape.rs` pins both: no emitted function nests
closures more than 10 deep, and the build's largest Go process stays under a
measured budget.

### No Go function grows with the square of a `case` (v0.35.4, #547)

Flattening makes a whole tail `if` / `case` tree one Go function. For a very
large `case` (an app's `update` with thousands of arms, the Sky.Spa split's
`spaDecodeFollow`) that function cost more than its size. Go gives a function
one frame holding every local of every arm (it shares no slot between
address-taken locals, and an arm's variant binder captured by a closure is
one), and one stack map per distinct set of live locals at a call, so the
stack-map table grows with locals × calls. On a large production web:app one
`update` had a 297 MB table (`gclocals·…`), and a WebAssembly module keeps its
read-only data in linear memory: the client started at 350 MB. A larger one
did not build at all (`function too big: … exceeds 65536 blocks`, the Go wasm
backend's limit).

The pass after flattening, `shape::outline_large_branches`, bounds each
function. In a body over `OUTLINE_FUNC_BUDGET` IR nodes:

- a terminating branch body with no `continue` becomes `return
  rt.Outline(func() T { … })`;
- the straight-line work before a TCO `continue` moves into
  `rt.Outline(func() struct{} { …; return struct{}{} })`, which assigns the
  loop parameters through the capture;
- a run of `if` arms over `OUTLINE_CHUNK` nodes becomes chunks,
  `_oN := rt.OutlineStep(func() rt.Step[T] { … })`, then `if _oN.K == 1 {
  return _oN.V }` and `if _oN.K == 2 { continue }`; inside, `return e` is
  `rt.StepReturn[T]` of `e`, `continue` is `rt.StepJump[T]()`, and the end is
  `rt.StepNext[T]()`.

Before these, a long `else if` chain is rewritten `if c { A }; rest` (when
`A` terminates), so it is a flat run the chunking cuts, and an outlined body
still over the budget gets the same steps inside. A list that terminated
before chunking ends with `panic(rt.Unreachable("chunk"))`. Closures capture
by reference, so every read and assignment keeps its meaning; `rt.Outline` / `rt.OutlineStep` are `//go:noinline`
(`runtime-go/rt/outline.go`), so the inliner cannot copy a body back. The pass
changes no `rt.Coerce` and no runtime contract. The new closures get no
`rt.StackGuard` (`guard_stack` runs before the pass); the guarded functions
around them still measure the stack. The large client went from 350
MB to 50 MB. The unit tests are in `shape.rs`; `scripts/spa-memory-e2e.sh`
measures the wasm memory of a counter and two generated large clients in
Chromium and WebKit.

### A closure over a record captures only the fields it reads (v0.35.5, #547)

A Go closure keeps alive every local it names. Sky lowers a record to a Go
struct value, so a lambda that reads `o.encFields` kept the whole of `o`
alive, with every list and function it holds. `Std.Codec.field` made such a
closure at every step of a `|> Codec.field` chain, so a codec of n fields kept
all n intermediate builders alive (32 MB for 400 fields; a large web:app
client's wasm memory grew by 58 MB at sign-in).

`capture::hoist_captured_fields` (`rust/crates/lower/src/capture.rs`), after
`flatten_tail_blocks` and before the outlining pass, reads each such field
once where the closure is made: `_cfN := o.f` immediately before the statement
that creates the closure, which then reads `_cfN`. A Sky record is immutable
and a Go struct value has no nil, so the read is pure, total and gives the
value the closure would read later. It applies only when the closure uses the
local through field reads alone, the local's Go type is a lowered record
struct, the function never assigns the local (TCO parameters, record-update
temporaries), the closure does not declare the same name, and the closure is
not called where it is made. It adds no `rt.Coerce`. The unit tests are in
`capture.rs`; `rust/crates/sky/tests/closure_capture_memory_flow.rs` measures
the live heap of a 400-field codec and a 2,000-step user builder.

A wasm client's own package compiles without inlining
(`go_cmd::MAIN_GCFLAGS_WASM`): the inliner copied each callee's locals, whole
Model records among them, into every caller's frame, and the stack maps of
those frames are read-only data a WebAssembly module keeps in linear memory
(11.2 to 6.7 MB on a large client; outlining smaller pieces did not shrink
them).

### A CAF's initialiser is a named function, never a closure in its accessor

A zero-parameter top-level binding (a CAF) is memoised through `rt.LazyCaf`
(`runtime-go/rt/lazycaf.go`). `lower_def` (CAF memoisation, in
`rust/crates/lower/src/lower.rs`) emits it as three items:

```go
var X__caf rt.LazyCaf[T]
func X__cafInit() T { <the binding's body> }
func X() T { return X__caf.Get(X__cafInit) }
```

It used to be `func X() T { return X__caf.Get(func() T { <body> }) }`. The
accessor is a one-line function, so Go inlines it into every caller, and the
closure literal, with every closure nested in it, was copied and compiled once
per call site. A Sky.Spa backend's Model wire codec is one CAF that every RPC
codec reads, so a generated backend at 200 Model fields compiled 100,681
functions, 82,216 of them copies of that one initialiser (62 s and 6.1 GB in
`go build`). Go inlines only direct calls, so a function passed by name is
compiled once. The accessor stays small and is still inlined.

Laziness, once-only evaluation and the session-stamp clearing all stay in
`LazyCaf.Get`, unchanged. A self-referential binding is still never memoised.
A profile or stack frame in `X__cafInit` reports as the binding `X`
(`demangleFrame` in `runtime-go/rt/profile.go`), as the closure `X.func1` did.
`rust/crates/codegen/tests/caf_accessor_shape.rs` pins the emitted shape.
`rust/crates/sky/tests/caf_inline_scale_flow.rs` counts the Go back end's
compiled functions (`-gcflags=sky-app=-bench`) for one CAF read by `n` and `2n`
functions, and fails when the count grows more than 2.3 times.
