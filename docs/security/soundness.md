# Soundness statement

Sky aims for "if it compiles, it works". This page lists every place where a
well-typed Sky program can still fail at run time. For each one it gives the
failure class, how an app guards it, and the gate that goes red when the
guarantee breaks. A place that is not on this page and fails at run time is a
bug: report it.

"Fails" here always means a loud failure. A well-typed program never gets a
silent wrong answer: it gets an `Err` it can handle, or a classified panic
that the panic net turns into a 500 (a server) or exit 1 with a structured log
line (a CLI). See `docs/architecture/sky-stdlib-correctness.md` §2.9.

Two tests keep this page true. `rust/crates/xtask/tests/panic_classes_match_the_runtime.rs`
fails when the panic class table below does not list exactly the classes the
runtime names (`loudPanicClass` and `classifyPanic`).
`rust/crates/xtask/tests/soundness_statement_is_complete.rs` fails when the
origin table does not cover every origin of
`docs/rust-rewrite/14-runtime-narrowing-taxonomy.md` §3 and every origin that
`rust/crates/xtask/coerce_floor.golden` names, or when a row names a gate file
that does not exist.

## Panic classes

The runtime names thirteen panic classes. The "Kind" column says why a
well-typed program can reach the class:

- **loud by design**: the operation has no answer of its type. The program is
  well-typed, and the failure is the documented behaviour.
- **boundary**: a value from outside Sky (Go code) does not fit.
- **bug**: well-typed Sky code must never reach it. If it does, it is a
  compiler or runtime bug: report it with the source.

| Class | Kind | How an app guards it | Gate |
|---|---|---|---|
| `DivisionByZero` | loud by design | Check a divisor it does not control before a Float `/`, `Decimal.fromFloat` or `Money.allocate`. Integer `//` and `%` by zero return 0. | `runtime-go/rt/panic_recover_test.go`, `runtime-go/rt/div_float_test.go` |
| `NumericOverflow` | loud by design | Check the operands, or use `Math.wrapAdd` / `wrapSub` / `wrapMul` / `wrapNegate` where wrap-around is intended. Keep a large amount as a `Decimal`. | `runtime-go/rt/int_overflow_test.go`, `runtime-go/rt/numeric_narrow_test.go`, `runtime-go/rt/decimal_range_test.go` |
| `RecursionLimit` | loud by design | Make a deep recursion tail-recursive, use a fold, or `Task.loop`. `App.withRecursionLimit` raises the budget. | `runtime-go/rt/stack_guard_test.go`, harness gate `runtime-stack-guards` (`rust/crates/xtask/src/harness/registry.rs`) |
| `JsonEncodeFailure` | loud by design | Check a Float with `Math.isNaN` before `Json.Encode.encode`. Keep functions, `Secret`s, keys and handles out of a record `Codec.auto` encodes. | `runtime-go/rt/json_tree_writer_test.go`, `runtime-go/rt/codec_auto_backstop_test.go` |
| `TypeMismatch` | bug | Nothing to guard. | `runtime-go/rt/panic_recover_test.go`, `runtime-go/rt/skycall_strict_test.go` |
| `UnsupportedDictKey` | bug | Nothing to guard: a concrete composite `Dict` key is the compile error `[E2008]` (`docs/KNOWN_LIMITATIONS.md` 8). | `runtime-go/rt/dict_typed_key_test.go`, `rust/crates/ty/tests/dict_key.rs` |
| `CoerceFailure` | boundary, else bug | At a floor origin (R3, R4, the wire decoders, R10 / R11) data from outside does not fit its type: see the next two sections. Anywhere else it is a bug. | `runtime-go/rt/coerce_strict_test.go`, harness gate `strict-runtime-narrowing` (`runtime-go/rt/coerce_strict_gate_test.go`) |
| `ComparisonMismatch` | bug | Nothing to guard: ordering needs a `comparable` type. | `runtime-go/rt/panic_recover_test.go`, `runtime-go/rt/cmp_composite_test.go` |
| `IndexOutOfRange` | boundary, else bug | Sky indexing returns `Maybe`. Reached only through Go code a binding calls. | `runtime-go/rt/panic_recover_test.go` |
| `NilDereference` | boundary | A Go binding returns a nil handle, and Go code (a callback) uses it outside the binding call. A use through a binding is an `Err`. | `runtime-go/rt/panic_recover_test.go`, `runtime-go/rt/ffi_convert_test.go` |
| `FfiConversion` | boundary | A Go value does not convert in a callback Go runs outside the binding call. Give the callback an `error` result in Go, or check the value before it crosses. | `runtime-go/rt/ffi_convert_test.go` |
| `CompilerBug` | bug | Nothing to guard. | `runtime-go/rt/panic_recover_test.go`, `runtime-go/rt/unreachable_test.go` |
| `Unexpected` | bug | Nothing to guard. The log keeps the raw message and the stack frame. | `runtime-go/rt/panic_recover_test.go` |

