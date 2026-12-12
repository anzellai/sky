# 14 — Runtime-Narrowing Taxonomy (origins, floor, levers)

> **Status: primary. This is the floor authority for the Rust compiler.**
>
> Every claim below is traceable to a line of Rust source, Go runtime source, a
> committed gate golden, or a committed measurement run. Where a claim from the
> legacy Haskell reference could not be verified against the Rust compiler it is
> marked **UNVERIFIED** and NOT carried over. Where a quantity is not measured it
> says **UNMEASURED** rather than a plausible number.
>
> **What this replaces.** `docs/history/compiler/sky-compiler-architecture.md` §6
> (rt.Coerce origin catalog), §7 (architectural levers) and §8 (irreducible
> floor). That document describes the **retired Haskell** pipeline; its §6 table
> cites `Compile.hs` line numbers. It is retained for historical context only.
> Cite **this** document for the Rust compiler. The legacy §6 numbers are mapped
> to the new ones in §6 — they are not
> silently renumbered, because prior commits, docs and agent transcripts cite the
> old numbers and will be read again.

---

## 0. Why this document exists

The legacy §6/§7/§8 taxonomy was the only place the repository defined "what is
closeable and what is floor", and `CLAUDE.md` §0.3 mandated citing it. So a rule
designed to stop optimism-without-mechanism was pointing at a **different
compiler's** architecture.

It cost real work. The legacy claim that closing its category 6 "requires
monomorphising every HOF call site into a generated typed dispatcher (Go binary
size explodes)" produced the same wrong conclusion **three times**. It was closed
twice by eta-expansion at a statically-known shape — one emit per definition, no
monomorphisation, no binary growth — measured 1.36× and 1.34×
(`docs/perf/runs/hof-dispatch-20260815/`,
`docs/perf/runs/typed-destructure-20260815/`). The retraction landed in the
*legacy* document while this — the **primary** one — still described a
monomorphiser as real, which is how the conclusion came back a third time
(`07-lowering-and-ir.md` §5.1).

This document is written to be cited by agents. Treat anything it states without
evidence as the next three wrong conclusions; that is why it is explicit about
what it does not know.

---

## 1. The distinguishing test

**If both the value's Go shape and the slot's Go shape are known at emit time,
the narrowing is closeable. If either shape only exists at run time, it is
floor.**

That test — and not a category name — decides floor membership. It is the test
that separated the two `reflect.MakeFunc` populations that had been described in
near-identical prose and were therefore filed together:

* A `func(Attr) bool` flowing into a `func(any) bool` slot: **both shapes are
  `GoTy`s in hand** at `Ctx::coerce_if_needed`
  (`rust/crates/lower/src/lower.rs:4666`). Closeable — and closed, by
  `func_shape_eta` (`lower.rs:4776`).
* `sky_call(app.view, model)` (`runtime-go/rt/live.go:4143`): the runtime holds
  `app.view` as `any` and cannot name the user's `Model`. Floor.

Corollary, and the reason the legacy floor estimate was ~10× too large: **a
category is not floor because it reaches `reflect`.** It is floor because a shape
is absent at emit time.

---

## 2. What the Rust compiler actually emits

### 2.1 The token surface

