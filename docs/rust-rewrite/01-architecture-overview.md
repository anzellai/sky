# 01 — Architecture Overview

The compiler is a **demand-driven, incremental query engine** (salsa), not a
batch pipeline. Everything downstream of source text is a *query* whose result is
memoised and automatically recomputed when its inputs change. The CLI and the LSP
are two front-ends over the **same** query database — the LSP is not a special
case, it is the query engine with a different driver.

This shape is the direct answer to laws L1 (no globals — the `db` *is* the state),
L2 (incremental for free), and L5 (queries compose along an explicit DAG).

> **Implementation status — the salsa engine IS the running engine.**
> This banner used to say the opposite ("not yet the running engine … a spike
> with one input and one tracked query, `line_count`"), and it was badly out of
> date: `line_count` is gone, and the real build driver constructs
> `skydb::SkyDatabase` (`rust/crates/project/src/build.rs:124`) and demands
> `skydb::go_program` (`:419`) to produce the emitted Go — replacing the eager
> `lower_program_cfg` + `emit_program` pair it used to call directly.
>
> `skydb` (`rust/crates/skydb/src/lib.rs`) is a real `salsa` 0.28 database with
> `#[salsa::input]`s (`SourceFile`, `BuildConfig`) and these tracked queries
> spanning the whole DAG:
>
> | Query | Where | Grain |
> |---|---|---|
> | `parse` | `skydb:482` | per `SourceFile` |
> | `module_exports` | `skydb:126` | per module |
> | `resolve_query` | `skydb:181` | per module |
> | `type_world_query` / `check_world_query` | `skydb:202` / `:224` | whole program |
> | `record_result_sig_query` / `callsite_param_records_query` | `skydb:243` / `:272` | whole program |
> | `caller_record_args_query` (one inference per caller, shared by every #166 harvest) / `wants_callsite_harvest_query` | `skydb` | per `DefId` |
> | `direct_callers_query` (syntactic reverse-call index) | `skydb` | whole program |
> | `infer_query` | `skydb:304` | per `DefId` |
> | `go_program` | `skydb:434` | **whole program** |
>
> Two things below are still *not* what the code does, and are called out where
> they appear rather than blanket-disclaimed here:
>
> - **Lowering has no per-def or per-module grain.** The diagram's
>   `typed_hir(DefId)` → `go_module(ModuleId)` edges do not exist; there is one
>   whole-program `go_program`. See [`07` "Position in the query
>   graph"](07-lowering-and-ir.md#position-in-the-query-graph).
> - **`exhaustiveness(DefId)` is not a separate tracked query.**
>
> The hand-rolled `hir::db::SourceDb` (`rust/crates/hir/src/db.rs`) still exists
> as a second backend with identical `ModuleId` semantics, and its `RefCell`
> exports cache is gone (`db.rs:61`). Remaining engine work is tracked in
> [`12`](12-migration-and-milestones.md).

## Data flow (target: all edges are salsa queries)

```mermaid
flowchart TD
    subgraph Inputs["Inputs (set by the driver)"]
      SRC["source_text(FileId)"]
      TOML["sky_toml / project config"]
      FFI["ffi_surface (pinned, deterministic)"]
    end
    SRC --> CST["parse(FileId) -> Lossless CST + parse diagnostics"]
    CST --> AST["ast(FileId) -> typed AST view (rowan)"]
    AST --> ITEMS["module_items(FileId) -> declarations, exports"]
    ITEMS --> RES["resolve(ModuleId) -> names -> DefId (imports, scopes)"]
    TOML --> GRAPH["module_graph(project) -> topo order"]
    ITEMS --> GRAPH
    RES --> INFER["infer(DefId) -> types, per-region type map, diagnostics"]
    FFI --> INFER
    INFER --> EXH["exhaustiveness(DefId) -> diagnostics"]
    INFER --> HIR2["typed_hir(DefId) -> lowering IR (typed)"]
    HIR2 --> GO["go_module(ModuleId) -> deterministic Go source"]
    GO --> WRITE["build(project) -> write sky-out/, run go build"]

    RES -. LSP .-> HOVER["hover / goto / completion / diagnostics"]
    INFER -. LSP .-> HOVER
```

- **Inputs** are the only mutable things; the driver `set_*`s them. Everything
  else is a pure function of inputs, memoised by salsa. Editing one file
  invalidates only the queries that transitively depend on it (L2).
- **No phase reaches into a global.** `infer` cannot read a `globalCgEnv`; it
  takes the `db` and asks `resolve(module)`. That is L1, enforced structurally.

## The interner is the spine (L3)

Everything with identity is an integer id, allocated in an arena, compared by
`==` on the int:

| Interned thing | Id | Replaces (Haskell) |
|---|---|---|
| File path | `FileId` | ad-hoc `FilePath` keys |
| Module name | `ModuleId` | `ModuleName.Canonical` |
| Definition (top-level/local) | `DefId` | name-string map keys |
| Symbol name | `Name` (interned `str`) | `String` everywhere |
| Type | `Ty` (interned) | `T.Type` + structural `Eq` |
| **Type variable** | `TyVarId` (arena) | **`UF.Point` pointer identity** ← the one real typechecker design task, solved for free |
| Source span | `Span { FileId, TextRange }` | `A.Region` |

Interning gives three wins at once (L3): O(1) identity comparison, arena
allocation (no GC pressure, predictable memory — the user's TCO/memory concern),
and **deterministic iteration** when you walk ids in allocation order (L4).

## Controlled mutation, not purity theatre and not IORef soup

Haskell forced a false choice: pure-threading (verbose) or IORef globals
(untraceable). Rust's idiom is the middle path the compiler actually wants:

- **Interners / arenas** are append-only stores inside the `db`. Monotonic,
  single-writer, deterministic — the "register-on-first-mention" pattern the
  Haskell code kept reinventing, now the default.
- **Union-find** (type inference) is a `Vec<TyVarId>` with in-place path
  compression + union-by-rank — genuinely mutable, genuinely fast, *local* to the
  inference query, never global. This is the honest scoped-mutation sweet spot
  we kept reaching for.
- **Everything else is pure** and memoised by salsa.

## Diagnostics as data (L7, L8)

- Parsing produces a **lossless CST** (rowan): every byte, including trivia and
  errors, is in the tree. The LSP works on syntactically broken code; formatting
  is exact; error recovery is built in (L8).
- Every query returns `(result, Vec<Diagnostic>)` — errors never throw, never
  short-circuit the whole build. `Diagnostic` is a structured value (span, code,
  severity, labels, suggested fix) rendered by one reporter for CLI *and* LSP.

## Determinism, end to end (L4)

- No `HashMap` iteration reaches output; emission walks `BTreeMap` / `IndexMap` /
  interned-id order.
- Fresh names (type vars, temporaries) are drawn from a counter seeded by a
  deterministic pre-order traversal, at the *collection* site, never from
  hashmap order at the emission site (the precise mistake the Haskell "sort keys
  before iterating" idea got wrong at the record-field site).
- The FFI surface is generated once, deterministically, and pinned/committed —
  the platform-variant Go inspector never runs mid-build (see [`09`](09-runtime-and-ffi.md)).
- A CI gate compiles the corpus N× across seeds + platforms and byte-diffs.

## The Go backend stays (L10, L9)

The compiler still emits Go and reuses the existing `runtime-go/rt` runtime
(goroutine-backed Tasks, the deploy story, a private deploy platform). The rewrite fixes the
*lowering* — a **typed IR** with a well-specified type system so coercion is the
rare, explicit exception rather than a pervasive `rt.Coerce` residual surface
(L9). See [`07`](07-lowering-and-ir.md) + [`08`](08-go-codegen.md).

## Why this specifically fixes the AI-velocity problem

- **Bounded context:** a change to inference touches the `ty` crate; a model
  loads that crate, not a 60k-line world. Queries have typed inputs/outputs, so
  a local edit is locally verifiable.
- **The type system catches the model's mistakes** the way it catches a human's
  — exhaustive matches, no `any`, `Result` everywhere (L6).
- **rust-analyzer** gives the model (and you) real hover/goto/rename *inside the
  compiler* — the tooling hole, closed for the authors too.
