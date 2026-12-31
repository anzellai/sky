# Sky stdlib — Canonical correctness reference

Pairs with `docs/rust-rewrite/` (the primary compiler reference; the
Haskell-era `docs/history/compiler/sky-compiler-architecture.md` is historical
context only). The compiler docs explain HOW Sky source becomes Go; this doc
explains WHAT the stdlib surfaces guarantee.

This reference is grounded in the v0.17 HEAD sources at
`sky-stdlib/`, the Rust kernel registry, and the Go runtime in
`runtime-go/rt/`. Every claim either cites a `file:line` location,
flags itself UNVERIFIED, or notes the regression spec that proves it.

---

## 1. Overview

### 1.1 What the stdlib is

Sky's stdlib is Layer-3: every kernel module is surfaced as Sky source
under `sky-stdlib/{Sky/Core,Std,Sky/Http}/*.sky` (13,091 lines as of
HEAD). Each binding is one of:

1. **Pure Sky** — recursive / case-of / accumulator implementation.
   `List.foldl`, `Maybe.map`, `Result.combine`, every Std.Ui combinator.
2. **`Ffi.kernel "Name"` alias** — Sky-source typed declaration whose
   call sites the compiler routes to the kernel dispatch,
   which then calls a Go runtime function in `runtime-go/rt/`. Zero
   runtime cost over a direct call; `sky doc` surfaces the entry.

The stdlib is the public contract. Anything not surfaced here is
private compiler/runtime machinery and may change without notice.

### 1.2 Backends

| Backend       | View renders as            | Effect runtime              |
|---------------|----------------------------|------------------------------|
| **Sky.Live**  | HTML over HTTP + SSE diffs | Goroutine pool + session store |
| **Sky.Tui**   | ANSI cells (rivo/uniseg)   | Goroutine pool + raw TTY    |
| **Sky.Webview** | WKWebView (macOS v0.1)   | Same as Sky.Live, no HTTP   |
| **Sky.Cli**   | stdio / `Std.Log`          | Goroutine pool              |
| **Sky.Http.Server** | Plain HTTP responses | Goroutine pool              |

All five share the same `Element msg` / `Html msg` / `Cmd msg` /
`Sub msg` ADTs, so a `view` function paints identically across them
(modulo `<style>`-driven primitives, which Sky.Tui silently ignores).

### 1.3 Compiler version

Compiler version this doc tracks: **v0.16.6 release candidate** (per
CLAUDE.md current state) with the v0.17 typed-codegen close in
progress on `feat/v0.17-fully-typed-codegen`. Every law and emission
rule below holds against that compiler. Where v0.17 changes a
surface, the change is called out inline.

### 1.4 Effect tiers (single rule)

> **Every observable side effect returns `Task Error a`.**

```mermaid
flowchart LR
    Pure[Pure: bare a] --> Fallible[Fallible-pure: Result e a / Maybe a]
    Fallible --> Effects[Effects: Task Error a]
    Effects --> Diverging[Diverging: Int -> a]
```

| Tier              | Examples                                                          |
|-------------------|-------------------------------------------------------------------|
| Pure              | `String.length`, `List.map`, `Crypto.sha256`, `Time.timeString`   |
| Fallible-pure     | `String.toInt`, JSON decoders, `Auth.hashPassword`                |
| Effects           | `File.*`, `Http.*`, `Db.*`, `Time.now`, `Crypto.randomBytes`      |
| Diverging         | `System.exit : Int -> a`                                          |

`System.getenvOr key default : String` stays bare — the default plugs
the failure case at the call site, no `Task` wrap needed.

---

## 2. Sky.Core algebraic primitives

### 2.1 `Sky.Core.Maybe`

**File**: `sky-stdlib/Sky/Core/Maybe.sky` (250 lines).

**Type**:
```elm
type Maybe a = Just a | Nothing
```

**Surface** (signatures verified at lines indicated):

| Function       | Signature                                          | File:line |
|----------------|----------------------------------------------------|-----------|
| `withDefault`  | `a -> Maybe a -> a`                                | `Maybe.sky:42` |
| `map`          | `(a -> b) -> Maybe a -> Maybe b`                   | `Maybe.sky:52` |
| `andThen`      | `(a -> Maybe b) -> Maybe a -> Maybe b`             | `Maybe.sky:62` |
| `map2..5`      | `(a -> b -> ... -> z) -> Maybe a -> ... -> Maybe z` | `Maybe.sky` |
| `andMap`       | `Maybe a -> Maybe (a -> b) -> Maybe b`             | applicative `<*>` |
| `combine`      | `List (Maybe a) -> Maybe (List a)`                 | `Maybe.sky:193` |
| `isJust`/`isNothing` | `Maybe a -> Bool`                            | `Maybe.sky` |
| `toResult`     | `e -> Maybe a -> Result e a`                       | `Maybe.sky` + `rt.Maybe_toResult` |

**Mathematical claims (Functor / Applicative / Monad)**:

* **Functor laws**
  * Identity: `map identity m == m` — held by case-arm reduction
    (`Just a → Just (identity a) = Just a`; `Nothing → Nothing`).
  * Composition: `map (f << g) m == map f (map g m)` — held by the
    same arm-reduction; verified by inspection.
* **Applicative laws** (via `andMap` + `Just`)
  * Identity: `Just identity \`andMap\` v == v`.
  * Homomorphism: `Just f \`andMap\` Just x == Just (f x)`.
  * Interchange: `u \`andMap\` Just y == Just (\f -> f y) \`andMap\` u`.
  * Composition: standard.
* **Monad laws** (via `andThen`)
  * Left identity: `Just a |> andThen f == f a` — arm 1 of `andThen`.
  * Right identity: `m |> andThen Just == m` — both arms reduce.
  * Associativity: `(m |> andThen f) |> andThen g == m |> andThen (\x -> f x |> andThen g)`.

**Partial functions**: NONE. Every arm of every public function is
total. `withDefault` plugs `Nothing`; `map`/`andThen` propagate.