An FFI call boundary and a transaction body never turn a loud-by-design panic
into an `Err` (`isLoudByDesignPanic`, `runtime-go/rt/panic_loud.go`).

## Runtime narrowing origins

The compiler erases some values to Go `any` and narrows them back at a typed
slot. Doc 14 (`docs/rust-rewrite/14-runtime-narrowing-taxonomy.md`) §3 lists
every place the lowerer emits a narrowing. Since v0.33.0 every narrowing is
strict (doc 14 §9.9): a value that does not fit is a `CoerceFailure` that
names the slot's type and the field, never a zero value or a guess.

"Floor" means the value's shape exists only at run time (doc 14 §1), so the
narrowing cannot be removed, and a mismatch can come from data outside the
program. "Closeable" means both shapes are known when the Go is emitted, so a
mismatch there is a compiler bug.

| Origin | Site | Class | Failure and guard | Gate |
|---|---|---|---|---|
| `R1` | `coerce_if_needed`, a value whose Go type differs from the slot's | closeable, case by case | `CoerceFailure` is a bug. | `rust/crates/xtask/coerce_floor.golden` (`xtask coerce-floor`), `runtime-go/rt/coerce_strict_test.go` |
| `R2` | `eta_narrow`, an erased callback slot | closeable (already the closed form) | `CoerceFailure` is a bug. | `rust/crates/xtask/coerce_floor.golden`, `runtime-go/rt/coerce_strict_test.go` |
| `R3` | an argument narrowed into a typed Go FFI parameter | contract floor (doc 14 §4.1) | A value that does not convert (an integer out of range, a Go value of another type) is an `Err` of the binding's `Result Error a`. Handle the `Err`. | `runtime-go/rt/ffi_convert_test.go` |
| `R4` | a Go FFI return, `any` to the Sky type | contract floor (doc 14 §4.1) | Same as R3: the binding's `Err`. A recovered Go panic is an `Err` too. | `runtime-go/rt/ffi_convert_test.go`, `runtime-go/rt/ffi_return_ownership_test.go` |
| `R5` | a runtime kernel return | closeable (doc 14 §4.4) | `CoerceFailure` is a runtime bug. | `rust/crates/xtask/coerce_floor.golden`, harness gate `kernel-shape` (`rust/crates/xtask/src/kernel_shape.rs`) |
| `R6` | an ADT payload read (`SkyADT.Fields[i]`) | closeable for app ADTs, blocked for stdlib ADTs (doc 14 §4.5) | `CoerceFailure` is a bug. | `rust/crates/xtask/coerce_floor.golden`, `runtime-go/rt/coerce_strict_test.go` |
| `R7` | a tuple pattern on an erased field | closeable | `CoerceFailure` is a bug. | `rust/crates/xtask/coerce_floor.golden`, `runtime-go/rt/coerce_strict_test.go` |
| `R8` | a record or `Maybe` field pattern on an erased field | closeable where the nominal is known | `CoerceFailure` is a bug. | `rust/crates/xtask/coerce_floor.golden`, `runtime-go/rt/coerce_strict_test.go` |
| `R9` | an operand of a string `+` that is not statically `string` | closeable | `CoerceFailure` is a bug. | `rust/crates/xtask/coerce_floor.golden`, `runtime-go/rt/coerce_strict_test.go` |
| `R10` | an open record row lowered to `any` | policy floor (doc 14 §4.6) | The field exists in a well-typed program, so a failure is a bug. A row from a decoder follows the wire decode rules below. | `runtime-go/rt/coerce_strict_test.go`, `runtime-go/rt/coerce_map_to_struct_test.go` |
| `R11` | a field read (`rt.Field`) on a value of Go type `any` | policy floor (doc 14 §4.6) | Same as R10. A field name two keys match only without case is refused. | `runtime-go/rt/coerce_strict_test.go`, `runtime-go/rt/coerce_map_to_struct_test.go` |
| `R12` | a polymorphic def's signature erased to `any` (surfaces at R1) | closeable (doc 14 §5.5) | `CoerceFailure` is a bug. | `rust/crates/xtask/coerce_floor.golden`, `runtime-go/rt/coerce_strict_test.go` |