The narrowing/erasure vocabulary of emitted Go is a closed, gate-enforced set:
`TRACKED` in `rust/crates/xtask/src/coerce_floor_gate.rs:116-150`. A second gate
(`corpus::emit_shape`'s `narrowing_set_matches_coerce_floor`) reads that same
accessor rather than keeping a copy, so the two cannot drift.

| Family | Tokens | Runtime definition |
|---|---|---|
| general narrowing | `rt.Coerce[T]` | `runtime-go/rt/rt.go:5887` |
| primitive | `rt.AsInt` `rt.AsString` `rt.AsBool` `rt.AsFloat` `rt.AsRune` | `rt.go:2499` and neighbours |
| lenient primitive | `rt.AsIntOrZero` `rt.AsFloatOrZero` `rt.AsBoolOrFalse` | `rt.go:2541` … |
| wire-decode primitive | `rt.CoerceString` `rt.CoerceInt` `rt.CoerceBool` `rt.CoerceFloat` | `rt.go:6248-6254` |
| list | `rt.AsList` `rt.AsListT[T]` `rt.AsListAny` | `rt.go:2222` / `rt.go:2321` |
| tuple | `rt.AsTuple2` `rt.AsTuple2T` `rt.AsTuple3` `rt.AsTuple3T` | `rt.go:1534` / `rt.go:1589` |
| dict | `rt.AsDict` `rt.AsMapT` `rt.AsMapAny` | `rt.go:4998` / `rt.go:2410` |
| reflective | `rt.Field` `rt.SkyCall` | `rt.go:5772` / `rt.go:10565` |

The cost classes the gate ratchets on are **adapter** (a `reflect.MakeFunc`
thunk — cost per *invocation* of the adapted func), **dispatch** (`rt.SkyCall`),
and **narrow** (at most one assertion or one container rebuild per evaluation of
the site).

> **The `adapter` invariant, and the one construct that violates it textually.**
> `classify()` (`coerce_floor_gate.rs`) keys purely on the emitted TEXT: a
> `rt.Coerce[T]` whose `T` begins with `func(` is counted as an `adapter`, on the
> premise that a func-targeted `rt.Coerce` runs `makeFuncAdapter` / `reflect.MakeFunc`.
> That premise holds for the PRIMARY func-adapt path — `coerce_if_needed`'s
> `func_shape_eta` miss (§5.1), which emits a bare `rt.Coerce[func(…)…]`.
>
> It does NOT hold inside the reflection-free func-slot type-switch the `Ctx::widen`
> / `box_func_value` workstream emits (`crates/codegen/src/lib.rs`, the `GoTy::Func`
> arms). `box_func_value` boxes every widened func value into the canonical curried
> `func(any) any`, and the narrow-back switch recovers it reflection-free in two
> arms — an exact-shape assertion, then a static uncurry of `func(any) any`. Its
> trailing `reflect.MakeFunc` fallback is reached only by a genuinely divergent Go
> func shape and is dead for any widen-boxed source. That tail is emitted as
> **`rt.CoerceFuncSlot[T]`** — behaviourally identical to `rt.Coerce`, but a
> DISTINCT, census-UNTRACKED name — precisely so a dead fallback is not counted as
> a live adapter. `CoerceFuncSlot` is deliberately absent from `TRACKED`; a future
> classifier must keep it that way (or track it as its own class), and must never
> "recover" the count by matching the raw `func(` text, which would re-introduce
> the false positive. The `narrow` count RISES in exchange (§7): the reflection-free
> uncurry emits explicit per-argument `rt.AsInt` / `rt.AsString` / `rt.Coerce[any]`
> narrows where a single opaque reflect dispatch stood before — one coarse token
> traded for N precise ones.

### 2.2 The five `CoerceReason` values, and what each renders as

`CoerceReason` (`rust/crates/lower/src/ir.rs:71-91`) is stamped at the emission
site and rendered as a `/* … */` comment. The exact rendered forms are locked by
`rust/crates/codegen/tests/render_shapes.rs:130-248`:

| Reason | Rendered | Locked at |
|---|---|---|
| `GenericErase` | `/* generic erase */ rt.Coerce[Main_Model_R](x)` | `render_shapes.rs:141` |
| `FfiReturn` | `/* FFI return */ rt.AsListT[int](xs)` | `render_shapes.rs:156` |
| `WireDecode` | `/* wire decode */ rt.AsMapT[string](d)` | `render_shapes.rs:173` |
| `PrimitiveJoin` | `/* primitive join */ rt.AsInt(x)` | `render_shapes.rs:189` |
| identity (`from == to`) | *elided entirely — no comment, no op* | `render_shapes.rs:230` |

The `to` type — not the reason — selects the runtime helper: a `List` narrowing
goes through `rt.AsListT[T]` and never `rt.Coerce[[]T]`; a `Dict` narrowing goes
through `rt.AsMapT[V]` because Go maps are invariant and `rt.Coerce[map[…]…]`
would panic (`render_shapes.rs:146`, `:161-163`).

---

## 3. The origin catalogue — the emission allowlist

The Rust lowerer inserts a `Coerce` node at exactly **nine** sites. This is the
whole list; it is `grep`-checkable:

```bash
grep -rn 'CoerceReason::' rust/crates/lower/src/lower.rs
```

| # | Site | Origin | Reason stamped | Closeable? |
|---|---|---|---|---|
| **R1** | `lower.rs:4666-4703` (`coerce_if_needed`) | value's `GoTy` ≠ slot's `GoTy`, after `func_shape_eta` declined | `FfiReturn` if source is `any`, else `PrimitiveJoin` | **case-by-case** — this is a fall-through, not an origin |
| **R2** | `lower.rs:4720-4731` (`eta_narrow`) | inside an eta wrapper: the erased HOF slot being un-erased at the boundary the wrapper exists to create | `GenericErase` | **already the closed form** — this is the *replacement* for an adapter, not a defect |
| **R3** | `lower.rs:7589-7612` (`ffi_coerce_arg`) | narrowing an argument into a typed Go FFI parameter slot (`rt.FfiT_*`) | `FfiReturn` | **floor** — the Go signature is the authority |
| **R4** | `lower.rs:7627-7648` (`ffi_emit_call`) | **genuine Go FFI return**, `any → actual` | `FfiReturn` | **floor** (§4.1) |
| **R5** | `lower.rs:9118-9147` (`kernel_call_lowered`) | **runtime kernel** call return, `any → actual` | `KernelReturn` (since #230; `FfiReturn` for an `rt.Ffi_*` call, which is R4) | **closeable** (§4.4) |
| **R6** | `lower.rs:11755-11767` (the `rt.SkyADT` `Fields[i]` arm of `pattern_test`) and `:11843-11859` (the sealed-variant arm); since v0.27.0 also `narrow_erased` via `narrow_ctor_subject` / the `Pattern::Alias` arm of `pattern_test` | ADT payload: `SkyADT.Fields[i]` is `any`, narrowed to the sub-pattern's type — including a sub-pattern under an `as` binding, and any ctor pattern whose subject reaches it erased | `GenericErase` | **closeable for app ADTs (already), blocked for stdlib ADTs** (§4.5) |
| **R7** | `lower.rs:11461-11527` (the tuple arm of `pattern_test`) | tuple pattern: `rt.T2.V{i}` erased field | `GenericErase` | **closeable** — `GoTy::Tuple` already renders `rt.T2[A,B]` when both are known |
| **R8** | `lower.rs:11938-11987` (`bind_field_pat`) | record / `Maybe` field pattern on an erased named field | `GenericErase` | **closeable** where the nominal is known |
| **R9** | `lower.rs:13089-13104` (`coerce_to_str`) | operand of a Go string `+` that is not statically `string` | `FfiReturn` ← **mislabelled** | **closeable** — it is downstream of whatever produced the `any` |

Two further **narrowing emissions that are not `Coerce` nodes**, and therefore do
not appear in that grep:

| # | Site | Origin | Emits |
|---|---|---|---|
| **R10** | `rust/crates/lower/src/goty.rs:632-649` | a genuinely OPEN record row (`ext = Some(ρ)`) that matched no nominal — lowered to `GoTy::Any` deliberately, so field reads route reflectively | `rt.Field` / `rt.RecordUpdate` |
| **R11** | `lower.rs:5197-5212` (`Expr::Access` on an `any` base), `:5307-5312` (`Expr::Accessor`), `:11555-11573` (record pattern) | field read on a value whose Go type is `any` (the R10 consequence, plus the row-poly param→result erasure in `lower_def`, `lower.rs:3585-3592`) | `rt.Field` |
| **R12** | `lower.rs:3566` (`lower_def`) | **polymorphic-def signature erasure.** A top-level Sky def's type variables erase to `any`. Before #229 `GoFuncDecl.type_params` was empty at every construction site of `lower_def` (the CAF initialiser `lower.rs:3884`, the CAF accessor `:3934`, the function `:3952-3963`). Since #229 (lever §5.5) a qualifying annotated def is a Go generic (`lower/generic_sig.rs:92`, `qualify`) and a direct call instantiates it (`lower.rs:6977`, `generic_call_targs` at `:3138`). The residual (§7) still erases: the def's own signature carries no narrowing, the cost lands on the CALLER, which widens a typed slice element-by-element at **R1**. Hidden numeric params are a separate case (`number_params`, `lower/numeric.rs:36`). | surfaces as R1: `rt.AsListT[any]` on the argument, `rt.Coerce` per element inside the `func_shape_eta` wrapper, `rt.Coerce` on the result |

`rt.RecordUpdate` (`rt.go:3760`) is a reflective record rebuild and is **not** in
`TRACKED` — see §8.

**R12 is why a census of R1 under-attributes this class.** R1 is a fall-through,
so the widening is filed under "no better shape was known" when in fact the shape
was known at both ends and the *callee's signature* was the thing that could not
express it. `07-lowering-and-ir.md` §6 row 8 asserted this class "Deleted"; that
is true for parametric record aliases (`Cfg_R[Msg]`, `TypeEnv::record_params`)
and false for defs. Corrected there, and recorded here, because a primary
reference asserting a false close is the exact failure §0 of this document was
written about.

The lever is §5.5.

### 3.1 The `CoerceReason` comment is NOT the origin catalogue

**Read this before censusing origins by the emitted comment.**

`coerce_if_needed` infers the reason from the *shape alone* — any `any → T` it
sees is stamped `FfiReturn` (`lower.rs:4688-4692`). The overwhelming majority of
`/* FFI return */` comments in emitted Go therefore have **nothing to do with Go
FFI**. A kernel returning `any` (R5), a string-concat operand (R9), and a genuine
`Ffi.callPure` result (R4) all render the same comment.

The codebase already knows this. `eta_narrow`'s doc comment
(`lower.rs:4708-4719`) says so in as many words:

> Reusing the generic inference here would file every one of these under "FFI
> return" and quietly corrupt the doc-08 §6 origin catalogue — the same catalogue
> that decides which categories are lowering-closeable and which are floor.

That fix was applied **only inside eta wrappers**. Sites R1 and R9 still
stamp `FfiReturn` for non-FFI origins. R5 stamps `KernelReturn` since #230
(`/* kernel return */`), so a kernel return is no longer counted as an FFI
return.

Two consequences a reader must not get wrong:

1. **A count of `/* FFI return */` is not a count of floor sites.** It is an
   upper bound on `any`-sourced narrowings, attributed to the wrong origin.
2. **`WireDecode` and `TeaDispatch` are never stamped by the lowerer at all.**
   `grep -rn 'CoerceReason::WireDecode\|CoerceReason::TeaDispatch'
   rust/crates/lower` returns nothing; the only uses are in
   `codegen/tests/render_shapes.rs`. Both variants are reachable only from the
   render tests. So the two categories the legacy document called the irreducible
   floor **are not observable in the Rust compiler's own attribution** — because
   in the Rust compiler they do not happen in emitted Go at all
   (§4.2, §4.3).

---

## 4. Floor and not-floor, on Rust evidence

### 4.1 Go FFI return (R3 + R4) — **FLOOR**

`lower.rs:7627-7648` wraps a foreign call whose Go result is `any` in a narrowing
to the Sky-side type. The Go function's signature is the authority on the value's
shape and the compiler reads it through the FFI surface, but the *value* arrives
as `interface{}` at run time. The slot's shape is known; the value's is not.
Floor by §1.

**Scope, stated precisely:** floor means *this narrowing*. It does not mean the
FFI subsystem is unimprovable. The legacy §8.1 escape (typed wrapper shims from
`tools/sky-ffi-inspect`) is a real design and remains **UNVERIFIED** against the
Rust `ffi` crate — no one has costed it here. Do not cite it as either available
or refuted.

### 4.2 Wire decode (R = none) — **FLOOR, and not in emitted Go**

The Rust lowerer emits no `WireDecode` narrowing (§3.1). Wire
decoding happens **inside the runtime**: `runtime-go/rt/db_decoder.go` (10
`SkyCall` sites), the session-store gob round trip, and the Sky.Live message
decode path. Those decoders return `any` because the bytes on the wire do not
carry the Go type.

Two things follow, and they matter for how a claim is worded:

* A census of emitted `main.go` (which is all `xtask coerce-floor` sees —
  `coerce_floor_gate.rs:84-88`) **cannot see this category at all**. Zero
  wire-decode tokens in the golden is not evidence the category is closed.
* The emitted side is not entirely absent from the picture: for a **sealed** ADT
  the lowerer emits a per-variant typed JSON factory into `init()`
  (`lower.rs:2551`, `rt.RegisterAdtVariant` with `rt.JsonUnmarshal` per
  field). That is a generated typed decoder for exactly the shape the legacy §8.2
  said would require "code-generated per-Msg decoder (large compile-time cost)".
  It exists, for app-module ADTs. **How much of the wire-decode floor it actually
  removes at run time is UNMEASURED.**

### 4.3 TEA dispatch (R = none) — **FLOOR, and it is not one call**

The runtime holds the user's `view` / `update` / `subscriptions` as `any` and
cannot name their types. `sky_call` (`live_core.go:3325`) does
`reflect.ValueOf(f).Call(...)`; `sky_call2` (`live_core.go:3371`) the two-argument
form.

The often-repeated summary — "the ONE `sky_call(app.view, model)` per interaction"
— is right about `view` and **wrong as an enumeration of the boundary**. The TEA
boundary in `runtime-go/rt/live.go` is:

| Call | Line | When |
|---|---|---|
| `sky_call2(app.update, msg, model)` | `live.go:4013` (also `:1979`, `:2004`) | per interaction |
| `sky_call(app.view, model)` | `live.go:4143` | per interaction |
| `sky_call(app.view, model)` again | `live.go:4154` | dev-only, opt-in `SKY_LIVE_VIEW_DETERMINISM_CHECK` |
| `sky_call2(app.guard, msg, model)` | `live.go:3976` | per interaction, when a guard is configured |
| `sky_call(app.subscriptions, model)` | `live.go:4708` | per subscription recompute |
| `sky_call(app.init, req)` | `live.go:2641`, `:1423` | per session |
| `sky_call(app.onNavigate, page)` | `live.go:1970` | per navigation |
| `safeSkyCall(msg, value)` / curried walk | `live_core.go:2779`, `:2791` (`safeSkyCall`), `live.go:2071` | per event-handler application |
| `sky_call(task, nil)` / `sky_call(toMsg, result)` | `live.go:4536`, `:4538` | per `Cmd.perform` |

All of these are floor **as calls**: the callee's shape exists only at run time.

`msg_dispatch.go` is the standing counter-move: per-Msg typed dispatch registries
populated from emitted `init()` blocks (`RegisterMsgUpdate` /
`RegisterMsgVariant` / `RegisterMsgDecoder`), consumed at `sky_call2`
(`msg_dispatch.go:243` onward, "Stage 6"). That narrows the *work inside* the
reflect call; it does not remove the reflect call. Its measured effect is
**UNMEASURED** in the committed perf corpus.

### 4.4 NOT floor: the kernel return (R5)

Every runtime kernel is `any`-based by ABI (`func String_append(a, b any) any`),
so `kernel_call` narrows the result at `lower.rs:9118-9147` and stamps
`FfiReturn`. It is not an FFI return and it is not floor: the kernel's real
result type is known to the compiler — `kernel_runtime_arity`
(`lower.rs:9155`) already reads a per-symbol table, and
`dict_typed_key_specialised` (defined `lower.rs:3441`, applied at
`lower.rs:7848`) already re-targets a kernel call
at a typed entry point (`rt.Dict_toListIntKey`) when the key type is known. The
same lever — a typed kernel entry point selected at emit time — applies to
returns.

**Measured (#230).** Since #230 the R5 narrowing carries its own comment,
`/* kernel return */` (`CoerceReason::KernelReturn`), and `xtask coerce-floor
--write-reasons` commits the census by reason comment and, for R5, by kernel
to `docs/coverage/coerce-floor-reasons.tsv` (generated, never hand-typed).
Before any #230 routing, over all 86 rows (narrow 14454, adapter 0): `kernel
return` 800, `FFI return` 4862, `generic erase` 3652, `primitive join` 936,
no comment 4204. R5 is therefore about 5.5% of the narrow tokens; the largest
R5 families are `List.map` (60), `Char.toCode` (45), `String.fromInt` (43),
`List.reverse` (38) and `Db_storeProblem` (36), each on a path the existing
twins do not reach (an erased argument or an erased result type). Read the
file, not this paragraph, for the current numbers.

### 4.5 NOT floor, but blocked: stdlib ADT payloads (R6)

An ADT lowered as the erased bag (`type Name = rt.SkyADT`,
`codegen/src/lib.rs:184`; `SkyADT{Tag int; SkyName string; Fields []any}`,
`rt.go:4153`) forces a narrowing on every payload read. An ADT lowered as a
**sealed interface** (`GoTypeDef::SealedIface`, constructed at `lower.rs:2559`)
does not — the variant struct has typed `V{i}` fields.

Which one you get is decided by `sealed_unions` (`lower.rs:732-760`), and the
predicate has two clauses:

1. `should_seal_prefix` (`lower.rs:2683-2687`) — **excludes every `Sky_Core_*`,
   `Std_*` and `Sky_Http_*` ADT.**
2. every variant field type must resolve unambiguously.

So `Main_Msg` is sealed; **`Std_Ui_Element`, `Std_Ui_Attribute`,
`Sky_Core_Error`, `Std_Money` are not.** The stated reason is a runtime contract,
not a type-system limit (`lower.rs:2670-2682`): the runtime constructs those
values directly as `rt.SkyADT`, and `rt.SkyADT` does not implement the
`SkyVariant` interface, so sealing them would make runtime-produced values fail
the user-side variant assertion.

This is load-bearing, because the legacy category 11 was specifically about the
**`Element` / `Attribute` walker** — the exact set `should_seal_prefix` excludes.
`07-lowering-and-ir.md` §6 row 1 says that class is "**Deleted.** Sealed-iface ADT
emission … is the default here". **That is true for app-module ADTs and false for
stdlib ADTs**, and the stdlib ones are where the volume is: `26-ui-showcase`,
whose entire content is `Std.Ui` primitives, carries `narrow=446` in the golden.

**Classification: closeable in principle, blocked by a runtime contract.**
Closing it means making the runtime's directly-constructed `Std.Ui` values
satisfy the sealed representation. That is a floor-touching tactic under
`CLAUDE.md` §0.3 rule 5 and needs user authorisation before iterations are spent.

### 4.6 NOT floor by the test, but floor today: open rows (R10 / R11)

`goty.rs:632-649` erases a genuinely open record row to `GoTy::Any` **on
purpose**, and its comment calls the consequence "the documented irreducible
floor". The reasoning is sound and worth preserving: lowering an open row to a
closed anonymous struct physically DROPS the fields not named in the row, so a
`Dict k (List Record)` whose record is field-accessed silently loses `name`. The
erasure buys "no Sky program can ever silently lose record fields" at the price
of a reflective `rt.Field`.

By §1 this is floor — the value's shape is genuinely
unknown at emit time, because the row variable is unresolved. But note *why*: it
is a consequence of the erased-ABI + no-monomorphisation policy
(`07-lowering-and-ir.md` §5.1), not of a runtime contract. A different ABI would
classify it differently. Call it **policy floor**, and do not conflate it with
R4's **contract floor**.

---

## 5. The levers, on Rust evidence

### 5.1 Eta-expansion at the slot's shape — the primary lever

`func_shape_eta` (`lower.rs:4776-4873`) replaces a func-shaped `rt.Coerce` with a
closure **at the slot's shape** whose parameters narrow inward and whose result
widens back. Two forms:

* **Source is a func literal** — retype it *in place*: declare the params at the
  slot's types under fresh names, bind the body's original names to the narrowed
  values (`lower.rs:4806-4850`). Preferred because wrapping a literal in a second
  closure rebuilds the inner closure per call unless Go's inliner folds it.
  Measured on M1 / Go 1.26, six probes × six attributes: in-place ~1.8–4.2 µs/op
  vs ~4.3–9.0 µs/op for the wrapper form, **at identical allocation counts**
  (`lower.rs:4799-4805`).
* **Source is an identifier or selector** — wrap it (`lower.rs:4851-4873`).

It returns `None` — leaving the runtime coerce — in exactly four documented
cases (`lower.rs:4776-4798`, and `func_shape_eta_applies`, `:4888`):

1. the source is not itself a Go func (an `any`-typed thunk in a func slot is a
   genuine runtime narrowing);
2. the arities differ (Sky curries, Go does not; the runtime's
   uncurried-to-curried branch is what finishes a partial application);
3. the source expression is a call — the eta wrapper calls its source once per
   invocation, so `mkPredicate cfg` would be re-evaluated per element;
4. a param or result whose narrowing would **rebuild** a slice or map —
   `rt.AsListT[T]` / `rt.AsMapT[V]` copy element-by-element, so a `List.foldl`
   with a `Dict` accumulator would go O(n·k) where the reflect adapter is O(1).
   *Never trade an O(1) reflect box for an O(n) copy.*

The same eta-expansion is what `kernel_value_eta` (`lower.rs:5758-5830`) and
`lower_ctor_value` (`lower.rs:5874-5978`) already do for their own shape
mismatches.

**The lever's discipline, learned the expensive way:** the decision is driven by
the SLOT (`expected`), never by the reference's own inferred type. The first
version of `kernel_value_eta` keyed on the inferred type and eta-expanded
`List.map String.toUpper xs`, where `any(rt.String_toUpper)` was already valid Go
— *widening* the floor across 13 examples, caught by `coerce-floor`
(`lower.rs:5758-5766`).

### 5.2 Slot-typed construction

Where a literal has no identity beyond its contents, take the slot's type as
authoritative rather than narrowing back into it:

* **Record literals** — `lower_expr` adopts the slot's nominal when the slot is a
  named record carrying exactly this literal's field names
  (`lower_expr_at`, `lower.rs:4508`), so `{ key = k, value = v }` is built AS `Main_Kv_R{…}`
  instead of built anonymously and narrowed with `rt.Coerce`.
* **`if` / `case` / `let`** — the same principle, `lower_expr_at`, `lower.rs:4508`.

### 5.3 Typed kernel entry points

`dict_typed_key_specialised` (`lower.rs:3441`, applied at `lower.rs:7848`)
re-targets a kernel call at a typed entry point when the key type is known.
Generalising this to kernel
*returns* is the R5 lever (§4.4).

**Two shipped instances**, both re-pointing at a typed twin that already existed
in `runtime-go/rt` with **no caller anywhere in the repo** — the same "compiled
into every binary and unreachable" condition Stage 2 and Stage 3 found:

* **The list arm of `++`.** `lower_binop`'s `"++"` arm emits
  `rt.List_appendT[T](a, b)` when both operands lower to the same
  `GoTy::Slice(T)` and `provable(T)` holds, instead of
  `rt.AsListT[T](rt.Concat(any(a), any(b)))`. The erased form misses
  `rt.Concat`'s `[]any` fast path on any typed slice, `rt.AsList`-reflect-widens
  **both** operands element-wise, and the enclosing slot narrows all of it back:
  five slices and ~2(n+m) element boxes per evaluation, against one `append`
  into one fresh slice.
* **Unary list kernels that only read a length.** `kernel_call` emits
  `rt.List_isEmptyT[T](xs)` / `rt.List_lengthT[T](xs)` over a proven slice,
  instead of `rt.AsBool(rt.List_isEmpty(any(xs)))`, whose body calls the
  unexported `asList` and therefore reflect-walks the list and boxes every
  element in order to compute `len(items) == 0`.

A third instance, `kernel_typed_return_twin` (`lower.rs`), routes a fully
applied call of `Error.isRetryable` / `Error.domain` / `Error.retryAfter` to
`rt.Error_isRetryableT` / `Error_domainT` / `Error_retryAfterT`
(`runtime-go/rt/error_kernels.go`). They take the erased `Error` and return
`bool` / `SkyMaybe[string]` / `SkyMaybe[int]`, so the call site narrows
nothing, and the read of the stdlib ADT (R6, §4.5) happens once inside the
runtime instead of as three Sky payload narrowings. The ADT's representation
is unchanged. A value reference keeps the erased symbol.

The same table now carries the String / Encoding / Basics / Json.Encode
kernels whose erased result has one Go type. Each entry names its parameter
shapes: a parameter typed `Some(t)` (`String.fromInt` takes `int`,
`String.endsWith` takes two `string`s, `String.join` a `[]string`) is used only
when the argument already lowers to exactly `t`, which is the §1 test applied
per call site; otherwise the erased call stays, byte for byte. The pre-existing
typed twins (`rt.String_fromIntT`, `String_toUpperT`, `String_endsWithT`,
`Encoding_urlEncodeT`, `Basics_notT`, …) are checked against their erased forms
in `runtime-go/rt/kernel_twins_test.go`; the new erased-argument twins
(`String_leftT`, `String_dropRightT`, `JsonEnc_encodeT`, …,
`runtime-go/rt/kernel_twins.go`) call the erased kernel and assert its one
result type, so their semantics are the erased kernel's by construction.
Measured: narrow 14423 -> 12669 over all 80 coerce-floor rows, adapter 0.
(`::` was left untouched at that stage; v0.29.0 routes it, below.)

The table also covers the typed Math companions (`Math_sqrtT` … `Math_roundT`,
`Math_absT`, `Math_minT` / `Math_maxT`), `Basics_modByT`, `List_rangeT`,
`Regex_replaceT` and `String_fromFloatAnyT`. A kernel with two typed shapes
(`Math.min` over two `Int`s or two `Float`s) has a second entry
(`kernel_typed_return_alt`), and the call site takes the one whose parameter
types the lowered arguments match. `String_fromFloatT` is NOT used: it formats
with `'g'` where the erased kernel uses `'f'`, so it is a different function.

The v0.28.0 phase 4 entries route `String.split` / `String.isEmpty` /
`String.lines` over proven strings to `rt.String_splitT` / `String_isEmptyT`
(both pre-existing and, until then, never called) and `String_linesT`, and
`System.getenvOr`, `Secret.reveal` and `Crypto.sha256` over erased arguments
to `System_getenvOrT` / `Secret_revealT` / `Crypto_sha256T`, which assert the
erased kernel's one result type inside the runtime
(`kernel_twins_test.go`, `TestSplitLinesEnvSecretShaTwinsMatchErased`).

An empty list literal `[]` in a typed slot is built at the slot's slice type
(`lower_expr_at`, lever §5.2): it carries no element, so `[]T{}` is exactly the
value the former `rt.AsListT[T]([]any{})` produced.

`list_unary_prim_twin` (`lower.rs`) stops at twins returning a Go **primitive**,
and that boundary is load-bearing rather than a convenient stopping point:
`bool` and `int` need no container rebuilt on the way out, so the twin is a
strict removal. `rt.List_headT` returns `rt.SkyMaybe[A]` where its consumers take
`rt.SkyMaybe[any]` — a distinct instantiation needing a reflective
`rt.MaybeCoerce` rebuild, so it RELOCATES cost, which is the same reason `head`
is absent from `SKY_LIST_HOF_TWINS`.

**v0.29.0: `::`, `List.reverse`, `List.take` and `List.drop`.** `::` was this
stage's negative control. It is now routed, because the erased form was not a
narrowing cost but a complexity defect: `rt.AsListT[T](rt.List_cons(any(x),
any(xs)))` reflect-widened the whole tail and narrowed it back on every cons,
O(n) per cons and O(n²) for the accumulator loop. A `::` whose tail lowers to
`[]T` (the slot `[]T` or `any`) emits `rt.List_consT[T](x, xs)` typed `[]T`,
with no widen of the tail and no `AsListT` of the result; the runtime twin is
amortised O(1) on the cons blocks of `runtime-go/rt/list_block.go`. The head
is used as it is when it lowers to `T`, widened when `T` is `any`, and
narrowed by one O(1) element coerce when it is an erased `any` under a
provable `T`; every other head shape keeps the erased call. The `List.cons`
value in a typed `func(T, []T) []T` slot goes through `kernel_value_eta` to
the same twin (§5.1), and stays the bare symbol in an `any` slot. `reverse`,
`take` and `drop` over a proven slice go to `rt.List_reverseT` / `takeT` /
`dropT` (one fresh slice / a re-slice). Measured: narrow 17301 -> 16733 over
all 86 coerce-floor rows, adapter 0; `xtask perf-gate` cons-reverse (1e6
conses then reverse) 0.032 s and 0.000 mallocs per element, where the erased
form did not finish 32,000 conses in 13 s.

**v0.29.0: a compiled Regex, and `Result.withDefault`.** `Regex.fromString`
over a proven String goes to `rt.Regex_fromStringT`, which returns
`rt.SkyResult[rt.SkyADT, rt.SkyADT]`: the Go type of `Result Error Regex`
itself, because both stdlib ADTs are emitted `= rt.SkyADT`. The twin is used
only where the call's own type is exactly that, or `any` (a typed Result
anywhere else would need a rebuild). `Regex.never` in a `Regex` slot is
`rt.Regex_neverT()`, and `findAll` / `find` / `split` over a proven String go
to their typed twins. `Result.withDefault d r` over a proven
`rt.SkyResult[E, A]` goes to `rt.Result_withDefaultT[E, A]`, on the Prelude
kernel path and on the `Sky.Core.Result` def path (`SKY_LIST_HOF_TWINS`,
`result_with_default_plan`); the erased forms narrowed the result (R5 / R12)
and rebuilt a typed Result as `rt.SkyResult[any, any]`. In the same change
`App.withPersistExclude` stopped adding a field to the `App` record: each
`(App a)` unwrap of that unsealed stdlib ADT narrows every payload field (R6,
§4.5), so the field cost one `rt.AsListT[string]` per builder in every
`Std.App` program. The list travels in `WebOpts.persistExclude` instead,
which is narrowed once as a whole. Measured: narrow 16974 -> 16561 over all
86 coerce-floor rows (golden 16697), adapter 0, no row above its golden.

**v0.32.0: `Maybe.andThen` and `Result.andThen`.** Both defs carry their
annotations, so the lowering world types a chain's continuation at its
instance (and a bind line's chosen `andThen`, which is the same `Res::Def`).
The def itself still erases (R12), so the call goes to the typed twin
`rt.Maybe_andThenT[A, B]` / `rt.Result_andThenT[E, A, B]` when the argument
and the continuation lower to proven Go types (`SKY_LIST_HOF_TWINS`,
`and_then_plan`): the continuation is typed in place, `x + y` is Go `+`, and
the `MaybeCoerce[any]` round trip and the result narrowing are gone. An
unproven call (a Result whose error type only the def's annotation names, a
func payload, a partial application) keeps the erased call, byte for byte.
Measured over the rows that reach these defs: narrow 00-standard-libs 106 ->
103, 36-composite-server 166 -> 162, 73-ai-train 1234 -> 1231, 74-ai-cloud
1325 -> 1322, 77-demo-expenses 249 -> 248, apps/relay 115 -> 113, adapter 0,
no measured row above its golden.

**v0.32.2 (#344): a chain through a parameter's function.** In
`steps.insert 1 2 |> Task.andThen k` with `steps : Steps`, only the
annotation names the error type, and the lowering view infers from the body
alone (doc 13 D3), so the call, the continuation and the chain lowered at
`rt.SkyResult[any, int]` / `rt.SkyTask[any, int]`: the erased
`Sky.Core.Result.andThen` (R12 surfacing as R1) and a second Task result
narrowing. `ty::db::pin_param_types` gives an expression the annotated type
where it only replaces a free variable with a ground type, when a parameter's
annotated type is ground and the body left it open, so `and_then_plan` sees
the field's Go type (§1: it is in the struct declaration). Two §5.2 rules
keep the more precise values from paying at erased slots: a record literal
for an anonymous struct slot with the same fields, and `Just` / `Nothing` /
`Ok` / `Err` for a slot whose type arguments are the value's own or `any`, are
built at the slot; and a func literal's `_` parameter boxed into the erased
ABI is not narrowed. Measured over the 82 rows both runs covered: narrow
14061 -> 13044, adapter 0, no row above its golden (13-skyshop not measured).

**v0.29.0: Std.Xml accessors, and the union codec's variants.** A Std.Xml
`Node` is an opaque handle (the stdlib ADT `Node__Internal` holding the Go
tree, not a Sky ADT whose payload each read would narrow, R6 §4.5). Its
accessors (`parse`, `name`, `namespace`, `text`, `attributes`, `children`,
`elements`, `elementsNamed`, `attribute`) and `Std.Xml.Encode.encode` /
`document` go to typed twins (`rt.Xml_nameT` and the rest), so a read narrows
nothing (R5, §5.3; `project/tests/xml_typed_emit.rs`,
`runtime-go/rt/xml_kernels_test.go`). `Codec.taggedUnion` gained the variants'
argument schemas for `Codec.toXml` / `fromXml`; the `Variant` payload is now a
named record unwrapped once when the codec is built (`variantPayloads`), so the
decoder and the XML description read typed records. Reading the schemas
through a second `Variant` match measured +1 narrow in three rows
(`73-ai-train`, `74-ai-cloud`, `sky-bundled/ai-train`); unwrapping once brings
the total back. Measured: narrow 16561 over all 86 coerce-floor rows (golden
16561), adapter 0, no row above its golden.

**v0.29.0: Std.Image.Canvas handles.** A `Canvas`, a `Mask` and a `Font` are
opaque handles (stdlib ADTs `Canvas__Internal`, `Mask__Internal`,
`Font__Internal` holding the Go display list, mask and parsed font, R6 §4.5).
Every drawing step (`blank`, `fromImage`, `rect`, `roundedRect`, `ellipse`,
`arc`, `line`, `paste`, `pasteCanvas`, `blur`, `resize`, `text`), the three
masks and `defaultFont` go to typed twins (`rt.Image_canvasRectT` and the
rest) that return the handle ADT itself, so a step narrows nothing (R5, §5.3;
`project/tests/canvas_typed_emit.rs`, red before the twins with
`rt.Coerce[Std_Image_Canvas_Canvas]` in every wrapper;
`runtime-go/rt/canvas_kernels_test.go` checks each twin against its erased
kernel). The `Paint` payload read in the wrappers stays the stdlib-ADT floor
(R6). No coerce-floor row imports the module.

**#230: `Task.map`, `Task.sequence`, and the largest R5 families.** A
fully applied `Task.map f t` whose task lowers to a proven
`rt.SkyTask[E, A]` and whose callback lowers to `func(A) B` goes to
`rt.Task_mapT[E, A, B]` (`task_map_plan`), and `Task.sequence ts` over a
proven `[]rt.SkyTask[E, A]` to `rt.Task_sequenceT[E, A]`
(`task_sequence_plan`). Both twins existed with no caller.
`runtime-go/rt/task_twins_test.go` runs each against its erased kernel: the
same result, the same effects in the same order, the same short circuit and
the same result on a second run, and 200,000 chained typed maps at a constant
Go stack. The callback is lowered at its typed slot, so the eta wrapper that
narrowed its argument (`rt.AsInt(_w0)`) is gone. A task result narrowing is
`rt.TaskCoerceT`, a phantom pointer copy, so no cost moves into a rebuild.
The negative controls: a kernel callback (`Task.map String.fromInt t`) keeps
the erased call, because in the erased slot it narrows nothing and in a typed
slot it would gain an `rt.AsString` eta wrapper (measured: +1 narrow); a func
payload keeps the erased call too (`project/tests/task_typed_emit.rs`). The
same change adds erased-argument twins (`runtime-go/rt/kernel_twins.go`,
`TestErasedArgumentTwinsMatchErased`) for the largest single-result families
of the R5 census: `Char.toCode`, `String.fromInt` / `join` / `padLeft` /
`padRight` / `repeat`, `Math.round`, `modBy`, `not`, `Bytes.length`,
`Encoding.base64Encode`, `Crypto.hmacSha256` / `constantTimeEqual`,
`Time.format`, `Basics.errorToString` and five `Std.Db` / `Std.Codec`
helpers. Each returns a Go primitive, so none moves cost into
`rt.MaybeCoerce` or `rt.Eq`. Measured over all 86 rows: narrow 14454 ->
13839, adapter 0, no row above its golden; by reason, `kernel return` 800 ->
427, `FFI return` 4862 -> 4596, `generic erase` 3652 -> 3673, no comment
4204 -> 4207, `primitive join` 936. The remaining R5 families are list
kernels over an erased element type (`List.map` 60, `List.reverse` 38,
`List.concatMap` 32), whose result is a container a twin would rebuild.

**#230: lists whose element type holds `any`.** A list whose Go type is
`[]any` (a `List Json.Encode.Value`, or the list of an erased def, R12) has
an exact Go type, so `List.reverse` / `take` / `drop` / `length` /
`isEmpty` go to their typed twins instantiated at it (`slice_elem_exact`),
and `List.map` / `filter` / `filterMap` / `indexedMap` do so when the
callback already takes that element type (`list_hof_typed`). The negative
control is a list read from an open record (R10 / R11): its Go type is
`any`, not a slice, so the erased call stays
(`project/tests/any_element_list_emit.rs`; the twins at `any` are checked in
`TestListTwinsAtAnyElementMatchErased`). Measured: narrow 13839 -> 13748,
`kernel return` 427 -> 339, adapter 0, no row above its golden. What R5 has
left is the R12 residual and kernels with no typed twin: `List.map` over a
list typed `any` or with a callback of another element type (44),
`List.concatMap` (32) and `List.concat` (16) with no typed twin,
`Codec_autoCols` (24, a reflective `[]any` by design), `Math.max` (14,
`number`-constrained), `List.sort` / `sortBy` (13 each, `comparable`). These
wait for #229 (typed instantiation of a polymorphic def, §5.5).

**Decoder callbacks stay floor.** The argument of a `Json.Decode.map` /
`andThen` / `mapN` callback is the decoded value, which the runtime decoder
produces as `any` (§4.2): its Go shape exists only at run time, so by §1 the
`rt.AsInt(_w0)` in the callback's eta wrapper is the wire-decode floor,
seen from the emitted side. A typed callback twin would move that assertion
into the runtime, where the census cannot see it, and remove nothing.

**The new negative control is `List.head`.** It stays off every twin table for
the reason given above: `rt.List_headT` returns `rt.SkyMaybe[A]` where its
consumers take `rt.SkyMaybe[any]`, so routing it relocates the cost into a
`rt.MaybeCoerce` rebuild instead of removing it. It is the evidence that the
routing keys on what a twin removes, not on operator or kernel shape. A change
that routes `head` must measure that it removes cost, and must name a new
control here.

Three properties of this lever are worth carrying:

* **The failure mode is a `go build` error, never a silent miscompile** — the
  same property §5.5 records. Committing to `[]T` at emit time is sound exactly
  when the operand really is a `[]T`, which is what Go's own type checker
  decides.
* **A typed twin is not automatically a correct twin.** `rt.List_appendT` was
  `return append(a, b...)`, which reuses the left operand's backing array
  whenever it has spare capacity, where `rt.Concat` has always returned a fresh
  slice. Sky lists are immutable values, so re-pointing at it as written would
  have made `ys ++ zs` mutate a list nobody appended to — and one of the sites
  the change converts in `19-skyforum` has a live Sky.Live **model field** as its
  left operand. Every corpus gate passes that bug; it returns the right value and
  corrupts a different one. Before re-pointing at any unreachable twin, check it
  against the semantics of what it replaces, not just its type.
* **A frame invisible to pprof is not a frame that costs nothing.**
  `rt.List_isEmpty` does not appear at all in a 385-node listing at
  `-nodefraction=0`, and `rt.List_length` sits at 0.011% — yet removing them was
  worth **−3.6%** of all objects per interaction. The cost was the `any(xs)` box
  at the CALL site, attributed to whichever function inlined it, and the erased
  body forced Go to keep three `Std_Ui.renderNodeAs` closures as real functions
  (`renderNodeAs.func1.{1,2,4}`, 888–899 objects/interaction each). Replacing the
  body with `len(xs) == 0` made them inlinable and the frames stopped existing.
  A profile attributes to frames; a cost paid at a call site and inlined away has
  no frame to be attributed to.

Measured effect on a real app: `docs/perf/runs/stage4-typed-list-plumbing-20260816/`
— **−21.3% / −21.9%** objects per interaction for the pair, at 94 and 974
elements, with the allocation effect flat across the 10× view-size change.

### 5.4 Sealing more ADTs

The R6 lever (§4.5). Requires
a runtime change; floor-touching under `CLAUDE.md` §0.3 rule 5.

### 5.5 Typed instantiation of a polymorphic Sky def

The R12 lever, **landed in #229 for the unconstrained, non-row-polymorphic
defs whose generic body narrows nothing**. §5.3 generalised from kernels to
**Sky-source defs**, with a Go generic supplying the typed entry point instead
of a second hand-written runtime symbol, so unlike §5.3 it needs **no runtime
change at all**.

A qualifying polymorphic def is emitted as `func F[T1 any, T2 any](…)` and
each direct call instantiates it from the arguments' own lowered Go types
(`Main_count[Main_Item_R](items)`, no `rt.AsListT[any]` rebuild). The pieces:
`GoFuncDecl.type_params` (`ir.rs:471`), rendered by `codegen/src/lib.rs:346`;
`GoExprKind::GenericCall`, rendered by `codegen/src/lib.rs:618`;
`sky_ty_to_go_params` (`goty.rs:372`), which maps a `Ty::Var` to a supplied
`GoTy`. The #229 parts:

* **A separate generic-signature table** (`lower/generic_sig.rs:71`,
  `build`). The erased caller-facing slots (`def_param_tys` /
  `def_result_tys`, `GoMemo::def_slot`) stay the ABI form for every path that
  names no type arguments: a partial application, a value reference, an
  over-application, `func_shape_eta`. `qualify` admits a def only when the
  instantiation `F[any, …]` has exactly those erased slots
  (`generic_sig.rs:175`), so such a path names `F[any, …]` and the slot types
  agree. A def qualifies when it is annotated, has value parameters (one per
  arrow), has no constrained variable (`number`, `comparable`, `appendable`,
  …), no open row, no numeric elaboration, and each signature variable pairs
  with exactly one variable of the def's own body table (the solved body names
  its variables `t<n>`, not as the annotation does).
* **The body is lowered once with its own variables mapped to the type
  parameters** (`Ctx::goty_own`, `lower.rs:2951`). The mapping has type
  parameters, so it bypasses every shared memo (`GoMemo`'s record nodes, the
  env's `goty_cache`); a `T1` never reaches another def. Inside the body the
  def's own type parameters are provable type arguments (`Ctx::proven`,
  `lower.rs:3119`), so a list twin takes them (`rt.List_reverseT[T1]`).
* **The B3 check** (`Ctx::generic_body_refused`, `lower.rs:3168`) refuses a
  generic body that narrows (`Coerce`) or widens (`Widen`) a value whose Go
  type holds a type parameter, compares one, asserts one, or types a `nil` as
  one. A refused def is lowered erased. The verdict is taken once per def
  (`Ctx::generic_verdict`, `lower.rs:2982`) on a throwaway lowering whose
  records are dropped; a def that meets another def still being decided (a
  mutual recursion) is erased, so a verdict never rests on an undecided one.
* **Type arguments** (`Ctx::generic_call_targs`, `lower.rs:3138`) come only
  from an argument type that is proven (no `any`, no anonymous struct, #166
  D2; a type parameter only of the enclosing generic def). A parameter no
  argument proves takes `any`.
* **No escape.** After lowering, every emitted function is checked to use
  only the type parameters it declares (`lower.rs:1217`,
  `generic_sig::escaped_tyvar`); a violation is a hard lowering error.

Properties that decide soundness:

* **The body must not re-narrow.** `destructure_ops` (`lower.rs:12461`) keys
  on `GoTy::Slice(_)`, including `Slice(TyVar)`, and selects `rt.SkyLenT` /
  `rt.SkyElemT` / `rt.SkyTailSliceT`, which compile to `len(xs)` / `xs[i]` /
  `xs[1:]`. Anything else that would narrow is refused by B3.
* **A zero-param def cannot be generic.** The CAF path emits a package-level
  `GoItem::Var` and Go has no generic package-level variable.
* **A generic Go function has no bare value form.** Every non-call reference
  emits `F[any, …]`. Its SIGNATURE is the erased one (checked by `qualify`),
  but it is **not byte-identical** to the erased function: its body is the
  generic body (`rt.List_reverseT[T1]` where the erased body called
  `rt.List_reverseAny`), and Go compiles `F[any]` as a GC-shape stencil with a
  dictionary argument. Behaviour at `any` is the erased behaviour; the emitted
  text and the machine code are not. Every failure mode of this lever is a
  `go build` error or a B3 refusal, never a silent miscompile.
* **A recursive generic def** has no depth twin (`rec_depth.rs:109` skips a
  function with type parameters) and carries `rt.StackGuard()` instead.

**On the no-monomorphisation policy (§5.6).** This is one emit per definition
in the lowerer's output, never one wrapper per instantiation. Go's own
stenciling merges instantiations by GC shape, so the growth is bounded by
distinct GC shapes rather than by instance count. The binary size and `go
build` time are MEASURED in the #229 commit (see the CHANGELOG entry); do not
claim "no binary growth" from this section.

### 5.6 What is NOT a lever

**Monomorphisation.** There is no monomorphiser, there never was one in the Rust
compiler, and it is policy rather than a gap
(`07-lowering-and-ir.md` §5.1; `grep -rn 'mono_instances\|subst_tyvars'
rust/crates` returns nothing). Sky's Go ABI is erased; a monomorphiser would have
to un-erase it first and would buy binary growth proportional to instance count.
**Before concluding anything here needs monomorphisation, apply
§1** — if the shape is statically known, the answer
is an eta-expansion.

---

## 6. Mapping from the legacy §6 numbers

Prior commits, docs and transcripts cite the legacy numbers. This is the
translation. "No analogue" means the Haskell mechanism does not exist here —
not that the problem was solved.

| Legacy § | Legacy name | Rust analogue | Fate |
|---|---|---|---|
| 1 | `coerceToFieldType` final-else fallback | **R1** `coerce_if_needed` | **transfers.** Same role: the fall-through when no better shape is known. |
| 2 | Primitive helper (`rt.CoerceString/Int/…`) | **R1** with `PrimitiveJoin` → renders `rt.AsInt` / `rt.AsString` (`render_shapes.rs:189-192`) | **transfers, renamed.** The `rt.Coerce*` primitive tokens remain in `TRACKED` but the Rust lowerer's primitive path renders `rt.As*`. |
| 3 | Map→struct narrowing for Db rows | no emission site — the narrowing lives inside `rt.Coerce`'s reflect path (`rt.go:5887` onward) and `db_decoder.go` | **moves into the runtime.** Not visible to an emitted-Go census. |
| 4 | TEA dispatch return narrowing (*legacy: FLOOR*) | **no emitted analogue** — `runtime-go/rt/live.go` `sky_call`/`sky_call2` | **transfers as a runtime floor.** Never appears in `main.go`. See §4.3. |
| 5 | Ctor partial-application adapter | `lower_ctor_value` (`lower.rs:5874`) eta-expands by construction | **closed by construction.** |
| 6 | Polymorphic kernel-fn arg | `func_shape_eta` (`lower.rs:4776`) | **closed for the statically-shaped majority**; 35 residual `adapter` tokens across 9 of 61 projects (§7). |
| 7 | Record-update / RecordExt narrowing | **R10 / R11** — `goty.rs:632-649` open-row erasure → `rt.Field` / `rt.RecordUpdate` | **transfers, with a different justification** — a deliberate correctness trade, not a missing context. See §4.6. |
| 8 | Cross-module dep-ctx fallback | **no analogue.** There is no dep-emission context: lowering is one whole-program pass from a single `main` root with one worklist (`lower.rs:1031-1036`, `07-lowering-and-ir.md` §5.2). | **gone by construction.** |
| 9 | Go FFI return (*legacy: FLOOR*) | **R4** `lower.rs:7627-7648`, plus **R3** on the argument side | **transfers, still floor.** |
| 10 | gob/JSON wire decode (*legacy: FLOOR*) | **no emitted analogue** — `db_decoder.go`, session-store gob, Sky.Live decode | **transfers as a runtime floor**, partially met on the emitted side by generated per-variant JSON factories for **sealed** ADTs (`lower.rs:2551`). |
| 11 | Element / Attribute / Msg sealed-iface walker | **R6** `lower.rs:11755-11767`, gated by `sealed_unions` (`lower.rs:732-760`) | **splits.** `Msg` (app ADT) → closed. `Element` / `Attribute` (`Std_*`) → **still open**, excluded by `should_seal_prefix`. |
| 12 | Anonymous-record narrowing | `GoTy::Struct` anon structs (`goty.rs:651-675`); narrowing falls to **R1** | **transfers, much reduced** — a CLOSED record keeps its precise anon struct. |
| — | *(new in Rust)* | **R5** kernel return, `lower.rs:9118-9147` | **new category.** No legacy number; the Haskell pipeline did not have an all-`any` kernel ABI narrowed at one enumerated site. |
| — | *(new in Rust)* | **R9** string-concat operand, `lower.rs:13089-13104` | **new category.** |
| — | *(new in Rust)* | **R2** `eta_narrow`, `lower.rs:4720-4731` | **new, and it is the CLOSED form** — an R2 token is what an adapter *became*. Counting it as a regression is the misreading the golden's header warns about. |

Legacy §7 levers 7.1 (LowerCtx propagation), 7.2 (σ-recovery into dep ctx), 7.5
(IORef → reader threading) describe Haskell plumbing with **no Rust analogue**:
lowering carries `expected` as a parameter (`lower_expr`, `lower.rs:4459`), there is no dep
context, and there are no compiler globals to thread. Legacy §7.3 (sealed-iface)
maps to §5.4; legacy §7.4 (per-instance kernel σ) is
**superseded** — it proposed monomorphisation, and §5.1 is the cheaper mechanism.

---

## 7. The census

`xtask coerce-floor` re-emits every project through the same
`emit_example_source` path `repro`/`build-run` use and counts the `TRACKED`
tokens in the emitted `main.go`. The blessed result is
`rust/crates/xtask/coerce_floor.golden`.

At `4d50b447`:

```bash
$ grep -vc '^#' rust/crates/xtask/coerce_floor.golden          # 61   projects
$ grep -v '^#' … | grep -o 'adapter=[0-9]*' | cut -d= -f2 | paste -sd+ | bc   # 35
$ grep -v '^#' … | grep -o 'narrow=[0-9]*'  | cut -d= -f2 | paste -sd+ | bc   # 9479
$ grep -v '^#' … | grep -vc 'adapter=0'                        # 9    non-zero
```

**61 projects · 35 `adapter` across 9 of them · 9,479 `narrow` · 0 `dispatch`.**

Three things a reader must not conclude from that:

* **`dispatch=0` is not progress.** `rt.SkyCall` is reached from inside the
  runtime, never emitted into `main.go`. The column is an armed tripwire for a
  lowering that starts emitting it (`coerce_floor_gate.rs:84-88`).
* **The golden's header quotes 24 residual adapters**, from a 56-project
  measurement taken at the eta-expansion transition. The current total is 35
  across a 61-project set. Both are true of their own moment; re-derive from the
  golden rather than quoting either.
* **`narrow` is one class, not one cost.** `rt.AsListT[T]` rebuilds a slice
  element-by-element; `rt.Coerce[int]` is one assertion. The classes separate
  cost *orders*. Nothing in the census weights by execution frequency — that is
  what `docs/perf/runs/` is for (`coerce_floor_gate.rs:69-91`).

### 7.0 The R12 residual after #229

The #229 generic emit (§5.5) moved the census from **13,748** `narrow` to
**13,602** (86 rows, `adapter=0`, `dispatch=0` before and after; 18 rows fell,
none rose). By `/* reason */` (`docs/coverage/coerce-floor-reasons.tsv`,
`TOTAL` rows): no comment 4,207 → 4,176, `FFI return` 4,589 → 4,552,
`generic erase` 3,673 → 3,637, `kernel return` 339 → 336, `primitive join`
940 → 901.

What still erases, and so still surfaces as R1 at its callers:

* **A constrained def** (`number`, `comparable`, `appendable`, `compappend`,
  `encodable`, `govalue`): a Go `any` type parameter cannot express the
  bound, and a `number` def has hidden numeric parameters (`number_params`).
* **A row-polymorphic def or an open row in the signature** (R10 / R11).
* **An unannotated def**: only an annotation names the variables to pair.
* **A body the B3 check refuses**: it calls an erased kernel or def with a
  type-parameter container (`List.member`, `List.head` through
  `rt.MaybeCoerce`), compares type-parameter values (`==`), or narrows a
  kernel result to a type parameter.
* **A mutual recursion between generic candidates** (`generic_verdict` erases
  the def that meets another undecided one).
* **A call whose argument proves no type argument**: an anonymous record
  argument (#166 D2), an `any` value, or a result-only type variable. The
  call names `F[any, …]` (`Std.App.app` with a record literal is
  `Std_App_app[any, any]`).

### 7.1 `examples/*/sky-out-rust/main.go` is not evidence

Those files are **untracked local build artefacts** (`git log -- <path>` is
empty). At the time of writing they predate the eta-expansion commit `e613cbec`
(2026-08-15 22:40) and still contain `rt.Coerce[func(string) any](…)` adapters in
projects the golden records at `adapter=0`. The prebuilt `rust/target/release/sky`
and `.../xtask` are likewise older than `e613cbec`.

**Use them for SHAPE — what an emitted construct looks like — never for COUNTS.**
For counts, cite the golden. For a post-eta emitted line, the one committed
quotation is `docs/perf/runs/forum-rebaseline-20260816/forum-baseline.md:126-132`,
from a build at `50c8dcee`:

```go
rt.AsListT[Std_Ui_Element](rt.List_indexedMap(
    any(func(_p0 any, _p1 any) Std_Ui_Element {
        return View_Posts_postRow(v_0, rt.AsInt(_p0), rt.Coerce[State_Post_R](_p1))
    }),
    any(v_1)))                       // v_1 is []State_Post_R — a TYPED slice
```

That is the R2 shape: the callback is a func literal **retyped in place** at the
erased slot's shape, with the narrowings pushed inside. No `rt.Coerce[func(…)…]`
wraps it. Note what remains visible in it: a typed `[]State_Post_R` is widened to
`any`, re-boxed element-by-element by the runtime helper, and narrowed back — the
round trip §9.2 is about, and the one still open after the adapter half closed.

---

## 8. What this document does NOT establish

Stated plainly, because a reference whose blind spots are undocumented gets cited
for things it never checked.

* **Per-origin token counts, except R5.** `docs/coverage/coerce-floor-reasons.tsv`
  (`xtask coerce-floor --write-reasons`, #230) counts the tokens by the reason
  comment. `kernel return` is R5 alone. `FFI return` still mixes R1, R3, R4
  and R9, `generic erase` mixes R2, R6, R7 and R8, and a token with no comment
  (`rt.Field`, R11, and runtime helper calls) is counted apart. A ranking
  among those mixed origins stays **UNMEASURED**.
* **`rt.RecordUpdate` is not counted anywhere.** It is a reflective record
  rebuild (`rt.go:3760`) and is absent from `TRACKED`
  (`coerce_floor_gate.rs:116-150`). R10/R11's cost is invisible to the census.
* **The runtime's own narrowing is invisible to the census.** By design
  (`coerce_floor_gate.rs:84`). Wire decode and TEA dispatch are therefore
  unmeasured *by that gate*, not absent.
* **Whether a narrowing is CORRECT.** This is a cost taxonomy. Soundness is
  `xtask repro` / `build-run` / the panic-class gates.
* **The FFI typed-shim escape** (legacy §8.1) — **UNVERIFIED** against the Rust
  `ffi` crate.
* **`msg_dispatch.go`'s typed-dispatch registries** — populated and consumed, but
  their effect on interaction cost is **UNMEASURED** in the committed corpus.
* **Line numbers drift.** Every `file:line` here was read at `4d50b447`. Prefer
  the named function (`Ctx::coerce_if_needed`, `func_shape_eta`, `sealed_unions`)
  and use the line as a hint.

---

## 9. Empirical corrections already earned

Recorded here because each one was paid for, and because the claim each replaced
is still quoted in older material.

### 9.1 The monomorphisation dichotomy is FALSE

**Retracted claim** (legacy §8.3, and `07-lowering-and-ir.md` before it was
corrected): closing the HOF-adapter category "requires monomorphising every HOF
call site into a generated typed dispatcher (Go binary size explodes)".

**What happened instead:** eta-expansion at the statically-known shape, one emit
per definition, no monomorphisation, no binary growth.

| Change | Measurement | Run |
|---|---|---|
| eta-expand a func value into a func slot | **1.36×** throughput, ranges non-overlapping (132.2/137.1/137.2 → 184.9/184.9/184.9 interactions/s; p95 ~580 ms → ~362 ms) on `examples/26-ui-showcase`, 384 elements, `GOMAXPROCS=1`, closed loop, 25 sessions, 20 s, 3 runs/arm, compilers differing only by this branch | `docs/perf/runs/hof-dispatch-20260815/` |
| typed list destructuring | **1.34×** throughput, ranges non-overlapping | `docs/perf/runs/typed-destructure-20260815/` |
| adapter census across the 56 projects emitting under both compilers | `adapter` **269 → 24** (−91%); 24 projects driven to 0; **0 rose**. `narrow` 8055 → 8234 (+179) — the trade, since an N-ary callback swaps one coarse token for N precise ones. Total 8324 → 8258 | `coerce_floor.golden:37-46` |

The conclusion was reached **three times** before it was tested once. Both closes
came from applying §1, and nothing else.

### 9.2 The per-element `rt.SkyCall` path is CLOSEABLE, not floor

The legacy §8.3 heading named `rt.SkyCall` without distinguishing the TEA
boundary from the per-element path inside the erased list helpers
(`List_mapAny`, `List_filterMap`, `List_foldlAnyT`, `List_indexedMap`,
`List_find` — `rt.go:3152-3489`). The section was then mis-cited as floor for a
category that is not.

The two populations, separated by §1:

* **TEA boundary** — floor (§4.3).
* **Per-element helper path** — the callback's shape and the slot's shape are
  both known at emit time. Closeable, and the adapter half is closed
  (§5.1). What remains
  open is the *boxing round trip*: the emitted call widens a typed slice to `any`,
  `rt.asList` re-boxes every element, `SkyCall` reflect-calls per element, and
  `rt.AsListT` walks the `[]any` back, asserting per element
  (`forum-baseline.md:134-147`).

### 9.3 "~100 ns per element. Bounded." was wrong on both halves

The retracted text (legacy §5.3) carried no measurement. What has been measured:

**The cost was understated.** On the `Std.Ui` marker scan
(`hasMarker name attrs = List.any (\a -> isMarker name a) attrs`), six probes over
six attributes = 36 visits: **318 allocations with the adapter, 126 without** —
5.3 allocations per element visit. `Std.Ui` runs that scan six times per element
of every layout.

**"Bounded" was wrong about the population.** From
`docs/perf/runs/forum-rebaseline-20260816/`, `examples/19-skyforum` at
`50c8dcee`, M1 arm64, `GOMAXPROCS=1`, 50 sessions closed-loop, three runs per
size, every run asserting `patch_rate: 1`:

| Quantity | Measured |
|---|---|
| CPU samples with `reflect.Value.call` on the stack, 974 elements | **64.9 – 66.5%** |
| …with `rt.SkyCall` on the stack | 64.8 – 66.3% |
| Allocation *underneath* `reflect.Value.call` | **89.2%** (94 el) / **91.1%** (974 el) |
| Allocation underneath `rt.SkyCall` | 87.0% / 90.9% |
| The erasure round trip's OWN bookkeeping (self-allocation, sums without double-counting) | **20.8%** / **20.3%** |
| Objects per rendered element | **~250** (`objects = −34 + 248 × elements`, R² = 0.99999) |
| Interaction cost per element | **18.3 µs** (30–94 el) rising to **20.4 µs** (382–1614 el) |
| The diff — the only output the interaction needs | **1.1 – 1.2%** of CPU |

The share is flat across a 10× change in view size, so it is structural, not a
small-view artefact.

**Not stated here: a per-dispatch nanosecond cost, or a dispatch count per
interaction.** Both are **UNMEASURED** — no artefact in `docs/perf/runs/` counts
`SkyCall` invocations, and `skyCallDirect`'s `[]reflect.Value` is mostly
stack-allocated, so the allocation profile cannot be read as a call count either.
What *is* pinned is their product: at 974 elements, 0.65 × 17.8–18.7 ms ≈
**11.5–12.4 ms per interaction** on stacks bearing a reflective dispatch. A
figure for either factor alone has to be measured, not divided out.

### 9.4 Two structural facts worth carrying

From the same run, at 974 elements:

* **Half the machine is the garbage collector and its allocator (49.0–49.6%). A
  quarter is reflection (23.3–24.5%). Under 4% is the user's compiled Sky.**
* A Sky.Live interaction rebuilds the whole `Element` tree through reflective
  dispatch, converts it to `Html`, converts that to `VNode`, renders the entire
  page to a string — and then diffs. The reply on the wire is **411–413 bytes**.

Caveats the run states for itself: arm64, one host, one commit; one interaction
shape (an upvote toggle that re-renders the whole page); the CPU runs use the
`memory` session store, so the gob path is absent from those profiles by
construction; no network term. And its own §4 records that **CPU self-time
attribution is unreliable on that host at high interaction rates** — the analysis
rests on the 974-element runs, where three repeats agree, and on allocation
profiles, which agree to 0.2%.

### 9.5 R8 on a TYPED container payload was an identity narrowing (closed, v0.27.0)

`bind_field_pat` (`lower.rs`, the `GenericErase` Coerce reached from
`ctor_pattern`) built the payload selector as `any` unconditionally, so a
`case` on a subject whose Go type was already `rt.SkyResult[E, A]` /
`rt.SkyMaybe[A]` emitted `rt.Coerce[E](_subj.ErrValue)` / `rt.AsInt(_subj.OkValue)`
— boxing a typed field into `any` and asserting it straight back. By §1 both
shapes were known at emit time and EQUAL, so this was never floor; the §2.2
identity rule simply was not reached. The selector now carries the field's
Go type (lever §5.2). Measured by `xtask coerce-floor`: `narrow` 13063 →
12171 (−892) over 52 rows, none raised; the build with the change reverted
reproduced 13063 exactly, and every removed token sits in a hunk that reads a
payload field (`docs/history/v0.27/phase7-plan.md`). R8 on an ELEMENT-ERASED
container (`rt.SkyResult[E, any]` matched by `Ok (Just x)`) still narrows —
there the value's shape is `any` and the narrowing is genuine.

---

### 9.6 A Go FFI type captured by a same-named app type (closed, v0.27.0)

An annotation that names a Go type through an FFI package (`GoHttp.Client`)
fell back to its bare name in `ty/src/sig.rs` `rewrite_alias_refs`, and
`lower/src/goty.rs` `app_to_go` preferred the current module's same-named
nominal. With an app `type alias Client`, the R4 FFI return reached a slot
typed as the app's record: `rt.Coerce[Main_Client_R]` on a `*http.Client`,
a `CoerceFailure` at run time on a program `sky check` accepted.

- **Origin:** R4 (the Go FFI return, §4.1), reaching a user-annotated slot.
- **Floor check (§1):** the value's Go shape is a Go-opaque handle, known only
  at run time; the slot's shape must therefore be the Go-opaque `any`, never a
  Sky nominal. The floor itself is unchanged: it is still one narrowing at the
  FFI boundary, now to the right shape.
- **Change:** the checker keys the type `go@<package>.<Name>`
  (`ty::nominal::go_type`), which is never `same` as a Sky type, and the
  lowering maps it to `any`. Authorised by the user on 2026-09-29 for this fix
  only.
- **Measured:** `xtask coerce-floor` unchanged on all 75 rows (narrow 12171,
  adapter 0).
- **Verification:** `rust/crates/sky/tests/ffi_go_type_identity_flow.rs` (runs
  the Go value through an annotated helper; rejects the record), the reject
  corpus `ffi_go_type_is_not_an_app_type.sky`, `ty/tests/ffi_result_check.rs`.

### 9.7 Go FFI values crossing the boundary untyped (closed, v0.27.0, surface format 3)

The pinned signature a `sky add` binding carries used a checker wildcard
(`any`) wherever it could not describe the Go value, and the typed wrapper
passed values through raw. As a result, a program that `sky check` accepted
still went wrong at run time:

- A `*string` result was typed `String` and panicked at R4 (C-4).
- A `map[int]V` was typed `Dict String V` and arrived empty (C-5).
- An opaque Go value was usable at any type and panicked at its narrowing
  (C-6).
- A `uint64` wrapped, and an Int argument for a `uint8` parameter was
  truncated (C-7).
- A callback's result was a wildcard, so `go build` failed (C-12).

In addition, an argument was narrowed into its typed slot
(`rt.Coerce[skyffi.FfiT_…_P<i>]`, R3) OUTSIDE the wrapper's recover, so an
argument of the wrong Go type crashed the process.

- **Origin:** R3 (`lower.rs` `ffi_coerce_arg`, the typed-slot narrowing) and
  R4 (`lower.rs` `ffi_emit_call`, the Go FFI return, §4.1).
- **Lever:**
  - §5.1 for the callback: it is typed at the pinned signature's shape, and
    the runtime adapter (`rt.ffiCallback`) converts its arguments and result.
  - The §5.3 analogue for values: a typed wrapper entry that converts each
    non-native value with `rt.FfiArg[T]` / `rt.FfiRet`
    (`runtime-go/rt/ffi_convert.go`).
  - The §9.6 precedent for opaque types: `go@<module>.<Name>` nominals,
    which lower to `any`.
- **Floor check (§1):** the value's Go shape still exists only at run time.
  R4 therefore stays exactly one narrowing, `any → rt.SkyResult[E, T]`, and
  it is now to a slot shape that describes the value truthfully. R3 is no
  longer a call-site narrowing for a format-3 surface: it is RELOCATED, not
  removed. The wrapper declares a non-native parameter `any` and narrows it
  with `FfiArg[T]` inside its guard (`SkyFfiGuardT`), so a mismatch is an
  `Err`. Those `FfiArg[T]` / `FfiRet` sites live in the generated
  `sky-ffi/go/*_bindings.go`, which `coerce-floor` does not count (it counts
  `main.go`); a fall in the `main.go` number is that relocation, and the
  generated sites are the other half of the ledger. The reflect `MakeFunc`
  adapter moves from a call-site `rt.Coerce[func…]` into `rt.ffiCallback`.
  No `adapter` token is emitted. Floor-touching: authorised by the user for
  the v0.27.0 FFI fixes.
- **Change:**
  - The inspector computes each slot's Sky type from go/types
    (`tools/sky-ffi-inspect/sky3.go`).
  - The generator writes surface format 3 (`ffi::gen::SURFACE_FORMAT`).
  - The checker parses it with no unchecked wildcard (`ty/src/ffi_sig.rs`).
  - `[E2013]` rejects a Sky value passed for a Go interface parameter
    (`ty/src/ffi_iface.rs`).
  - A binding of an older surface whose wrapper is unsound is refused with
    the `sky install` fix (`ffi::surface::binding_needs_format3`).
- **Measured:** the `ffi_sig` census of wildcard positions (bindings with at
  least one / occurrences), before → after:
  - mux: 74/156 → 7/8
  - net/http: 407/731 → 74/81
  - uuid: 61/91 → 6/6

  Every remaining position is a checked parameter: an empty Go interface,
  which Go itself accepts, or a non-empty one. `[E2013]` checks a non-empty
  one at every depth the signature puts it (a parameter, a `List`/`Maybe`
  element, a tuple component, a callback's result) for a direct, curried or
  piped call, and through a binding bound to a name or passed as a value
  (each `goi@` slot carries a Go-value bound from the reference). The
  run-time check in the guard covers the one form the checker cannot see:
  an ANNOTATED generic helper (`send : a -> Result Error ()`), whose rigid
  variable drops the Go-value bound (`ty/src/unify.rs`). There a non-Go
  shape is an `Err` through `FfiArg[T]`, and since v0.27.0 a Sky
  runtime value is an `Err` too (`ffiRefuseSkyOwned`,
  `runtime-go/rt/ffi_convert.go`): before it, a value whose Go type the
  runtime defines (`Secret`, a `Std.Sync` handle, a key type, Noise / CPace
  state) passed whenever it implemented the interface. This is the stated
  compile-time limit; it is checked at run time and never passes silently
  (`TestFfiSkyValueToGoInterfaceIsErr`; the compile-time reject twin is
  `an_unannotated_helper_given_a_sky_value_for_a_go_interface_is_rejected`).
  `xtask coerce-floor` (`rust/crates/xtask/coerce_floor.golden`, v0.26.1 ->
  the v0.27.0 release head; the figures include the phase-7 typed payload
  patterns recorded in the golden): `narrow` 02-go-stdlib 11 -> 8,
  03-tea-external 4 -> 3, 05-mux-server 10 -> 3, 07-todo-cli 177 -> 170,
  08-notes-app 462 -> 403, 13-skyshop 1479 -> 1297; `adapter` 0 on every
  row. The relocated sites, counted in the
  regenerated fixtures (`rust/crates/ffi/tests/fixtures/*_bindings.go`,
  `grep -o`): mux 90 `FfiArg[` / 52 `FfiRet(`, net/http 202 / 188, uuid
  50 / 51. For the Stripe SDK (example 13) the generated file carries 8853
  `FfiArg[` and 16418 `FfiRet(` sites. Struct fields (25,000 getters and
  25,000 setters in that SDK) go through the reflective
  `SkyFfiFieldGet3` / `SkyFfiFieldSet3` instead of a typed wrapper each: typed
  field wrappers made `go build` of the bindings about 4.7 times slower (486 s
  against 103 s for the format-2 file on the same machine). With reflective
  fields, `sky check` of example 13 takes 58 s.
- **Verification:**
  - `rust/crates/sky/tests/ffi_result_enforced_flow.rs`:
    - `format3_go_values_convert_or_are_err`: a local Go package covering
      each class, run end to end.
    - `format3_misuse_is_a_type_error_with_a_migration_hint`.
    - `an_old_surface_is_refused_only_where_a_binding_needs_format3`.
  - `rust/crates/ty/tests/ffi_result_check.rs`.
  - `runtime-go/rt/ffi_convert_test.go`.
  - `tools/sky-ffi-inspect/sky3_test.go`.
  - The byte-golden fixtures in `rust/crates/ffi/tests/fixtures/`.

### 9.8 An open row captured by an alias with the same field set (closed, v0.27.1)

On the lowering path an unannotated callee is a fresh type variable, so a
parameter read only through `req.body` and passed to such a callee keeps the
open row `{ body : String | r }`. `goty.rs` resolved that row to any record
alias whose field-name set was exactly `{ body }`. When a WIDER record flowed
in (the stdlib `Request`), the emitted Go converted it to the alias and back,
and every other field was lost: a silent wrong answer, not a panic. Found in a
Sky.Spa split whose app declared `type alias MessageForm = { body : String }`;
every RPC after sign-in ran signed out. The same capture was in the corpus: a
user `Game` row resolved to the stdlib `Std.Durable.ResultRow { result }`.

- **Origin:** R10/R11 (§4.6): the open-row path of `go_ty`'s `Ty::Record` arm.
- **Lever:** none; this is a soundness fix that WIDENS. An open row resolves to
  a nominal (by exact field set, or as a Model subset) only when no other
  nominal record collects the row's fields with fields of its own
  (`wider_nominal_could_carry`). Otherwise it takes the §4.6 policy-floor path
  (`any` + `rt.Field`), which keeps the whole value.
- **Floor check (§1):** the row variable is unresolved at emit time, so the
  value's shape is not known: policy floor, as §4.6.
- **Verification:** `rust/crates/sky/tests/codegen_open_row_alias_flow.rs`
  (the value keeps its cookie and path at run time) and
  `spa_split_flow.rs::spa_rpc_keeps_its_cookie_when_an_alias_is_exactly_body`.
  `coerce-floor` recorded the widening: narrow +8 over three rows, adapter 0.
- **Scope (v0.28.0):** the build interns the whole stdlib, so the check
  counts only record aliases declared in a module the program loads: the
  entry's transitive import closure, seeded with the source modules behind the
  kernel qualifiers (`hir::KERNEL_MODULES`), `Sky.Core.Error`, and any module
  declaring a record alias named like a kernel-implicit type (a bare `Request`
  expands through the bare alias table). A value of an alias outside that set
  cannot exist in the program (`lower.rs::program_type_closure`,
  `lower/tests/open_row_wider_nominal_scope.rs`). Without it a new
  `Std.Ai.Eval.ScorerScore { scorer, mean, count }` widened
  `09-live-counter`'s `{ count | r }` view row.

### 9.9 The floor narrowers are strict (v0.33.0)

The narrowing at the floor stays: a value whose shape exists only at run time
(§1) is still narrowed by `rt.Coerce` / `coerceInner` / `ResultCoerce` /
`MaybeCoerce` and the record rebuilds in `runtime-go/rt/rt.go`. What changed
is what a narrowing does when the value does NOT fit the slot. Before
v0.33.0 several branches answered a value anyway, and that value was wrong:

| Branch (counter in `coerce_metrics.go`) | Before | Since v0.33.0 |
|---|---|---|
| a missing or null key for a `Maybe` field (`maybe-absent`) | the zero `SkyMaybe`, which is `Just` of the Go zero | `Nothing` |
| a present value for a `Maybe` field of a map or `any` field | the zero `SkyMaybe` (`Just 0`), because no rule wrapped it | `Just` of the value |
| a missing key / struct field for any other field (`missing-field`) | the Go zero | refused |
| a null for a slot whose Go zero is not nil (`nil-to-zero`) | the Go zero | refused |
| an `Ok` / `Just` for a slot that is not a container (`ok-unwrap`) | the payload | refused |
| a value that does not narrow, in a record, list, map, tuple or container payload (`narrow-failed`) | left at the zero, or dropped from a map | refused |
| a value that is not a string, for a `String` slot (`stringify`) | its `%v` print form | refused |
| a non-`Maybe` value for `MaybeCoerce` (`narrow-failed`) | `Nothing` | refused |
| a field name two or more map keys match case-insensitively, none exactly (`ambiguous-field`) | whichever key a scan met first | refused |
| an `Ok` / `Just` that reaches an `As*` helper (`AsString`, `AsInt`, `AsList`, …) (`as-unwrap`) | the payload (v0.29.2, `unwrapSkyContainer`) | refused, naming the expected type |

"Refused" is a classified `CoerceFailure` (the message starts `rt.Coerce:
expected`, `classifyPanic` in `panic_recover.go`) that names the slot's type
and, for a record, the Sky field. No panic class was added: `CoerceFailure`
is the class of a value that does not fit its narrowing. There is no off
switch. The one extra mode is a count-only report for surveys, read only in
test mode (`SKY_TEST_MODE` with `SKY_COERCE_REPORT=<file>`).

`Ffi.callPure` returns its kernel's value as it is (`runPureWithRecover`). It
used to wrap every value in `Ok`, and 74 bare-typed stdlib functions
(`Decimal.zero : Decimal`, …) relied on `rt.Coerce` taking the `Ok` off. That
unwrap could not tell the `callPure` contract from a real wrong shape, so it
went with the strict `ok-unwrap`.

The `As*` helpers took the same `Ok` / `Just` off (`as-unwrap`), for the same
producer. With `callPure` no longer wrapping, no runtime kernel, stdlib
module or emitted call depends on it: the whole `go test ./rt/` suite was run
with the unwrap recording its callers instead of refusing (a temporary survey
hook, removed), and every caller was a test that built the `Ok` itself; the
compiled example and conformance programs were run against the strict build.
So the unwrap is refused too (`unwrapSkyContainer`, `rt.go`), and `isNumeric`
no longer reads an `Ok` / `Just` as a number (a `Result` or `Maybe` is not
`comparable`).

The branches that stay lenient, with the reason, and counted:

* **`case-fold`** — a field found by a case-insensitive key that is the ONLY
  match. A Go field (`UserId`), its Sky name (`userId`) and a SQL column or a
  runtime map key (`userid`, `path`) differ in case only; one match is one
  answer. The exact Go name and the exact Sky name (the `sky:` tag) are tried
  first. `rt.Field` on a map follows the same rule.
* **`nil-nillable`** — a nil for a slot whose Go zero IS nil (a pointer, an
  interface, a function, a channel, a Go map or slice) or Unit. The runtime's
  empty List is a nil slice, so nil and `[]` are one value; an `any` slot
  cannot say more.
* **`ok-wrap`** — `ResultCoerce` reads a value that is not a `Result` as
  `Ok`. A `Result`-typed stdlib function whose `Ffi.callPure` kernel returns
  a bare value relies on it.

- **Origin:** R4 / R3 (§4.1, Go FFI return and argument values narrowed by
  `rt.Coerce`), the wire decoders (§4.2: `Db.query` rows, JSON objects,
  session values rebuilt by `narrowMapToStruct`), and R10 / R11 (§4.6: the
  open-row `rt.Field` read). All are floor, touched for this change under
  `CLAUDE.md` §0.3 rule 5.
- **Lever:** none from §5. Like §9.8 this is a soundness fix: no emission
  changes, and the narrowing that stays now fails loudly instead of answering
  a wrong value.
- **Floor check (§1):** the value's shape exists only at run time (an
  `interface{}` from Go, the bytes of a row or a JSON object, an unresolved
  row), so the narrowing stays floor. The slot's shape is known, which is what
  lets the narrower name the field it refuses.
- **Verification:** `runtime-go/rt/coerce_strict_test.go` (`Maybe` missing =
  `Nothing`, a missing required field names the field, an ambiguous case is
  refused, `Ok` / `Just` is not its payload, nothing is dropped or printed,
  the counters, the report mode) and `as_err_value_test.go` (the `As*`
  helpers refuse an `Ok` / `Just`), run together as the harness gate
  `strict-runtime-narrowing` (`coerce_strict_gate_test.go`); falsified by
  restoring the `continue` on a missing `Maybe` field. `xtask coerce-floor` is unchanged (no emitted token
  changed).

## 10. How to cite this document

A claim that a tactic closes a runtime-narrowing goal must name:

1. **The origin** — an `R`-number from §3, with its `lower.rs` /
   `live.go` / `goty.rs` site.
2. **The lever** — a subsection of §5.
3. **The floor check** — apply §1 explicitly. If the
   tactic touches R3/R4 (§4.1), the wire decoders
   (§4.2), the TEA boundary
   (§4.3) or the stdlib-ADT representation
   (§4.5), it is
   floor-touching and needs user authorisation per `CLAUDE.md` §0.3 rule 5.
4. **The verification** — which gate would go red if the tactic regressed.
   `xtask coerce-floor` refuses to bless an `adapter` increase, so an adapter
   regression cannot be normalised away.

A verdict that cannot make all four citations is not a verdict.

---

## References

* `rust/crates/lower/src/lower.rs` — the emission allowlist, `func_shape_eta`,
  `sealed_unions`
* `rust/crates/lower/src/goty.rs` — Sky type → `GoTy`, the open-row erasure
* `rust/crates/lower/src/ir.rs` — `CoerceReason`
* `rust/crates/codegen/tests/render_shapes.rs` — the locked rendered forms
* `rust/crates/xtask/src/coerce_floor_gate.rs` + `coerce_floor.golden` — the census
* `runtime-go/rt/rt.go`, `runtime-go/rt/live.go`, `runtime-go/rt/msg_dispatch.go`
* `docs/perf/runs/forum-rebaseline-20260816/` — the only attribution data from a
  real application producing real patches
* `docs/perf/runs/hof-dispatch-20260815/`, `docs/perf/runs/typed-destructure-20260815/`
* [`07-lowering-and-ir.md`](07-lowering-and-ir.md) §5.1 — no monomorphiser, and why
* [`08-go-codegen.md`](08-go-codegen.md) §3 — the runtime ABI
* `docs/history/compiler/sky-compiler-architecture.md` — **legacy Haskell reference,
  historical context only**