**Invariants**:
* `combine` is short-circuit: first `Nothing` returns `Nothing`
  without forcing the remainder (because Sky is strict, "without
  forcing" means without further `case`-of). Verified by reading
  `combineHelp` at `Maybe.sky:203`.
* `map2..5` are strict in all arguments — if ANY is `Nothing` the
  result is `Nothing`.

**Verification**: by inspection of the case-arm structure. No
dedicated property-test spec for the algebraic laws (UNVERIFIED by
test). Maybe is small enough that the law-by-inspection bar is met.

**Known gaps**: None.

---

### 2.2 `Sky.Core.Result`

**File**: `sky-stdlib/Sky/Core/Result.sky` (228 lines).

**Type**:
```elm
type Result e a = Ok a | Err e
```

**Surface**:

| Function       | Signature                                          | File:line |
|----------------|----------------------------------------------------|-----------|
| `withDefault`  | `a -> Result e a -> a`                             | `Result.sky:27` |
| `map`          | `(a -> b) -> Result e a -> Result e b`             | `Result.sky:37` |
| `andThen`      | `(a -> Result e b) -> Result e a -> Result e b`    | `Result.sky:47` |
| `mapError`     | `(e -> e2) -> Result e a -> Result e2 a`           | `Result.sky` |
| `map2..5`      | `(a -> b -> ... -> z) -> Result e a -> ... -> Result e z` | `Result.sky` |
| `andMap`       | `Result e a -> Result e (a -> b) -> Result e b`    | applicative `<*>` |
| `combine`      | `List (Result e a) -> Result e (List a)`           | `Result.sky:199` |
| `toMaybe`      | `Result e a -> Maybe a`                            | `Result.sky` + `rt.Result_toMaybe` |
| `fromMaybe`    | `e -> Maybe a -> Result e a`                       | `Result.sky` + `rt.Result_fromMaybe` |

**Mathematical claims**:

`Result e` is a Bifunctor (functor in both `e` via `mapError` and
`a` via `map`) and a Monad in `a` (`Err e` short-circuits).

* **Functor laws** in `a` — held by arm reduction (same shape as
  Maybe; `Err e` propagates, `Ok a` maps).
* **Bifunctor laws** — `map identity == identity` and `mapError
  identity == identity` hold; composition law on each side holds.
* **Monad laws** in `a` — same proof as Maybe (Err is the bottom).

**Partial functions**: NONE.

**Invariants**:
* `combine` is short-circuit on first `Err` (`Result.sky:203`).
* `map2..5` short-circuit on first `Err`; the first encountered `Err`'s
  value is preserved (later `Err`s discarded).
* `toMaybe (Ok a) == Just a`, `toMaybe (Err e) == Nothing`. The Sky
  definition (an imported `Sky.Core.Result`) and the runtime kernel (the bare
  `Result.toMaybe` qualifier) agree; `CoreHelpersConformanceTest` pins the
  kernel path and `JsonConformanceTest` the imported one.
* `fromMaybe err (Just a) == Ok a`, `fromMaybe err Nothing == Err err`, and
  `Maybe.toResult == Result.fromMaybe`. `toMaybe (fromMaybe err m) == m` for
  every `m`; `fromMaybe err (toMaybe r) == r` when `r` is `Ok`. The Sky
  definitions and the kernels (`rt.Result_fromMaybe`, `rt.Maybe_toResult`)
  agree; the same two suites pin both paths.

**Verification**: by inspection. The CLAUDE.md non-regression rule
"no `Result String a` in public surfaces" is enforced by the compiler
test suite (`cargo test`, error-shape gates).

**Known gaps**: None.

---

### 2.3 `Sky.Core.List`

**File**: `sky-stdlib/Sky/Core/List.sky` (543 lines, the largest core
algebraic module).

**Type**: builtin `List a`. At run time a list is a Go slice (`[]T` under
typed emission, `[]any` erased), not a cons cell.

**Costs (v0.29.0)**: `x :: xs` is amortised O(1): a typed `::` lowers to
`rt.List_consT[T]`, which writes into free room in front of the list's
backing block, claimed with one compare-and-swap so no other list sees the
slot (`runtime-go/rt/list_block.go`). Three shapes still copy, O(n): replacing
a head, a second cons onto a shared tail, and the first cons onto a list that
is not a cons block. `head`, `tail`, `length`, `isEmpty` and (typed) `take` /
`drop` are O(1); `reverse`, `map`, `filter`, `++` are O(n). An old list keeps
its whole block alive (the space cost). Go code must not change a list it is
given (`docs/ffi/boundary-philosophy.md`).

**Surface (key entries)**:

| Function       | Signature                                          | TCO class | File:line |
|----------------|----------------------------------------------------|-----------|-----------|
| `map`          | `(a -> b) -> List a -> List b`                     | CPS       | `List.sky:52` |
| `foldl`        | `(a -> b -> b) -> b -> List a -> b`                | auto-TCO  | `List.sky:138` |
| `foldr`        | `(a -> b -> b) -> b -> List a -> b`                | CPS       | `List.sky:160` |
| `filter`       | `(a -> Bool) -> List a -> List a`                  | CPS       | `List.sky` |
| `concat`       | `List (List a) -> List a`                          | CPS       | `List.sky` |
| `concatMap`    | `(a -> List b) -> List a -> List b`                | accumulator | `List.sky` |
| `take`/`drop`  | `Int -> List a -> List a`                          | CPS / TCO | `List.sky` |
| `append`       | `List a -> List a -> List a`                       | CPS       | `List.sky` |
| `length`       | `List a -> Int`                                    | CPS       | `List.sky` |
| `range`        | `Int -> Int -> List Int`                           | CPS       | `List.sky` |
| `reverse`      | `List a -> List a`                                 | auto-TCO  | via reverseHelp |
| `member`/`any`/`all`/`find` | `(a -> Bool) -> List a -> Bool/Maybe a` | auto-TCO | `List.sky` |
| `zip`          | `List a -> List b -> List (a, b)`                  | CPS       | `List.sky` |
| `indexedMap`   | `(Int -> a -> b) -> List a -> List b`              | CPS       | `List.sky` |

**Mathematical claims**:

* **Functor laws** for `map` (identity + composition).
* **`foldr` universal property**:
  `foldr cons nil = identity` for cons-list construction.
* **`foldl`/`foldr` duality**:
  `foldr f z xs = foldl (\acc x -> f x acc) z (reverse xs)`.
* **Stack-safety contract (NEW v0.17)**: ALL 13 listed operations
  run on constant Go stack regardless of input size. Per CLAUDE.md
  "Closed in v0.17" log, the per-op closure spec lives at
  `test/Sky/Build/CpsStackConstantBound/` and gates the auto-TCO
  marker pattern.

**Partial functions**:

* `head : List a -> Maybe a` (total; returns `Nothing` on `[]`).
* `tail : List a -> Maybe (List a)` (total).
* There is NO `head!` or `unsafeHead`. The historical Elm shape
  `List.head : List a -> Maybe a` is preserved.

**Invariants**:
* `length` is non-negative.
* `range a b` is empty if `a > b`; inclusive `[a, b]` otherwise.
* `zip xs ys` length is `min (length xs) (length ys)`.
* `take n` / `drop n` clamp `n` to `[0, length xs]`.

**Verification**: per-op spec under
`test/Sky/Build/CpsStackConstantBound/` (each verifies the rewritten
body emits the auto-TCO marker — i.e. that the rewrite landed, not
the law itself). Law-by-inspection for the algebraic content.

**Known gaps**:
* No spec asserts e.g. `foldl (-) 0 [1,2,3] == -6` as a runtime check
  — algebraic correctness is by inspection. The 39-example sweep is
  the closest end-to-end gate (uses every primitive across multiple
  examples).
* `Limitation #8` close is recent (v0.17): for huge inputs (>200k
  elements) prior compilers would stack-overflow. The architectural
  fix landed; consumers built before v0.17 should rebuild.

---

### 2.4 `Sky.Core.Dict` and `Sky.Core.Set`

**Files**: `Dict.sky` (127 lines), `Set.sky` (92 lines). Both are
`Ffi.kernel` aliases — implementations live in Go runtime
(`runtime-go/rt/rt.go` and `stdlib_extra.go` hold the `Dict_*` / `Set_*` kernels;
`runtime-go/rt/dict_persistent.go` holds the persistent store both sit on).

**Types**:
```elm
type Dict k v  -- runtime: rt.SkyDict[V], a persistent map; the key is
               -- encoded to a tagged string (encodeDictKey, rt.go)
type Set a     -- runtime: SkySet{items SkyDict[any]} keyed by
               -- identityKey (stdlib_extra.go); typed code may hold a []A
```

**Costs (v0.29.0, measured)**: a Dict is a persistent value
(`runtime-go/rt/dict_persistent.go`): a flat array of up to 16 entries, then a
16-way hash array mapped trie over the encoded keys, with a seeded 64-bit hash.
`get` / `member` are O(log n) (a scan of at most 16 entries while small);
`insert` / `remove` copy one root-to-leaf path, O(log n), and share the rest,
so a fold of n inserts is O(n log n); `size` / `isEmpty` are O(1). Over a typed
dict the compiler calls typed twins (`rt.Dict_getIntT[V]`,
`rt.Dict_insertStrT[V]`, `…ProbeT` for other keys), and an erased kernel keeps
the dict's value type, so a typed slot takes the result in O(1)
(`rt.AsMapT`). Enumeration (`toList`, `keys`, `values`, `foldl`, `map`) sorts
the decoded keys on every call: O(n log n). Set sits on the same store. The
design was chosen by measurement (`docs/perf/runs/dict-hamt-20261028/`): at
sizes 1 to 64 no insert or get is slower than 1.06x the old map, and `xtask
perf-gate` `dict-counts` (1e6 updates over 1e5 keys) runs in about 0.9 s.

**Surface highlights**:

| Function           | Signature                                 |
|--------------------|-------------------------------------------|
| `Dict.empty`       | `Dict k v`                                |
| `Dict.insert`      | `k -> v -> Dict k v -> Dict k v`          |
| `Dict.get`         | `k -> Dict k v -> Maybe v`                |
| `Dict.remove`      | `k -> Dict k v -> Dict k v`               |
| `Dict.member`      | `k -> Dict k v -> Bool`                   |
| `Dict.keys`        | `Dict k v -> List k`                      |
| `Dict.toList`      | `Dict k v -> List (k, v)`                 |
| `Dict.union`       | `Dict k v -> Dict k v -> Dict k v`        |
| `Set.fromList`     | `List a -> Set a`                         |
| `Set.union`/`diff`/`intersect` | `Set a -> Set a -> Set a`     |

**Mathematical claims**:

* `Dict` is a finite map. Equality on keys uses Sky's structural
  `==` (compiles to `rt.Compare`). Therefore `Dict.member k d` is
  true iff `Dict.get k d` returns `Just _`.
* `Set` is a finite set: `Set.union a b` is commutative + idempotent
  + associative.
* **`==` and `Set` agree on custom types.** Two values of a custom type
  are equal iff they have the same constructor and equal fields
  (`runtime-go/rt/union_value.go`, shared by `deepEq`, the `Set` /
  `Cache` / `Std.Ui.Lazy` identity key and `compare`). So
  `Set.member x (Set.fromList xs)` iff `List.member x xs`, and
  `Set.size (Set.fromList [ A, B ]) == 2` for two distinct nullary
  constructors (v0.27.7; before it, every nullary constructor of a
  sealed type compared and keyed alike).
* **Persistence**: every operation returns a new value, and the old one
  is unchanged. A write copies one path of the trie (O(log n)) and shares
  the rest; `dict_persistent_test.go` re-checks every kept version of a
  40,000-step model test. Equality (`==`) compares content, not layout.

**Partial functions**: NONE.

**Invariants**:
* Iteration order of `Dict.toList` / `keys` / `values` / `foldl` is
  ascending key order, as in Elm, for every key type the runtime can
  decode (`dictEntries`, rt.go). There is no
  insertion-order or `sync.Map` path; the earlier text that said so
  was stale.
* `Limitation #5` was CLOSED in v0.17: `Dict.toList (Dict.fromList
  [(1,"a")])` now type-checks both inline and let-bound.

**Verification**: `tests/` under stdlib exercises basic membership +
union; `examples/00-standard-libs` exercises both modules in the
120-assertion stdlib smoke test.

**Known gaps**:
* Enumeration sorts on every call (above).
* A composite (tuple, list, record, custom type) key is rejected at check
  time, `[E2008]` (`docs/KNOWN_LIMITATIONS.md`): its string encoding is not
  injective and cannot be decoded. The persistent store keys on the same
  encoded strings, so v0.29.0 does not lift this.

---

### 2.5 `Sky.Core.String`

**File**: `String.sky`. Every entry is an `Ffi.kernel` alias backed by
a Go runtime function, except `foldl` / `foldr` (Sky over `uncons`).

**The unit** is the Unicode code point (a Go rune): every index and
length. Not bytes (`Sky.Core.Bytes`), not graphemes (`String.graphemes`).

**Costs (v0.29.0)**: `length` O(n), no allocation; `slice` / `left` /
`dropLeft` O(k) for index k and `right` / `dropRight` O(k) from the end,
each returning a substring that shares the input's bytes; a negative
`slice` index O(n); `uncons` O(1); `foldl` / `foldr` / `toList` /
`fromList` / `concat` / `join` O(n). `++` is O(|a|+|b|), so `++` in a
loop is O(n²): cons pieces and `String.concat (List.reverse pieces)`
once. A per-character `slice` loop over a string of 4 kB or more uses a
one-entry index cache (`runtime-go/rt/string_fast.go` states its
limits).

**Key signatures**:

```elm
length         : String -> Int                    -- rune count, not byte count
reverse        : String -> String                 -- rune-aware
toInt          : String -> Maybe Int
fromInt        : Int -> String
toFloat        : String -> Maybe Float
fromFloat      : Float -> String
toUpper        : String -> String                 -- Unicode-aware
toLower        : String -> String
trim/trimStart/trimEnd : String -> String          -- trims Unicode whitespace
contains/startsWith/endsWith : String -> String -> Bool  -- needle-first
containsIn/startsWithIn/endsWithIn : String -> String -> Bool  -- haystack-first (v0.15.47+)
slice          : Int -> Int -> String -> String   -- rune indices, Elm semantics
dropLeft/dropRight : Int -> String -> String       -- rune-based (v0.16.31)
uncons         : String -> Maybe ( Char, String )  -- O(1) (v0.29.0)
foldl/foldr    : (Char -> b -> b) -> b -> String -> b  -- O(n) (v0.29.0)
casefold/equalFold : ...                            -- Unicode case-folded comparison
isEmail/isUrl   : String -> Bool                    -- format checks
words/lines    : String -> List String
```

**Mathematical claims**:
* `reverse (reverse s) == s` — held by rune-aware reversal.
* `toInt (fromInt n) == Just n` — round-trip on Int. (For Float,
  round-trip is APPROXIMATE due to IEEE 754; documented in
  CLAUDE.md as "no silent numeric coercion".)
* `toUpper` and `toLower` are NOT inverses for all strings ("ß" /
  "ı" / Turkish dotted-i edge cases — standard Unicode behaviour).
* `length s == List.length (toList s)` (in runes, not bytes).
* `casefold` produces a normalised comparable form (Unicode Annex
  #44 case folding); `equalFold a b == (casefold a == casefold b)`.

**Partial functions**: NONE. `toInt` / `toFloat` return `Maybe`.
`slice` clamps out-of-bounds indices.

**Invariants**:
* All indices are RUNE indices, not byte indices. A `String` of
  Japanese text with `length == 5` has 5 visible characters
  regardless of UTF-8 byte length.
* `String.toList : String -> List Char` produces `List Char` where
  `Char` is one Unicode code point — not a grapheme cluster.
  `String.graphemes` counts grapheme clusters; no function splits a
  string into them (documented gap).

**Verification**: stdlib smoke test (examples/00) hits ~30 of 38
entries. The compiler test suite's UI-layout specs don't cover
String, but the `tests/Sky.Core.String*` suite covers padding,
trim, and contains.

**Known gaps**:
* `Limitation #462` (CLOSED v0.16.4 region): `String.padLeft /
  padRight` previously emitted the char as decimal codepoint. Now
  fixed.
* The walking kernels keep an invalid UTF-8 byte inside a result as it
  was (the old rune round trip wrote U+FFFD); valid text is unchanged.

---

### 2.6 `Sky.Core.Math` (36 entries)

**File**: `Math.sky` (206 lines).

**Surface**: `abs`, `min`, `max`, `sqrt`, `pow`, `cbrt`, `hypot`,
`exp`, `exp2`, `log`, `log2`, `log10`, `floor`, `ceil`, `round`,
`trunc`, `sin`, `cos`, `tan`, `asin`, `acos`, `atan`, `atan2`,
`sinh`, `cosh`, `tanh`, `asinh`, `acosh`, `atanh`, `mod`,
`remainder`, plus constants `pi`, `e`, `phi`, `sqrt2`, `inf`, `nan`.

**Mathematical claims**:
* Backed 1:1 by Go's `math` package. Therefore IEEE 754 semantics:
  `Math.sqrt -1 == nan`, `Math.log 0 == -inf`, `Math.atan2 0 0 == 0`.
* `Math.round` is BANKER'S round (round-half-to-even) — consistent
  with Go.

**Verification**: `examples/00-standard-libs` smoke. The
parity-with-Go is by-inspection of the runtime binding (one-line
delegates).

**Known gaps**:
* `Limitation #4` close (v0.17 / task #632): `Math.atan2 0 -1`
  now parses without parens around `-1`.

---

### 2.7 `Sky.Core.Crypto`

**File**: `Crypto.sky` (158 lines).

**Surface**:

| Function                | Signature                                    | Tier  |
|-------------------------|----------------------------------------------|-------|
| `sha256`/`sha512`/`sha1`/`md5` | `String -> String`                  | pure  |
| `hmacSha256`/`hmacSha512` | `String -> String -> String`               | pure  |
| `rsaSha256Sign`/`Verify`  | `String -> String -> ...`                  | Result Error _ |
| `ecdsaP256Sign`/`Verify`  | `String -> String -> ...` (v0.34.5)        | fallible-pure (`Result Error String` / `Result Error Bool`) |
| `constantTimeEqual`     | `String -> String -> Bool`                   | pure  |
| `xchachaSeal`/`xchachaSealWith` | `Secret -> String (-> String) -> Task Error String` | effect (random nonce) |
| `xchachaOpen`/`xchachaOpenWith` | `Secret -> String (-> String) -> Result Error String` | fallible-pure |
| `aesGcmEncrypt`/`chacha20Encrypt` | `Secret -> String -> Task Error String` | effect (random nonce; a Task since v0.27.0) |
| `aesGcmDecrypt`/`chacha20Decrypt` | `Secret -> String -> Result Error String` | fallible-pure |
| `chacha20Poly1305Seal`/`Open`, `xchacha20Poly1305Seal`/`Open` | `Secret -> String -> String -> String -> Result Error String` | fallible-pure (caller nonce; deterministic) |
| `aesKeyFromPassword`/`chachaKeyFromPassword` | `Secret -> String -> Secret` | pure (PBKDF2) |
| `randomBytes`           | `Int -> Task Error String`                   | effect |
| `randomToken`           | `Int -> Task Error String`                   | effect |

**Security claims**:
* `constantTimeEqual` IS constant-time. Backed by Go's
  `subtle.ConstantTimeCompare` — verified by Go stdlib audit.
* `randomBytes` / `randomToken` use `crypto/rand`, NOT
  `math/rand`. UNVERIFIED-by-test, but verified by inspection of
  the runtime binding.
* Every AEAD encrypt draws its nonce from `crypto/rand` when the Task
  RUNS (not when the value is built), so running one Task twice gives two
  ciphertexts (`TestCryptoAeadEncryptIsATask`). AEAD provides
  confidentiality + authenticity.
* `xchachaSeal` (XChaCha20-Poly1305, 24-byte random nonce) is the
  recommended default: a random 24-byte nonce does not repeat in practice,
  where the 12-byte nonce of `aesGcmEncrypt` / `chacha20Encrypt` limits one
  key to well under 2^32 messages.
* The explicit-nonce AEADs (`chacha20Poly1305Seal`, 12-byte nonce;
  `xchacha20Poly1305Seal`, 24-byte nonce) draw nothing, so they are pure:
  equal inputs give equal bytes. Their safety depends on the CALLER never
  repeating a nonce under one key; a repeat breaks confidentiality and
  authenticity. Verified against RFC 8439 §2.8.2 and draft-irtf-cfrg-xchacha
  §A.3.1 (`TestChaCha20Poly1305Rfc8439Vector`,
  `TestXChaCha20Poly1305DraftVector`, `TestExplicitNonceAeadNegative`).
* `hashPassword` (in `Std.Auth`) is Argon2id since v0.33.0
  (`golang.org/x/crypto/argon2`, §5.4). bcrypt hashes still verify.

**Verification**: `runtime-go/rt/crypto_aead_test.go` covers the AEAD
round-trips, tamper and wrong-key refusal, and the Task shape;
`crypto_sign_kx_test.go` the XChaCha20-Poly1305 draft vector.

**Known gaps**: none for password hashing. `Std.Auth` has Argon2id since
v0.33.0 (§5.4).

### 2.7a `Std.Crypto.Sign` / `Kx` / `Kdf` / `Noise` / `Cpace`, `Std.Qr` (v0.27.0)

**Laws and invariants**, each with its test
(`runtime-go/rt/crypto_sign_kx_test.go`, `noise_test.go`, `cpace_test.go`,
`qr_test.go`; conformance suites `CryptoPrimitives`, `Noise`, `Cpace`, `Qr`;
corpus Family S surfaces `sign`, `kx`, `kdf`, `noise`, `cpace`, `qr`):

* **Ed25519** (RFC 8032): `verify (publicKey k) m (sign k m) == True`;
  signing is deterministic (RFC 8032 §7.1 vectors); `verify` is `False` for a
  changed message, another key, a flipped bit or a wrong-length signature,
  never a panic. `publicKeyFromBytes` rejects a non-curve point.
* **X25519** (RFC 7748): `sharedSecret a (publicKey b) == sharedSecret b
  (publicKey a)`; a low-order peer key (all-zero result, §6.1) is an `Err`.
* **X-Wing** (`Std.Crypto.Kx.Hybrid`, v0.33.0,
  draft-connolly-cfrg-xwing-kem-11; `runtime-go/rt/crypto_xwing_test.go`,
  harness gate `xwing-vectors`): the draft's three vectors byte for byte
  (public key, ciphertext, shared secret, through the core and the kernels);
  the public key of a seed equals Go's `crypto/hpke` MLKEM768-X25519;
  `decapsulate sk (encapsulate (publicKey sk)).ciphertext` is the sender's
  shared secret; a changed ciphertext gives a different secret, never an
  `Err` or a panic (ML-KEM implicit rejection); a wrong length, an
  unreduced ML-KEM key or a low-order X25519 part is an `InvalidInput` `Err`
  in the domain `"crypto"`. Primitives only from Go's `crypto/mlkem`,
  `crypto/ecdh` and `crypto/sha3`. ML-KEM is never offered alone.
* **HKDF-SHA256** (RFC 5869): A.1–A.3 vectors; `expand` is an `Err` outside
  1..8160 bytes or for a pseudorandom key under 32 bytes.
* **Secret keys never print.** `Sign.SecretKey`, `Kx.SecretKey`, `Hybrid.SecretKey`,
  `Noise.Handshake`, `Noise.Transport`, `Cpace.Pending` redact themselves in
  every fmt verb, `%#v`, `encoding/json` and `toString`, and refuse gob, so a
  Sky.Live session store cannot persist them. Export is to a `Secret` only.
* **Noise IK** (`Noise_IK_25519_ChaChaPoly_SHA256` and, through
  `initiatorWith` / `responderWith Blake2s`,
  `Noise_IK_25519_ChaChaPoly_BLAKE2s`): the four cacophony IK vectors of each
  suite; a SHA256 and a BLAKE2s peer do not complete a handshake; a state value is single-use (an older value returns `Err`, so a
  nonce is never reused); a different prologue, a tampered message or a
  low-order ephemeral key fails the step; a failed transport decrypt does
  not advance the nonce.
* **CPace** (draft-irtf-cfrg-cpace-21, CPACE-X25519-SHA512): the Appendix
  B.1 vectors (generator, shares, K, ISK, the B.1.10 low-order and
  non-canonical points); equal inputs give equal ISKs, a different password,
  sid or channel id gives unrelated ones; a `Pending` finishes once.
  **Verdict: awaiting external review** (an Internet-Draft; no independent
  security review of this implementation).
* **QR** (ISO/IEC 18004): module-exact against an independent encoder for
  versions 1–40, all four levels and all eight masks; the chosen mask has the
  minimum penalty of the eight; capacity limits (2953 bytes at L, 1273 at H)
  are `Err` past the edge.

---

### 2.8 `Sky.Core.Jwt`

**File**: `Jwt.sky` (611 lines).

**Surface**:
```elm
type Algorithm                                  -- opaque
hs256       : Secret -> Algorithm               -- HMAC-SHA256, 32-byte floor
rs256       : Secret -> Algorithm               -- RSA signing key (PEM)
rs256Verify : String -> Algorithm               -- RSA public key (PEM)
eddsa       : Sign.SecretKey -> Algorithm       -- Ed25519 signing
eddsaVerify : Sign.PublicKey -> Algorithm       -- Ed25519 verifying
type Claims                                     -- opaque builder

encode     : Algorithm -> Claims -> Result Error String
decode     : Algorithm -> Int -> Secret -> Result Error String
decodeWith : DecodeOptions -> Algorithm -> Int -> Secret -> Result Error String
  -- `now` is unix seconds. The token is a Secret (v0.33.0).
  -- The result is the verified payload JSON.

claims : Claims  -- empty
issuer / subject / audience / expiresAt / notBefore / issuedAt
 / jwtId / withClaim : ... -> Claims -> Claims  -- builders
```

**Security claims**:
* `decode` checks that the header `alg` is exactly the algorithm the caller
  passes (`checkHeader`). A token cannot pick its own verification method:
  `none`, HS512 for HS256 and an HMAC token for an RSA key are refused.
* `decode` verifies the signature before it reads the claims. The HS256
  MAC compare is `Crypto.constantTimeEqual`.
* `decode` refuses a signing key (`rs256`, `eddsa`). Verify with
  `rs256Verify` / `eddsaVerify`.
* `exp` is required (`decodeWith { requireExpiry = False }` turns that
  off). `exp` and `nbf` must be integers. `decodeWith` adds `aud` / `iss`
  checks and a leeway of 0 to 300 seconds. `decode` has no leeway.
* `hs256` refuses a secret under 32 bytes in `encode` and `decode`
  (RFC 7518 §3.2). `rs256` and `rs256Verify` refuse an RSA key under 2048
  bits (`runtime-go/rt/rt_server_kernels.go`). `eddsaVerify` refuses a
  non-canonical signature.
* `Std.Auth.verifyToken` does not use this module. It uses
  `parseHS256Strict` (`runtime-go/rt/jwt_strict.go`, §5.4).

**Verification**: `tests/Jwt/JwtStrictTest.sky`,
`tests/conformance/tests/JwtAuthConformanceTest.sky`,
`runtime-go/rt/jwt_strict_test.go`, `sign_canonical_test.go` and
`crypto_policy_test.go`. Issue #555 fix (typed-Dict claims round-trip via
gob) lives in `Auth_signToken` runtime — claims are no longer dropped at
signing.

**Known gaps**:
* No JWE (encrypted JWT) — JWS only.
* No JWK / JWKS public-key set discovery — caller must pass the
  exact public key.

---

### 2.9 `Sky.Core.Task` (concurrency + effects)

**File**: `Task.sky` (305 lines).

**Type**: `Task e a` — opaque; runtime is a `func() (Result[e,a],
error)` thunk wrapped in a typed dispatch (since v0.15.46, all
Task callbacks are typed `SkyTask[E, T]` so the kernel knows the
exact runtime shape).

**Surface**:

| Function          | Signature                                         |
|-------------------|---------------------------------------------------|
| `succeed`         | `a -> Task e a`                                   |
| `fail`            | `e -> Task e a`                                   |
| `map`             | `(a -> b) -> Task e a -> Task e b`                |
| `andThen`         | `(a -> Task e b) -> Task e a -> Task e b`         |
| `mapError`        | `(e -> e2) -> Task e a -> Task e2 a`              |
| `onError`         | `(e -> Task e2 a) -> Task e a -> Task e2 a`       |
| `fromResult`      | `Result e a -> Task e a`                          |
| `andThenResult`   | `(a -> Result e b) -> Task e a -> Task e b`       |
| `sequence`        | `List (Task e a) -> Task e (List a)`              |
| `parallel`        | `List (Task e a) -> Task e (List a)`              |
| `parallelN`       | `Int -> List (Task e a) -> Task e (List a)`       |
| `perform`         | `Task e a -> (Result e a -> msg) -> Cmd msg`      |
| `run`             | `Task e a -> Result e a` (synchronous main-only)  |
| `lazy`            | `(() -> a) -> Task e a`                           |
| `retryWith`       | `RetryPolicy e -> Task e a -> Task e a`           |
| `loop`            | `(state -> Task e (Step state a)) -> state -> Task e a` |
| `forever`         | `Task e a -> Task e b`                            |
| `spawn`           | `Task e a -> Task e ()`                           |

**Mathematical claims**:
* **Monad laws** in `a`:
  * Left identity: `succeed a |> andThen f == f a`.
  * Right identity: `t |> andThen succeed == t`.
  * Associativity: standard.
* **`sequence` vs `parallel`**:
  * `sequence` is left-to-right; if task N fails, tasks N+1..end
    are NOT started.
  * `parallel` starts all tasks concurrently; if ANY fails, the
    overall task fails with the first-completed error. Other
    in-flight tasks are NOT cancelled (UNVERIFIED — runtime
    detail; cancellation would require context plumbing).
* **`retryWith`**:
  * `RetryPolicy` is HM-pure (v0.15.50+ — portable to Rust/WASM
    backends). `ShouldRetry e` ADT: `RetryAlways | RetryWhen (e ->
    Bool)`. Builders: `linearBackoff`, `exponentialBackoff`,
    `withJitter`, `withMaxAttempts`, `withBaseMs`, `withKind`,
    `withRetryOn`.
* **`loop` / `forever` (v0.27.0) — stack safety**:
  * `loop step s0` runs `step s0`, then `step s1` for each `Loop s1`, and
    succeeds with `a` at the first `Done a`. The first `Err e` from a step is
    the result; no later step runs.
  * CONSTANT STACK: the runtime (`runtime-go/rt/task_loop.go`) forces each
    step to completion inside one Go `for` loop, so the goroutine stack depth
    is that of one step, at any iteration count.
* **The Task trampoline (v0.27.0) — every Task runs in constant stack per
  continuation**:
  * A Task is data: `rt.SkyTask[E, A]` holds an immutable task node (E and A
    are phantom, so `rt.TaskCoerceT` between instantiations copies a pointer
    and allocates nothing). One interpreter, `forceTask`
    (`runtime-go/rt/task_trampoline.go`), forces every Task; it keeps pending
    continuations on its own heap frame stack.
  * TAIL CONTINUATIONS: a bind (`andThen`) or catch (`onError`) frame is popped
    BEFORE the task its continuation returns is run, so recursion through
    either runs at a constant Go stack and a constant frame stack
    (`count 2000000` finishes under a 1 MB stack cap).
  * FOLDS: `map`, `mapError`, `andThenResult` are frames; `sequence` runs its
    elements inside the same loop through one frame holding its index and
    accumulator. A left-nested chain keeps its pending frames on the heap.
  * SEMANTICS unchanged: left-to-right effect order, first `Err` short-circuits,
    `sequence` stops at the first `Err`, `lazy` re-runs its thunk per force, a
    kernel thunk's Result of any instantiation is read as that Result, a bare
    value is `Ok value`.
  * ONE CLASSIFIER: every site that forces or converts a value that may be a
    Task (`AnyTaskRun`, `anyTaskInvoke`, `SkyCall`, `sky_call`, `Task_lazy`,
    `Coerce`, `coerceInner`, `narrowReflectValue`, `narrowSkyContainer`,
    `coerceReflectArg`, `skyCallDirect`, `skyValueAsType`, the session-value
    validator) recognises a SkyTask through `taskNodeOf` / `isSkyTaskType`.
    A site that cannot force what it was handed (a func with parameters, a
    zero SkyTask, a Task applied to arguments, a Task as `Task.lazy`'s thunk)
    panics classified `CoerceFailure`; it never returns the unforced value.
  * NOT covered, by design: a recursive call outside a continuation
    (`step (n - 1) |> Task.map f`) runs while the task is built — strict
    recursion, as in Elm (`docs/KNOWN_LIMITATIONS.md` #9). Past the
    recursion limit it is the classified `RecursionLimit` (#11), not a fatal
    stack overflow.
  * `Step` is decoded by constructor NAME (`SkyName`), never by numeric tag.
    A value that is not a `Step` is a classified `CoerceFailure` panic.
  * `forever t` = `loop (\_ -> t |> map (\_ -> Loop ())) ()`: it re-runs `t`
    until `t` fails and fails with that error; its success type is free.
* **`spawn`**: forcing `spawn t` returns `Ok ()` at once and runs `t` on a new
  goroutine. `t`'s result is discarded. A panic in `t` is recovered and
  logged as a classified panic line (class, errId, hint; `logClassifiedPanic`
  in `panic_recover.go`) — never silently dropped, never fatal to the parent.

**Effect-boundary law**: every Task at the top of `main` MUST be
forced — either by explicit `Task.run` (a one-shot CLI) or by the
runtime entry point (`App.run`, `Server.listen`). A `let _ = TaskExpr`
inside Sky source is auto-forced by the compiler via
`rt.AnyTaskRun`. This is structural — the compiler emits the wrap;
the user does not opt in. Classification follows the statically known Task
type, including signature-constrained parameters, aliases, local helpers and
lambda contexts. A wildcard inside a tuple destructure does not force its slot:
lowering evaluates the whole tuple RHS once, then extracts or drops its fields
as data. Ordinary
function values and unconstrained polymorphic values remain latent.

The lowerer keeps logical Task-discard metadata separate from its body-only
Go representation tables (`rust/crates/lower/src/lower/task_discard.rs`). A
definition with unresolved root-discard sites and a solved signature receives
one additional signature-seeded inference pass. It reads only the selected
solved type heads, avoiding a complete annotated-table materialization. Only
the Task classification is retained; temporary inference state is dropped. Existing Go
parameter, result and coercion types continue through the existing body-type
and signature handling. This restores omitted forcing without changing their
representation.

The existing body-typing counter does not count this additional inference pass;
compile-growth checks must also measure the actual compiler work and time.

**Synchronous panic gate (v0.15.43)**: every emitted `func main()`
starts with `defer rt.LogPanicAndExit()`. A panic in synchronous
Sky (Sky.Cli / batch / non-server `main`) is recovered, classified
(DivisionByZero / NumericOverflow / RecursionLimit / TypeMismatch /
CoerceFailure / etc., the thirteen panic classes of `classifyPanic`), logged with
a 4-byte errId, and the process exits 1. Server handlers have a
per-request defer/recover. The Cmd.perform goroutine wraps
`rt.SafeGo`.

**The panic classes (v0.33.0)**: `classifyPanic`
(`runtime-go/rt/panic_recover.go`) names thirteen panic classes. It asks
`loudPanicClass` (`runtime-go/rt/panic_loud.go`) first. A panic that matches
no other class is logged as `Unexpected`, with the raw message. The table is
checked against the code: `rust/crates/xtask/tests/panic_classes_match_the_runtime.rs`
reads the classes from the two functions and fails when a class has no row
here or a doc states another count.

| Class | Raised when |
|---|---|
| `DivisionByZero` | Float `/` by zero, `Decimal.fromFloat` of NaN or infinity, `Money.allocate` into fewer than one part. Integer `//` and `%` by zero return 0 and do not panic. |
| `NumericOverflow` | Checked Int arithmetic leaves the 64-bit range: `+`, `-`, `*`, `^`, negate, `minInt // -1`, `abs minInt`, a `List.range` span. `round` / `floor` / `ceil` / `trunc` of NaN, infinity or a Float out of the Int range. `Decimal.toInt` / `toMinor` / `toFloat` and `Money.toMinor` past their range, and a Decimal place or exponent outside -100000 to 100000. `Math.wrapAdd` / `wrapSub` / `wrapMul` / `wrapNegate` wrap on purpose. |
| `RecursionLimit` | A recursion uses more stack than its budget, min(448 MiB, GOMEMLIMIT / 4), 112 MiB on wasm (`runtime-go/rt/stack_guard.go`): a non-tail call, a recursion through a callback, or a runtime walk of a deep value (`==`, `Json.encode`, a view render). A value nested more than 10,000 levels (2,000 on wasm) handed to a Go standard-library walk (fmt, JSON, gob, `reflect.DeepEqual`) fails the same way. `App.withRecursionLimit` raises the budget in code. `SKY_RECURSION_LIMIT` can only lower the depth limit. |
| `JsonEncodeFailure` | `Json.Encode.encode` of a NaN or infinite Float, or `Codec.auto` of a value with no JSON form. |
| `TypeMismatch` | A value of the wrong runtime type reaches a numeric or boolean position. |
| `UnsupportedDictKey` | A `Dict` key that cannot decode back from its string form is iterated. |
| `CoerceFailure` | A value does not fit its runtime narrowing (see the next paragraph). |
| `ComparisonMismatch` | An ordering operator compares values of different types. |
| `IndexOutOfRange` | A Go index is out of bounds. |
| `NilDereference` | A nil Go FFI value is used. |
| `FfiConversion` | A Go FFI value cannot convert, in a callback Go runs outside the binding call. |
| `CompilerBug` | An unreachable path or an unrewritten `Ffi.kernel` sentinel runs. |
| `Unexpected` | A panic matches no other class. The log keeps the raw message and the stack frame. |

The first four are the loud failures of well-typed code (AGENTS.md, "the one
honest carve-out"). Every place a well-typed program can still fail at run
time, with its class, its guard and its gate, is in the soundness statement,
[`docs/security/soundness.md`](../security/soundness.md). An FFI call boundary and a transaction body never turn
them into an `Err` (`isLoudByDesignPanic`).

**Strict runtime narrowing (v0.33.0)**: `rt.Coerce` and the record, list,
map and tuple rebuilds in `runtime-go/rt/rt.go` no longer answer a zero value
for a value that does not fit the slot. They fail with a classified
`CoerceFailure` that names the slot's type and, for a record, the Sky field.
A missing or null key for a `Maybe` field is `Nothing`. A field lookup tries
the exact field name first. A name that two or more keys match only without
case is refused. There is no off switch. See
`docs/rust-rewrite/14-runtime-narrowing-taxonomy.md` §9.9.

**Recursion stack gate (v0.33.0)**: Go stops the process on a stack
overflow, which is not a panic. The guard measures the stack in bytes
(`runtime-go/rt/stackhi`, assembly on amd64, arm64 and wasm) and
`rt.StackGuard` (`runtime-go/rt/stack_guard.go`) raises the classified
`RecursionLimit` past min(448 MiB, GOMEMLIMIT / 4), 112 MiB on wasm, so the panic net above
sees it. The compiler gives every recursive group a depth twin whose
`rt.RecGuard` measures every 64 levels, and guards every function and closure
that calls a function value or hands one to Go code
(`rust/crates/lower/src/lower/rec_depth.rs`). Every runtime function in a
recursive group or making an indirect call is guarded, every unbounded
standard-library walk checks its value's depth, and no frame passes 64 KiB
(gate `runtime-stack-guards`, `tools/stackguard-lint`). Residuals: FFI Go code
that recurses on its own data, and targets with no stack measurement, which
keep depth counters (`docs/KNOWN_LIMITATIONS.md` #11). Tests:
`rust/crates/sky/tests/recursion_depth_guard_flow.rs`,
`runtime-go/rt/stack_guard_test.go`, `stack_guard_walk_test.go`,
`rec_depth_test.go`, `runtime-go/rt/stackhi`, and the release job
`gate-recursion-cross-target` (linux amd64 and arm64, darwin arm64, windows
amd64, js/wasm).

**Verification**: runtime tests in `runtime-go/rt/task_test.go`,
`retry_test.go`, `task_loop_test.go` (2,000,000 steps under a 1 MB stack cap,
flat heap, plus a child-process control proving a nested force still overflows
the same cap), `task_trampoline_test.go` (2,000,000 steps of `andThen`,
`onError` and left-nested recursion in child processes at a 1 MB cap; constant
heap for `Task.forever` and a recursive service loop; free `TaskCoerceT`;
every force site; classified fallbacks), `task_spawn_log_test.go`; Sky suite
`tests/conformance/tests/TaskLoopConformanceTest.sky`, and
`rust/crates/sky/tests/task_trampoline_flow.rs` (a compiled Sky program). Examples 07-todo-cli and 18-job-queue exercise the
two-level error pattern (correlation ID + structured log + user
message).

**Known gaps**:
* `parallel` starts EVERY task at once (unbounded fan-out) and does
  NOT cancel already-running siblings on first failure — documented
  runtime behaviour, not a soundness bug. Under fan-out load (a
  service dispatching to thousands of items) prefer **`parallelN
  limit tasks`**, which caps the live worker count at `limit` via a
  semaphore AND stops launching the tail of a batch once the first
  `Err` is seen (so a doomed batch does not keep spawning work). Same
  result contract as `parallel`; `limit` is clamped to ≥ 1. The
  bounded fan-out is goroutine-leak-tested
  (`runtime-go/rt/task_parallel_test.go`:
  `TestTaskParallelN_BoundsConcurrency` + `_NoLeakOnEarlyError`).
* `lazy` defers the task BODY, not the parent — so `lazy (\() ->
  Task.fail e)` returns a task that fails on first force; no
  difference from `Task.fail e` for non-side-effecting failures.

---

### 2.10 Other Sky.Core modules (terse)

| Module    | Lines | Purpose                                                    | Correctness verdict |
|-----------|-------|------------------------------------------------------------|---------------------|
| `Basics`  | 49    | `identity`, `always`, `not`, `clamp`, `modBy`, `compare`   | Pure, by-inspection |
| `Bytes`   | 112   | empty/length/fromString/toString/fromHex/toHex/append/slice | Round-trips by-inspection |
| `Char`    | 57    | `isAlpha`/`isDigit`/`isLower`/`isUpper`/`toUpper`/`toLower`/`toCode` (v0.16.7 #419) | Unicode-aware |
| `Encoding` | 47   | base64/urlEncode/hexEncode + inverses                       | Round-trip pairs |
| `Path`    | 27    | `base`/`dir`/`ext`/`isAbsolute`                             | OS-aware via filepath |
| `Process` | 418   | `run`; streaming `spawn` with an output ring, PTY, signals (v0.27.0) | Effect; see Task tier and §2.10a |
| `Regex`   | 42    | `match`/`find`/`findAll`/`replace`/`split`                  | RE2 backed (Go) — no catastrophic backtracking |
| `Random`  | 144   | int/float/range/choice/shuffle/weighted; seed variants       | Entropy: crypto/rand for Task tier; splitmix64 for seeded tier |
| `Uuid`    | 38    | `v4` (random) / `v7` (timestamp-ordered) / `parse`           | RFC 4122 compliant |
| `Http`    | 142   | get/post/request + parseQuery; `HttpResponse` typed record   | Effect; see Task tier; TLS via Go net/http |
| `WebSocket` | 297 | client + server bidirectional sockets                        | Built on nhooyr.io/websocket; production gate refuses empty originPatterns when ENV=production |
| `Time`    | 76    | now/sleep/every/unixMillis/format*/timeString                | UTC by default; IANA zones via Std.Time |
| `ToString` | 54   | `fromInt`/`fromFloat`/`fromBool`/`fromTime`                  | Naming-consistency aliases; zero runtime cost |
| `Pure`    | 143   | uniform `() -> Task Error a` companion surface (v0.15.50+)   | Tail-call aliases; HM-portable |
| `Tuple`   | 74    | `pair`/`first`/`second`/`mapFirst`/`mapSecond`/`mapBoth` (v0.27.0) | Pure Sky, total; `first == fst`, `second == snd` |
| `Json.Encode` / `Json.Decode` | — | builders + decoders over one shared `Value` type; `Decode.value` (raw tree, `json.Number` keeps exact number text), `Encode.raw` (validated `json.RawMessage`) | Decode is total (`Result Error a`). `encode` is total except for a NaN/infinite Float, which is the classified `JsonEncodeFailure` panic (JSON has no such number; `encode` has no error result) — never a silent `""` |

Algebraic correctness for these is uncontroversial. Effect-tier
modules inherit Task's contract (failure surfaced; never panics in
well-typed code).

### 2.10j JSON objects with arbitrary keys and the Dict wire law (v0.31.0)

**Invariants**, each with its test (`runtime-go/rt/json_duplicate_keys_test.go`;
conformance suite `JsonObjectKeysConformanceTest`):

* **One parse rule for every decoder.** JSON text that repeats a key in one
  object is an `Err` naming the key and the path of its object
  (`jsonParseDocument` → `jsonCheckDuplicateKeys`). `Decode.decodeString`,
  `Codec.fromJson`, `Codec.auto`, a Sky.Spa payload and a `Std.Db.Store` JSON
  column all parse there. `decodeValue` refuses an `Encode.object` that gives
  a key twice, so `decodeValue d v == decodeString d (Encode.encode 0 v)`
  still holds.
* **Bounded depth.** Every decoder reads at most 10000 nested arrays and
  objects (the parser's limit for text, `jsonMaxDepth` for a `Value`), so a
  recursive decoder (`Decode.lazy`, `Codec.lazy`) gives an `Err` on deep
  input, never a stack overflow.
* **Key order.** `keyValuePairs`, `dict`, `Encode.dict`, `Codec.dict` and
  `Codec.auto` use byte-wise key order. A decoded object keeps no key order.
* **The Dict wire law.** For a `Dict k v` with String, Int or enum keys,
  `Codec.toJson (Codec.dict ck cv) d` is byte for byte the JSON a `Codec.auto`
  record field of the same type writes, at any depth (nested dicts, dicts in a
  `List`, a `Maybe` or a variant payload), and each codec reads the other's
  JSON. The schemas match (`{"type":"object","additionalProperties":…}`, a
  `propertyNames` pattern for Int keys).
* **No lost entry.** `Codec.dict` reads both its object form and the older
  `[key, value]` pairs form. An Int key is read strictly (the decimal text
  only). Two members or pairs that read as one Dict key are an `Err`.
  `Encode.dict` keeps both members when its key function maps two keys to one
  text, and every decoder then refuses the object.

* **Every scalar key.** The law holds for String, Int, Float, Bool, Char
  (`Codec.char`) and enum keys. The key text is the runtime's one text of the
  key (`dictJSONKey` / `dictFloatKeyText`): a Float in Go's shortest `%v`
  form, -0 written as `"0"`, NaN as `"NaN"`, the infinities as `"+Inf"` /
  `"-Inf"`. These are valid JSON member names, so no key is refused on write.
  `-0.0 == 0.0`, so the two are one Dict key, and every NaN is one Dict key:
  the Dict holds one entry for each, and the JSON writes that entry once.
  `Codec.dict` reads each key in its one text only. A Dict key is always one of these scalars (the
  compiler refuses a composite key, `[E2008]`), so only a key codec with no
  scalar description (a `lazy`, a `taggedUnion`) keeps the pairs array.

### 2.10a `Sky.Core.Process` streaming and `Std.Watch` (v0.27.0)

**Invariants**, each with its test (`runtime-go/rt/process_spawn_test.go`,
`process_live_test.go`, `watch_test.go`; conformance suite `ProcessWatch`;
corpus Family S surfaces `process`, `watch`; the TEA flow
`rust/crates/sky/tests/process_watch_tea_flow.rs`):

* **Offsets are absolute and the child never waits for a reader.** Byte `n`
  of a stream has offset `n` for the life of the process. The ring keeps the
  last `bufferSize` bytes; a read below the oldest kept byte returns from
  that byte with `dropped = True`, and `from`/`next` say exactly which bytes
  were returned. A child that writes past the ring with no reader at all
  still exits (`TestProcessLargeOutputBeyondTheRingSetsDropped`).
* **Resumable.** `readFrom p s n` returns the bytes from `n`; a reader that
  stops and restarts at its `next` loses nothing the ring still holds. An
  `events` Sub keeps its cursor on the handle, so a dropped and re-added Sub
  continues rather than replays.
* **One consumer mode.** Task reads and an `events` Sub never both consume
  one process (or one watcher); the second mode is `Err InvalidInput` (Task)
  or refused and logged (Sub).
* **No zombie, no orphan.** The reaper waits as soon as the child starts
  (`TestProcessNoZombie`). The child has its own process group and `kill`
  signals the group (`TestProcessKillReachesGrandchild`). `close`, the end
  of the owning Sky.Live session (`App.stop` included,
  `TestAppStopKillsSessionChildrenAndWatchers`) and every runtime exit path
  (`ExitProcess`, `LogPanicAndExit`, the shutdown drain) kill what still
  runs.
* **Subscription teardown: the stream leaves first.** A dropped `events` /
  `changes` Sub stops reading before it releases its claim; in the
  single-process loops the manager waits for that before `update` returns
  (`TestProcessEventsSubTeardownStreamLeavesFirst`), no Msg is sent after
  the drop, and no goroutine is left (`TestProcessNoGoroutineLeak`,
  `TestWatchCloseStopsDelivery`). In Sky.Live the drop does not wait (an
  `update` that drops its own Sub runs on the runner's goroutine), so a Sub
  asked for again while the dropped runner is still releasing is handed
  over: the new runner claims once the old one released and continues from
  its cursor, never refused and never reading alongside it
  (`TestLiveSourceSubReRequestedWhileReleasingIsHandedOver`,
  `TestSourceRunnerHandsOverAStoppingClaim`). A runner that is still
  running is a real second consumer and is refused.
* **PTY.** The child sees a terminal of the requested size; `resize`
  changes what `stty size` reports; `resize` without a PTY is `Err`. Linux
  and macOS only; elsewhere `Err Unavailable`, never a panic.
* **Watch coalescing.** Within one debounce window each path appears once:
  Created+Modified → Created, Created+Removed → nothing, Removed+Created →
  Modified, a Removed and a Created of one inode (kqueue) or one rename
  cookie (inotify) → `Renamed` (`TestPendingSetMergeRules`). An OS queue
  overflow or an unconsumed backlog makes the next batch exactly
  `[ Overflow ]` (`TestWatchOverflow`).

---

## 3. Std.Ui layout DSL

This is the section the user flagged as "particularly UI libs, so
we're certain what goes what and are things mathematically correct".

### 3.1 Core types

```elm
-- sky-stdlib/Std/Ui.sky:54
type Element msg
    = ElText String
    | ElNode LayoutContext (List (Attribute msg)) (List (Element msg))
    | ElLink (List (Attribute msg)) { url : String, label : Element msg }
    | ElImage (List (Attribute msg)) { src : String, description : String }
    | ElButton (List (Attribute msg)) { onPress : Maybe msg, label : Element msg }
    -- ... (full ADT)

-- sky-stdlib/Std/Ui.sky:70
type Attribute msg
    = AttrWidth Length
    | AttrHeight Length
    | AttrPadding Int Int Int Int      -- top right bottom left
    | AttrSpacing Int
    | AttrAlign HAlign VAlign
    | AttrEvent (Event msg)
    | AttrStyle String String          -- CSS prop, value
    | AttrAttribute String String       -- raw HTML attr (data-*, aria-*, ...)
    -- ... (full ADT)

type Length
    = Px Int | Fill Int | Content | Min Int Length | Max Int Length
    | Vh Int | Vw Int
```

`Element msg` and `Attribute msg` are PARAMETRIC on the user's `msg`
type, so event-emitting elements carry their typed handlers all the
way to the runtime dispatch. This is the foundation that closes the
"untyped event handler" class.

### 3.2 Layout combinators

| Combinator        | CSS emitted                                                             | File:line |
|-------------------|-------------------------------------------------------------------------|-----------|
| `el attrs child`  | `display: flex; flex-direction: column;` (single child)                  | `Ui.sky:219` |
| `row attrs cs`    | `display: flex; flex-direction: row;`                                    | `Ui.sky:224` |
| `column attrs cs` | `display: flex; flex-direction: column;`                                 | `Ui.sky:229` |
| `wrappedRow`      | `display: flex; flex-direction: row; flex-wrap: wrap;`                   | `Ui.sky` |
| `grid`            | `display: grid; grid-template-columns: ...;`                             | `Ui.sky` |
| `gridColumns N`   | `grid-template-columns: repeat(auto-fill, minmax(Npx, 1fr));`            | `Ui.sky` |
| `layout attrs el` | 100vh page wrapper + flex column root                                    | `Ui.sky:1697` |
| `layoutWith cfg el` | additive: `wrapperAttrs` reach outer 100vh `<div>`, `rootAttrs` apply to root | `Ui.sky` |

### 3.3 The `Ui.fill` asymmetry (load-bearing invariant)

This is the most-important Std.Ui invariant. Verified at the source
level in `sky-stdlib/Std/Ui.sky` and gated by
`test/Sky/Build/UiFillCssSpec.hs`.

**Type**:
```elm
-- sky-stdlib/Std/Ui.sky:415
fill : Length
fill = Fill 1

fillPortion : Int -> Length
fillPortion n = Fill n
```

**Emission contract** (v0.15.55, refined v0.15.56):

| Position                          | CSS emitted                                  |
|-----------------------------------|----------------------------------------------|
| Main-axis fill                    | `flex-grow: N; min-{w,h}: 0;`                |
| Cross-axis HEIGHT fill (row child)| (nothing — relies on flex default `align-items: stretch`) |
| Cross-axis WIDTH fill (column / el / textColumn child) | `width: 100%;` |

```mermaid
flowchart TD
    Parent[Parent layout context] --> Decide{Child fills which axis?}
    Decide -->|Main axis| Grow["emit: flex-grow: N; min-w/h: 0"]
    Decide -->|Cross HEIGHT in row| Nothing["emit: nothing (default stretch)"]
    Decide -->|Cross WIDTH in column| Width["emit: width: 100%"]
```

**Why the asymmetry**: CSS Flexbox §9.8 resolves `%` against a
parent's USED size only when "definite". A flex-grow-derived height
is INDEFINITE. Row parents commonly have indefinite heights → the
pre-v0.15.55 `height: 100%` on cross-axis fill collapsed every
child to text-content height (issue #63 — three-pane app shell,
Input.multiline → 22/51 px). Width keeps `100%` because column-parent
widths are typically definite AND it survives the
`[Ui.width fill, Ui.centerX]` cascade.

**Mathematical claim**: `Ui.fill` is the maximum-monotone element of
the `Length` lattice with respect to the parent's available space.
For a row of two `Ui.fill` children, each gets 50% main-axis. For
`[Ui.fillPortion 1, Ui.fillPortion 2]` the second gets `2/3`.

**Verification**:
* `test/Sky/Build/UiFillCssSpec.hs` (currently modified per git
  status — verify the spec is green before relying).
* `examples/26-ui-showcase` exercises every Std.Ui primitive
  visually; regression review catches collapse bugs.

### 3.4 The `align-self` single-emission invariant

**v0.15.56 F4 contract** (file `Ui.sky`):

* At MOST ONE `align-self` declaration per emitted element.
* Sourced from `alignSelfX/Y` ONLY — the cross-axis fill emitters
  dropped their redundant `align-self: stretch`.
* `stretch` is the default `align-items` value, so the dropped
  declaration was a no-op AND created cascade conflict with explicit
  alignment attrs (`Ui.centerX/Y`, `alignLeft/Right/Top/Bottom`).

**Test**: `test/Sky/Build/UiAlignSelfSpec.hs` (currently modified per
git status — same caveat).

**Mathematical claim**: rendering is ORDER-INDEPENDENT — swapping
the order of two alignment attributes in `[Ui.centerX, Ui.alignTop]`
produces byte-identical output.

### 3.5 Void-element pseudo-class hoist (v0.15.57 #409)

**Problem**: pre-v0.15.57, the runtime prepended sky-id-scoped
`<style>` blocks as the FIRST CHILD of the carrying element. Fine
for `<div>` / `<button>`. SILENTLY DROPPED on void HTML elements
(`<input>`, `<img>`, `<br>`, `<hr>`, ...) — `renderVNode` skips
children for void tags.

**Post-v0.15.57**: the style block is hoisted to a SIBLING slot
immediately after the void element. CSS selector still keys off the
void element's sky-id, so the rule applies correctly.

**Implication**: `Input.text [Background.activeColor (...), ...] cfg`
now correctly applies `:active` / `:hover` colours to the `<input>`.

**v0.29.12 (#326)**: the same placement covers every element whose
children are its content or are dropped by the parser: `<textarea>`,
`<title>`, `<select>`, `<option>`, `<optgroup>`, `<datalist>`,
`<script>`, `<style>`, `<iframe>`, `<noscript>`, `<template>`
(`canHoldInjectedStyle` in `runtime-go/rt/live_core.go`). Such an
element hands its style to its parent, which places it directly after
the element or hands it further up. Before this, a `<style>` child of a
`<textarea>` showed as the text in the box.

**Verification**: a compiler-test spec exists under
`Sky.Build.UiPseudoClassHoist*Spec` (UNVERIFIED at this read — file
exists per CLAUDE.md reference; line counts not checked).

### 3.6 Media-query auto-wrapping

**Hover gate** — every `:hover` rule emitted via
`Background.hoverColor` / `Font.hoverColor` / `Border.hoverColor` /
etc. is AUTO-WRAPPED in `@media (hover: hover)` by the runtime. This
closes the classic mobile "tap-and-stay-hovered" bug.

**Reduced-motion gate** — every CSS transition (`Std.Ui.Transition`)
and keyframe animation (`Std.Ui.Animation`) is AUTO-WRAPPED in
`@media (prefers-reduced-motion: no-preference)` by default. Opt out
via `Transition.attributeUnsafe` or
`respectReducedMotion = False` on the Animation Spec ONLY when motion
is semantically required.

**Implementation** at `Std/Ui.sky:1183`:
```elm
"(prefers-reduced-motion: reduce)"   -- runtime checks; spec sees no-preference
```

**Mathematical claim**: for any element with hover state H and
non-hover state N, on a touch device the runtime presents N
(not H stuck-after-tap). For any reduced-motion-preferring user, the
runtime presents the keyframe-final state, NOT the animated
transition.

### 3.7 Pseudo-class / transition / animation rule storage

Three parallel mechanisms, identical pattern:

| Surface         | Marker attr               | Where the rule is emitted              |
|-----------------|---------------------------|-----------------------------------------|
| Pseudo-classes  | `data-sky-pc-rules`       | `Ui.sky:1936` (parsed by runtime into `<style data-sky-pc="<sid>">`) |
| Transitions     | `data-sky-tr-rules` + `data-sky-tr-respect` | `Ui.sky:1949` (`<style data-sky-tr=...>`) |
| Animations      | `data-sky-anim-rules`     | `Ui.sky:1977` (`<style data-sky-anim=...>`) |
| Media queries   | `data-sky-mq-q` + `data-sky-mq-rules` | `Ui.sky:1244` (`<style data-sky-mq=...>`) |

Each element gets a sky-id; the runtime expands the marker attr into
a sibling `<style>` whose CSS selector keys off the sky-id. Two
elements naming the same animation `"fadeIn"` with different
keyframes don't collide globally because the runtime auto-suffixes
the `@keyframes` name with the element's sky-id-derived ident
(`fadeIn__r_1_div_0`).

### 3.8 Std.Ui surface catalogue

```mermaid
flowchart TB
    Element[Element msg ADT]
    Element --> Layout[Layout: el / row / column / wrappedRow / grid / paragraph / textColumn]
    Element --> Sized[Sized: link / image / button / input / form]
    Element --> Text[Text: text / none]
    Element --> Raw[Escape: html]

    Attr[Attribute msg ADT]
    Attr --> Sizing[Sizing: width / height / Length: px/fill/content/vh/vw/minimum/maximum]
    Attr --> Padding[Padding: padding / paddingXY / paddingEach / spacing]
    Attr --> Align[Alignment: centerX/Y / alignLeft/Right/Top/Bottom / pointer]
    Attr --> Overflow[Overflow: clip / clipX/Y / scrollbars]
    Attr --> Nearby[Nearby: above/below/onLeft/onRight/inFront/behind]
    Attr --> Event[Events: onClick / onSubmit / onInput / onFocus / onKeyDown / ...]
    Attr --> Style[Style sub-modules]

    Style --> Background[Background: color / image / linearGradient / hover/focus/active/disabled variants]
    Style --> Border[Border: color / width / rounded / solid/dashed/dotted / shadow / inner / hover variants]
    Style --> Font[Font: color / family / size / weight / italic / underline / letterSpacing / hover/focus variants]
    Style --> Region[Region: semantic landmarks → h1..h6, main, nav, aside, footer, aria-*]
    Style --> Input[Input: button/text/multiline/email/password/checkbox/radio/slider]
    Style --> Lazy[Lazy: LRU-cached subtrees]
    Style --> Keyed[Keyed: sky-key for diff identity]
    Style --> Responsive[Responsive: classifyDevice / adapt]
    Style --> Transition[Transition: typed CSS transitions w/ reduced-motion gate]
    Style --> Animation[Animation: keyframe specs w/ reduced-motion gate]
    Style --> Transform[Transform: typed transform property helpers]
    Style --> Grid[Grid: Track ADT (fr/px/auto/minContent/minmax/repeat/repeatAutoFit/repeatAutoFill)]
```

### 3.9 Std.Ui correctness verdict

| Property                                       | Status                                                   |
|------------------------------------------------|----------------------------------------------------------|
| ADT exhaustiveness                             | Verified by exhaustiveness checker in compiler |
| `fill` asymmetric emission                     | Specified at `Ui.sky:415` + verified by `UiFillCssSpec` |
| `align-self` single-emission                   | Specified F4 contract + verified by `UiAlignSelfSpec` |
| Void-element pseudo-class hoist                | Shipped v0.15.57 (#409) |
| `:hover` auto-wrapped in `@media (hover: hover)` | Documented + implemented |
| Transitions/animations auto-wrapped in `@media (prefers-reduced-motion: no-preference)` | Documented + implemented |
| Sky.Ui → Sky.Tui parity                        | ~95% of primitives; gradients/letter-spacing/image-fills emit deduped `tuiWarn` |
| Sky.Ui → Sky.Webview parity                    | Same renderer as Sky.Live (WKWebView; macOS only in v0.1) |
| No raw HTML / no `data-sky-eval`               | Enforced — `Std.Html` escapes everything; `eval` is forbidden |

### 3.10 Std.Ui known gaps

* `Ui.fill` cross-axis HEIGHT in a row parent is invisible (relies
  on flex default `align-items: stretch`). If a user overrides
  `align-items` on the row container via raw style, cross-axis fill
  becomes a no-op. Documented in CLAUDE.md.
* `Limitation #17` (HM type-checker heap on monolithic Std.Ui apps)
  — split modules at ~25+ polymorphic `Element Msg` helpers per
  the AI-rule in CLAUDE.md.
* `Lazy` cache (`SKY_UI_LAZY_CAP=N`) is per-process LRU; cross-process
  Sky.Live sub-app boundaries cannot share lazy entries.

---

## 4. Std.Html + Sky.Live TEA architecture

### 4.1 Std.Html ADT

**File**: `sky-stdlib/Std/Html.sky:26`.

```elm
type Html msg
    = HElement String (List (Attribute msg)) (List (Html msg))
    | HText String
    | HRaw String     -- trusted pre-rendered content only
```

**Contract**:
* `HText s` is HTML-escaped on render.
* `HRaw s` is NOT escaped. Use ONLY for trusted strings (e.g.
  Markdown-rendered output from a trusted source).
* `HElement tag attrs children` — `tag` is the lowercase HTML
  element name; attrs are rendered via `Std.Html.Attributes`.

**Compositional law**: `text` / `node` / `voidNode` form the smallest
generators. Every other helper (`div`, `span`, `p`, ...) is `node
"<tag>"` partial-applied. So `div [] [text "x"]` is structurally
identical to `node "div" [] [text "x"]`.

### 4.2 TEA shape (`Std.App` — `App.app` + builders)

The unified front door is `Std.App`: write the TEA record once and
compose the optional pieces with `App.with…` builders. A build-time
`--target family[:variant]` (default `web`) selects the backend — the
web target runs on the Sky.Live runtime documented in the rest of this
section.

```elm
appDef =
    App.app
        { init = init                   -- () -> (Model, Cmd Msg)
        , update = update               -- Msg -> Model -> (Model, Cmd Msg)
        , view = view                   -- Model -> Element Msg
        , subscriptions = subscriptions -- Model -> Sub Msg
        }
        |> App.withRoutes [ App.route "/" HomePage ] -- URL routing
        |> App.withNotFound HomePage                  -- fallback (MANDATORY for web)
        |> App.withHead headFor                       -- OPTIONAL Model -> List (Html Msg)
        |> App.withRequest onRequest                  -- OPTIONAL Request -> Model -> (Model, Cmd Msg)

main : Task Error ()
main =
    App.run appDef                       -- --target web (default) → runLive
```

(Use `App.web` in place of `App.app` when `view : Model -> Html Msg`
is raw `Std.Html` rather than a `Std.Ui` `Element`.) The `init` seed
is `()`; the incoming `Request` (path / query / method / headers /
cookies) is delivered through `App.withRequest`, which runs after
`init` and before the first paint.

**Low-level mechanism.** `App.run` lowers to `Std.Live`'s `Live.app`
over a **row-poly** cfg (extensible records) — `routes` / `notFound` /
`head` and the optional `consoleAuth` (row-poly) and `status` (i18n)
fields. Apps that omit optional fields build byte-identical to the
pre-extension shape. User code never imports `Std.Live` directly;
`Std.App` composes it.

### 4.3 `init` lifecycle

```mermaid
flowchart LR
    Req[HTTP request hits /] --> Cookie{live session cookie present?}
    Cookie -->|No| Init["init req called → Model + Cmd Msg"]
    Cookie -->|Yes| Resume["Restore Model from session store; init does NOT run"]
    Init --> Render[Render view → full HTML]
    Resume --> Render
    Render --> SSE[Open SSE channel for patches]
```

**Critical contract**: `init` is per-SESSION, not per-page-reload.
Browser reload while session alive → resume from store. Force fresh
init with `Cmd.perform (Live.endSession ()) (\_ -> Ignore)`: the session ends,
its tabs reload, and the old session cookie is never adopted again.

**`req` shape** (v0.16.7 #417 + v0.16.8 #423):

| Field         | Type                  | Notes |
|---------------|-----------------------|-------|
| `req.path`    | `String`              | URL path |
| `req.query`   | `String`              | Raw query string (use `Sky.Core.Http.parseQuery`) |
| `req.params`  | `Dict String String`  | Matched `:name` route segments |
| `req.method`  | `String`              | "GET" / "POST" / ... |
| `req.headers` | `Dict String String`  | Canonical names (`X-Sky-Api-Key`) on every request path, whatever case the client sent; `Server.header` ignores case |
| `req.cookies` | `Dict String String`  | Parsed |

Adding ANY of these fields to a user `req` access pattern is
row-poly safe — pre-v0.16.8 apps that read `req.path` continue to
build.

### 4.4 Cmd / Sub algebra

**`Std.Cmd`** (`sky-stdlib/Std/Cmd.sky:36-83`):

```elm
type Cmd msg                                   -- opaque

none      : Cmd msg                             -- identity
batch     : List (Cmd msg) -> Cmd msg           -- associative + commutative monoid w/ none
perform   : Task e a -> (Result e a -> msg) -> Cmd msg
publish   : String -> any -> Cmd msg            -- pub/sub (echo by default)
publishNoEcho : String -> any -> Cmd msg        -- pub/sub (skip publisher's subscription)
```

**`Std.Sub`** (`sky-stdlib/Std/Sub.sky:14-51`):

```elm
type Sub msg                                    -- opaque

none           : Sub msg
every          : Int -> msg -> Sub msg          -- tick every N ms
batch          : List (Sub msg) -> Sub msg
subscribeTopic : String -> (any -> msg) -> Sub msg
```

**Monoid laws on `Cmd.batch` and `Sub.batch`**:
* `Cmd.batch [Cmd.none, c] == c` (left identity)
* `Cmd.batch [c, Cmd.none] == c` (right identity)
* `Cmd.batch [Cmd.batch [a, b], c] == Cmd.batch [a, Cmd.batch [b, c]]`
  (associativity)
* Commutativity is NOT guaranteed — the runtime preserves dispatch
  order for deterministic Msg ordering. UNVERIFIED-by-test but
  documented.

### 4.5 SSE patch protocol

```mermaid
sequenceDiagram
    participant Browser
    participant Server as Sky.Live runtime
    participant Update as user update fn

    Browser->>Server: GET / (full HTML)
    Server-->>Browser: HTML + open SSE channel /_sky/sse
    Server->>Server: heartbeat every 15s
    Note over Server: hello handshake with seq=0
    Browser->>Server: POST /_sky/event (typed Msg payload)
    Server->>Update: dispatch Msg, get (Model', Cmd)
    Server->>Server: diff(prevVNode, view Model')
    Server-->>Browser: SSE event "patch" with VNode patch JSON
    Server->>Server: execute Cmd in goroutine
    Note over Server,Update: If Cmd.perform completes → new Msg → another diff
```

**Hardening rules** (documented in CLAUDE.md "Reverse-proxy
hardening"):
* `X-Accel-Buffering: no` on every SSE response.
* 2KB padding + immediate `event: hello` handshake.
* Heartbeats every 15s.
* Client `connected` only flips on `hello` (never raw
  `EventSource.open`).
* 8s watchdog reopens on missing hello.
* 35s watchdog reopens on missing heartbeat.
* POST 200 OK without `X-Sky-Live: 1` → wedged-proxy detected →
  reroute.

**XSS hardening** (#338 / C9): `__skyReviveScripts` allowlist drops
event handler attributes (`onclick`, `onerror`, ...). Re-injection
of scripts post-patch goes through this gate.

**Input preservation** (3 failure modes closed):
1. Empty patches JSON-ack (don't HTML-fallback) → preserves
   uncontrolled fields like password.
2. Full-body swap preserves EVERY uncontrolled
   INPUT/TEXTAREA/SELECT (not just `document.activeElement`).
3. Open `<select>` defence — `__skyApplyPatches` skips patches
   targeting focused/contained selects.

### 4.6 URL routing + history

* `routes` is matched in DECLARATION ORDER. Put literals before
  patterns (`/apps/new` before `/apps/:slug`).
* Captured `:name` segments are reflect-called against the Page
  constructor as Strings.
* `data-sky-path` sentinel `<div>` in view → runtime pushes/replaces
  history. Called from both full-body patches and SSE patches.
* `sky-nav` link attribute → runtime intercepts click, fetches with
  `X-Sky-Nav: 1`, full-body patches, pushes history.
* `popstate` listener re-fetches the URL with `X-Sky-Nav: 1` for
  Back/Forward.

### 4.7 Wire-event arg shapes (mandatory contract)

| Event                       | Element type    | Args                                |
|-----------------------------|-----------------|-------------------------------------|
| `click`/`focus`/`blur`/`mouseover/out` | any      | `[]`                                |
| `input`/`change`            | checkbox        | `[checked : Bool]`                  |
| `input`/`change`            | radio           | `[checked : Bool]` — use `onClick` per choice instead |
| `input`/`change`            | number / range  | `[value : Float]`                   |
| `input`/`change`            | text / textarea / select | `[value : String]`         |
| `submit`                    | form            | `[formData]` — `Dict String String` OR typed record |
| `keydown`/`keyup`/`keypress` | any            | `[key : String]`                    |

### 4.8 Password forms — mandatory pattern

**Rule**: Use `onSubmit` with form data; NEVER `onInput` per
keystroke on password fields.

```elm
type alias AuthCreds = { email : String, password : String }
type Msg = UpdateEmail String | DoSignIn AuthCreds

view model =
    form [ onSubmit DoSignIn ]
        [ input [ type "email", name "email", value model.email, onInput UpdateEmail ] []
        , input [ type "password", name "password" ] []   -- no value, no onInput
        , button [ type "submit" ] [ text "Sign in" ]
        ]
```

**Three reasons** (CLAUDE.md):
1. Password managers watch DOM mutations on password inputs; every
   server-driven re-render with `value=` triggers re-prompt.
2. Secret never lives in Model → never serialised into session store.
3. Form submit reads live DOM value, not debounced keystrokes.

The `DoSignIn AuthCreds` constructor takes a typed record. The wire
driver decodes form data directly into the Go struct via
case-insensitive `json.Unmarshal`. No per-Msg decoder boilerplate.

### 4.9 Sky.Live correctness verdict

| Property                                       | Status                                                   |
|------------------------------------------------|----------------------------------------------------------|
| TEA shape (init/update/view/subs) is total     | Verified by HM type-checker |
| Cmd/Sub `none`/`batch` monoid                  | Held by inspection; compiler-test specs cover `batch` |
| SSE patch idempotence                          | `__skyApplyPatches` is idempotent on no-op patches |
| Input preservation across re-renders           | Closed via 3 documented mechanisms (C1 residuals) |
| XSS-resistant `__skyReviveScripts`             | Allowlist + event-handler stripping (#338) |
| Session restore on browser reload              | Verified — `init` does NOT run on resume |
| URL routing — literal before pattern           | Documented; matching is by-declaration-order |
| Password-form anti-pattern enforcement         | Documented; not statically checked (UNVERIFIED) |
| Production gate (ENV != dev) closes console/banner/metrics | Implemented in `productionFromEnv()`; v0.15.43 panic gate |

### 4.10 Sky.Live known gaps

* The password-form rule is documentation-only — a user could still
  write `onInput UpdatePassword` and the compiler will accept it.
  Statically checking would require a side-table of "password
  fields" — UNVERIFIED whether a future LSP lint can cover this.
* SSE patches scope to `<body>` — head updates require a full
  reload. `Std.Live.Head` (v0.15.58) splices into `<head>` only on
  full GETs.
* `Cmd.batch` commutativity is NOT guaranteed; dispatching same
  pair `[a, b]` vs `[b, a]` may produce different Msg-ordering
  outcomes if those Msgs depend on each other.

---

## 5. Std.Db + Std.Auth

### 5.1 Std.Db typed parameter binding (v0.16.26)

**File**: `sky-stdlib/Std/Db.sky` (551 lines).

**Type ADT** at `Db.sky:349-358`:

```elm
type SqlValue
    = SqlString String   -- TEXT / VARCHAR / CHAR / UUID-as-text / JSON-as-text
    | SqlInt Int         -- INTEGER / SMALLINT / BIGINT / SERIAL
    | SqlFloat Float
    | SqlBool Bool
    | SqlBytes String    -- BLOB / BYTEA (raw bytes as Sky String)
    | SqlDecimal Decimal -- arbitrary-precision NUMERIC / DECIMAL
    | SqlTime Time       -- TIMESTAMP / TIMESTAMPTZ
    | SqlMoney Money     -- TEXT "ISO_CODE AMOUNT" (paired with Db.Decode.money)
    | SqlNull SqlValue   -- typed NULL — wrapped variant is the type-witness
```

**Nullability invariant**: `SqlNull (SqlInt 0)` means "NULL, Int
type". The wrapped value is the WITNESS — its Sky value is
discarded; only the driver needs the type tag.

**`fromMaybe*` helpers** at `Db.sky:367+`:

```elm
fromMaybeString : Maybe String -> SqlValue
fromMaybeString m =
    case m of
        Just v  -> SqlString v
        Nothing -> SqlNull (SqlString "")
```

8 variants cover String / Int / Float / Bool / Bytes / Decimal /
Time / Money.

**`SqlField` ADT** (PATCH semantics):

```elm
type SqlField = SetField SqlValue | OmitField
```

Used by `Db.updateFields conn table whereCols setFields` to generate
dynamic UPDATE that includes only `SetField` columns. Identifier
allowlist rejects characters outside `[A-Za-z0-9_.]`.

### 5.2 Std.Db security invariants

* **No raw string concatenation in SQL**. `Db.exec` /
  `Db.query` use parameterised SQL (the `?` / `$1` placeholders) at
  the Go driver level. `SqlValue` parameters bind through the
  driver's typed adapter.
* **Identifier allowlist**: dynamic column names in `updateFields`
  / `insertFields` are validated against `[A-Za-z0-9_.]`. An
  attempted `'; DROP TABLE users; --` column name is rejected
  before SQL generation.
* **`Std.Db.Store` checks every name before any statement** (v0.29.0).
  Every verb (`create`, `migrate`, `insert`, `insertMany`, `upsert`,
  `update`, `updateWhere`, `updateFields`, `setFields`, `adjust`, `all`,
  `findBy`, `delete`, `deleteWhere`, `toList`, `toRows`, `toMaybe`,
  `count`, `toSql`, `toPairs`, `toPairsMaybe`, and the v0.29.0 writes
  `insertOrIgnore`, `insertOrIgnoreOn`, `upsertWith`, `updateSet`,
  `copyInto`, `copyIntoOrIgnore`, `insertReturning`,
  `updateFieldsReturning`, `deleteWhereReturning`) runs the store check first
  (for a join, `exists` or `inQuery`, on every store it reads): the table name matches
  `^[A-Za-z_][A-Za-z0-9_]*$` and is at most 63 bytes, the primary key is
  empty or a codec column, and no builder recorded an unknown column.
  Every column, result field and JSON key a query names is resolved
  against the codec (field or snake name) and must pass the same rule.
  A failure is `Err` (InvalidInput) and no statement reaches the driver.
  In a join each name is checked against its own side's codec (ON pairs,
  `whereLeft` / `whereRight`, `orderLeft*` / `orderRight*`), and a bare
  name both sides have is refused. A subquery column, a `correlate`
  pair and the inner condition are checked against the inner codec, the
  outer column against the outer one, and the two must be of one kind.
  Sources: `storeError`, `refOf`, `colRef`, `prepare`, `fromClause`,
  `subSelect`, `existsSql` in `Std/Db/Store.sky`.
  `pushProject` and `dumpSchema` run the same check on every `Table`,
  builder problems included (`Table.problems`), so `sky db push` and
  `sky db migrate --gen` refuse an unknown index column before any DDL.
* **Conflict and RETURNING writes are one statement, checked first**
  (v0.29.0). A conflict target (`upsertWith`, `insertOrIgnoreOn`) is the
  primary key, a `unique` column or a `uniqueOn` set of required columns;
  a rule never sets a key or generated column; `keepMin` / `keepMax` spell
  out the NULL rule in one CASE text for both dialects (LEAST / GREATEST
  differ). `updateSet` and `copyInto` check every target and source kind
  and refuse a nullable source into a required target; every parameter in
  a CASE or SELECT list is `CAST(? AS <type>)`, so PostgreSQL can type it.
  `copyInto` refuses an unmapped required column without a default and an
  unmapped `defaultWith` column. RETURNING goes through
  `Db_writeReturningObjects`, which carries the SSR settle guard of
  `Db_exec` and decodes through the codec; a refused write is `Err`.
  Of concurrent `insertOrIgnore` (or `updateFieldsReturning` claim) calls on
  one key exactly one wins: pinned by `StoreQueryConformanceTest` and the
  `TestStoreWritePostgres*` Go tests on separate PostgreSQL sessions.
* **One migrate rule, one renderer** (v0.29.0, user decision D1).
  `Store.migrate` / `sky db push` (`Db_autoMigrate`) and `sky db migrate`
  (`renderMigOp` of an `addColumn` op) render an added column through one Go
  function, `renderAddColumn` (`runtime-go/rt/db_migrate_ops.go`): a
  `Maybe` field is nullable, any other field `NOT NULL DEFAULT <declared,
  else zero>`, a required blob nullable with a warning, a unique column an
  extra unique index. An existing column is never altered. The parity
  fixture `runtime-go/rt/testdata/migrate_parity.json` is held by a Rust test
  (the diff gives its ops) and Go tests on both dialects (the runtime runs
  exactly `renderMigOp` of those ops). Every op file, old or new, renders
  with this one renderer. The ledger checksum of an op file is
  `migOpsChecksum`, the sha256 of its ops in a canonical form (sorted keys,
  numbers as written, a `"v"` key dropped), so a renderer change never
  changes it; hand-written `Db.migrate` SQL and `Ai_migrate` keep the sha256
  of the SQL text. `_sky_migrations.kind` (`ops` / `sql`) says which; a row
  with no kind (written by v0.28) of an op file is re-stamped once with the
  ops checksum (`migLedgerCheck`, shared by apply and `SKY_DB_OP=status`).
  The SQLite apply-time stamp of an op file is swapped in at apply
  (`migApplyText`), never in hand-written SQL. An op file that adds a
  required unique column to a table with 2 or more rows fails on its unique
  index; the apply rolls back and names the table, the column and the fix (`migRequiredUniqueHint`).
  Every literal in index DDL is a constant rendered by Store
  (`predicateSql`), and every index column is an identifier (B10).
* **One statement per Store call, joins and subqueries included.** A
  join is `a INNER|LEFT JOIN b ON …` with every column under a quoted
  alias (`a.col AS "a__col"`, so PostgreSQL keeps its case); the read
  kernel `Db_queryObjectGroups` splits the row by prefix and gives the
  right side as `null` when its first ON column is NULL (LEFT JOIN). A
  subquery is `IN (SELECT sqN.col … AND sqN.col IS NOT NULL)` or
  `[NOT] EXISTS (SELECT 1 FROM t sqN WHERE sqN.x = outer.y AND (…))`,
  so a `deleteWhere` with `inQuery` sees one moment of the inner table.
* **The only literals in Store SQL text**: LIMIT/OFFSET digits from a
  Sky `Int` (refused when negative), a JSON key (identifier rule), the
  fixed tokens of the renderer (`ESCAPE '!'`, `'$.key'`), and the DDL
  defaults (`schemaDefault`, `'` doubled). Every value binds as a
  parameter, including a `countIfAs` condition and a text needle. A
  `defaultText` value is percent-encoded inside the colspec flag (`%`
  and `|`), so it cannot add a flag (`codecFlagValueDecoder`,
  `db_codec.go`), and the `touch` flag is matched exactly.
* **A row error is never a short list**: `dbQueryRows` checks
  `rows.Err()` after the loop, so an error after row 1 (a malformed
  JSON value, `SQLITE_BUSY`) is `Err` (v0.29.0, B1).
* **Same answer on both dialects** for the Store query builders, with
  the documented exceptions: text collation (`minAs`/`maxAs`/`gt`/ORDER
  BY on text), the text of a JSON number through `jsonText`, and
  `LOWER` (ASCII only on SQLite). NULLs order first ascending and last
  descending on a nullable column on both. Pinned by
  `StoreQueryConformanceTest` on SQLite (`conformance`) and PostgreSQL
  (`store-query-postgres`).
* **`Db.unsafeFindWhere`** is the only escape hatch with raw SQL.
  Its name carries the warning; CLAUDE.md flags it. Callers must
  ensure no untrusted input enters the WHERE clause.
* **Tenant isolation** (v0.16.6): `HubStoreReaderWithTenant`
  enforces a `tenant=?` SQL WHERE prefix at the runtime layer for
  the bundled console. Cross-tenant reads are rejected at the SQL
  layer, not just the application layer (defence in depth).

### 5.3 Std.Db migrations

`Db.migrate` (`Db.sky`) implements versioned forward-only schema
migrations:
* Stores applied versions in `_sky_migrations` (created lazily).
* CHECKSUM gate: each migration's body is hashed; replaying with a
  mutated body fails loudly (silent-drift defence).
* `sky db status` / `sky db migrate` are the CLI surfaces.
* Migrations are NOT reversible — Sky chose forward-only.

### 5.4 Std.Auth contract

**File**: `sky-stdlib/Std/Auth.sky`. Runtime: `runtime-go/rt/db_auth.go`,
`runtime-go/rt/jwt_strict.go`.

```elm
register  : Db -> String -> Secret -> Task Error Int       -- email, password
login     : Db -> String -> Secret -> Task Error Int
loginWith : LoginOptions -> Db -> String -> Secret -> Task Error Int
setRole   : Db -> Int -> String -> Task Error ()

hashPassword     : Secret -> Result Error String           -- Argon2id
hashPasswordWith : PasswordHasher -> Secret -> Result Error String
hashPasswordCost : Secret -> Int -> Result Error String    -- bcrypt, explicit cost
verifyPassword   : Secret -> String -> Result Error Bool   -- password, stored hash
passwordStrength : Secret -> Result Error String

signToken       : Secret -> a -> Int -> Result Error String   -- a is encodable
verifyToken     : Secret -> Secret -> Result Error Value      -- key, token; the claims as Json.Value
verifyTokenWith : { audience : Maybe String, issuer : Maybe String } -> Secret -> Secret -> Result Error Value
signTokenWithClaims      : Jwt.Algorithm -> Jwt.Claims -> Result Error String
verifyTokenWithAlgorithm : Jwt.Algorithm -> Int -> Secret -> Result Error String
setSlidingCookie         : Request -> Secret -> Response -> Response
```

**Credentials (v0.33.0)**: every password and every token to verify is a
`Secret`, as the signing key already was. The stored hash stays a `String`,
and the tokens that `signToken` and `signSlidingToken` return stay `String`s.
The caller wraps a credential where it enters the program
(`Secret.fromEnv`, or `Secret.fromString` on a request value). `==` on a
value that holds a `Secret` is refused (`[E2018]`).

**Passwords (v0.33.0)**:
* `hashPassword` writes Argon2id (RFC 9106) with m=19456 KiB, t=2, p=1 and a
  16-byte random salt, as a PHC string (`$argon2id$v=19$m=19456,t=2,p=1$…`).
  These are the OWASP minimum. The password must be 8 to 72 bytes. At most
  128 MiB of hashing memory, and one default hash per CPU, is in use at once
  across the process. The memory is outside the Go heap and is unmapped as
  the hashes finish (v0.35.6), so a burst adds no GC headroom.
* `hashPasswordWith` (`argon2id |> withMemoryKiB |> withIterations |>
  withParallelism`) can only raise the parameters. A value below the default
  or above its cap (256 MiB, 16 passes, 16 lanes) is `InvalidInput`.
* `verifyPassword` and `login` also accept a bcrypt hash from an earlier
  release. On a successful sign-in, `login` replaces a bcrypt hash, or an
  Argon2id hash below the current parameters, with a new Argon2id hash.
* `hashPasswordCost password cost` writes bcrypt at the cost the code gives.
  It has no default cost. A cost below 10 is `InvalidInput`, except in test
  mode. A cost above bcrypt's maximum (31) is clamped to it.

**Sign-in limits (v0.33.0)**: failed sign-ins are counted in the
`sky_auth_attempts` table of the app's own database (shared by every replica,
keys hashed). Over a limit the answer is `PermissionDenied` with the domain
failure `auth` / `TooManyAttempts` (retryable, `Error.retryAfter` gives the
window), and no password check runs. A success clears the pair's count.
* `loginWith (loginOptions |> fromClient addr |> withAttemptLimit n secs)`
  counts three keys: `n` failures per (email, address) pair, `20 × n` per
  address, `10 × n` per email. The defaults are `n = 5` in 15 minutes. So one
  address gets 5 per email and 100 in all, and one email gets 50.
* Plain `login` knows no client address. It applies only the per-email
  ceiling, `10 × n` (50 by default).
* `withAttemptLimit` takes 1 to 1000 attempts and 1 second to 1 day.
  `SKY_AUTH_LOGIN_MAX_ATTEMPTS` can only lower the default `n`, and only when
  the code does not call `withAttemptLimit`. It follows the `[env]` prefix.
* An unknown email, a wrong password and a disabled account give the same
  `PermissionDenied` in the same time.

**Tokens**:
* `signToken` / `verifyToken` take the secret as a typed `Secret` argument.
  Since v0.33.0 `verifyToken` also takes the token as a `Secret`.
  A secret shorter than 32 bytes is refused (`authSecretMinBytes`, RFC 7518
  §3.2). There is no `SKY_AUTH_TOKEN_SECRET` runtime check: nothing in
  `runtime-go/` reads that name. It is only a convention in user code.
* `verifyToken` and `verifyTokenWith` use `parseHS256Strict`
  (`runtime-go/rt/jwt_strict.go`), the one place the runtime parses a JWT.
  The header `alg` must be HS256. `exp` is required. A future `iat` is
  refused. `exp` / `nbf` / `iat` have 30 seconds of clock skew.
  `verifyTokenWith` also checks `aud` and `iss` when the caller names them.
  Every refusal is one fixed `PermissionDenied` text. The reason goes to the
  server log only.
* `Sky.Core.Jwt`: `hs256` refuses a secret under 32 bytes. `rs256` and
  `rs256Verify` refuse an RSA key under 2048 bits
  (`runtime-go/rt/rt_server_kernels.go`). `eddsa` / `eddsaVerify` sign and
  verify Ed25519 (`EdDSA`).
* `passwordStrength` returns `"weak"`, `"fair"` or `"strong"`.

**Verification**:
* `runtime-go/rt/auth_login_contract_test.go` and `auth_secret_test.go` cover
  the sign-in contract and the token secret floor.
* `runtime-go/rt/auth_hardening_test.go` covers Argon2id hashing, the bcrypt
  upgrade on sign-in, the cost floor and the sign-in limits.
* `runtime-go/rt/jwt_strict_test.go` covers the token rules.
* The v0.16.6 tenant gate has a dedicated test verifying
  cross-tenant queries are rejected at the SQL layer.

### 5.5 Std.Db / Std.Auth verdict

| Property                            | Status                                          |
|-------------------------------------|-------------------------------------------------|
| SqlValue covers full driver type range | 9 variants (closed v0.16.26) |
| Identifier allowlist on dynamic SQL | Specified + enforced |
| Migration checksum gate             | Implemented in `migrate` |
| `signToken` secret is a typed `Secret` | Enforced; 32-byte minimum |
| Password hashing                    | Argon2id default (v0.33.0); bcrypt verified and upgraded on sign-in |
| Sign-in limits                      | Database-backed, per pair / address / email (v0.33.0) |
| Token verification                  | HS256 only, `exp` required, 30 s skew (v0.33.0) |
| Tenant isolation in console store   | v0.16.6 SQL-layer enforcement |
| X25519 / Ed25519                    | Shipped: `Std.Crypto.Kx`, `Std.Crypto.Sign`, `Jwt.eddsa` |
| JWE (encrypted JWT)                 | NOT shipped — only JWS |
| Migration rollback                  | NOT supported (forward-only by design) |

---

## 6. Cross-backend parity

```mermaid
flowchart LR
    SkySrc[Same view function: Model -> Element Msg]
    SkySrc --> Live[Sky.Live: WebKit/Chromium]
    SkySrc --> Tui[Sky.Tui: ANSI cells]
    SkySrc --> Webview[Sky.Webview: WKWebView]

    Live -->|HTTP + SSE| LiveR[liveAppRun + session store]
    Tui -->|Goroutine + raw TTY| TuiR[Tui runtime + uniseg]
    Webview -->|In-process Bind/Eval| WvR[webview_go]
```

| Feature                                    | Sky.Live | Sky.Tui | Sky.Webview |
|--------------------------------------------|----------|---------|-------------|
| Std.Ui layout primitives                   | Full     | ~95%    | Full (mirrors Live) |
| Background gradients / image fills         | ✓        | warn    | ✓ |
| Font letter-spacing                        | ✓        | warn    | ✓ |
| Pseudo-classes (:hover / :focus)           | ✓        | warn    | ✓ |
| Transitions / animations                   | ✓        | warn    | ✓ |
| Media queries                              | ✓        | ignored | ✓ |
| `Std.Live.Head` per-page `<head>` injection | ✓        | n/a     | ✓ (head ignored — single shell window) |
| URL routing + history                      | ✓        | n/a     | ✓ (in-process navigation only) |
| SSE diff patches                           | ✓        | ✓ (cell diff) | ✓ (in-process) |
| Session store (memory/sqlite/redis/...)    | ✓        | n/a     | n/a (single process) |
| `Cmd.perform`                              | ✓        | ✓       | ✓ |
| `Cmd.publish` / `Sub.subscribeTopic`       | ✓        | ✓       | ✓ |
| Production gate (ENV != dev)               | ✓        | n/a     | n/a |
| TTY signal teardown (SIGTERM/SIGHUP/SIGQUIT/SIGINT) | n/a | ✓       | ✓ (WKWebView lifecycle) |
| Backend OS support                          | Any (Linux/macOS/Win Go) | Any TTY | macOS only in v0.1 |
| cgo required                                | No       | No      | Yes (sky build auto-detects `rt.Webview_app`) |

**Identical `view` function** — the same `Model -> Element Msg`
produces three byte-identical paint results modulo style primitives
that one backend does not implement (Sky.Tui silently ignores
`<style>`; Sky.Webview honours media queries identically to
Sky.Live).

---

## 7. Correctness verdict

### 7.1 Per-module verdict

| Module                | Mathematical | Structural | Verified by                          | Verdict       |
|-----------------------|--------------|------------|--------------------------------------|---------------|
| `Sky.Core.Maybe`      | Functor/App/Monad laws hold by inspection | n/a | Inspection + sweep | SOLID |
| `Sky.Core.Result`     | Functor/Bifunctor/Monad laws hold | n/a | Inspection + sweep | SOLID |
| `Sky.Core.List`       | Functor + fold laws + constant-stack contract | n/a | Per-op CPS spec | SOLID (v0.17 close) |
| `Sky.Core.Dict`/`Set` | Finite map/set laws | Stable iteration | Sweep | SOLID |
| `Sky.Core.String`     | Rune-aware round-trips | n/a | Smoke test | SOLID-mostly (grapheme gap) |
| `Sky.Core.Math`       | IEEE 754 via Go math | n/a | Inspection | SOLID |
| `Sky.Core.Crypto`     | AEAD + constant-time-equal | n/a | rt/crypto_aead_test.go + crypto_sign_kx_test.go | SOLID |
| `Std.Crypto.Sign`/`Kx`/`Kdf` | RFC 8032 / 7748 / 5869 vectors + low-order refusal | Redacting key types | rt/crypto_sign_kx_test.go + conformance | SOLID |
| `Std.Crypto.Kx.Hybrid` | X-Wing draft-11 vectors + low-order refusal + implicit rejection | Redacting key type | rt/crypto_xwing_test.go + tests/Crypto/HybridTest.sky | SOLID |
| `Std.Crypto.Noise`    | Cacophony IK vectors; IKhfs + X-Wing hybrid: pinned own vectors, tamper, mode and suite mismatch, wasm interop | Single-use state values | rt/noise_test.go + rt/noise_hybrid_test.go + tests/Crypto/NoiseHybridTest.sky + conformance | SOLID |
| `Std.Crypto.Cpace`    | Draft B.1 vectors | Single-use `Pending` | rt/cpace_test.go + conformance | Experimental: awaiting external review |
| `Std.Qr`              | Module-exact vs an independent encoder | Pure, TinyGo-clean | rt/qr_test.go + conformance | SOLID |
| `Sky.Core.Jwt`        | Header alg pinned + signature-then-claims + exp required | Key floors (HS256 32 bytes, RSA 2048 bits) | tests/Jwt/JwtStrictTest.sky + rt/jwt_strict_test.go | SOLID |
| `Sky.Core.Task`       | Monad laws + effect tier discipline | Panic gate v0.15.43 | rt/task_test.go + retry_test.go | SOLID |
| `Std.Ui`              | n/a (DSL) | `fill` asymmetry + `align-self` single-emission + pseudo-class hoist + media-query auto-wrap | `UiFillCssSpec` + `UiAlignSelfSpec` + 39-example sweep | SOLID (v0.15.55-57 close) |
| `Std.Html`            | Compositional generators | Escape contract | Inspection | SOLID |
| `Std.Live` runtime    | TEA shape + Cmd/Sub monoid | SSE + XSS hardening + input preservation | Many compiler-test specs + 39-example sweep + Playwright | SOLID-with-caveats (password rule docs-only) |
| `Std.Db`              | n/a | SqlValue + tenant SQL gate + migration checksum | rt/db tests + v0.16.6 gate | SOLID (v0.16.26 close) |
| `Std.Auth`            | n/a | Typed secret + Argon2id + sign-in limits + strict HS256 verify | rt/auth_hardening_test.go + rt/jwt_strict_test.go | SOLID |

### 7.2 Overall verdict

**SOLID across the stdlib surface area** with three documented
caveats:

1. **Std.Ui** correctness is verified at the EMISSION level
   (`UiFillCssSpec`, `UiAlignSelfSpec`) but visual-regression is by
   the 39-example sweep, not pixel-diff. A CSS-engine regression in
   Chromium/WebKit/Firefox could break user code without Sky
   noticing.
2. **Stdlib algebraic laws** (Functor / Monad on Maybe / Result /
   List / Task) are verified BY INSPECTION, not by property test.
   Adding QuickCheck-style law specs is documented as a future
   gap.
3. **Password-form rule** is documentation, not a static check.

The "no runtime panic from well-typed Sky code" non-regression rule
(CLAUDE.md Rule 8) is enforced by:
* HM type checker (catches the bulk).
* `rt.Coerce` retreat (v0.15 Stage D — elides redundant wraps).
* Synchronous-panic gate (v0.15.43 — `defer rt.LogPanicAndExit()`
  catches what slips through).
* Per-request defer/recover in Sky.Http.Server handlers.
* `Cmd.perform` goroutines wrapped in `rt.SafeGo`.

---

## 8. Critical gaps + pending regression tests

Listed in priority order. Each is actionable — there's a clear
implementation step OR a clear spec to write.

### 8.1 High priority

**G1. Algebraic-law property specs** (Maybe / Result / List / Task).
* Status: UNVERIFIED-by-test for the laws themselves.
* Action: Add QuickCheck-shaped specs at
  `test/Sky/Core/Algebraic/*Spec.hs` asserting (a) functor
  identity + composition, (b) monad left/right identity +
  associativity, (c) `foldr cons nil = identity`.
* Effort: 1-2 sessions.

**G2. Grapheme-cluster API on Strings**.
* Status: Sky strings are rune-indexed; user code that needs visual
  character segmentation has no surfaced primitive.
* Action: Expose `String.toGraphemes : String -> List String` via
  the same uniseg dependency Sky.Tui already uses.
* Effort: 1 session.

**G3. `Limitation #8` regression sweep at 1M elements**.
* Status: v0.17 closed Limitation #8 (constant-stack list ops). No
  e2e test exists that runs `List.map`/`filter`/`foldr` on
  1,000,000 elements as a smoke gate.
* Action: Add `tests/SkyCoreList/LargeInputTest.sky` exercising
  each of the 13 listed ops on N=1M.
* Effort: 0.5 session.

**G4. Password-form static check (LSP lint)**.
* Status: Currently doc-only.
* Action: Add LSP diagnostic that flags `onInput` on `<input
  type="password">` elements with a quick-fix suggesting the
  `onSubmit` + typed-record pattern.
* Effort: 1-2 sessions.

### 8.2 Medium priority

**G5. Argon2id password hash variant**. **CLOSED in v0.33.0**:
`Auth.hashPassword` writes Argon2id, `hashPasswordWith` raises its
parameters, and `login` upgrades a bcrypt hash on sign-in (§5.4).

**G6. Ed25519 / X25519 in Crypto module**. **CLOSED in v0.27.0**:
`Std.Crypto.Sign` (Ed25519), `Std.Crypto.Kx` (X25519, low-order refusal) and
`Std.Crypto.Kdf` (HKDF-SHA256), with RFC vectors (§2.7a).

**G7. `Cmd.batch` ordering specification**.
* Status: Documented as "preserves dispatch order" but no spec
  encoding the guarantee.
* Action: Add a `cargo test` spec that batches a chain of `Cmd.publish`
  + `Cmd.perform` and asserts the resulting Msg order is
  left-to-right.
* Effort: 0.5 session.

**G8. Sky.Tui pseudo-class / animation gating**.
* Status: Sky.Tui emits `tuiWarn` for unsupported attrs, but the
  warn-vs-degrade decision is not formally documented per attribute.
* Action: Table at `docs/skytui/parity.md` listing every Std.Ui
  primitive + Tui behaviour (full / degraded / warn-then-ignore).
* Effort: 0.5 session.

### 8.3 Lower priority

**G9. JWE (encrypted JWT)**.
* Status: Only JWS. Many B2B integrations want encrypted JWTs.
* Action: Surface `Jwt.encryptToken` / `decryptToken` pair with
  AES-GCM payload encryption.
* Effort: 1-2 sessions.

**G10. JWK / JWKS discovery for RS256**.
* Status: Callers must provide the literal public key string.
* Action: Add `Jwt.fetchJwks : String -> Task Error JwksSet` and
  a `verifyTokenWithJwks` companion.
* Effort: 1 session.

**G11. Cross-process `Lazy` cache**.
* Status: LRU cache is per-process; sub-app boundaries don't share.
* Action: Optional Redis-backed lazy cache via existing
  `Std.Cache` Redis variant (UNVERIFIED whether Std.Cache supports
  Redis; currently in-memory only).
* Effort: 2 sessions.

**G12. Migration rollback (DOWN scripts)**.
* Status: `Db.migrate` is forward-only by design.
* Action: NOT recommended — forward-only is a deliberate choice.
  Document the rationale at `docs/skydb/overview.md`.
* Effort: 0.25 session (doc-only).

---

## 9. Read this together with the compiler doc

The companion `docs/rust-rewrite/` (`07-lowering-and-ir.md`,
`08-go-codegen.md`, `09-runtime-and-ffi.md`, and
`14-runtime-narrowing-taxonomy.md` for the narrowing floor) explains:

* How `Ffi.kernel "Name"` is routed (canonicalisation → kernel
  registry → Go runtime).
* How type-directed lowering propagates HM types into emitted Go
  (v0.15 baseline).
* How Go generics on parametric record aliases preserve
  type-information across calls.
* The IORef-defusing path that v0.17 is closing (LowerCtx
  threading replacing global IORefs).

The two documents together cover the full pipeline:

```mermaid
flowchart LR
    Source[Sky source] -->|This doc: stdlib surface contract| Stdlib[Stdlib usage]
    Source -->|Compiler doc: parsing / canon / HM / lowering| Codegen[Go IR + runtime]
    Stdlib --> Codegen
    Codegen --> Output[Typed Go binary + runtime]
```

When a user asks "is this Sky code mathematically correct?", route
to THIS doc. When they ask "how does Sky compile this code?", route
to the compiler doc.

---

*Last updated: 2026-06-23. Compiler tracked: v0.16.6 RC + v0.17 in
flight on `feat/v0.17-fully-typed-codegen`.*