`xtask coerce-floor` locks the count of narrowings per project in
`coerce_floor.golden` and fails on an increase, so a change that adds
narrowings is seen.

## Surfaces where data from outside meets a type

These are the places a well-typed program reads data it did not write in the
same process. Each one fails loudly, and most give an `Err` the app handles.

| Surface | What can fail | Class | How an app guards it | Gate |
|---|---|---|---|---|
| Go FFI (`sky add` bindings) | a Go error, a value that does not convert, a nil handle, a Go panic | `Err` of the binding's `Result`; `FfiConversion` / `NilDereference` only in a callback Go runs outside the call | Handle the `Result` at each call site. Prefer the stdlib. | `runtime-go/rt/ffi_convert_test.go`, `runtime-go/rt/ffi_return_ownership_test.go` |
| JSON, XML, CSV, form and config decoding | input that does not match the decoder or codec, a repeated JSON key | `Err` from the decoder | Handle the `Err`, answer 400 to a client. | `runtime-go/rt/fuzz_text_test.go`, harness gate `fuzz-decoder-seeds` (`rust/crates/xtask/src/harness/registry.rs`) |
| Sky.Live and Sky.Spa wire (events, RPC bodies, forms) | a forged or malformed message | refused (403 / 400), never a panic | Nothing: the runtime refuses what the page could not send. | `runtime-go/rt/fuzz_wire_test.go`, `runtime-go/rt/spa_fuzz_test.go` |
| `Std.Db` rows | a row whose column is missing, null for a non-`Maybe` field, or of another type (for example written by an older version of the app) | `CoerceFailure` naming the field, or the query's `Err` | Make a new column a `Maybe` field or give it a default. Run `sky db migrate` and `sky db check` before the new code reads. | `runtime-go/rt/coerce_strict_db_test.go`, `runtime-go/rt/db_decoder_test.go` |
| Session store records from an older version | a stored model that no longer decodes | the session is dropped and the request is served as a new session (`init`), never a panic | Nothing to do. A user may see the start page once after a deploy. | `runtime-go/rt/live_store_undecodable_test.go`, `runtime-go/rt/live_store_restart_test.go` |
| `Std.Durable` snapshots (`App.withDurable`) from an older version | a snapshot that no longer decodes | the run boots from `init`, and the stored snapshot is kept, not overwritten | Keep the model codec able to read the old shape (a new field as `Maybe`) when old snapshots must restore. | `runtime-go/rt/durable_tea_restore_test.go` |
| `Std.Durable` journal rows from an older workflow version | a resumed run whose definition changed | reconciled by `registerVersioned` and `pollWith` (`FailSafe` / `PinToStart`) | Register each version that has runs in flight. | `rust/crates/sky/tests/durable_versioning_flow.rs` |
| A Sky.Spa client's saved model | a saved model from an older build, or one that is not valid JSON | the client boots from the server's seed (or `init`), never a half-read model | `App.withPersistExclude` for fields the server owns. | `runtime-go/rt/spa_persist_test.go` |
| TEA dispatch (`update`, `view`, `subscriptions` called by the runtime) | a panic inside the app's own function | the panic net: the event is dropped, logged with an errId, and the user sees a notification | Nothing beyond the classes above. | `runtime-go/rt/live_dispatch_panic_test.go`, `runtime-go/rt/live_view_panic_test.go` |

## What this page does not cover

- Go code you call through `sky add` runs with the app's rights. Sky reports
  its failures as an `Err`, but it cannot contain what the Go code does (see
  [`README.md`](README.md), "What Sky trusts").
- Resource limits of the host (memory, file handles, disk). A Sky program
  that runs out of them fails as any Go program does.
- Experimental modules (`docs/policy/stability.md`) follow the same rules,
  but their API can change in any release.
