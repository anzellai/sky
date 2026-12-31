//! Gate bodies.
//!
//! Every body runs **inside the harness's child process** (see `child.rs`), so
//! anything a body spawns inherits the gate's process group and dies with it.
//!
//! Two shapes, and the difference is deliberate:
//!
//! * **In-process gates** (`roundtrip`, `reject`) call the SAME Rust core the
//!   CLI gate calls. There is no text between the check and the verdict, so
//!   there is nothing to scrape.
//! * **Wrapped external verifiers** (`conformance`, `verify-cli`) are NOT
//!   rewritten — v2 §7.5 keeps them. They gain a `--json <path>` mode and the
//!   gate reads the **file**. This is how v2 §5.3(d) ("no `grep` in a verdict
//!   path") and §7.5 ("no verifier is rewritten, they are wrapped") stop
//!   contradicting each other: wrapping a *text-emitting* script means parsing
//!   text; wrapping a *JSON-emitting* script does not.
//!
//! Every gate asserts an **exact** count, never a `>=`. `ty/tests/reject.rs`
//! USED to assert `>= 13` against an actual 63 — deleting 50 corpus files kept
//! it green. It now reads the exact count from
//! `ty::reject_corpus::EXPECTED_CORPUS_FILES`, the same constant
//! [`REJECT_EXPECTED`] pins here. Exact counts are why a shrinking corpus is a
//! failure.

use super::registry::{GateCtx, GateOutcome};
use std::path::{Path, PathBuf};
use std::process::Command;

// ---------------------------------------------------------------------------
// Expected assertion counts. Pinned, exact, and updated deliberately.
// ---------------------------------------------------------------------------

/// `.sky` files under `examples/`, excluding generated dirs. Measured.
/// **178 since 2026-08-22**: `examples/60-spa-todos` (the Sky.Spa example) added
/// its client/server `Main.sky` + `shared/Shared.sky` + the two symlinked
/// `Shared.sky` (+5); all reprint byte-exact with zero ERROR nodes.
/// **187 since 2026-08-24**: the v0.22.0 Sky.Spa release added examples
/// `61-app-kanban`, `62-app-notes`, `63-app-chat` and `64-app-native` (+9 `.sky`
/// files across their `src/`); all still reprint byte-exact with zero ERROR nodes.
/// **202 at the merge of the two v0.28.0 phase 2 parts**, measured by the
/// `roundtrip` gate: the 9 files of `68-ai-dataset`, `69-ai-scrub` and
/// `70-ai-synthetic`, and the 3 files of `71-ai-registry` (`src/Main.sky`,
/// `src/Support.sky`, `tests/RegistryExampleTest.sky`), which the registry part
/// added as `68-ai-registry` without moving this count.
/// **211 since v0.28.0 phase 2 part C**, measured by the `roundtrip` gate:
/// the 9 files of `examples/72-ai-support-desk` (7 under `src/`, 2 suites).
/// **214 at the merge of v0.28.0 phase 3** (+3, examples/73-ai-train:
/// src/Main.sky, src/Support.sky, tests/TrainExampleTest.sky), measured by the
/// `roundtrip` gate.
pub const ROUNDTRIP_EXPECTED: u64 = 227; // +1: examples/78-i18n-booking/src/Main.sky (v0.31.0); +4: examples/77-demo-expenses (three src modules and one tests suite); -2 in v0.29.0: examples/simple and examples/test_pkg removed (repo tidy);  +5: examples/74-ai-cloud (src/Main.sky, Cloud.sky, Ai.sky, Suites.sky, tests/CloudTest.sky, v0.28.0 phase 4), measured by the `roundtrip` gate on the merged tree; +5: examples/75-ai-everywhere (four src modules and one tests suite, v0.28.0 phase 5); +1: examples/65-metadata-service (v1 B5 load-test app); +1: examples/66-slack-agent (Std.Ai capstone, src/Main.sky); +1: examples/67-durable-counter (App.withDurable demo); +9: examples/68-ai-dataset, 69-ai-scrub, 70-ai-synthetic (src/Main.sky, one src module and one tests suite each, v0.28.0 phase 2)
/// Files in `rust/crates/ty/tests/reject/corpus/`. Measured — and read from the
/// SINGLE declaration both reject faces share, so the harness cannot pin a
/// different corpus size than `xtask reject` and `cargo test -p ty --test
/// reject` enforce.
pub const REJECT_EXPECTED: u64 = ty::reject_corpus::EXPECTED_CORPUS_FILES as u64;
/// Conformance cases that actually RUN on a healthy tree. Measured: **770**.
///
/// v2 §5.4 fixes this number at **772**, and 772 is what a static count of
/// `Test.test` leaves in `tests/conformance/tests/` returns. The two disagree,
/// and the static count is the wrong one for a gate:
///
/// `StoreConformanceTest.sky:75` and `StoreCrudConformanceTest.sky:68` each
/// declare a `Test.test "setup"` leaf inside the `Err` arm of
/// `case setup () of` — a case that materialises ONLY when the DB setup fails.
/// On a healthy run those two arms are not taken, so 770 leaves exist.
///
/// Pinning 770 is strictly stronger than pinning 772 would have been: if a DB
/// setup ever does fail, the count rises to 771/772 AND the new leaf fails, so
/// the gate goes red on both counts rather than passing a suite that quietly
/// swapped 13 real assertions for one "setup failed".
///
/// **910 since 2026-08-10** (was 770). Two suites were added for stdlib modules
/// that no test had ever executed because nothing in the repo imported them:
/// `EmailConformanceTest` (+64, the whole pure `Std.Email` builder surface) and
/// `DbSchemaConformanceTest` (+76, every `Std.Db.Schema` constructor/modifier
/// plus the `toProject` encoding). `scripts/conformance.sh` globs
/// `tests/*Test.sky`, so both are discovered by the existing gate.
///
/// **923 since 2026-08-12** (was 910). `DictSetConformanceTest` gained 13 cases
/// for the `Set` element-collision class: `SkySet` keyed its backing map on
/// `fmt.Sprintf("%v", element)`, which is not injective on composites, so
/// `Set.fromList [ ( "a b", "c" ), ( "a", "b c" ) ]` returned a set of size ONE
/// and one element of the user's data was silently gone. The new cases cover
/// tuples / lists / records / ADTs carrying strings through `size`, `toList`,
/// `member`, `union` and `intersect`, plus two guards that de-duplication and
/// string-free composites still behave.
///
/// **935 since 2026-08-12** (was 923). `UiParagraphInlineConformanceTest` adds 12
/// cases for the paragraph-child markup class: `Ui.el` inside `Ui.paragraph` —
/// the highlight-a-phrase pattern `paragraph`'s own docstring recommends —
/// emitted a `<div>` inside the `<p>`, which the HTML parser hoists out, so the
/// browser rendered a paragraph, a sibling block, and an orphaned text run. The
/// cases assert the EMITTED MARKUP because every other gate passed on it: the
/// broken version compiled, type-checked and ran. Seven pin the fix (tag +
/// display, both halves), five pin what must NOT change outside a paragraph,
/// since keying on parent context risks flattening every layout in every app.
/// +16 since 2026-11-07: CodecNominalBuiltinCollisionTest and
/// CodecNominalRecordConformanceTest each add eight executed cases.
pub const CONFORMANCE_EXPECTED: u64 = 2442; // +3 Config (Config.list reads a TOML array of tables, Config.nullable is Nothing for a missing key and Just for a present one, Config.nullable keeps the Err of a present value) — v0.35.2; +4 Ordering (List.sortWith with compare, ascending and stable, descending with the arguments swapped, a tie broken by a second key, Order sorts LT < EQ < GT) -3 HigherKindedAnnotation (an applied type variable is the error [E1019]) — v0.35.0; +3 HigherKindedAnnotation (a type variable with arguments ignores them: a list, a String and a Maybe go through unchanged, [W1019]) +4 LetTailLoop (mutual tail calls between let functions: 10000000 steps, an odd count, a three-function cycle with a case, closures keep their own step) — v0.34.5; +6 LetTailLoop (a let-bound tail loop of 10000000 steps: generic numbers, a Float accumulator, enclosing variables, nested in a local function with a case, closures made in the loop keep their own step, inside a top-level tail loop) — v0.34.4; +2 SyncFile (File.writeFileWithMode creates a private file; File.writeAtomic keeps the mode, with fsync and linkCount) — v0.34.4; +2 DictSet (Dict.filter with Int and String keys and the empty dict, in a key-polymorphic helper) — v0.34.4; +5 OperatorSection ((::), arithmetic, (++) / comparison / Bool, pipe sections, a section bound in a let) +1 StringWalk (String.map) — v0.34.4; +6 Array (insertAt then get and length, insertAt at 0 / length / out of range, removeAt then length and removeAt undoes insertAt, slice and append round trip at every cut, persistence after edits, a text buffer of 600 middle edits against a List model) +5 Config (Config.keyValuePairs over a TOML table in byte-wise order, Config.dict from TOML / YAML / JSON, byte-wise Dict keys, a refused member and an empty table, nested tables) — v0.34.4; +12 CodecSetAndAliasPayload (Codec.auto reads back Set fields of Int, Char and tuple elements, equal Sets compare equal, union payloads of an Int alias, a cross-module alias, an alias of an alias, a parameterised alias and a List alias read back, a Store row with both, a JSON string for an Int alias payload refused) — v0.33.0; +1 TaskHelpers (a variadic kernel passed as a value, Task.andThen Http.request, runs like the lambda form) — v0.33.0; +9 TaskHelpers (Task.bestEffort on a failing and a succeeding task, Task.unless both ways, Task.toResult Ok and Err with the error kept, never failing) — v0.32.0; +8 LetBind (bind lines `p <- e` against the hand-written andThen chain: a Task block with Std.Sync, Result Ok and Err, Maybe, a JSON Decoder, two million recursions through a bind line, tuple / record / one-variant patterns, a head known only after the bind) — v0.32.0; +1 TimeConformance (the New York gap hour through fromPartsWith Compatible) — v0.31.0; +32 StdTimeEdges (calendar validation, gaps and overlaps with each Disambiguation, Lord_Howe and Apia, toParts, isZone and zones, next and previous transitions) — v0.31.0; +54 JsonObjectKeys (Float, Bool and Char keys and Codec.char under the Codec.dict = Codec.auto law, -0 and 0 one key, strict key texts; Decode.keyValuePairs / dict / lazy with key paths and the 10000 depth bound, a repeated key refused at every depth and through decodeValue / Codec / Codec.auto / a Store JSON column, Encode.dict order and collisions, Codec.dict object form for String / Int / enum keys and the pairs form it still reads, strict Int keys, the Codec.dict = Codec.auto wire law, the map schema, schemaValueError / schemaFitError, zeroJson, toXml / fromXml, Codec.lazy) — v0.31.0; +7 Math (Judge round 7: an integer literal stands for a number variable and the body keeps it generic: isPositive 0.5, double 2.5, inc, sumAll over Floats, an unannotated + helper on Floats, Basics.abs and negate of a Float) — v0.29.2 seventh Judge, 2026-11-02; +3 StoreQuery (the seventh Judge: a Codec.auto Just written as null in a Dict value, a variant payload or a Maybe of a variant is refused by a Store write and Just values there round-trip; two fields naming one key in a nested record, a List or Maybe of records or a variant payload are a builder problem and a decode Err; a Json.Value slot whose blank holds no JSON value is a builder problem) +3 Money (allocate of 1.005 USD sums exactly to [0.345, 0.33, 0.33]; allocate of sub-minor amounts sums exactly for 1 to 7 parts; toMinor of 9 ETH) — v0.29.2 seventh Judge, 2026-11-02; +10 StoreQuery (the sixth Judge: a Codec.auto custom type field round-trips each variant exactly, a variant carrying a Decimal or a nested anonymous record of Money is a builder problem, an annotated empty List / Dict witness and a List Json.Value witness read, two fields naming one key are a problem, == on Decimal and Json.Value compares the value, a Just written as null is refused by a Store write, updateFields / setFields refuse a long decimal, Money reads a currency code in upper case, a Codec.auto Currency field round-trips, SQLite migrate refuses a REAL in a decimal column) — v0.29.2 sixth Judge, 2026-11-02; +3 StoreQuery (an Int condition on a foreign TEXT and NUMERIC column answers as in v0.29.1: eq, lt, a short and a long inList, findBy; toSql marks the column and runs through Db.query) — v0.29.2 sixth Judge, 2026-11-02; +17 StoreQuery (the fifth Judge: a generative test of every codec constructor and every combination up to depth 3, through JSON and a Store, written and read back or refused with the table still readable; an enum value not in its pairs refused naming the constructor; Decimal.fromString bounded by the canonical text; a computed long Decimal refused; Codec.auto Decimal / Money / NaN Float fields refused; autoWith keys naming one column, duplicate enum names, union tags and object keys as builder problems; setFields, updateFieldsReturning and copyIntoOrIgnore name their verb; inList and eq on a foreign INTEGER and SMALLINT column with out-of-range values) — v0.29.2 fifth Judge, 2026-11-02; +15 StoreQuery (inList of any length: a 1,100-value list bound as one parameter matches IN (?, …) on each column kind, with not_, NULLs, duplicates, text case, decimals, booleans and a float near 1e-308; an empty list; 40,000 and 70,000 values; toSql with one parameter; a long list on a v0.28 TEXT Bool / Float column) — v0.29.2 inList, 2026-11-02; +20 StoreQuery (each write verb refuses a USD Money in a Codec.list (Codec.moneyIn GBP) column and names itself, no false refusal on Nothing / a nested record / Json.Value / a 20,000-element list, Codec.writeChecks, moneyIn USDT / USDC / BTC / CurrencyRaw "gbp" keep their currency, an invalid code a builder problem, the USDT legacy refusal text, autoWith keyed by the record field and a key that names no field) — v0.29.2 fourth Judge, 2026-11-02; +36 StoreQuery (the codec matrix: Codec.decimal / moneyIn / moneyObject / isoCurrency / value as an object field, an autoWith override, a Maybe of each and a list of each, and a Money in another currency refused in each moneyIn usage) +2 Codec (every ColType an autoWith override gives keeps its type through its kind, and the round trip covers every constructor) +1 Money (convert divides by the inverse rate) — v0.29.2 third Judge, 2026-11-02; +1 Money (every Money Err names the operation called: Money.sum, Money.fromString) — v0.29.2 second Judge, 2026-11-02; +4 StoreQuery (a Codec.decimal / moneyIn field on a Codec.auto JSON text column refused by migrate with the conversion, the conversion then orders and compares by value, Store.defaultDecimal, a both-engine keyword column a builder problem) +2 Money (eqCurrency, a typed Rates value) — v0.29.2 Judge fixes, 2026-11-02; +2 Money (the Std.Money redesign: every combining operation is a Result, explicit Rates, currencyFromCode; 69 -> 71 cases) +5 Codec (Codec.value: List and Dict of Json.Value round-trip exactly, autoWith override, open schema, JSON text column) +2 StoreQuery (Codec.value through a JSON text column; a JSON field on a BYTEA / BLOB column refused by migrate) +1 ImageCanvas (pasteExact byte for byte, paste blends) — v0.29.2 second batch, 2026-11-01; +13 StoreQuery (decimal columns: Codec.decimal / moneyIn / Maybe decimal round-trip, 30 digits, order and compare by value, findBy decimal text, exact sumAs / minAs / maxAs, migrate zero, the refusals, a Money in another currency refused, a legacy auto JSON text value read, COLLATE sky_decimal on SQLite only; Store.noCond) +13 Codec (Codec.decimal encode / read / refusals / schema, auto Decimal and Money schema exact, toXml / fromXml, moneyIn, moneyObject, isoCurrency, strict auto Money) +1 Money (addChecked in one currency; add / sub of two currencies now fail loudly, so their two cases test addChecked / subChecked) — v0.29.2, 2026-11-01; +3 StoreQuery (time columns: a Store String field and Db.query + getField read timestamptz, timestamp, date and time as stable text independent of the host time zone, and the text writes back unchanged) — v0.29.1, 2026-11-01; +4 SyncFile (File.remove, readDir and readFile of a missing path are NotFound, mkdirAll under a regular file is Io, none of them Ffi) — v0.29.1, 2026-11-01; +1 StoreQuery (Store.generated after Store.serial keeps the serial id on SQLite and PostgreSQL) — v0.29.1, 2026-10-31; +6 StoreQuery +5 Codec (Maybe fields of every kind with a Nothing blank round-trip a value and NULL; autoWith with 1, 2 and 3 Maybe Int overrides round-trips a value and NULL and reads 3000, 0 and NULL written by raw SQL or JSON text) — v0.29.1, 2026-10-31; +11 HttpHeader (header names in any case: Server.header on a canonical and on a hand-built lower-case request, Http.header on a canonical and on a mocked lower-case response, absent names) — v0.29.1, 2026-10-31; +1 StoreQuery (migrate refuses a partial index comparing a v0.28 TEXT Bool column with TRUE, naming the column) +1 Codec (a List or Dict of Json.Value under Codec.auto reads as an Err) — v0.29.1 item 5; +9 StoreQuery (external columns: defaultWith on a column the codec does not carry with insert, all and findBy, insertMany and upsert; defaultNow and touchOnUpdate; defaultInt and generated; migrate, create and pushProject refuse a missing one; unique and a name that is not a column name are still refused) — v0.29.1, 2026-10-31; +3 StoreQuery (a v0.28 TEXT column of a nested Maybe Bool / Float keeps v0.28's text and eq matches old and new rows; toSql hides the SQLite column marks; an open JSON value with a nested key named like its column, set to null, is written) +1 Codec (a Json.Value field under Codec.auto reads back any JSON) — v0.29.0; +5 StoreQuery (a Maybe nested in a JSON column: a List (Maybe custom type) round-trips and a JSON null element reads as Nothing, a taggedUnion or enum element its codec does not read is an Err naming the table and column on read and is refused on setValue) +5 Codec (Codec.maybe reads only null as Nothing, at any depth; Codec.error details stay the one lenient Maybe while the message is strict; fieldReadError) — v0.29.0; +32 StoreQuery (value kinds: setValue / setWhen / otherwise / const / updateFields / defaultWith / a declared default of the wrong kind, a name that is not an enum name, JSON the codec does not read, SqlNull into a required column and an Infinity are refused before a statement; select / selectAs / selectColumn / an aggregate key into a Maybe field whose codec would read the source as Nothing are refused; a condition with text that is not an Int, with SqlNull or a Float on an Int column, and adjust on a nullable or text column are refused; an Int into a Float column, SqlNull into a Maybe, an enum name and JSON the codec reads are written; legacy text ints and 0/1 bools read, an unparsable stored value and a selectRaw missing a column are an Err naming the table, column and kind; insertMany and upsert write a defaultWith value; JSON a custom type codec does not read is refused, and a stored value or a projection a Maybe field reads as Nothing is an Err) +4 Codec (schemaFitError, schemaValueError) — v0.29.0; +1 StoreQuery (Just values round-trip through nullable blob columns and a nested Maybe) — v0.29.0; +1 StoreQuery (rule D1: a Maybe list field of a Codec.object codec is nullable, added or created, and Nothing inserts) — v0.29.0; +8 StoreQuery (rule D1, each column's own zero: a Codec.list field beside a taggedUnion field defaults to [] and the old row decodes, the taggedUnion sibling is Err on a table with a row, a Codec.enum field defaults to its first name and a nullary custom type under Codec.auto to the witness's name, both decode, a plain String keeps '') +3 Codec (Codec.fieldZeros: object fields that have a zero, auto blank fields, a nested no-zero object left out and a non-record codec gives none) — v0.29.0; +4 Store (rule D1 for a required JSON column: Codec.auto blank as the DEFAULT with a quote escaped, the old row decodes it, a Codec.object list field defaults to [], a taggedUnion field with no zero is Err on a table with a row) +3 Codec (Codec.zeroJson: auto blank in field order, object field zeros, none for taggedUnion and result) — v0.29.0; +43 StoreQuery batch D (Std.Db.Store writes: insertOrIgnore and two concurrent claims of one key, insertOrIgnoreOn, upsertWith with addExcluded / keepMin / keepMax / setExcluded and the NULL rules, DO NOTHING, updateSet with setCol / setWhen keep and otherwise on int and bool / setValue, copyInto / copyIntoOrIgnore and an aggregate roll-up, insertReturning with a serial id and a defaultNow stamp, updateFieldsReturning claims once and a UNIQUE violation is Err, deleteWhereReturning, every refusal before a statement, pushProject and dumpSchema refuse a builder problem) — v0.29.0; +24 StoreQuery batch C (Std.Db.Store migrate, user decision D1: a required field added NOT NULL with its declared default (B9) else the zero, a Maybe field nullable, defaultNow stamped at the ALTER and at insert, migrate twice is [], a required unique column on a table with rows is Err, index / uniqueOn / uniqueWhere and their refusals, index names that never collide, create makes the index, a String primary key refuses NULL (B8), pushProject checks the primary key, Schema.toProject carries withIndex and keeps a | in a default) — v0.29.0; +58 StoreQuery batch B (Std.Db.Store joins: join / leftJoin toSql and pairs against a hand-written join, Nothing for an unmatched row, whereRight in ON, a nullable right column, a grouped and a self join, quoted camelCase aliases, the refusals; subquery conditions: inQuery / notInQuery with the NULL rules, an ordered limit, exists / notExists / correlateAll against a hand-written NOT EXISTS, nested aliases, a one-statement deleteWhere and updateFields, the refusals) — v0.29.0; +80 StoreQuery (Std.Db.Store query path on SQLite: found bugs B2 to B6, grouped aggregates + having, select / selectColumn / distinct / latestPer, NULL ordering, escaped and case-insensitive text match, column conditions, jsonText; the same file is the store-query-postgres gate) — v0.29.0; +17 ImageGif (Std.Image animated GIF: frames, every operation keeps the frames, Gif and Preserve, the comment dropped, still GIF, reduceFrames, the 1x1x100000 and 5000x5000x50 bombs, a tiny PNG and JPEG claiming 20000 x 20000, WebpLossless) +16 ImageCanvas (Std.Image.Canvas: every format at the canvas size, shapes by pixelDiff, persistence, text and measure, masks and paste, colour_range, canvas_too_large, a 400-megapixel paste, font errors, size_mismatch, an Open Graph card with a QR code) — v0.29.0; +14 OfficeXlsx (Std.Office.Xlsx: read (write x) == x for every Cell kind, the phantom 1900-02-29, sheet features read back, sheetNames, deterministic bytes, an accountant's ledger export, the sheet_name / no_visible_sheet / validation_too_long / range / date_range refusals, read limits, not_zip / not_office) +10 OfficeDocx (Std.Office.Docx: read (write x) == x for every Block kind, deterministic bytes, an invoice with a table and a link, toText, joined runs, unsafe_link, heading_level / list_level, not_office, maxBlocks) — v0.29.0; +23 Xml (Std.Xml parse refusals: DOCTYPE, billion laughs, XXE, depth 10,000, node / size / attribute limits, charset; an Atom feed and a SAML-style assertion by local name, Latin-1, &nbsp; in HtmlEntities, Std.Xml.Decode paths, encode round trip, a sitemap.xml, encodeStrict) +13 Zip (Std.Zip: three CSVs as one download, an EPUB container.xml, deterministic write, unsafe and repeated paths, the entry / total / ratio / count limits, not_zip) +16 CodecXml (Codec.toXml / fromXml for every combinator, attribute fallback, namespaced input, wrong root, the lossy cases, a SOAP-style order, jsonSchema unchanged) — v0.29.0; +8 Regex (Regex.fromString: an invalid pattern is Err InvalidInput with the RE2 text, an interpolated pattern checked at run time, the triple-quoted spellings \s+ \b\w+\b \d{2,4} \\d \{{, the plain "\\s+", Regex.never, Regex.match = contains) — v0.29.0; +12 Array (Sky.Core.Array: fromList / toList, get and set in and out of range, persistence, push across the 32 and 1024 boundaries, initialize / repeat, map / indexedMap / filter, foldl / foldr order, append / slice, toIndexedList / isEmpty, ==, an edit-distance table) — v0.29.0; +14 StringWalk (String.uncons / foldl / foldr, slice / left / right / dropLeft / dropRight by code point with negative and clamped indexes, toList / fromList round trip, a CSV splitter, a character loop over a large string) — v0.29.0; +2 Native (Native.selection / setSelection off a Sky.Spa client are Err Unavailable) — v0.29.0; +11 ProcessRunCommand (Process.runCommand / withStdin: stdin to cat, exit code 3 as a result, stderr kept apart, NotFound / InvalidInput, a 200 kB input, spawn with withStdin) — v0.29.0; +21 RegexMatch (Regex.findMatch / findAllMatches / replaceWith: groups, a group that did not take part, character positions after multi-byte text, match numbers, a log-line parser, a template filler, find of an empty match) — v0.29.0; +27 CoreSmallFunctions (Char.isAlphaNum / isSpace, List.map2 / map3 / unique, String.indexes: Elm semantics, shorter-list stop, first-occurrence order, character indexes) — v0.29.0; +32 Email (custom headers: Email.header refusals, listUnsubscribe text and sanitising, withHeader replacement) — v0.27.20; +19 CodecConformance + SkyCoreErrorCoverage (the `Domain` error detail: wire round-trip, forward-compatible decode, Error.domain / failureOf / isRetryable / retryAfter) — v0.28.0; +5 List (List.repeat: Elm semantics, n <= 0, a 1M list) +2 SyncFile (File.writeBytes keeps non-UTF-8 bytes) — v0.27.13; +6 Math (toFloat, Elm Basics) +13 Json (Pipeline.optional strict on a present value, Decode.null / nullable / maybe) — v0.27.12; +12 ImageEdit (Std.Image trim, crop, toAlpha, whiteToAlpha: sizes, clamping, padding, the Rgb key, InvalidInput on all-margin, a negative size, a channel above 255 and bytes that are not an image) — v0.27.10; +4 Codec (Codec.inline: flat-record JSON both ways, round-trip, a missing embedded field) +7 Codec (a repeated JSON key fails to decode, names the key, across Codec.inline, encoding unchanged) — build-speed branch; +1 StdDbLifecycle (a SQL NULL column reads as "" through getField, getString and Dict.get) — v0.27.2; +14 Ordering (the derived order of comparable values, C-11) +2 ProcessWatch +4 SyncFile (S1) +2 JwtAuth (verifyToken claims decoded with Json.Decode, S3d) — v0.27.0 final batch; +3 SyncFile (a nullary union printed by name at the top level and nested, a nested pattern over a runtime-built enum ordinal) — v0.27.0 named-int enums; +29 SyncFile (Sky.Core.File stat / lstat / realPath / readLink / chmod / permissions / resolveWithin, Std.Sync Ref / Mutex / Queue, the Sky-syntax toString printer) — v0.27.0 downstream round 3; +14 LanguageShapes (`as` over a nested ctor pattern on the ADT bag, a Task-returning parameter / record field in a free Task slot, let-polymorphism, Module.value.field) — v0.27.0 downstream round 3; +6 CoreHelpers (Result.fromMaybe / Maybe.toResult, kernel path) +4 Json (the same, imported Sky.Core.Result / Sky.Core.Maybe) — v0.27.0 downstream request; +3 Native (Native.scanCode off-client is Unavailable, every CodeFormat, the message) — v0.27.0 native scanner; +9 Json (Decode.decodeValue, the documented Decode.value key order, one document per decodeString) +37 Encoding (RFC 4648 section 10 base32 / base32hex vectors, unpadded form, strict-decode negatives) +5 Noise (the BLAKE2s suite, suite mismatch, protocolName) — v0.27.0 downstream requests; +5 CryptoPrimitives (explicit-nonce ChaCha20-Poly1305 RFC 8439 2.8.2 and XChaCha20-Poly1305 draft A.3.1 vectors, determinism, negatives) — v0.27.0 judge fix; +3 TaskLoop (andThen / onError recursion at two million steps, a 100,000-task sequence) — v0.27.0 phase 7 Task trampoline; +12 UiTextWrap +19 UiCanvas (Std.Ui.text span wrap, Std.Ui.Canvas SVG, Std.Ui.Terminal payloads) — v0.27.0 phase 6C; +10 Native (secure store, biometrics, Std.Bundle builders off-client) — v0.27.0 phase 6B; +24 ProcessWatch — v0.27.0 phase 5B streaming processes and Std.Watch; +25 CryptoPrimitives +11 Noise +10 Cpace +12 Qr — v0.27.0 phase 5A crypto/QR modules; +15 Auth +16 Db +11 Db.Store lifecycle — B1 authdb coverage; +19 Codec.error/Codec.result wire round-trips — v0.24.0 Sky.Spa error/result codecs; +7 TaskLoop (Task.loop/forever) +12 CoreHelpers (Result.toMaybe, Sky.Core.Tuple) +10 Json (Decode.value, Encode.raw, imported Result.toMaybe) — v0.27.0
/// `verify-cli.sh` entries that actually assert something. The 14th entry
/// (`11-fyne-stopwatch`) is a declared skip and is deliberately NOT counted:
/// v2's "SKIP counted as pass" defect is closed by making skips invisible to
/// the assertion count rather than by counting them as successes.
pub const VERIFY_CLI_EXPECTED: u64 = 13;
/// `examples/*` projects that own a `tests/` directory. Measured: 14 by the
/// `sky-verify` gate in v0.28.0 (`--verify-falsifiers`). It was 11 after
/// v0.28.0 phase 2 part C (examples 68 to 72), and examples 73, 74 and 75
/// each added a `tests/` suite without moving it. An earlier count of 6 went
/// stale the same way. A new suite moves this count in the same commit.
/// 15: examples/77-demo-expenses adds tests/ExpenseTest.sky.
pub const SKY_VERIFY_EXPECTED: u64 = 15;

/// Total checkable branches across the diff-fuzz fixtures. Measured: **48** —
/// `spa-derived-read` 5 (whole-model reads + the Msg-arg collision, and
/// `Bump`, a client arm promoted to the server since v0.33.0: it computes a
/// value a server arm reads), `spa-diff-narrow` 3 (narrow read/write sets,
/// and `Tick`, promoted the same way), `spa-partition-io` 3
/// (Save / SaveTagged / Bulk), `spa-guard` 2 (Stamp, and Save — a
/// client-result root, checked by its leaf and command since v0.27.9; an
/// App.app app, analysed via app_config_defs), `spa-readset-noneleaf` 9 (reads
/// through model-derived locals, client-result roots with a `Cmd.none` leaf,
/// a guard-helper write), `spa-async-leaves` 26 (v0.27.9: 17 async arms that
/// make their own model write in the client through `let` / `if` / `case` /
/// helpers, 16 of them with a client leg, and 9 that hold). Exact: a fence
/// change that drops or adds a checkable branch flips this and fails.
pub const SPA_DIFF_FUZZ_EXPECTED: u64 = 48;

// ---------------------------------------------------------------------------
// In-process gates
// ---------------------------------------------------------------------------

pub fn roundtrip(ctx: &GateCtx) -> GateOutcome {
    let results = crate::roundtrip_scan(&ctx.repo_root);
    let assertions = results.len() as u64;
    let failing: Vec<&str> = results
        .iter()
        .filter(|r| !r.ok())
        .map(|r| r.rel.as_str())
        .collect();

    if failing.is_empty() {
        GateOutcome::new(
            true,
            assertions,
            format!("{assertions} files: byte-exact reprint, zero ERROR nodes"),
        )
    } else {
        GateOutcome::new(
            false,
            assertions,
            format!(
                "{} of {assertions} file(s) fail round-trip or contain ERROR nodes: {}",
                failing.len(),
                preview(&failing)
            ),
        )
    }
}

/// `xtask sky-fmt-check`: every tracked `.sky` / `.skyi` outside the
/// reasoned exclusion list parses and is `sky fmt` clean (v0.27.16).
pub fn sky_fmt_check(ctx: &GateCtx) -> GateOutcome {
    let r = match crate::sky_fmt_check::scan(&ctx.repo_root) {
        Ok(r) => r,
        Err(e) => return GateOutcome::new(false, 0, e),
    };
    let mut bad: Vec<&str> = r.unformatted.iter().map(String::as_str).collect();
    bad.extend(r.unparsable.iter().map(String::as_str));
    bad.extend(r.bad_exclusions.iter().map(String::as_str));
    GateOutcome::new(
        r.ok(),
        r.passed(),
        if r.ok() {
            format!(
                "{} files formatted, {} excluded with a reason",
                r.checked, r.excluded
            )
        } else {
            format!(
                "{} checked (floor {}): {}",
                r.checked,
                crate::sky_fmt_check::MIN_FILES,
                preview(&bad)
            )
        },
    )
}

pub fn reject(ctx: &GateCtx) -> GateOutcome {
    let rows = match crate::reject_gate::scan(&ctx.repo_root) {
        Ok(r) => r,
        Err(msg) => return GateOutcome::new(false, 0, msg),
    };
    let assertions = rows.len() as u64;

    // `known-leniency` files are documented accept-parity cases; they are
    // reported but not part of the hard gate. They still COUNT as assertions —
    // the file was checked — so removing one still shrinks the count.
    let holes: Vec<&str> = rows
        .iter()
        .filter(|r| !r.known_leniency && !r.rejected())
        .map(|r| r.name.as_str())
        .collect();

    if !holes.is_empty() {
        return GateOutcome::new(
            false,
            assertions,
            format!(
                "{} soundness hole(s) — accepted but must be rejected: {}",
                holes.len(),
                preview(&holes)
            ),
        );
    }

    // Rejection alone is not the whole criterion: where a corpus file DECLARES
    // the diagnostic code its defect is about, the rejection must carry that
    // code (`ty::reject_corpus`, AT-LEAST rule). Without this the harness would
    // be a THIRD, weaker face of the same check.
    let code_gaps: Vec<String> = rows
        .iter()
        .filter(|r| !r.known_leniency && r.rejected() && !r.missing_codes().is_empty())
        .map(|r| format!("{} (missing {:?})", r.name, r.missing_codes()))
        .collect();
    if !code_gaps.is_empty() {
        let refs: Vec<&str> = code_gaps.iter().map(|s| s.as_str()).collect();
        return GateOutcome::new(
            false,
            assertions,
            format!(
                "{} file(s) rejected, but NOT by the declared diagnostic code: {}",
                refs.len(),
                preview(&refs)
            ),
        );
    }

    if let Err(msg) = ty::reject_corpus::check_code_census(&rows) {
        return GateOutcome::new(false, assertions, msg);
    }

    let (rust_code, oracle_code, no_code) = ty::reject_corpus::code_census(&rows);
    GateOutcome::new(
        true,
        assertions,
        format!(
            "{assertions} ill-typed programs, every hard-gate one rejected; \
             {rust_code} pin a rust-specific code, {oracle_code} derive it from the \
             oracle header, {} unpinned",
            no_code.len()
        ),
    )
}

// ---------------------------------------------------------------------------
// Wrapped external verifiers — read the JSON file, never the stdout
// ---------------------------------------------------------------------------

pub fn conformance(ctx: &GateCtx) -> GateOutcome {
    let json = scratch(&ctx.repo_root).join("conformance.json");
    let _ = std::fs::remove_file(&json);

    let run = match sh(
        &ctx.repo_root,
        "scripts/conformance.sh",
        &["--json".into(), json.display().to_string()],
    ) {
        Ok(r) => r,
        Err(e) => return GateOutcome::new(false, 0, e),
    };

    let Some(v) = read_json(&json) else {
        // The script ran but produced no machine-readable result. That is a
        // FAIL, not a pass-by-exit-code: the whole point of the wrapper is that
        // the verdict comes from the file.
        return GateOutcome::new(
            false,
            0,
            format!(
                "conformance.sh produced no JSON at {} (exit {:?}); \
                 verdict refused — the gate asserts on the result file, not on stdout",
                json.display(),
                run.code
            ),
        );
    };

    conformance_verdict(&v)
}

/// The verdict on a `conformance.sh --json` manifest: every suite ran green
/// and the suites hold EXACTLY [`CONFORMANCE_EXPECTED`] cases. The harness
/// gate and the per-commit `conformance-count` check (#533) share it, so a
/// case added without moving the count fails on the pull request, not first
/// at the release.
pub fn conformance_verdict(v: &serde_json::Value) -> GateOutcome {
    // The manifest names the suites; each suite's own `Sky.Test` report holds
    // the per-case truth. Aggregation happens HERE, in a real JSON parser,
    // rather than in the shell — a shell that parses its own output is how
    // `grep -qE "0 fail"` came to match inside "10 fail".
    let suites_run = u(v, "suites_run");
    let empty = Vec::new();
    let suites = v.get("suites").and_then(|s| s.as_array()).unwrap_or(&empty);

    let mut cases = 0u64;
    let mut failed = 0u64;
    let mut suites_failed = 0u64;
    let mut broken: Vec<String> = Vec::new();

    for s in suites {
        let name = s.get("name").and_then(|n| n.as_str()).unwrap_or("?");
        let exit_code = s.get("exit_code").and_then(|c| c.as_i64()).unwrap_or(-1);
        let report = s.get("report").and_then(|r| r.as_str()).unwrap_or("");

        // A suite whose per-case report is missing or unreadable contributes
        // ZERO cases and is counted FAILED. Treating it as "skipped" is the
        // silent-shrink path that lets a suite stop running and still pass.
        let Some(rep) = read_json(Path::new(report)) else {
            suites_failed += 1;
            broken.push(format!("{name} (no per-case report)"));
            continue;
        };
        cases += u(&rep, "total");
        failed += u(&rep, "failed");
        if exit_code != 0 || u(&rep, "failed") > 0 {
            suites_failed += 1;
            broken.push(name.to_string());
        }
    }

    // EXACT, never `>=`. A suite that stops being discovered, or a case that
    // stops being emitted, shrinks `cases` and fails here.
    if cases != CONFORMANCE_EXPECTED {
        return GateOutcome::new(
            false,
            cases,
            format!(
                "expected EXACTLY {CONFORMANCE_EXPECTED} conformance cases, got {cases} \
                 across {suites_run} suite(s). If cases were deliberately added or removed, \
                 update CONFORMANCE_EXPECTED in harness/bodies.rs in the same commit."
            ),
        );
    }
    if failed > 0 || suites_failed > 0 {
        return GateOutcome::new(
            false,
            cases,
            format!(
                "{failed} failing case(s); {suites_failed} suite(s) red: {}",
                preview(&broken.iter().map(String::as_str).collect::<Vec<_>>())
            ),
        );
    }
    GateOutcome::new(
        true,
        cases,
        format!("{cases} cases across {suites_run} suites, all green"),
    )
}

pub fn verify_cli(ctx: &GateCtx) -> GateOutcome {
    let json = scratch(&ctx.repo_root).join("verify-cli.json");
    let _ = std::fs::remove_file(&json);

    // `--rebuild` is not optional for a gate.
    //
    // Without it `verify-cli.sh` only builds an example when `sky-out/app` is
    // MISSING, so it certifies whatever binary an earlier run left behind. A
    // gate that can pass on a stale artifact cannot be falsified by a source
    // mutation — its declared mutation would report VACUOUS forever and be
    // misread as a harness defect. Forcing the rebuild is what makes this gate
    // verify the tree under test.
    let run = match sh(
        &ctx.repo_root,
        "scripts/verify-cli.sh",
        &[
            "--rebuild".into(),
            "--json".into(),
            json.display().to_string(),
        ],
    ) {
        Ok(r) => r,
        Err(e) => return GateOutcome::new(false, 0, e),
    };

    let Some(v) = read_json(&json) else {
        return GateOutcome::new(
            false,
            0,
            format!(
                "verify-cli.sh produced no JSON at {} (exit {:?}); verdict refused",
                json.display(),
                run.code
            ),
        );
    };

    let pass = u(&v, "pass");
    let fail = u(&v, "fail");
    let skip = u(&v, "skip");
    // A SKIP asserts nothing, so it contributes nothing. This is the structural
    // form of v2's "SKIP counted as pass" defect fix: skips cannot inflate the
    // numerator because they are not in it.
    let assertions = pass + fail;

    if assertions != VERIFY_CLI_EXPECTED {
        return GateOutcome::new(
            false,
            assertions,
            format!(
                "expected EXACTLY {VERIFY_CLI_EXPECTED} asserting entries, got {assertions} \
                 ({pass} pass / {fail} fail / {skip} skip). A newly-skipped entry shrinks \
                 this count on purpose."
            ),
        );
    }
    if fail > 0 {
        let names = v
            .get("entries")
            .and_then(|e| e.as_array())
            .map(|a| {
                a.iter()
                    .filter(|e| e.get("outcome").and_then(|o| o.as_str()) == Some("fail"))
                    .filter_map(|e| e.get("name").and_then(|n| n.as_str()))
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        return GateOutcome::new(false, assertions, format!("{fail} failing: {names}"));
    }
    GateOutcome::new(
        true,
        assertions,
        format!("{pass} entries verified, {skip} declared skip(s)"),
    )
}

/// The directory `spa-diff-fuzz` generates, builds and runs one fixture in.
///
/// It carries the process id. It used to be `<tmp>/sky-spa-diff-fuzz/<fixture>`
/// for every process of the user, so two runs at once (the baseline in one
/// worktree, a mutated run or another worktree's gate) wiped and rewrote each
/// other's harness: a sibling's mutated harness then turned a clean baseline
/// red (`DIVERGENCE`, or a build of half-written files), and a re-run on its
/// own was green. Each gate body runs in its own child process, so the pid
/// makes the directory private to one run (as `sky-dispatch-destructive-<pid>`).
pub(crate) fn spa_diff_fuzz_out_dir(fixture: &str) -> PathBuf {
    spa_diff_fuzz_out_dir_for(std::process::id(), fixture)
}

fn spa_diff_fuzz_out_dir_for(pid: u32, fixture: &str) -> PathBuf {
    std::env::temp_dir()
        .join(format!("sky-spa-diff-fuzz-{pid}"))
        .join(fixture)
}

/// Removes this run's `spa-diff-fuzz` directory on every return path.
struct SpaDiffFuzzCleanup(PathBuf);

impl Drop for SpaDiffFuzzCleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Sky.Spa **differential split fuzzer** (docs/design/auto-testing.md mode A).
///
/// For each in-repo auto-split fixture: GENERATE the harness IN-PROCESS (via the
/// `project` crate, so a mutation to the wire emitters or the read/write-set
/// analysis is reflected in the harness SOURCE — the falsifier reaches it without
/// rebuilding the `sky` binary), BUILD it with the fresh compiler, and RUN it
/// OFFLINE. The harness runs each checkable server branch two ways over the same
/// random `(Model, Msg)` — direct `update` vs the split plumbing — comparing the
/// model, the command shape and the leaf each leg took (and, for a
/// client-result arm the client runs itself, whether the client sends the
/// request exactly where the direct leg performs), and exits non-zero on a
/// divergence (a read/write-set drop, a Msg-arg collision, a dropped branch
/// read, a request sent on a `Cmd.none` leaf). The
/// verdict is the harness's exit status; no stdout is parsed for pass/fail.
pub fn spa_diff_fuzz(ctx: &GateCtx) -> GateOutcome {
    let sky = ctx.repo_root.join("sky-out/sky");
    if !sky.is_file() {
        return GateOutcome::new(
            false,
            0,
            format!(
                "no compiler at {} — build it first (scripts/build.sh). \
                 A gate that cannot run has not passed.",
                sky.display()
            ),
        );
    }
    // In-repo auto-split fixtures, fuzzed OFFLINE (no DB / no network). Each is a
    // direct `Spa.app` entry, so no App.app synthesis is needed. `spa-derived-read`
    // mirrors the two shipped bugs: a helper-threaded model read (SetScale/Via/Let)
    // and a Msg-arg/Model-field collision (SetScaleArg).
    // Both direct `Spa.app` fixtures AND `App.app`/`App.web` ones: the analysis
    // reads `update` from `Std.App.app/web` configs too (app_config_defs), so an
    // App.app app is fuzzed in-process without the App -> Spa source synthesis.
    // `spa-guard` is App.app; the harness omits the guard on both legs, so its
    // plain `Stamp` server branch diffs the App.app plumbing, and `Save` (a
    // client-result root) its leaf and command. `spa-readset-noneleaf` holds the
    // reads through model-derived locals and the `Cmd.none` leaves of
    // client-result roots: the leaf/command and client-leg comparisons.
    // `spa-async-leaves` holds the async arms that make their own model write
    // in the client through `let` / `if` / `case` / helpers (v0.27.9): their
    // client leg's model and where it sends are compared.
    const FIXTURES: &[&str] = &[
        "rust/crates/sky/tests/fixtures/spa-derived-read",
        "rust/crates/sky/tests/fixtures/spa-diff-narrow",
        "rust/crates/sky/tests/fixtures/spa-partition-io",
        "rust/crates/sky/tests/fixtures/spa-guard",
        "rust/crates/sky/tests/fixtures/spa-readset-noneleaf",
        "rust/crates/sky/tests/fixtures/spa-async-leaves",
    ];
    let mut assertions = 0u64;
    let _cleanup = SpaDiffFuzzCleanup(
        spa_diff_fuzz_out_dir("x")
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default(),
    );
    for fx in FIXTURES {
        let project_dir = ctx.repo_root.join(fx);
        let name = Path::new(fx)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("fixture");
        // NOT under `scratch()` (`.skycache/…`): `sky build`'s module discovery
        // skips any path with a dot-directory segment, so a generated project
        // there fails with "no .sky under src/". Use a non-dot temp dir.
        let out_dir = spa_diff_fuzz_out_dir(name);
        let _ = std::fs::remove_dir_all(&out_dir);
        // GENERATE in-process — reflects emitter / analysis mutations.
        let report = match project::spa_split::generate_diff_fuzz(
            &ctx.repo_root,
            &project_dir,
            None,
            &out_dir,
            200,
            20260912,
        ) {
            Ok(r) => r,
            Err(e) => {
                return GateOutcome::new(false, assertions, format!("{name}: generate failed: {e}"))
            }
        };
        assertions += report.checked.len() as u64;
        // BUILD the generated harness with the fresh compiler.
        match Command::new(&sky)
            .args(["build", &report.entry_rel])
            .current_dir(&out_dir)
            .output()
        {
            Ok(o) if o.status.success() => {}
            Ok(o) => {
                let tail: Vec<String> = String::from_utf8_lossy(&o.stderr)
                    .lines()
                    .rev()
                    .take(4)
                    .map(|s| s.to_string())
                    .collect();
                return GateOutcome::new(
                    false,
                    assertions,
                    format!(
                        "{name}: harness build failed: {}",
                        tail.into_iter().rev().collect::<Vec<_>>().join(" | ")
                    ),
                );
            }
            Err(e) => {
                return GateOutcome::new(
                    false,
                    assertions,
                    format!("{name}: harness build spawn failed: {e}"),
                )
            }
        }
        // RUN offline — a divergence is a non-zero exit.
        match Command::new(out_dir.join("sky-out/app"))
            .current_dir(&out_dir)
            .env_remove("DATABASE_URL")
            .output()
        {
            Ok(o) if o.status.success() => {}
            Ok(o) => {
                let msg = String::from_utf8_lossy(&o.stdout);
                return GateOutcome::new(
                    false,
                    assertions,
                    format!(
                        "{name}: DIVERGENCE — {}",
                        msg.trim().lines().next().unwrap_or("split leg != direct")
                    ),
                );
            }
            Err(e) => {
                return GateOutcome::new(
                    false,
                    assertions,
                    format!("{name}: harness run spawn failed: {e}"),
                )
            }
        }
    }
    // EXACT — a fence change that adds/drops a checkable branch flips this.
    if assertions != SPA_DIFF_FUZZ_EXPECTED {
        return GateOutcome::new(
            false,
            assertions,
            format!(
                "checkable-branch count {assertions} != expected {SPA_DIFF_FUZZ_EXPECTED} \
                 — the diff-fuzz fence changed; update SPA_DIFF_FUZZ_EXPECTED if intended"
            ),
        );
    }
    GateOutcome::new(
        true,
        assertions,
        format!("{assertions} checkable branch(es) diffed; no split-vs-direct divergence"),
    )
}

/// `sky verify` over every `examples/*` project that owns a `tests/` suite.
///
/// These suites hold real assertions and, before this gate, were invoked by
/// **zero** scripts and **zero** workflows (v2 §6.1) — so they had never run in
/// CI. The verdict is each project's **exit status**, which `sky verify`
/// computes from structured internal state; no stdout is parsed.
pub fn sky_verify(ctx: &GateCtx) -> GateOutcome {
    let sky = ctx.repo_root.join("sky-out/sky");
    if !sky.is_file() {
        return GateOutcome::new(
            false,
            0,
            format!(
                "no compiler at {} — build it first (scripts/build.sh). \
                 A gate that cannot run has not passed.",
                sky.display()
            ),
        );
    }

    let projects = projects_with_tests(&ctx.repo_root);
    let mut failures: Vec<String> = Vec::new();
    let mut assertions = 0u64;

    for p in &projects {
        assertions += 1;
        let out = Command::new(&sky)
            .arg("verify")
            .arg(p)
            .current_dir(&ctx.repo_root)
            .output();
        match out {
            Ok(o) if o.status.success() => {}
            Ok(o) => {
                let name = p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("?")
                    .to_string();
                let tail: String = String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .filter(|l| l.contains('✗'))
                    .take(3)
                    .collect::<Vec<_>>()
                    .join(" | ");
                failures.push(format!("{name} ({tail})"));
            }
            Err(e) => failures.push(format!("{}: spawn failed: {e}", p.display())),
        }
    }

    if assertions != SKY_VERIFY_EXPECTED {
        return GateOutcome::new(
            false,
            assertions,
            format!(
                "expected EXACTLY {SKY_VERIFY_EXPECTED} projects with a tests/ suite, \
                 found {assertions}"
            ),
        );
    }
    if failures.is_empty() {
        GateOutcome::new(true, assertions, format!("{assertions} projects verified"))
    } else {
        GateOutcome::new(
            false,
            assertions,
            format!(
                "{} project(s) failed: {}",
                failures.len(),
                failures.join("; ")
            ),
        )
    }
}

/// `examples/*` directories that own a non-empty `tests/` dir, sorted.
///
/// Discovery is by structure, not by a hand-maintained list, so a new suite is
/// picked up automatically — and the EXACT `SKY_VERIFY_EXPECTED` count means
/// adding one is a deliberate, visible registry edit rather than a silent
/// budget change.
fn projects_with_tests(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(root.join("examples")) else {
        return out;
    };
    let mut dirs: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    dirs.sort();
    for d in dirs {
        if !d.is_dir() {
            continue;
        }
        // USER RULE (anzellai/sky#299): examples/76-ai-shell-command is excluded
        // from CI in general; skip every `crate::ci_excluded` example by name.
        if crate::ci_excluded::is_ci_excluded_path(&d) {
            continue;
        }
        let tests = d.join("tests");
        let has_suite = std::fs::read_dir(&tests)
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .any(|e| e.path().extension().and_then(|x| x.to_str()) == Some("sky"))
            })
            .unwrap_or(false);
        if has_suite {
            out.push(d);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Harness self-verification
// ---------------------------------------------------------------------------

/// THE CANARY — permanently registered, deliberately vacuous.
///
/// It asserts `true`. Paired with a no-op patch (`MutationKind::NoOp`), a
/// CORRECT falsifier runner must report `VACUOUS` for it, because nothing
/// changed and so the gate cannot have gone red.
///
/// Reporting `PROVEN` here is a **harness failure**, and it is the only
/// construction that catches a verifier whose every answer is "green" — or one
/// that applies its patch in the wrong tree and then reports success from a
/// run that never saw the patch (v2 §7.5).
pub fn canary(_ctx: &GateCtx) -> GateOutcome {
    GateOutcome::new(
        true,
        1,
        "vacuous by construction — the falsifier must report VACUOUS for this gate",
    )
}

/// SELF-TEST — hangs forever, having first spawned a grandchild that also hangs.
///
/// The grandchild is the point. Killing only the direct child would leave it
/// running; only `killpg` over the gate's process group reaps both. The
/// harness test asserts **both** pids are gone after the budget expires, which
/// is the property the BlueDB precedent's detached-thread timeout cannot have.
pub fn selftest_hang(_ctx: &GateCtx) -> GateOutcome {
    let grandchild = Command::new("sh")
        .arg("-c")
        .arg("sleep 600")
        .spawn()
        .map(|c| c.id())
        .unwrap_or(0);

    if let Ok(p) = std::env::var("SKY_HARNESS_HANG_PIDFILE") {
        let _ = std::fs::write(&p, format!("{}\n{}\n", std::process::id(), grandchild));
    }

    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
    }
}

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

pub(crate) fn scratch(root: &Path) -> PathBuf {
    let d = root.join(".skycache/harness");
    let _ = std::fs::create_dir_all(&d);
    d
}

struct Sh {
    code: Option<i32>,
}

/// Run a repo script. Its stdout/stderr are inherited (so CI logs keep the
/// human-readable output) and are NEVER consulted for the verdict.
fn sh(root: &Path, script: &str, args: &[String]) -> Result<Sh, String> {
    let path = root.join(script);
    if !path.is_file() {
        return Err(format!("missing verifier script {}", path.display()));
    }
    let status = Command::new("bash")
        .arg(&path)
        .args(args)
        .current_dir(root)
        .status()
        .map_err(|e| format!("could not run {script}: {e}"))?;
    Ok(Sh {
        code: status.code(),
    })
}

// ---------------------------------------------------------------------------
// Layer 1 — the combinatorial corpus (v2 §3) and the shared-world differential
// ---------------------------------------------------------------------------

/// Cases the generator produces — EVERY family, which is what the manifest
/// declares membership over. Read from the generator, not hand-copied, so the
/// harness cannot pin a different corpus size than the manifest declares.
///
/// **342 since 2026-08-11** (was 206): families R (code-pinned reject pairs) and
/// E (10 emit-shape property cases) joined the manifest. **441 since the
/// `dict_composite_key` defect** (+9 = 1 defect × 3 positions × 3 import shapes),
/// the `[E2008]` unsupported-`Dict`-key rejection.
///
/// **481 since the Family-S shape close** (+40), and both halves are Family S:
///
/// * **+15** — the `dict_key_crossing` stratum: 5 key types × 3 access shapes.
///   #174 reached a release WITH Family S already asserting `Sky.Core.Dict` at
///   five edge classes, because the battery crossed neither the key TYPE nor
///   the polymorphic-helper ACCESS shape against the ITERATION operations. It
///   asserted `String` keys, which are the one type that always worked.
/// * **+25** — five surfaces the ledger listed as dark-but-assertable
///   (`Sky.Core.Bytes`, `Sky.Core.Jwt`, `Std.Codec`, `Std.Markdown`,
///   `Std.Compression`) × their five edge classes.
///
/// **487 since the Sky.Core.Tuple Family-S surface** (+2, the module's nominal
/// and boundary edge classes; it landed dark in v0.27 and the dark-module
/// ratchet refused it).
///
/// **505 since the v0.27.0 crypto and QR surfaces** (+18: `sign` 3, `kx` 2,
/// `kdf` 4, `noise` 2, `cpace` 2, `qr` 5 edge classes). The six modules land
/// covered, so the dark-module count stays at its ceiling.
///
/// **510 since the v0.27.0 process and watch surfaces** (+5: `process` 3 —
/// nominal, boundary, failure — and `watch` 2 — nominal, failure).
/// `Sky.Core.Process` (dark until now) and the new `Std.Watch` land covered.
///
/// **519 since the v0.27.0 canvas and terminal surfaces** (+9: `canvas` 4 —
/// nominal, empty, boundary, unicode — and `terminal` 5 edge classes). The new
/// `Std.Ui.Canvas` and `Std.Ui.Terminal` land covered, so the dark-module
/// count stays at its ceiling.
///
/// **614 since the v0.27.0 round-3 language strata** (+95, Family L:
/// `as_pattern_nesting` 24, `task_slot` 32, `let_polymorphism` 24,
/// `qualified_field` 15). Each pins a downstream reproduction as its
/// coordinate; see `corpus/lang_shapes.rs`.
///
/// **616 since the v0.27.0 Std.Sync surface** (+2: `sync` nominal and
/// failure). The new `Std.Sync` lands covered, so the dark-module count stays
/// at its ceiling.
///
/// **676 since the v0.27.7 `adt_equality` stratum** (+60, Family L: 6 pairs of
/// constructor values x 5 carriers x 2 union representations). `==` and `/=`
/// on two different constructors of a sealed type answered as if they were
/// equal; see `corpus/lang_shapes.rs` `adt_equality`.
///
/// **678 since v0.28.0** (+2, Family S: the `ailocal` surface, nominal and
/// failure edges, for `Std.Ai.Local`; see `corpus/stdlib.rs`
/// `ailocal_battery`).
///
/// **682 since v0.28.0 phase 1 part B** (+4, Family S: the `aifailure` and
/// `aieval` surfaces, nominal and failure edges each, for `Std.Ai.Failure` and
/// `Std.Ai.Eval`).
///
/// **685 since v0.28.0 phase 2 part B** (+3, Family S: the `aistore` surface,
/// nominal and failure edges, and the `airegistry` surface, nominal edge, for
/// `Std.Ai.Store` and `Std.Ai.Registry`).
///
/// **688 since v0.28.0 phase 2 part A** (+6, Family S: the `aiscrub`,
/// `aidataset` and `aisynthetic` surfaces, nominal and failure edges each, for
/// `Std.Ai.Dataset.Scrub`, `Std.Ai.Dataset` and `Std.Ai.Dataset.Synthetic`).
///
/// **691 since the merge of the two v0.28.0 phase 2 parts** (measured by
/// `xtask corpus` on the merged tree: the part B and part A surfaces together).
///
/// **693 since v0.28.0 phase 2 part C** (+2, the `aipipeline` surface,
/// nominal and failure, measured by the `corpus-manifest` gate).
/// **695 at the merge of v0.28.0 phase 3** (+2, Family S: the `aitrain`
/// surface, nominal and failure, for `Std.Ai.Train`), measured by the
/// `corpus-manifest` gate.
/// **697 in v0.28.0 phase 5** (+2, Family S: the `aidevice` surface, nominal
/// and failure, for `Std.Ai.Device`), measured by the generator
/// (`corpus_count_sync`) and `xtask corpus --emit-manifest`.
/// **700 at the merge of v0.28.0 phases 4 and 5** (+3, Family S: the
/// `aiserve` surface, nominal, and the `aigooglecloud` surface, nominal and
/// failure), measured by `xtask corpus --emit-manifest` and the
/// `corpus-manifest` gate.
///
/// **680 since the v0.27.10 `alias_ctor_collision` stratum** (+4, Family L:
/// 2 `alias_names` x 2 `ctor_use`). Two modules that each declare `type alias
/// Reply` built each other's record; see `corpus/gen.rs`.
///
/// **704 at the merge of v0.27.10 into the v0.28.0 line** (700 + the 4
/// `alias_ctor_collision` cases).
///
/// **712 since the v0.27.14 `lambda_record_param` stratum** (+32, Family L:
/// 2 `anon_role` x 2 `acc_pos` x 2 `step_site` x 2 `anon_depth` x 2
/// `list_import`). A fold's
/// anonymous-record accumulator was narrowed to the element's named record;
/// see `corpus/lang_shapes.rs`.
///
/// **744 since the v0.27.16 `generic_alias_slot` stratum** (+32, Family L:
/// 8 `ga_slot` x 2 `ga_params` x 2 `ga_site`). A generic record-alias
/// constructor's erased Go return reached a `Just` / `Ok` / `Err` payload
/// unnarrowed; see `corpus/lang_shapes.rs`.
///
/// **768 at the merge of v0.27.17 into the v0.28.0 line** (744 + the 24
/// v0.28.0 Std.Ai surface cases).
///
/// **804 since the v0.29.0 `let_mutual_recursion` stratum** (+36, Family L:
/// 3 `letrec_group` x 3 `letrec_dep` x 4 `letrec_site`). Two local functions
/// of one `let` that call each other failed `go build`; see
/// `corpus/lang_shapes.rs`.
///
/// **809 since the v0.29.0 Sky.Core.Array Family-S surface** (+5: its
/// nominal, empty, boundary, unicode and failure cases).
///
/// **818 since the v0.29.0 `value_cycle` defect of Family R** (+9: 3
/// `rposition` x 3 `rimport`, each a rejection `[E1018]` with its twin).
///
/// **827 since the v0.29.0 `regex_invalid_literal` defect of Family R** (+9,
/// each a rejection `[E2014]` with its twin).
///
/// **837 since the v0.29.0 Std.Xml and Std.Zip Family-S surfaces** (+10:
/// the nominal, empty, boundary, unicode and failure cases of each).
///
/// **842 since the v0.29.0 Std.Office Family-S surface** (+5: the nominal,
/// empty, boundary, unicode and failure cases of `office`).
///
/// **844 since the v0.29.0 Std.Image.Canvas Family-S surface** (+2: the
/// nominal and failure cases of `imagecanvas`).
///
/// **892 since the v0.29.6 `generic_fn_record_slot` stratum** (+48, Family L:
/// 8 `gfr_slot` x 3 `gfr_site` x 2 `gfr_annot`). A record literal of
/// functions in `Just` / `Ok` / `Err` inside a record update failed `go
/// build`; see `corpus/lang_shapes.rs`.
///
/// **894 since the v0.30.0 `deadline` Family-S surface** (+2: the nominal
/// and failure cases of `Task.timeout` / `Task.remaining`).
///
/// **896 since the v0.30.0 `breaker` Family-S surface** (+2: the nominal
/// and failure cases of `Std.Breaker`).
///
/// **898 since the v0.31.0 `i18n` Family-S surface** (+2: the nominal and
/// failure cases of `Std.I18n` / `Std.I18n.Format`).
///
/// **1048 since v0.32.0 bind lines** (+150): the `let_bind` stratum (+96,
/// Family L: 4 `lb_monad` x 4 `lb_pattern` x 3 `lb_position` x 2 `lb_annot`)
/// and six Family-R bind-line defects (+54: `bind_outside_let` `[E0001]`,
/// `bind_split_scope` `[E1001]`, `bind_needs_type` `[E2015]`,
/// `bind_no_andthen` `[E2016]`, `bind_refutable_pattern` `[E3001]`,
/// `bind_mixed_types` `[E2001]`, each x 3 `rposition` x 3 `rimport`).
///
/// **1050 since the v0.33.0 `hybrid` Family-S surface** (+2: the nominal
/// and failure cases of `Std.Crypto.Kx.Hybrid`, the X-Wing KEM).
///
/// **1075 since the v0.34.4 `let_tail_loop` stratum** (+16, Family L:
/// 4 `ltl_site` x 2 `ltl_capture` x 2 `ltl_annot`). A `let`-bound tail loop
/// of 10000000 steps ended in RecursionLimit; see `corpus/lang_shapes.rs`.
/// **1077 since v0.35.6** (+2, Family S: the `origin` surface, its
/// `nominal` and `empty` edges; `corpus/stdlib.rs` `origin_battery`).
pub const CORPUS_EXPECTED: u64 = 1077;
/// The subset that is BUILT AND RUN. Split from [`CORPUS_EXPECTED`] when R and E
/// landed: the `corpus` gate runs only the behavioural cases (an ill-typed
/// family-R program has no binary to run, and a family-E verdict is a property of
/// the emitted Go), so pinning the full count there would have made the gate's
/// declared assertion count a number it never reaches.
///
/// Since 2026-10-14 the behavioural cases run in four shard gates (`corpus-1` …
/// `corpus-4`); each declares [`corpus_shard_expected`], derived from this
/// const, and the four sum to it. The history below names the unsharded
/// `corpus` gate that measured each number.
///
/// **470 since the v0.27.0 Std.Sync Family-S surface** (+2, both built and
/// run; the same +2 as `CORPUS_EXPECTED`).
///
/// **468 since the v0.27.0 round-3 language strata** (+95, every one built
/// and run; the same +95 as `CORPUS_EXPECTED`).
///
/// **373 since the v0.27.0 canvas and terminal Family-S surfaces** (+9, every
/// one built and run; the same +9 as `CORPUS_EXPECTED`).
///
/// **364 since the v0.27.0 process and watch Family-S surfaces** (+5, every
/// one built and run; the same +5 as `CORPUS_EXPECTED`).
///
/// **359 since the v0.27.0 crypto and QR Family-S surfaces** (+18, every one
/// built and run; the same +18 as `CORPUS_EXPECTED`).
///
/// **341 since the Sky.Core.Tuple Family-S surface** (+2: its nominal and
/// boundary cases, both built and run; 339 before, after `Std.Image`).
///
/// **337 since the Sky.Core.Secret Family-S surface** (was 335 since the
/// Family-S shape close, itself up from 296): the two `stdlib_edge/*-secret`
/// cases each carry a generator-constructed value, so both are built and run.
/// The count is enforced ONLY by the T2 `corpus` gate, which runs in the
/// nightly and (as of this cycle) the release gate — never in the per-commit
/// T1 tier — so a behavioural-case addition that forgets this const surfaces a
/// tier late. Both `CORPUS_EXPECTED` (all cases) and this (the built-and-run
/// subset) move by the same +2 when a behavioural case lands.
///
/// **530 since the v0.27.7 `adt_equality` stratum** (+60, all built and run;
/// the same +60 as `CORPUS_EXPECTED`).
///
/// **532 since v0.28.0** (+2, the `ailocal` stdlib surface, both built and
/// run).
///
/// **536 since v0.28.0 phase 1 part B** (+4, the `aifailure` and `aieval`
/// stdlib surfaces, all built and run).
///
/// **539 since v0.28.0 phase 2 part B** (+3, the `aistore` and `airegistry`
/// stdlib surfaces, all built and run).
///
/// **542 since v0.28.0 phase 2 part A** (+6, the `aiscrub`, `aidataset` and
/// `aisynthetic` stdlib surfaces, all built and run).
///
/// **545 since the merge of the two v0.28.0 phase 2 parts** (measured by
/// `xtask corpus` on the merged tree: both sets of surfaces, built and run).
///
/// **547 since v0.28.0 phase 2 part C** (+2, the `aipipeline` surface, built
/// and run; measured by the `corpus` gate).
///
/// **549 at the merge of v0.28.0 phase 3** (+2, the `aitrain` surface, built
/// and run; measured by the `corpus` gate).
///
/// **551 in v0.28.0 phase 5** (+2, the `aidevice` surface, built and run;
/// measured by the generator, `corpus_count_sync`).
///
/// **554 at the merge of v0.28.0 phases 4 and 5** (+3, the `aiserve` and
/// `aigooglecloud` surfaces, built and run; phase 4's `xtask corpus --run`
/// built and ran all of them green).
///
/// **534 since the v0.27.10 `alias_ctor_collision` stratum** (+4, all built
/// and run; the same +4 as `CORPUS_EXPECTED`).
///
/// **558 at the merge of v0.27.10 into the v0.28.0 line** (554 + 4).
///
/// **566 since the v0.27.14 `lambda_record_param` stratum** (+32, all built
/// and run; the same +32 as `CORPUS_EXPECTED`).
///
/// **598 since the v0.27.16 `generic_alias_slot` stratum** (+32, all built
/// and run; the same +32 as `CORPUS_EXPECTED`).
///
/// **622 at the merge of v0.27.17 into the v0.28.0 line** (598 + the 24
/// v0.28.0 Std.Ai surface cases).
///
/// **658 since the v0.29.0 `let_mutual_recursion` stratum** (+36, all built
/// and run; the same +36 as `CORPUS_EXPECTED`).
///
/// **663 since the v0.29.0 Sky.Core.Array Family-S surface** (+5, every one
/// built and run; the same +5 as `CORPUS_EXPECTED`).
///
/// **673 since the v0.29.0 Std.Xml and Std.Zip Family-S surfaces** (+10,
/// every one built and run; the same +10 as `CORPUS_EXPECTED`).
///
/// **678 since the v0.29.0 Std.Office Family-S surface** (+5, every one
/// built and run; the same +5 as `CORPUS_EXPECTED`).
///
/// **680 since the v0.29.0 Std.Image.Canvas Family-S surface** (+2, both
/// built and run; the same +2 as `CORPUS_EXPECTED`).
///
/// **728 since the v0.29.6 `generic_fn_record_slot` stratum** (+48, every one
/// built and run; the same +48 as `CORPUS_EXPECTED`).
///
/// **730 since the v0.30.0 `deadline` Family-S surface** (+2, both built
/// and run; the same +2 as `CORPUS_EXPECTED`).
///
/// **732 since the v0.30.0 `breaker` Family-S surface** (+2, both built
/// and run).
///
/// **734 since the v0.31.0 `i18n` Family-S surface** (+2, both built and
/// run).
///
/// **830 since the v0.32.0 `let_bind` stratum** (+96, every one built and
/// run; the same +96 as `CORPUS_EXPECTED`).
///
/// **832 since the v0.33.0 `hybrid` Family-S surface** (+2, both built and
/// run).
///
/// **857 since the v0.34.4 `let_tail_loop` stratum** (+16, every one built
/// and run; the same +16 as `CORPUS_EXPECTED`).
/// **859 since v0.35.6** (+2, the `origin` surface of Family S, built and
/// run; the same +2 as `CORPUS_EXPECTED`).
pub const CORPUS_BEHAVIOURAL_EXPECTED: u64 = 859;
/// Family R: 135 cases × 2 checks (the rejection carries its declared code; the
/// twin compiles). Both are counted because both can fail independently — a
/// rejection for the wrong reason and a broken twin are different defects.
///
/// **270 since the `dict_composite_key` defect** (was 252 / 126 cases): the
/// `[E2008]` unsupported-`Dict`-key rejection, crossed with the position and
/// import axes.
///
/// **288 since the v0.29.0 `value_cycle` defect** (144 cases): two values
/// defined in terms of each other, `[E1018]`.
///
/// **306 since the v0.29.0 `regex_invalid_literal` defect** (153 cases): a
/// literal `Regex.fromString` pattern that is not RE2, `[E2014]`.
///
/// **414 since the v0.32.0 bind-line defects** (207 cases): six defects of
/// bind lines in `let` (`[E0001]`, `[E1001]`, `[E2015]`, `[E2016]`, `[E3001]`,
/// `[E2001]`), each crossed with the position and import axes.
pub const CORPUS_REJECT_EXPECTED: u64 = 414;
/// Family E: one assertion per asserted property across the 10 cases. Measured:
/// **46** (the two struct-shape properties only apply to the named-alias arm).
pub const CORPUS_EMIT_SHAPE_EXPECTED: u64 = 46;
/// The isolation gate's sample size (v2 §3.2).
pub const CORPUS_ISOLATION_EXPECTED: u64 = 24;
/// The witness gate's shard size (v2 §4.4).
pub const CORPUS_WITNESS_EXPECTED: u64 = 16;
/// Items the shared-world differential compares: the reject + infer corpora.
///
/// **122 since 2026-08-11** (was 121): `unknown_module_aliased_import.sky` joined
/// the reject corpus as the checked-in regression for the aliased-unknown-module
/// soundness hole (see its header). The count is the two corpora summed, so a
/// reject-corpus addition moves it — as `dict_composite_key.sky` (the `[E2008]`
/// unsupported-`Dict`-key rejection) did at **125**.
///
/// **126 since 2026-08-12**: `ambiguous_type_name.sky` joined the reject corpus
/// with the type-namespace half of `[E1012]`. That commit bumped
/// `ty::reject_corpus::EXPECTED_CORPUS_FILES` but not this constant, so the
/// `shared-world` gate has been reporting `126/125` — the gate itself PASSES
/// (126 items, identical verdicts); only the harness census was behind. 68
/// reject-corpus files + 58 `examples/` directories = 126.
/// **127 since 2026-08-22**: `examples/60-spa-todos` (the Sky.Spa example) added
/// one `examples/` directory → 59 dirs + 68 reject = 127; verdicts identical.
/// **131 since 2026-08-24**: the v0.22.0 Sky.Spa release added examples
/// `61-app-kanban`, `62-app-notes`, `63-app-chat`, `64-app-native` → 63 dirs +
/// 68 reject = 131; verdicts still identical (shared + one full-rebuild fallback).
/// **138 since 2026-09-06**: the three `kernel_member_unknown_{live,jobs,tui}.sky`
/// reject fixtures added for the item-2 closure grew the reject corpus, plus new
/// `examples/` directories landed on the branch → 138 items total; all verdicts
/// still identical (137 shared, one full-rebuild fallback). This is a tier-only
/// exact-count ratchet — it drifted undetected because only the release/T1
/// harness checks the count; see the per-PR-ratchet work (v1 release hardening).
pub const SHARED_WORLD_EXPECTED: u64 = 223; // 223 in v0.35.7, measured by the `shared-world` gate (rust-ci config-gates-2, 223 items, identical verdicts): +5 reject files under ty/tests/reject/corpus (let_duplicate_name, let_duplicate_name_bind_then_define, let_duplicate_name_destructure, let_duplicate_name_function [E1002], let_destructure_binds_a_name_twice [E1003], #563); 218 in v0.35.0: +2 reject files under ty/tests/reject/corpus (order_int_comparator [E2001], an Int comparator to List.sortWith; higher_kinded_annotation [E1019]); 216 in v0.33.0, measured by the `shared-world` gate (216 items, identical verdicts): +3 reject files under ty/tests/reject/corpus (eq_secret_map2_helper, eq_secret_partial_helper, eq_secret_local_helper_value; E2018 through a comparing function passed as a value); 213 in v0.33.0, measured by the `shared-world` gate (release run 47505707448, gate-t1-1, 213 items, identical verdicts): +5 reject files under ty/tests/reject/corpus (eq_secret_in_union, eq_secret_list_member, eq_secret_record_helper, eq_secret_tuple_pipeline, ord_secret_sort; E2018 through a custom type, 46ba38ddf); 208 in v0.33.0, measured by the `shared-world` gate on 2026-12-04: +11 reject files under ty/tests/reject/corpus (case_budget, case_cons_only, case_msg_page_pair, case_nested_ctor, case_record_nested, case_tuple_missing, eq_on_function, eq_on_secret, topic_computed_string, unknown_pattern_ctor_case_arm, unknown_pattern_ctor_lambda); 197 in v0.32.0, measured by the `shared-world` gate (release run 45943970807): +5 reject files db_decoder_is_not_a_json_decoder.sky ([E2001], Std.Db.Decode has its own Decoder), refutable_function_param.sky, refutable_lambda_param.sky, refutable_let_destructure.sky, refutable_let_function_param.sky ([E3001], a binder pattern must match every value); 192 in v0.31.0, measured by the `shared-world` gate: +1 dir examples/78-i18n-booking; 191 in v0.30.0, measured by the `shared-world` gate: +5 reject files routed_page_routeless_on_navigate_record.sky, routed_page_routeless_on_navigate_int.sky, routed_page_routeless_on_navigate_string.sky, routed_page_raw_live_on_navigate.sky, routed_page_raw_spa_on_navigate.sky ([E2001], the `withOnNavigate` page has the model's page type); 186 in v0.30.0, measured by the `shared-world` gate: +4 reject files routed_page_custom_type_helper.sky, routed_page_custom_type_helper_unannotated.sky, routed_page_custom_type_record_field.sky, routed_page_served_by_generic_helper.sky ([E2001], the check at the served app); 182 in v0.30.0, measured by the `shared-world` gate: +5 reject files routed_page_let_local_helper.sky, routed_page_let_lambda_helper.sky, routed_page_let_alias_of_helper.sky, routed_page_let_record_helper.sky, routed_page_nested_let_helper.sky ([E2001], a routing helper bound in a let); 177 in v0.30.0, measured by the `shared-world` gate: +6 reject files routed_page_not_model_page_type.sky, routed_page_through_generic_helper.sky, routed_page_raw_generic_helper.sky, routed_page_raw_live.sky, routed_page_raw_spa_routes.sky, routed_page_raw_spa_not_found.sky ([E2001], a routed page has the model's page type); 171 in v0.30.0, measured by the `shared-world` gate: +1 reject file undefined_type_in_record_alias.sky; 170: +1 reject file ui_html_takes_html.sky ([E2001], `Ui.html` takes an `Html msg`, v0.29.11); 169: +1 dir examples/77-demo-expenses; 168 in v0.29.0 repo tidy: -2 dirs examples/simple and examples/test_pkg (removed);  170 in v0.29.0 batch C: +4 reject files value_cycle_top_level.sky, value_cycle_in_let.sky ([E1018]), regex_invalid_literal.sky ([E2014]), regex_pattern_string_form.sky ([E2001]); 166 at the merge of v0.27.18 into the v0.28.0 branch: 164 + 2 reject files constructor_clash_expression.sky + constructor_clash_pattern.sky ([E1017]); measured 164 by the `shared-world` gate at the merge of v0.28.0 phases 4 and 5: +1 dir examples/74-ai-cloud; measured 163 by the `shared-world` gate in v0.28.0 phase 5: +1 dir examples/75-ai-everywhere; measured 162 by the `shared-world` gate at the merge of v0.28.0 phase 3: +1 dir examples/73-ai-train; measured 161 by the `shared-world` gate in v0.28.0 phase 2 part C: +1 dir examples/72-ai-support-desk, +1 reject file ai_eval_passed_is_opaque.sky; measured 159 by the `shared-world` gate at the merge of the two v0.28.0 phase 2 parts (156 + the 3 dataset examples); +3 dirs: examples/68-ai-dataset, 69-ai-scrub, 70-ai-synthetic (v0.28.0 phase 2 part A); +1 dir: examples/71-ai-registry (Std.Ai.Registry, v0.28.0 phase 2 part B, renumbered from 68 at the merge); +5 reject files: value_restriction_*.sky (S3a), bounds_*.sky (S3b), pattern_ctor_too_many_args.sky (S3d) — v0.27.0 final batch; +1 reject file: ffi_kernel_through_another_qualifier.sky (`Webview.kernel` is [E1011], v0.27.0 judge round 2); +1 reject file: ffi_go_type_is_not_an_app_type.sky (a Go FFI type keeps its identity, v0.27.0 round 5); +1 reject file: let_application_not_generalised.sky (the let-generalisation value restriction, v0.27.0 round 3); +1 dir: examples/65-metadata-service (v1 B5); +1 dir: examples/66-slack-agent (Std.Ai capstone); +1 dir: examples/67-durable-counter (App.withDurable demo); +1 reject file: unknown_operator_bang_equals.sky ([E1014], v0.25.17); +1 reject file: dangling_export_value.sky ([E1015], v0.25.19); +4 reject files: ffi_result_*.sky + ffi_sky_ffi_call_is_stdlib_only.sky (v0.27.0 FFI Result enforcement)

/// The corpus manifest is the ONLY membership authority (v2 §3.1). This gate
/// fails when the generator and the checked-in manifest disagree, so a generator
/// edit that silently adds, drops, or reclassifies a case is a failing build
/// rather than a quiet change in what "100 % covered" means.
///
/// In-process and instant — no `sky` binary needed.
pub fn corpus_manifest(ctx: &GateCtx) -> GateOutcome {
    let cases = crate::corpus::all_cases();
    let n = cases.len() as u64;
    let code = crate::corpus::manifest::check(&ctx.repo_root);
    GateOutcome::new(
        code == 0,
        n,
        if code == 0 {
            format!("{n} cases; generator and corpus/manifest.toml agree")
        } else {
            format!("{n} cases; generator and corpus/manifest.toml DISAGREE")
        },
    )
}

/// How many shard gates run the behavioural corpus (`corpus-1` …).
pub const CORPUS_SHARDS: usize = crate::corpus::SHARDS;

/// The EXACT assertion count of corpus shard gate `corpus-{k+1}`: the number of
/// behavioural cases whose index is `k` mod [`CORPUS_SHARDS`]. Derived from
/// [`CORPUS_BEHAVIOURAL_EXPECTED`], which `corpus_count_sync` pins to the
/// generator, so a case added without moving that const fails per-commit, and
/// a shard that silently drops a case reports fewer assertions than this.
pub const fn corpus_shard_expected(k: usize) -> u64 {
    crate::corpus::shard_len(CORPUS_BEHAVIOURAL_EXPECTED as usize, k, CORPUS_SHARDS) as u64
}

/// One shard of the Layer-1 behavioural corpus: every case in slice `k` of
/// [`CORPUS_SHARDS`] built, run, and its value compared against the one the
/// GENERATOR constructed (v2 §4.4 class V). The four shard gates together run
/// every behavioural case exactly once.
///
/// The assertion count is the number of cases that produced a verdict, never
/// the size of the slice the generator declares: a run that loses a case
/// reports fewer than the gate's exact expected count, and the harness fails
/// it.
///
/// Blocked cases (known product defects) still run and still count as
/// assertions; they never contribute PASS and they fail the gate once their
/// expiry passes.
fn corpus_shard(ctx: &GateCtx, k: usize) -> GateOutcome {
    let (code, ran) = crate::corpus::runner::run_shard(&ctx.repo_root, k, CORPUS_SHARDS);
    GateOutcome::new(
        code == 0,
        ran as u64,
        format!(
            "shard {k}/{CORPUS_SHARDS}: {ran} generated case(s) built and run; values \
             compared against the generator's own"
        ),
    )
}

/// Corpus shard 0 of 4 (`corpus-1`).
pub fn corpus_1(ctx: &GateCtx) -> GateOutcome {
    corpus_shard(ctx, 0)
}

/// Corpus shard 1 of 4 (`corpus-2`).
pub fn corpus_2(ctx: &GateCtx) -> GateOutcome {
    corpus_shard(ctx, 1)
}

/// Corpus shard 2 of 4 (`corpus-3`).
pub fn corpus_3(ctx: &GateCtx) -> GateOutcome {
    corpus_shard(ctx, 2)
}

/// Corpus shard 3 of 4 (`corpus-4`).
pub fn corpus_4(ctx: &GateCtx) -> GateOutcome {
    corpus_shard(ctx, 3)
}

/// v2 §3.1 family R — the reject matrix.
///
/// Two assertions per case and BOTH are counted: the rejection must carry the
/// generator's declared diagnostic code, and the paired twin must compile. A
/// gate that counted only the first would go green against a checker that
/// rejects every program, which is the precise state the twin exists to exclude.
///
/// In-process (`ty::check_modules`) — no `sky` binary, no `go build`.
pub fn corpus_reject(ctx: &GateCtx) -> GateOutcome {
    let rows = match crate::corpus::reject_matrix::evaluate(&ctx.repo_root) {
        Ok(r) => r,
        Err(msg) => return GateOutcome::new(false, 0, msg),
    };
    let assertions = rows.len() as u64 * 2;
    let bad: Vec<&str> = rows
        .iter()
        .filter(|r| !r.ok())
        .map(|r| r.id.as_str())
        .collect();
    if bad.is_empty() {
        GateOutcome::new(
            true,
            assertions,
            format!(
                "{} reject case(s): each rejected by its declared diagnostic code, \
                 each paired twin accepted",
                rows.len()
            ),
        )
    } else {
        GateOutcome::new(
            false,
            assertions,
            format!(
                "{} of {} reject pair(s) failed (accepted-when-it-should-reject, wrong \
                 diagnostic code, or a rejected twin): {}",
                bad.len(),
                rows.len(),
                preview(&bad)
            ),
        )
    }
}

/// v2 §3.1 family E — emit-shape properties of the generated Go, no `go build`.
pub fn corpus_emit_shape(ctx: &GateCtx) -> GateOutcome {
    let code = crate::corpus::emit_shape::run(&ctx.repo_root);
    let n: u64 = crate::corpus::emit_shape::all()
        .iter()
        .map(|c| c.emit_properties.len() as u64)
        .sum();
    GateOutcome::new(
        code == 0,
        n,
        format!("{n} emit-shape properties asserted over the generated Go"),
    )
}

/// v2 §3.2 — a sampled case must give the SAME verdict alone, in a batch, and in
/// a shuffled batch. The only mechanism that notices when a new family starts
/// depending on whole-compilation state.
pub fn corpus_isolation(ctx: &GateCtx) -> GateOutcome {
    let code = crate::corpus::isolation::run(&ctx.repo_root);
    GateOutcome::new(
        code == 0,
        CORPUS_ISOLATION_EXPECTED,
        "sampled cases: identical verdicts alone / in-batch / shuffled".to_string(),
    )
}

/// v2 §4.4 — each case must emit DIFFERENT Go from its axis-neutralised twin.
/// A case that does not witness its axis does not cover it.
pub fn corpus_witness(ctx: &GateCtx) -> GateOutcome {
    let code = crate::corpus::witness::run(&ctx.repo_root);
    GateOutcome::new(
        code == 0,
        CORPUS_WITNESS_EXPECTED,
        "sharded cases each emit different Go from their axis-neutralised twin".to_string(),
    )
}

/// The shared-world differential (v2 §11-U1).
///
/// Phase 3 deliberately left this unregistered so as not to change the five-gate
/// set that phase was verified against. Registering it is a Phase 4 step: the
/// incremental world is now load-bearing for the corpus, so the proof that it
/// produces identical verdicts to the whole-program path belongs in the gate
/// set rather than in a doc.
pub fn shared_world(ctx: &GateCtx) -> GateOutcome {
    match crate::shared_world_gate::compare(&ctx.repo_root, false) {
        Err(e) => GateOutcome::new(false, 0, e),
        Ok(r) => {
            let n = r.compared as u64;
            if r.diverged.is_empty() {
                GateOutcome::new(
                    true,
                    n,
                    format!(
                        "{n} items, identical verdicts (counts, diagnostics, inferred types); \
                         {} shared, {} full-rebuild fallback(s)",
                        r.n_shared,
                        r.fallbacks.len()
                    ),
                )
            } else {
                GateOutcome::new(
                    false,
                    n,
                    format!("{} of {n} item(s) diverge: {}", r.diverged.len(), {
                        let v: Vec<&str> = r.diverged.iter().map(|s| s.as_str()).collect();
                        preview(&v)
                    }),
                )
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Layer 2 — real-world projects (v2 §6)
// ---------------------------------------------------------------------------

/// Member F: `sky-bundled/console` + `sky-bundled/doc` + `sky-bundled/ai`
/// (v0.28.0, the program behind `sky ai`) + `sky-bundled/ai-train` (v0.28.0
/// phase 3, the program behind the training verbs of `sky ai`).
///
/// Two assertions per project — the build's exit status, and the artifact it
/// was supposed to leave behind. The artifact half is not redundant: a builder
/// that exits 0 having emitted nothing is exactly the shape of the "could never
/// pass on a clean checkout" defect, inverted.
///
/// 6 -> 8: measured by the `apps-bundled` gate in v0.28.0 phase 3, which
/// adds `sky-bundled/ai-train` (its build and its binary).
pub const APPS_BUNDLED_EXPECTED: u64 = 8;

/// The single largest Sky application the project ships, gated by nothing.
///
/// `sky-bundled/console` is 5,746 lines across 11 modules, statically linked
/// into every binary the compiler emits; `sky-bundled/doc` backs `sky doc
/// --serve`. Neither is under `examples/`, so neither is in any corpus, and
/// `grep -rn 'regenerate-console\|console_app' .github/` returns nothing.
///
/// Registering this gate immediately found that the console **did not compile**:
/// `ef826e73` added `logoutUrl` to the shared `Model` in `State.sky` and updated
/// `Main.sky` but not `MainTui.sky`, which constructs the same record. It had
/// been broken since 2026-07-31 (fixed in the commit that added this gate).
pub fn apps_bundled(ctx: &GateCtx) -> GateOutcome {
    use super::layer2;

    let projects = [
        "sky-bundled/console",
        "sky-bundled/doc",
        "sky-bundled/ai",
        "sky-bundled/ai-train",
    ];
    let mut assertions = 0u64;
    let mut failures: Vec<String> = Vec::new();
    let mut timings: Vec<String> = Vec::new();

    for p in projects {
        let r = match layer2::clean_build(&ctx.repo_root, p) {
            Ok(r) => r,
            // No compiler, or not a project: nothing was asserted. Reporting 0
            // assertions is what makes this a FAIL rather than a quiet pass.
            Err(e) => return GateOutcome::new(false, assertions, e),
        };

        assertions += 1;
        if !r.ok {
            failures.push(format!(
                "{p}: `sky build` failed:\n{}",
                layer2::tail(&r.log, 12)
            ));
        }

        assertions += 1;
        if !r.binary.is_file() {
            failures.push(format!("{p}: no artifact at {}", r.binary.display()));
        }

        timings.push(format!("{p} {:.1}s", r.elapsed_s));
    }

    if failures.is_empty() {
        GateOutcome::new(
            true,
            assertions,
            format!(
                "bundled Sky apps build from a wiped slate ({})",
                timings.join(", ")
            ),
        )
    } else {
        GateOutcome::new(false, assertions, failures.join(" | "))
    }
}

/// Member G: the CLI verbs, owned by `rust/crates/sky/tests/cli_verb_flow.rs`.
///
/// v2 §6 row G puts the verbs in flow tests rather than an app, so this gate
/// does not re-implement them — it runs them and pins their population. Two
/// independent properties, neither of which scrapes test output:
///
///   * the suite's **exit status** (libtest's own verdict), and
///   * the **number of `#[test]` functions** in the file, counted from source.
///
/// The second is what makes deletion visible. `cargo test` on a file whose tests
/// were removed exits 0 having run nothing, which is the same shape as the
/// `0/0 … GATE: PASS` defect.
/// 10 -> 11: v0.27.0 phase 6B adds the `sky package` verb and its refusal test
/// (`package_refuses_a_release_it_cannot_ship`).
///
/// 11 -> 12: `config_migrate_checks_and_previews_without_writing`. The coverage
/// ledger used to credit `cli.migrate` (`sky config migrate`) from any quoted
/// `"migrate"` token in a flow file (`sky db migrate` calls); it now counts
/// only real invocations, so the verb got a real test.
///
/// 12 -> 13: v0.27.0 adds `sky package --upload testflight` and its refusal
/// test (`package_upload_refuses_before_any_network_call`); the upload itself
/// is proven with a fake `xcrun` in `native_shell_flow.rs`.
pub const CLI_VERBS_EXPECTED: u64 = 14; // +1 v0.27.0 final batch (S4)

pub fn cli_verbs(ctx: &GateCtx) -> GateOutcome {
    let suite = ctx.repo_root.join("rust/crates/sky/tests/cli_verb_flow.rs");
    let Ok(src) = std::fs::read_to_string(&suite) else {
        return GateOutcome::new(false, 0, format!("cannot read {}", suite.display()));
    };
    let n = src
        .lines()
        .filter(|l| l.trim_start().starts_with("#[test]"))
        .count() as u64;

    if n != CLI_VERBS_EXPECTED {
        return GateOutcome::new(
            false,
            n,
            format!(
                "expected EXACTLY {CLI_VERBS_EXPECTED} CLI-verb tests, found {n}. \
                 If a verb test was deliberately added or removed, update \
                 CLI_VERBS_EXPECTED in harness/bodies.rs in the same commit."
            ),
        );
    }

    // `CARGO_TARGET_DIR` is unset deliberately: inheriting a caller's target dir
    // has repeatedly produced cross-tree contamination on this repo.
    let out = Command::new("cargo")
        .args(["test", "-p", "sky", "--test", "cli_verb_flow"])
        .current_dir(ctx.repo_root.join("rust"))
        .env_remove("CARGO_TARGET_DIR")
        .stdin(std::process::Stdio::null())
        .output();

    match out {
        // A missing//unrunnable cargo is a FAIL, never a skip — "a gate that
        // cannot run has not passed".
        Err(e) => GateOutcome::new(false, 0, format!("could not run cargo test: {e}")),
        Ok(o) if o.status.success() => GateOutcome::new(
            true,
            n,
            format!("{n} CLI-verb flow tests green (toolchain-free assertions)"),
        ),
        Ok(o) => GateOutcome::new(
            false,
            n,
            format!(
                "cli_verb_flow suite failed (exit {:?}):\n{}",
                o.status.code(),
                super::layer2::tail(&String::from_utf8_lossy(&o.stdout), 25)
            ),
        ),
    }
}

/// Member D: Go FFI at 76k-symbol scale.
///
/// Three assertions: the dependency fetch, the build, and the artifact.
pub const APPS_FFI_SCALE_EXPECTED: u64 = 3;

/// The FFI-at-scale member, run pre-release (T4).
///
/// Not new source. `examples/13-skyshop` **is** the 76k-symbol benchmark v2 §6
/// row D is specified as the successor to, and nothing else in the corpus
/// exercises the FFI *scale* path — `safePkgName` aliasing, the typed-FFI cache,
/// `sky-ffi-inspect`'s memory behaviour.
///
/// It is T4 because the tier assignment justifies itself when measured: the
/// project declares an external Sky package and **refuses to build** until
/// `sky install` has fetched it. Measured cold on the dev host: install 131 s,
/// build 105 s, a 144 MB binary. Network-dependent, cold-expensive work does not
/// belong on the per-push path.
pub fn apps_ffi_scale(ctx: &GateCtx) -> GateOutcome {
    use super::layer2;

    const PROJECT: &str = "examples/13-skyshop";
    let sky = match layer2::sky_binary(&ctx.repo_root) {
        Ok(s) => s,
        Err(e) => return GateOutcome::new(false, 0, e),
    };
    let dir = ctx.repo_root.join(PROJECT);
    let mut assertions = 0u64;

    // `sky install` fetches the external Sky package + Go modules. This is the
    // surface the member owns; a gate that skipped it would not be the
    // FFI-at-scale gate.
    assertions += 1;
    let install = Command::new(&sky)
        .arg("install")
        .current_dir(&dir)
        .stdin(std::process::Stdio::null())
        .output();
    match install {
        Err(e) => {
            return GateOutcome::new(
                false,
                assertions,
                format!("`sky install` failed to spawn: {e}"),
            )
        }
        Ok(o) if !o.status.success() => {
            return GateOutcome::new(
                false,
                assertions,
                format!(
                    "`sky install` failed in {PROJECT} (exit {:?}):\n{}",
                    o.status.code(),
                    layer2::tail(&String::from_utf8_lossy(&o.stderr), 12)
                ),
            )
        }
        Ok(_) => {}
    }

    let r = match layer2::clean_build_keep_deps(&ctx.repo_root, PROJECT) {
        Ok(r) => r,
        Err(e) => return GateOutcome::new(false, assertions, e),
    };

    assertions += 1;
    if !r.ok {
        return GateOutcome::new(
            false,
            assertions,
            format!(
                "{PROJECT}: `sky build` failed:\n{}",
                layer2::tail(&r.log, 15)
            ),
        );
    }

    assertions += 1;
    if !r.binary.is_file() {
        return GateOutcome::new(
            false,
            assertions,
            format!("{PROJECT}: no artifact at {}", r.binary.display()),
        );
    }

    GateOutcome::new(
        true,
        assertions,
        format!(
            "76k-symbol FFI project installed and built ({:.0}s)",
            r.elapsed_s
        ),
    )
}

/// Member B: Relay, the headless HTTP/SSE/WebSocket gateway.
///
/// Sixteen: build, artifact, no bind-position literal, readiness, `/health`
/// status, `/health` identity, unauthenticated 401, authenticated 200, first
/// request served, limiter engaged, CORS header, the default `/api/fetch`
/// served, a caller URL to a private address refused, a file in `imports/`
/// read, a path out of `imports/` refused, port released.
pub const APPS_RELAY_EXPECTED: u64 = 16;

/// Build Relay, run it on a harness-chosen port, and assert what it *did*.
///
/// Every assertion below is a verdict, not a liveness check. "No crash" would
/// pass while a rate limiter never engaged and an unauthenticated request was
/// served — which is the shape of the defect this tier exists to catch.
///
/// Readiness deliberately requires BOTH the app's own line and an accepting
/// socket: `Sky.Http.Server.listen` has no post-bind hook, so the line is
/// printed *before* the bind succeeds. A collision on the port prints the line
/// and then dies, so grepping the line alone would report a server that is not
/// there.
pub fn apps_relay(ctx: &GateCtx) -> GateOutcome {
    use super::layer2;
    use std::time::Duration;

    const PROJECT: &str = "apps/relay";
    let mut a = 0u64;
    let mut fail: Vec<String> = Vec::new();
    macro_rules! check {
        ($cond:expr, $($msg:tt)*) => {{
            a += 1;
            if !$cond { fail.push(format!($($msg)*)); }
        }};
    }

    // ---- build ----------------------------------------------------------
    let r = match layer2::clean_build(&ctx.repo_root, PROJECT) {
        Ok(r) => r,
        Err(e) => return GateOutcome::new(false, 0, e),
    };
    check!(r.ok, "`sky build` failed:\n{}", layer2::tail(&r.log, 12));
    check!(r.binary.is_file(), "no artifact at {}", r.binary.display());
    if !fail.is_empty() {
        return GateOutcome::new(false, a, fail.join(" | "));
    }

    // ---- source guard ---------------------------------------------------
    let literals = layer2::bind_position_port_literals(&ctx.repo_root, PROJECT);
    check!(
        literals.is_empty(),
        "bind-position port literal(s) in project source: {} — a member with a \
         hardcoded port cannot be scheduled concurrently",
        literals.join(", ")
    );

    // ---- run ------------------------------------------------------------
    let port = match layer2::free_port() {
        Ok(p) => p,
        Err(e) => return GateOutcome::new(false, a, e),
    };
    let dir = ctx.repo_root.join(PROJECT);
    let env = [
        ("RELAY_PORT", port.to_string()),
        (
            "SKY_AUTH_TOKEN_SECRET",
            "layer2-relay-gate-secret-least-32-bytes-long".to_string(),
        ),
    ];
    let mut srv = match layer2::Server::spawn(&r.binary, &dir, port, &env) {
        Ok(s) => s,
        Err(e) => return GateOutcome::new(false, a, e),
    };

    let ready = srv.wait_ready("relay: listening on", Duration::from_secs(30));
    check!(
        ready.is_ok(),
        "{}",
        ready.as_ref().err().cloned().unwrap_or_default()
    );
    if ready.is_err() {
        let _ = srv.shutdown();
        return GateOutcome::new(false, a, fail.join(" | "));
    }

    // ---- behaviour ------------------------------------------------------
    match layer2::get(port, "/health") {
        Err(e) => {
            a += 2;
            fail.push(format!("GET /health: {e}"));
        }
        Ok(resp) => {
            check!(
                resp.status == 200,
                "GET /health: expected 200, got {}",
                resp.status
            );
            check!(
                resp.body.contains("\"service\":\"relay\""),
                "GET /health: body does not identify the service: {}",
                resp.body.trim()
            );
        }
    }

    // Unauthenticated access must be REFUSED. A gate that only asserted "200 on
    // /health" would pass an app that served every protected route wide open.
    match layer2::get(port, "/api/me") {
        Err(e) => {
            a += 1;
            fail.push(format!("GET /api/me: {e}"));
        }
        Ok(resp) => check!(
            resp.status == 401,
            "GET /api/me without a token: expected 401, got {}",
            resp.status
        ),
    }

    // A token minted by the app must then be ACCEPTED — otherwise "401 always"
    // would satisfy the assertion above.
    let token = layer2::get(port, "/api/token?sub=gate").ok().and_then(|r| {
        let b = r.body;
        let i = b.find("\"token\":\"")? + 9;
        let rest = &b[i..];
        Some(rest[..rest.find('"')?].to_string())
    });
    match token {
        None => {
            a += 1;
            fail.push("could not mint a token via /api/token".to_string());
        }
        Some(t) => match layer2::http(
            port,
            "GET",
            "/api/me",
            &[("Authorization", &format!("Bearer {t}"))],
            None,
            Duration::from_secs(15),
        ) {
            Err(e) => {
                a += 1;
                fail.push(format!("GET /api/me with a token: {e}"));
            }
            Ok(resp) => check!(
                resp.status == 200,
                "GET /api/me with a freshly minted token: expected 200, got {}",
                resp.status
            ),
        },
    }

    // Rate limiting must actually ENGAGE. Asserted as "the first is served AND
    // some later one is refused", which is robust to the bucket refilling
    // mid-burst while still failing outright if the limiter is inert.
    let mut statuses = Vec::new();
    for _ in 0..12 {
        match layer2::get(port, "/api/limited") {
            Ok(r) => statuses.push(r.status),
            Err(e) => {
                statuses.push(0);
                let _ = e;
            }
        }
    }
    check!(
        statuses.first() == Some(&200),
        "first /api/limited request should be served, got {:?}",
        statuses.first()
    );
    check!(
        statuses.contains(&429),
        "rate limiter never engaged over 12 requests: {statuses:?}"
    );

    // CORS preflight — the non-variadic kernel-alias middleware shape.
    match layer2::http(
        port,
        "OPTIONS",
        "/health",
        &[("Origin", "https://example.com")],
        None,
        Duration::from_secs(15),
    ) {
        Err(e) => {
            a += 1;
            fail.push(format!("OPTIONS /health: {e}"));
        }
        Ok(resp) => check!(
            resp.header("access-control-allow-origin").is_some(),
            "CORS preflight carried no Access-Control-Allow-Origin (status {})",
            resp.status
        ),
    }

    // Outbound fetch (SSRF). The default target is the relay's own loopback
    // `/upstream` and must be served; a URL the CALLER names that points at a
    // private address must be refused (`Http.publicOnly`). Asserting only the
    // refusal would pass an app whose fetch is broken altogether.
    match layer2::get(port, "/api/fetch") {
        Ok(r) => check!(
            r.status == 200 && r.body.contains("relay-upstream"),
            "GET /api/fetch: expected 200 from /upstream, got {}: {}",
            r.status,
            r.body.trim()
        ),
        Err(e) => {
            a += 1;
            fail.push(format!("GET /api/fetch: {e}"));
        }
    }
    let private = format!("/api/fetch?url=http://127.0.0.1:{port}/upstream");
    match layer2::get(port, &private) {
        Ok(r) => check!(
            r.status == 502 && r.body.contains("PermissionDenied"),
            "GET {private}: a caller URL to a private address must be refused, got {}: {}",
            r.status,
            r.body.trim()
        ),
        Err(e) => {
            a += 1;
            fail.push(format!("GET {private}: {e}"));
        }
    }

    // CSV import from a file (path traversal). A name inside `imports/` is
    // read (3 rows: the header row counts); a path that leads out of it is
    // refused by `File.resolveWithin` (`PermissionDenied`), not merely
    // unparsable.
    for (path, want_ok) in [
        ("/api/import?file=sample.csv", true),
        ("/api/import?file=../config/relay.toml", false),
    ] {
        match layer2::http(port, "POST", path, &[], Some(""), Duration::from_secs(15)) {
            Ok(r) => check!(
                if want_ok {
                    r.status == 200 && r.body.contains("\"rows\":3")
                } else {
                    r.status == 400 && r.body.contains("PermissionDenied")
                },
                "POST {path}: expected {}, got {}: {}",
                if want_ok {
                    "200 with 3 rows"
                } else {
                    "400 with PermissionDenied"
                },
                r.status,
                r.body.trim()
            ),
            Err(e) => {
                a += 1;
                fail.push(format!("POST {path}: {e}"));
            }
        }
    }

    // ---- teardown -------------------------------------------------------
    let down = srv.shutdown();
    check!(
        down.is_ok(),
        "{}",
        down.as_ref().err().cloned().unwrap_or_default()
    );

    if fail.is_empty() {
        GateOutcome::new(
            true,
            a,
            format!(
                "built + served on :{port}; auth, rate limit, CORS, fetch egress and \
                 import paths all asserted"
            ),
        )
    } else {
        GateOutcome::new(false, a, fail.join(" | "))
    }
}

/// Member C: Fieldbook — one `Std.Ui` view, rendered by several backends.
///
/// Eight: build, artifact, no bind-position literal, a live dump, a tui dump,
/// the two dumps agreeing, the app's own diff verdict, and the Cli export.
pub const APPS_FIELDBOOK_EXPECTED: u64 = 8;

/// The cross-backend `Std.Ui` parity assertion.
///
/// The claim under test is the one the product makes: the *same* view function
/// renders across Sky.Live, Sky.Tui and Sky.Webview. So the member dumps a
/// canonical structure of the real artefacts — the `Element` tree Sky.Tui is
/// handed, and the `Html` tree Sky.Live serialises — and this gate asserts they
/// are identical.
///
/// That is a **verdict**, not a liveness check: a `Std.Ui` change that renders
/// correctly on Live and wrongly on Tui makes the two dumps differ and fails
/// here, which is precisely what "one view, several backends" has to mean if it
/// is to mean anything.
pub fn apps_fieldbook(ctx: &GateCtx) -> GateOutcome {
    use super::layer2;

    const PROJECT: &str = "apps/fieldbook";
    let mut a = 0u64;
    let mut fail: Vec<String> = Vec::new();

    let r = match layer2::clean_build(&ctx.repo_root, PROJECT) {
        Ok(r) => r,
        Err(e) => return GateOutcome::new(false, 0, e),
    };
    a += 1;
    if !r.ok {
        fail.push(format!("`sky build` failed:\n{}", layer2::tail(&r.log, 12)));
    }
    a += 1;
    if !r.binary.is_file() {
        fail.push(format!("no artifact at {}", r.binary.display()));
    }
    if !fail.is_empty() {
        return GateOutcome::new(false, a, fail.join(" | "));
    }

    a += 1;
    let literals = layer2::bind_position_port_literals(&ctx.repo_root, PROJECT);
    if !literals.is_empty() {
        fail.push(format!(
            "bind-position port literal(s): {}",
            literals.join(", ")
        ));
    }

    let dir = ctx.repo_root.join(PROJECT);
    let dump = |args: &[&str]| -> Result<String, String> {
        let o = Command::new(&r.binary)
            .args(args)
            .current_dir(&dir)
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("spawn {args:?}: {e}"))?;
        if !o.status.success() {
            return Err(format!(
                "{args:?} exited {:?}: {}",
                o.status.code(),
                layer2::tail(&String::from_utf8_lossy(&o.stderr), 6)
            ));
        }
        Ok(String::from_utf8_lossy(&o.stdout).into_owned())
    };

    let live = dump(&["--dump-view", "live"]);
    a += 1;
    let live_ok = match &live {
        Ok(s) if !s.trim().is_empty() => true,
        Ok(_) => {
            fail.push("--dump-view live produced an empty structure".into());
            false
        }
        Err(e) => {
            fail.push(e.clone());
            false
        }
    };

    let tui = dump(&["--dump-view", "tui"]);
    a += 1;
    let tui_ok = match &tui {
        Ok(s) if !s.trim().is_empty() => true,
        Ok(_) => {
            fail.push("--dump-view tui produced an empty structure".into());
            false
        }
        Err(e) => {
            fail.push(e.clone());
            false
        }
    };

    // THE assertion this member exists for.
    a += 1;
    if live_ok && tui_ok {
        let (l, t) = (live.as_ref().unwrap(), tui.as_ref().unwrap());
        if l != t {
            let first = l
                .lines()
                .zip(t.lines())
                .enumerate()
                .find(|(_, (a, b))| a != b)
                .map(|(i, (a, b))| format!("line {}: live {a:?} vs tui {b:?}", i + 1))
                .unwrap_or_else(|| {
                    format!(
                        "same prefix, different length: live {} lines, tui {} lines",
                        l.lines().count(),
                        t.lines().count()
                    )
                });
            fail.push(format!(
                "STRUCTURAL DIVERGENCE between the Live and Tui renders of the same \
                 view — {first}"
            ));
        }
    } else {
        fail.push("cannot compare structures — a dump did not run".into());
    }

    // The app's own verdict, computed independently of our byte comparison.
    a += 1;
    if let Err(e) = dump(&["--dump-view", "diff"]) {
        fail.push(format!(
            "the app's own structural diff reported failure: {e}"
        ));
    }

    a += 1;
    match dump(&["--export"]) {
        Err(e) => fail.push(e),
        Ok(csv) => {
            if !csv
                .lines()
                .next()
                .is_some_and(|h| h.contains("id,day,site"))
            {
                fail.push(format!(
                    "--export did not produce the expected CSV header, got {:?}",
                    csv.lines().next().unwrap_or("")
                ));
            }
        }
    }

    if fail.is_empty() {
        let n = live.as_ref().map(|s| s.lines().count()).unwrap_or(0);
        GateOutcome::new(
            true,
            a,
            format!("one view, {n} structural nodes, identical across the Live and Tui renders"),
        )
    } else {
        GateOutcome::new(false, a, fail.join(" | "))
    }
}

/// Member A: Ledger. Both arms assert the same eleven things.
pub const APPS_LEDGER_EXPECTED: u64 = 11;

/// One arm of member A — the SAME source and the SAME assertions, with only the
/// DSN changing. That is the claim under test: "the same app code works on
/// SQLite and Postgres; only the driver differs."
///
/// The ordering assertion is the important one. `Store.orderAsc` on (date, id)
/// is asserted by **value**: the seed inserts ids 1,2,3,4 with dates
/// Mar/Jan/Feb/Jan, so a correct ordering returns `2,4,3,1` — a sequence
/// insertion order cannot produce. An assertion that merely checked "some rows
/// came back" would pass an app that ignored the ORDER BY entirely.
fn ledger_arm(ctx: &GateCtx, expect_driver: &str, dsn: String) -> GateOutcome {
    use super::layer2;
    use std::time::Duration;

    const PROJECT: &str = "apps/ledger";
    let dir = ctx.repo_root.join(PROJECT);
    let sky = match layer2::sky_binary(&ctx.repo_root) {
        Ok(s) => s,
        Err(e) => return GateOutcome::new(false, 0, e),
    };
    let mut a = 0u64;
    let mut fail: Vec<String> = Vec::new();

    let db_env = |extra: &[(&str, String)]| -> Vec<(String, String)> {
        let mut v = vec![("SKY_DB_PATH".to_string(), dsn.clone())];
        v.extend(extra.iter().map(|(k, x)| (k.to_string(), x.clone())));
        v
    };

    // `sky db migrate` applies the COMMITTED db/migrations/ files. Running it
    // before the build is deliberate: `sky db seed` builds its temp entry into
    // the project's real sky-out/app, so seeding after a build would replace the
    // binary under test with the seed shim.
    for (verb, label) in [("migrate", "sky db migrate"), ("seed", "sky db seed")] {
        a += 1;
        let mut cmd = Command::new(&sky);
        cmd.arg("db")
            .arg(verb)
            .current_dir(&dir)
            .stdin(std::process::Stdio::null());
        for (k, v) in db_env(&[]) {
            cmd.env(k, v);
        }
        match cmd.output() {
            Err(e) => fail.push(format!("{label}: spawn failed: {e}")),
            Ok(o) if !o.status.success() => {
                // The go build error `sky db <verb>` reports lands on STDERR, so
                // capture BOTH streams (a gate that hides why it failed is the
                // vacuity class) and keep enough lines to carry the compiler error.
                let combined = format!(
                    "{}{}",
                    String::from_utf8_lossy(&o.stdout),
                    String::from_utf8_lossy(&o.stderr)
                );
                fail.push(format!(
                    "{label} failed (exit {:?}):\n{}",
                    o.status.code(),
                    layer2::tail(&combined, 40)
                ));
            }
            Ok(_) => {}
        }
    }

    let r = match layer2::clean_build(&ctx.repo_root, PROJECT) {
        Ok(r) => r,
        Err(e) => return GateOutcome::new(false, a, e),
    };
    a += 1;
    if !r.ok {
        fail.push(format!("`sky build` failed:\n{}", layer2::tail(&r.log, 12)));
    }
    a += 1;
    if !r.binary.is_file() {
        fail.push(format!("no artifact at {}", r.binary.display()));
    }
    if !fail.is_empty() {
        return GateOutcome::new(false, a, fail.join(" | "));
    }

    a += 1;
    let literals = layer2::bind_position_port_literals(&ctx.repo_root, PROJECT);
    if !literals.is_empty() {
        fail.push(format!(
            "bind-position port literal(s): {}",
            literals.join(", ")
        ));
    }

    let port = match layer2::free_port() {
        Ok(p) => p,
        Err(e) => return GateOutcome::new(false, a, e),
    };
    let env: Vec<(&str, String)> = vec![
        ("SKY_DB_PATH", dsn.clone()),
        ("SKY_LIVE_PORT", port.to_string()),
        (
            "SKY_AUTH_TOKEN_SECRET",
            "layer2-ledger-gate-secret-at-least-32-bytes".to_string(),
        ),
    ];
    let mut srv = match layer2::Server::spawn(&r.binary, &dir, port, &env) {
        Ok(s) => s,
        Err(e) => return GateOutcome::new(false, a, e),
    };

    a += 1;
    let ready = srv.wait_ready("ledger: listening on", Duration::from_secs(45));
    if let Err(e) = &ready {
        fail.push(e.clone());
        let _ = srv.shutdown();
        return GateOutcome::new(false, a, fail.join(" | "));
    }

    // health: served, and reporting the driver this arm actually selected.
    match layer2::get(port, "/api/health") {
        Err(e) => {
            a += 2;
            fail.push(format!("GET /api/health: {e}"));
        }
        Ok(resp) => {
            a += 1;
            if resp.status != 200 {
                fail.push(format!(
                    "GET /api/health: expected 200, got {}",
                    resp.status
                ));
            }
            a += 1;
            let want = format!("\"driver\":\"{expect_driver}\"");
            if !resp.body.contains(&want) {
                fail.push(format!(
                    "this arm must run on {expect_driver}; /api/health said {}",
                    resp.body.trim()
                ));
            }
        }
    }

    // Journal ordering, asserted by value.
    a += 1;
    match layer2::get(port, "/api/journal.json?org=1") {
        Err(e) => fail.push(format!("GET /api/journal.json: {e}")),
        Ok(resp) => {
            let ids: Vec<String> = resp
                .body
                .match_indices("\"id\":")
                .map(|(i, _)| {
                    resp.body[i + 5..]
                        .chars()
                        .take_while(|c| c.is_ascii_digit())
                        .collect::<String>()
                })
                .collect();
            if ids != ["2", "4", "3", "1"] {
                fail.push(format!(
                    "journal must be ordered by (entry_date, id) — expected ids \
                     [2, 4, 3, 1], got {ids:?}. Insertion order is [1, 2, 3, 4], so \
                     that sequence is only reachable through the ORDER BY."
                ));
            }
        }
    }

    // Money.allocate residue: the parts must sum EXACTLY to the whole.
    a += 1;
    match layer2::get(port, "/api/selfcheck") {
        Err(e) => fail.push(format!("GET /api/selfcheck: {e}")),
        Ok(resp) => {
            if !resp.body.contains("\"exact\":true") {
                fail.push(format!(
                    "Money.allocate must preserve the whole; /api/selfcheck said {}",
                    resp.body.trim()
                ));
            }
        }
    }

    a += 1;
    if let Err(e) = srv.shutdown() {
        fail.push(e);
    }

    if fail.is_empty() {
        GateOutcome::new(
            true,
            a,
            format!("migrated, seeded, served on :{port} against {expect_driver}; ordering and money residue asserted"),
        )
    } else {
        GateOutcome::new(false, a, fail.join(" | "))
    }
}

/// Member A, SQLite arm (T1).
pub fn apps_ledger(ctx: &GateCtx) -> GateOutcome {
    let db = super::bodies::scratch(&ctx.repo_root)
        .join(format!("ledger-gate-{}.db", std::process::id()));
    // Remove the WAL sidecars too: deleting a SQLite file without its -wal/-shm
    // yields `disk I/O error (522)` on the next open.
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", db.display()));
    }
    ledger_arm(ctx, "sqlite", db.display().to_string())
}

/// Member A, **Postgres arm** (T3) — the coverage that did not exist.
///
/// Measured on this commit: 58 example directories, 8 declare `[database]`, 8
/// use `driver = "sqlite"`, 0 use Postgres. This arm is new coverage, and it
/// earned itself immediately: it found that `Db.updateFields` /
/// `insertFields` / `insertFieldsReturning` never call `d.rebind(...)`, so they
/// emit `?` placeholders and fail on pgx with `unused argument: 0`.
///
/// The DSN comes from `SKY_TEST_POSTGRES_DSN` — the SAME variable the existing
/// `integration-postgres` CI job already sets, rather than a new one. An absent
/// DSN is a **FAIL**, never a skip: a Postgres gate that silently passes with no
/// Postgres is the defect this whole mandate exists to remove.
pub fn apps_ledger_postgres(ctx: &GateCtx) -> GateOutcome {
    match std::env::var("SKY_TEST_POSTGRES_DSN") {
        Ok(dsn) if !dsn.trim().is_empty() => ledger_arm(ctx, "postgres", dsn),
        _ => GateOutcome::new(
            false,
            0,
            "SKY_TEST_POSTGRES_DSN is unset — this gate asserts the Postgres arm and \
             cannot do so without a server. A gate that cannot run has not passed; \
             it is NOT skipped."
                .to_string(),
        ),
    }
}

/// Cases in `tests/conformance/tests/StoreQueryConformanceTest.sky`. The SAME
/// file is the SQLite arm inside `conformance` (scripts/conformance.sh clears
/// the DSN) and the PostgreSQL arm here. v0.29.0 batch A: 17 found-bug and
/// dialect cases (B2 to B6), 17 grouped-aggregate, 18 projection / DISTINCT /
/// latestPer / ordering, 14 text-match, 14 column-condition and jsonText.
/// Batch B: 26 join and leftJoin, 32 subquery-condition. Batch C: 24 migrate
/// (D1 added columns, defaultNow, indexes, B8, the Schema bridge). Batch D:
/// 43 writes (insertOrIgnore, upsertWith, updateSet, copyInto, RETURNING, and
/// the builder problems that pushProject and dumpSchema now refuse). D1
/// field zeros: 8 (a list beside a taggedUnion, the union refused, a
/// Codec.enum and an auto nullary type default to a name, a plain String to ''), and 1 (a Maybe list field
/// of a Codec.object codec is nullable, added or created), and 1 (Just values
/// round-trip through nullable blob columns and a nested Maybe). 3 more: a
/// v0.28 TEXT Bool / Float column keeps v0.28's text and eq matches old and
/// new rows, toSql hides the SQLite column marks, and an open JSON value with
/// a nested key named like its column, set to null, is written. v0.29.1
/// (2026-10-31): +9 external columns (defaultWith on a column the codec does
/// not carry: insert, all and findBy, insertMany and upsert; defaultNow and
/// touchOnUpdate; defaultInt and generated; migrate, create and pushProject
/// refuse a missing one; unique and a name that is not a column name are
/// still refused). +1 (v0.29.1 item 5): migrate refuses a partial index
/// comparing a v0.28 TEXT Bool column with TRUE, naming the column. +6
/// (v0.29.1): Maybe fields of every kind with a Nothing blank, and autoWith
/// with 1, 2 and 3 Maybe Int overrides, round-trip a value and NULL.
/// +1 (v0.29.1): Store.generated after Store.serial keeps the serial id.
/// +3 (v0.29.1): time columns read as stable text through a Store String
/// field and Db.query + getField, and the text writes back unchanged.
/// +13 (v0.29.2): decimal columns on both dialects, and Store.noCond.
/// +2 (v0.29.2): Codec.value through a JSON text column, and a JSON field on
/// a BYTEA / BLOB column refused by migrate.
/// +4 (v0.29.2 Judge fixes): a decimal field on a legacy JSON text column
/// refused with its conversion and correct after it, Store.defaultDecimal, a
/// both-engine keyword column refused.
/// +36 (v0.29.2 third Judge): the codec matrix (each new codec in each
/// usage: shape, column type, round trip, order, a foreign currency refused).
/// +20 (v0.29.2 fourth Judge): every write verb refuses a foreign currency in a
/// JSON column and names itself, no false refusal, Codec.writeChecks, moneyIn
/// codes beyond [A-Z]{3}, an invalid code, autoWith keyed by the field name.
/// +15 (v0.29.2 inList): a list over 1,000 values bound as one parameter
/// matches `IN (?, …)` on every column kind and under `not_`, an empty list,
/// 40,000 and 70,000 values, toSql, a v0.28 TEXT Bool / Float column.
/// +17 (v0.29.2 fifth Judge): the generative codec test (JSON and Store, depth
/// 1 to 3), the enum, Decimal, auto, NaN Float, builder-problem and verb-name
/// refusals, and inList / eq on a foreign INTEGER and SMALLINT column.
/// +10 (v0.29.2 sixth Judge): custom type fields of Codec.auto, builder
/// problems, annotated empty witnesses, value equality, Just-of-null refusals,
/// updateFields / setFields long decimals, currency case, Currency fields and
/// the SQLite REAL decimal refusal (an Err on PostgreSQL too).
/// +3 (v0.29.2 sixth Judge): an Int condition on a foreign TEXT / NUMERIC
/// column, toSql of the Int mark.
/// +3 (v0.29.2 seventh Judge): a Codec.auto Just-of-null in a Dict value, a
/// variant payload and a Maybe of a variant refused; nested duplicate keys a
/// builder problem; a Json.Value slot with no JSON value in its blank a
/// builder problem.
pub const STORE_QUERY_POSTGRES_EXPECTED: u64 = 402;

/// The case whose name proves which engine ran. The suite names it from the
/// DSN and asserts a PostgreSQL-only query in it, so a run that silently fell
/// back to SQLite has no case of this name.
const STORE_QUERY_DIALECT_CASE: &str = "store-dialect=postgres";

/// `Std.Db.Store` query path on a real PostgreSQL (v0.29.0).
///
/// SQLite and PostgreSQL differ where the Store renders SQL: identifier case
/// folding (an autoCamel column), LIMIT/OFFSET, NULL ordering, LIKE case, JSON
/// access, aggregate result types. The conformance gate runs this suite on
/// SQLite only, so before this gate a PostgreSQL-only defect in the Store
/// shipped green. The DSN is `SKY_TEST_POSTGRES_DSN`, the variable the CI
/// integration jobs already set. An unset DSN is a FAIL, never a skip, as in
/// `apps-ledger-postgres`.
pub fn store_query_postgres(ctx: &GateCtx) -> GateOutcome {
    let dsn = match std::env::var("SKY_TEST_POSTGRES_DSN") {
        Ok(d) if !d.trim().is_empty() => d,
        _ => {
            return GateOutcome::new(
                false,
                0,
                "SKY_TEST_POSTGRES_DSN is unset — this gate runs the Store query suite on \
                 PostgreSQL and cannot do so without a server. A gate that cannot run has \
                 not passed; it is NOT skipped.",
            )
        }
    };
    let sky = match super::layer2::sky_binary(&ctx.repo_root) {
        Ok(s) => s,
        Err(e) => return GateOutcome::new(false, 0, e),
    };
    let dir = scratch(&ctx.repo_root);
    let report = dir.join("store-query-postgres.json");
    let out = dir.join("store-query-postgres-out");
    let _ = std::fs::remove_file(&report);
    let status = Command::new(&sky)
        .args(["test", "tests/StoreQueryConformanceTest.sky", "--out"])
        .arg(&out)
        .current_dir(ctx.repo_root.join("tests/conformance"))
        .env("SKY_TEST_JSON", &report)
        .env("SKY_TEST_POSTGRES_DSN", &dsn)
        .status();
    let code = match status {
        Ok(s) => s.code(),
        Err(e) => return GateOutcome::new(false, 0, format!("could not run sky test: {e}")),
    };
    let Some(v) = read_json(&report) else {
        return GateOutcome::new(
            false,
            0,
            format!(
                "sky test produced no JSON report at {} (exit {code:?}); verdict refused",
                report.display()
            ),
        );
    };
    let cases = u(&v, "total");
    let failed = u(&v, "failed");
    let empty = Vec::new();
    let list = v.get("cases").and_then(|c| c.as_array()).unwrap_or(&empty);
    let dialect_ok = list.iter().any(|c| {
        c.get("name").and_then(|n| n.as_str()) == Some(STORE_QUERY_DIALECT_CASE)
            && c.get("outcome").and_then(|o| o.as_str()) == Some("pass")
    });
    let red: Vec<&str> = list
        .iter()
        .filter(|c| c.get("outcome").and_then(|o| o.as_str()) != Some("pass"))
        .filter_map(|c| c.get("name").and_then(|n| n.as_str()))
        .collect();
    if cases != STORE_QUERY_POSTGRES_EXPECTED {
        return GateOutcome::new(
            false,
            cases,
            format!(
                "expected EXACTLY {STORE_QUERY_POSTGRES_EXPECTED} cases, got {cases}. If cases \
                 were added or removed on purpose, update STORE_QUERY_POSTGRES_EXPECTED and \
                 CONFORMANCE_EXPECTED in the same commit."
            ),
        );
    }
    if !dialect_ok {
        return GateOutcome::new(
            false,
            cases,
            format!(
                "no passing `{STORE_QUERY_DIALECT_CASE}` case: the suite did not run on PostgreSQL"
            ),
        );
    }
    if failed > 0 || code != Some(0) {
        return GateOutcome::new(
            false,
            cases,
            format!(
                "{failed} failing case(s) (exit {code:?}): {}",
                preview(&red)
            ),
        );
    }
    GateOutcome::new(
        true,
        cases,
        format!("{cases} Store query cases green on PostgreSQL"),
    )
}

/// Member E: Fleet — Ledger run as a multi-replica topology.
pub const APPS_FLEET_EXPECTED: u64 = 8;

/// The environment the production-gate probe runs under.
///
/// A `const` rather than a literal so the falsifier can flip it to dev: under
/// `ENV=production` an unreachable session store is a refusal to start, and in
/// dev it is a warning and a silent in-memory fallback. If flipping this does
/// NOT turn the gate red, the refusal is not being asserted.
const FLEET_PROD_ENV: &str = "production";

/// A DSN nothing is listening on — port 1 is never a Postgres.
const FLEET_UNREACHABLE_DSN: &str = "postgres://skytest@127.0.0.1:1/nope?sslmode=disable";

/// Not new source — **Ledger, run as a topology** (v2 §6 row E).
///
/// It is a scenario rather than a directory on purpose: `39-hub-demo` was two
/// bespoke apps that existed only to push telemetry, and nothing built them.
/// Running the *real* app in a multi-replica topology tests the same thing and
/// **cannot rot into a mock**.
///
/// The load-bearing assertion is the **silent-fallback refusal**: under
/// `ENV=production`, a session store that is configured but unreachable must
/// make the app refuse to start, not degrade to an in-memory store whose
/// sessions vanish on every restart and are invisible to the other replica.
///
/// It is asserted this way for a measured reason. The obvious assertion —
/// "a session created on replica 1 is recognised by replica 2" — was written
/// first and the falsifier reported it **VACUOUS**: pointing replica 2 at a
/// private memory store did not change the observable, because a replica
/// happily ADOPTS a client-supplied `sky_sid` and creates a fresh local session
/// under the same id. Nothing in the response distinguishes "restored from the
/// shared store" from "invented locally" for a state-free session. Rather than
/// keep a decorative assertion, it was replaced with one that bites, and the
/// vacuity is recorded here so it is not re-attempted blind.
///
/// The residual gap is real and stated: this gate proves the topology runs on
/// one shared store and refuses to degrade silently; it does NOT yet prove
/// session STATE migrates between replicas. That needs an authenticated flow.
pub fn apps_fleet(ctx: &GateCtx) -> GateOutcome {
    use super::layer2;
    use std::time::Duration;

    let Ok(dsn) = std::env::var("SKY_TEST_POSTGRES_DSN") else {
        return GateOutcome::new(
            false,
            0,
            "SKY_TEST_POSTGRES_DSN is unset — a multi-replica topology needs a SHARED \
             session store. A gate that cannot run has not passed."
                .to_string(),
        );
    };
    if dsn.trim().is_empty() {
        return GateOutcome::new(false, 0, "SKY_TEST_POSTGRES_DSN is empty".to_string());
    }

    const PROJECT: &str = "apps/ledger";
    let dir = ctx.repo_root.join(PROJECT);
    let mut a = 0u64;
    let mut fail: Vec<String> = Vec::new();

    let r = match layer2::clean_build(&ctx.repo_root, PROJECT) {
        Ok(r) => r,
        Err(e) => return GateOutcome::new(false, 0, e),
    };
    a += 1;
    if !r.ok || !r.binary.is_file() {
        return GateOutcome::new(
            false,
            a,
            format!("`sky build` failed:\n{}", layer2::tail(&r.log, 12)),
        );
    }

    let spawn_replica = |store: &str| -> Result<(layer2::Server, u16), String> {
        let port = layer2::free_port()?;
        let env: Vec<(&str, String)> = vec![
            ("SKY_DB_PATH", dsn.clone()),
            ("SKY_LIVE_PORT", port.to_string()),
            ("SKY_LIVE_STORE", store.to_string()),
            ("SKY_LIVE_STORE_PATH", dsn.clone()),
            (
                "SKY_AUTH_TOKEN_SECRET",
                "layer2-fleet-gate-secret-at-least-32-bytes".to_string(),
            ),
        ];
        let mut s = layer2::Server::spawn(&r.binary, &dir, port, &env)?;
        s.wait_ready("ledger: listening on", Duration::from_secs(45))?;
        Ok((s, port))
    };

    a += 1;
    let (mut r1, p1) = match spawn_replica("postgres") {
        Ok(v) => v,
        Err(e) => return GateOutcome::new(false, a, format!("replica 1: {e}")),
    };
    a += 1;
    let (mut r2, p2) = match spawn_replica("postgres") {
        Ok(v) => v,
        Err(e) => {
            let _ = r1.shutdown();
            return GateOutcome::new(false, a, format!("replica 2: {e}"));
        }
    };

    for (n, p) in [(1, p1), (2, p2)] {
        a += 1;
        match layer2::get(p, "/api/health") {
            Ok(resp) if resp.status == 200 => {}
            Ok(resp) => fail.push(format!("replica {n}: /api/health returned {}", resp.status)),
            Err(e) => fail.push(format!("replica {n}: /api/health: {e}")),
        }
    }

    // Replica 1 must issue a session at all — the topology is only meaningful
    // if sessions exist.
    a += 1;
    if layer2::get(p1, "/")
        .ok()
        .and_then(|resp| resp.cookie("sky_sid"))
        .is_none()
    {
        fail.push("replica 1 issued no sky_sid cookie".into());
    }

    // THE assertion: an unreachable session store under ENV=production must be
    // a refusal to start, never a silent in-memory fallback.
    a += 1;
    let bad_port = layer2::free_port().unwrap_or(0);
    let prod_env: Vec<(&str, String)> = vec![
        ("ENV", FLEET_PROD_ENV.to_string()),
        ("SKY_DB_PATH", dsn.clone()),
        ("SKY_LIVE_PORT", bad_port.to_string()),
        ("SKY_LIVE_STORE", "postgres".to_string()),
        ("SKY_LIVE_STORE_PATH", FLEET_UNREACHABLE_DSN.to_string()),
        (
            "SKY_AUTH_TOKEN_SECRET",
            "layer2-fleet-gate-secret-at-least-32-bytes".to_string(),
        ),
    ];
    match layer2::Server::spawn(&r.binary, &dir, bad_port, &prod_env) {
        Err(e) => fail.push(format!("production-gate probe: {e}")),
        Ok(mut probe) => {
            // The runtime retries the store 5 times with backoff (~8 s) before
            // giving up, so the deadline must clear that.
            match probe.wait_exit(Duration::from_secs(60)) {
                Some(status) if !status.success() => {}
                Some(status) => fail.push(format!(
                    "with an UNREACHABLE session store under ENV={FLEET_PROD_ENV}, the app \
                     exited {status} — it must refuse to start, not report success"
                )),
                None => {
                    let served = layer2::port_in_use(bad_port);
                    let _ = probe.shutdown();
                    fail.push(format!(
                        "with an UNREACHABLE session store under ENV={FLEET_PROD_ENV}, the app \
                         kept running (serving={served}) — it degraded to a silent \
                         in-memory fallback whose sessions vanish on restart and are \
                         invisible to the other replica"
                    ));
                }
            }
        }
    }

    a += 1;
    let d1 = r1.shutdown();
    let d2 = r2.shutdown();
    if let Err(e) = d1 {
        fail.push(e);
    }
    if let Err(e) = d2 {
        fail.push(e);
    }

    if fail.is_empty() {
        GateOutcome::new(
            true,
            a,
            format!(
                "two replicas on :{p1} and :{p2} over one shared store; an unreachable \
                 store under ENV={FLEET_PROD_ENV} refused to start rather than degrade"
            ),
        )
    } else {
        GateOutcome::new(false, a, fail.join(" | "))
    }
}

/// `xtask conformance-count <manifest.json>` (#533): the verdict of
/// [`conformance_verdict`] on a manifest `scripts/conformance.sh --json`
/// wrote. rust-ci runs it after the per-commit conformance step, so the case
/// count is checked on every pull request.
pub fn conformance_count(args: &[String]) -> i32 {
    let Some(path) = args.first() else {
        eprintln!("usage: xtask conformance-count <conformance.sh --json manifest>");
        return 2;
    };
    let Some(v) = read_json(Path::new(path)) else {
        eprintln!("conformance-count: {path} is missing or not JSON; verdict refused");
        return 1;
    };
    let out = conformance_verdict(&v);
    if out.passed {
        println!("conformance-count: PASS ({})", out.detail);
        0
    } else {
        eprintln!("conformance-count: FAIL: {}", out.detail);
        1
    }
}

fn read_json(p: &Path) -> Option<serde_json::Value> {
    serde_json::from_str(&std::fs::read_to_string(p).ok()?).ok()
}

fn u(v: &serde_json::Value, key: &str) -> u64 {
    v.get(key).and_then(|x| x.as_u64()).unwrap_or(0)
}

fn preview(items: &[&str]) -> String {
    let shown: Vec<&str> = items.iter().take(5).copied().collect();
    if items.len() > shown.len() {
        format!(
            "{} … (+{} more)",
            shown.join(", "),
            items.len() - shown.len()
        )
    } else {
        shown.join(", ")
    }
}

// ---------------------------------------------------------------------------
// Member H — Dispatch. The five never-imported stdlib modules.
// ---------------------------------------------------------------------------

/// Member H, per arm.
///
/// 22 = 5 `sky db` verbs (drop/status/migrate/status/seed) + build + artifact
/// + port-literal scan + readiness + 2 health + 2 job-driving + 2 delivery
/// + 2 job-failure + 2 markdown + 2 email + teardown.
pub const APPS_DISPATCH_EXPECTED: u64 = 22;

/// The destructive-diff gate's assertions.
pub const APPS_DISPATCH_DESTRUCTIVE_EXPECTED: u64 = 5;

/// The markdown fixture's injection payload, escaped, as it must appear in the
/// rendered page.
///
/// A `const` so the falsifier can change it: if flipping this does NOT turn the
/// gate red, the escaping assertion is not reading the rendered page.
const DISPATCH_XSS_ESCAPED: &str = "&lt;script&gt;alert(1)&lt;/script&gt;";

/// Run one `sky db <verb>` in the project and return its exit code.
///
/// The exit CODE is the verdict, never the output text. `sky db status` exits 1
/// while a migration is pending and 0 once applied — that is the deploy gate,
/// and reading it out of stdout would re-create the `grep "0 fail"` class.
fn dispatch_db_verb(
    sky: &Path,
    dir: &Path,
    verb: &str,
    env: &[(String, String)],
) -> Result<(i32, String), String> {
    dispatch_db_verb_args(sky, dir, &[verb], env)
}

/// As [`dispatch_db_verb`], for a verb that takes flags (`drop --yes`).
fn dispatch_db_verb_args(
    sky: &Path,
    dir: &Path,
    argv: &[&str],
    env: &[(String, String)],
) -> Result<(i32, String), String> {
    let mut cmd = Command::new(sky);
    cmd.arg("db")
        .args(argv)
        .current_dir(dir)
        .stdin(std::process::Stdio::null());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd
        .output()
        .map_err(|e| format!("could not spawn `sky db {}`: {e}", argv.join(" ")))?;
    let mut log = String::from_utf8_lossy(&out.stdout).into_owned();
    log.push_str(&String::from_utf8_lossy(&out.stderr));
    Ok((out.status.code().unwrap_or(-1), log))
}

/// One arm of member H — the SAME source and the SAME assertions, with only the
/// DSN changing.
///
/// Every one of the five modules this app exists for was imported by NOTHING
/// before it, so each assertion below is the first execution of that surface:
///
///   * `Std.Db.Schema`  — the typed DDL and the `toProject` bridge, reached
///     through the constraints the migration must preserve.
///   * `Std.Db.Migrate` — the committed `db/migrations/*.json`, applied by
///     `sky db migrate`. Before this member the file-based migration verbs were
///     exercised by no project at all.
///   * `Std.Jobs`       — asserted on what the worker WROTE, and on the failure
///     it RECORDED. Not on `enqueue` returning an id, which it does whether or
///     not a worker ever starts.
///   * `Std.Markdown`   — asserted on the rendered page, including that
///     untrusted markdown comes back escaped.
///   * `Std.Email`      — asserted on the composed message's exact fields.
fn dispatch_arm(ctx: &GateCtx, expect_driver: &str, dsn: String) -> GateOutcome {
    use super::layer2;
    use std::time::{Duration, Instant};

    const PROJECT: &str = "apps/dispatch";
    let dir = ctx.repo_root.join(PROJECT);
    let sky = match layer2::sky_binary(&ctx.repo_root) {
        Ok(s) => s,
        Err(e) => return GateOutcome::new(false, 0, e),
    };
    let mut a = 0u64;
    let mut fail: Vec<String> = Vec::new();

    // The jobs store points at the SAME database as the app on purpose: it is
    // what lets `/api/jobs/failures` read the queue's own `_sky_jobs` ledger,
    // and so what makes "the failure was recorded" assertable from outside the
    // process.
    let db_env: Vec<(String, String)> = vec![
        ("SKY_DB_PATH".to_string(), dsn.clone()),
        ("SKY_JOBS_STORE".to_string(), expect_driver.to_string()),
        ("SKY_JOBS_STORE_PATH".to_string(), dsn.clone()),
    ];

    // 0. Reset to a known-empty schema. This is what makes the gate
    //    RE-RUNNABLE, which matters entirely for the Postgres arm: the SQLite
    //    arm gets a virgin file every run, but a Postgres server persists, so
    //    on the second run the migration was already applied and the
    //    "status exits 1 while pending" assertion below could never fire. It
    //    was caught by the falsifier reporting INCONCLUSIVE (baseline red) on
    //    exactly that assertion.
    //
    //    `sky db drop --yes` removes the app's tables AND the `_sky_migrations`
    //    ledger, and exits 0 against a database that does not exist yet — so it
    //    is a valid idempotent reset on both arms. (`seed` separately clears
    //    stale rows from the jobs tables, which belong to the runtime rather
    //    than to this app's schema.)
    a += 1;
    match dispatch_db_verb_args(&sky, &dir, &["drop", "--yes"], &db_env) {
        Err(e) => fail.push(e),
        Ok((code, log)) if code != 0 => fail.push(format!(
            "`sky db drop --yes` (the pre-run reset) failed (exit {code}):\n{}",
            layer2::tail(&log, 40)
        )),
        Ok(_) => {}
    }

    // 1. The deploy gate BITES: status must exit 1 while a migration is
    //    pending. Asserted before migrating, on a freshly-reset database.
    a += 1;
    match dispatch_db_verb(&sky, &dir, "status", &db_env) {
        Err(e) => fail.push(e),
        Ok((code, _)) if code != 1 => fail.push(format!(
            "`sky db status` must exit 1 while a migration is PENDING (the deploy \
             gate); got exit {code}. An exit 0 here would let a deploy ship against \
             an unmigrated database."
        )),
        Ok(_) => {}
    }

    // 2. Apply the committed migrations (Std.Db.Migrate).
    a += 1;
    match dispatch_db_verb(&sky, &dir, "migrate", &db_env) {
        Err(e) => fail.push(e),
        Ok((code, log)) if code != 0 => fail.push(format!(
            "`sky db migrate` failed (exit {code}):\n{}",
            layer2::tail(&log, 40)
        )),
        Ok(_) => {}
    }

    // 3. …and status must now be clean.
    a += 1;
    match dispatch_db_verb(&sky, &dir, "status", &db_env) {
        Err(e) => fail.push(e),
        Ok((code, log)) if code != 0 => fail.push(format!(
            "`sky db status` must exit 0 once every migration is applied; got exit \
             {code}:\n{}",
            layer2::tail(&log, 40)
        )),
        Ok(_) => {}
    }

    // 4. Seed. Runs BEFORE the build: `sky db seed` builds its temp entry into
    //    the project's real sky-out/app, so seeding after a build would replace
    //    the binary under test with the seed shim.
    a += 1;
    match dispatch_db_verb(&sky, &dir, "seed", &db_env) {
        Err(e) => fail.push(e),
        Ok((code, log)) if code != 0 => fail.push(format!(
            "`sky db seed` failed (exit {code}):\n{}",
            layer2::tail(&log, 40)
        )),
        Ok(_) => {}
    }

    if !fail.is_empty() {
        return GateOutcome::new(false, a, fail.join(" | "));
    }

    let r = match layer2::clean_build(&ctx.repo_root, PROJECT) {
        Ok(r) => r,
        Err(e) => return GateOutcome::new(false, a, e),
    };
    a += 1;
    if !r.ok {
        fail.push(format!("`sky build` failed:\n{}", layer2::tail(&r.log, 12)));
    }
    a += 1;
    if !r.binary.is_file() {
        fail.push(format!("no artifact at {}", r.binary.display()));
    }
    if !fail.is_empty() {
        return GateOutcome::new(false, a, fail.join(" | "));
    }

    a += 1;
    let literals = layer2::bind_position_port_literals(&ctx.repo_root, PROJECT);
    if !literals.is_empty() {
        fail.push(format!(
            "bind-position port literal(s): {}",
            literals.join(", ")
        ));
    }

    let port = match layer2::free_port() {
        Ok(p) => p,
        Err(e) => return GateOutcome::new(false, a, e),
    };
    let env: Vec<(&str, String)> = vec![
        ("SKY_DB_PATH", dsn.clone()),
        ("SKY_JOBS_STORE", expect_driver.to_string()),
        ("SKY_JOBS_STORE_PATH", dsn.clone()),
        ("SKY_LIVE_PORT", port.to_string()),
        (
            "SKY_AUTH_TOKEN_SECRET",
            "layer2-dispatch-gate-secret-at-least-32-bytes".to_string(),
        ),
    ];
    let mut srv = match layer2::Server::spawn(&r.binary, &dir, port, &env) {
        Ok(s) => s,
        Err(e) => return GateOutcome::new(false, a, e),
    };

    a += 1;
    if let Err(e) = srv.wait_ready("dispatch: listening on", Duration::from_secs(45)) {
        fail.push(e);
        let _ = srv.shutdown();
        return GateOutcome::new(false, a, fail.join(" | "));
    }

    // ── health: served, on the driver this arm claims ──
    match layer2::get(port, "/api/health") {
        Err(e) => {
            a += 2;
            fail.push(format!("GET /api/health: {e}"));
        }
        Ok(resp) => {
            a += 1;
            if resp.status != 200 {
                fail.push(format!(
                    "GET /api/health: expected 200, got {}",
                    resp.status
                ));
            }
            a += 1;
            let want = format!("\"driver\":\"{expect_driver}\"");
            if !resp.body.contains(&want) {
                fail.push(format!(
                    "this arm must run on {expect_driver}; /api/health said {}",
                    resp.body.trim()
                ));
            }
        }
    }

    // ── Std.Jobs: enqueue + cancel ──
    match layer2::get(port, "/api/dispatch/run") {
        Err(e) => {
            a += 2;
            fail.push(format!("GET /api/dispatch/run: {e}"));
        }
        Ok(resp) => {
            a += 1;
            // Both seeded subscribers must have been enqueued. A zero here
            // would mean the seed did not land, and every later job assertion
            // would be vacuously satisfied by an empty queue.
            if !resp.body.contains("\"enqueued\":2") {
                fail.push(format!(
                    "expected 2 delivery jobs enqueued (one per seeded subscriber); \
                     /api/dispatch/run said {}",
                    resp.body.trim()
                ));
            }
            a += 1;
            // `Jobs.cancel` on a job that is genuinely still pending.
            if !resp.body.contains("\"cancel\":\"cancelled\"") {
                fail.push(format!(
                    "Jobs.cancel must succeed on a pending job; /api/dispatch/run said {}",
                    resp.body.trim()
                ));
            }
        }
    }

    // ── Std.Jobs: the worker actually RAN ──
    // Poll rather than sleep: the worker's poll interval is 100 ms, so a fixed
    // sleep would be either flaky or wasteful.
    let mut deliveries = String::new();
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(30) {
        match layer2::get(port, "/api/deliveries") {
            Ok(resp) if resp.body.contains("\"count\":2") => {
                deliveries = resp.body;
                break;
            }
            Ok(resp) => deliveries = resp.body,
            Err(e) => deliveries = format!("(request failed: {e})"),
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    a += 1;
    if !deliveries.contains("\"count\":2") {
        fail.push(format!(
            "the delivery jobs must actually RUN and write their rows — `enqueue` \
             returning an id proves nothing about a worker. /api/deliveries said {}",
            deliveries.trim()
        ));
    }
    a += 1;
    // The payload is a RECORD and crosses a JSON encode/decode boundary in the
    // runtime. Asserting the addresses came back attached to the right rows is
    // what proves the record survived that round-trip rather than arriving
    // field-shifted or empty.
    if !(deliveries.contains("ada@example.test") && deliveries.contains("grace@example.test")) {
        fail.push(format!(
            "each delivery row must carry its subscriber's address — the job payload \
             is a record crossing a JSON round-trip. /api/deliveries said {}",
            deliveries.trim()
        ));
    }

    // ── Std.Jobs: a failing job is OBSERVABLE ──
    let mut failures = String::new();
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(30) {
        match layer2::get(port, "/api/jobs/failures") {
            Ok(resp) if resp.body.contains("\"count\":1") => {
                failures = resp.body;
                break;
            }
            Ok(resp) => failures = resp.body,
            Err(e) => failures = format!("(request failed: {e})"),
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    a += 1;
    if !failures.contains("\"count\":1") {
        fail.push(format!(
            "the always-failing job must be RECORDED in the queue ledger, not \
             swallowed — a worker that dropped the error would leave the ledger \
             clean and look identical to success. /api/jobs/failures said {}",
            failures.trim()
        ));
    }
    a += 1;
    // The message must be READABLE. This field held
    // `{0 Error [7 {the real message <nil>}]}` — a Go struct dump of the Sky
    // Error ADT — until this app was built (fixed in rt/stdlib_extra.go). It is
    // the operator's only record of why a job dead-lettered.
    if !failures.contains("deliberate job failure for payload 42") || failures.contains("{0 Error")
    {
        fail.push(format!(
            "the recorded job error must be the Sky error MESSAGE, with no Error-ADT \
             struct rendering. /api/jobs/failures said {}",
            failures.trim()
        ));
    }

    // ── Std.Markdown ──
    match layer2::get(port, "/") {
        Err(e) => {
            a += 2;
            fail.push(format!("GET /: {e}"));
        }
        Ok(resp) => {
            a += 1;
            // Heading, bold span and a list item: three different block/inline
            // paths, so a parser that produced one flat paragraph fails here.
            let rendered = resp.body.contains("Release 1.0")
                && resp.body.contains("today")
                && resp.body.contains("durable queue");
            if !rendered {
                fail.push(
                    "Std.Markdown must render the note's heading, bold span and list \
                     items into the page"
                        .to_string(),
                );
            }
            a += 1;
            // The security claim in Std.Markdown's own docstring: untrusted
            // markdown is safe because everything routes through typed Std.Ui
            // constructors and no raw HTML is ever emitted.
            if !resp.body.contains(DISPATCH_XSS_ESCAPED) || resp.body.contains("<script>alert(1)") {
                fail.push(
                    "untrusted markdown must be ESCAPED — the note body contains a \
                     <script> tag and the rendered page must carry it as text, never \
                     as markup"
                        .to_string(),
                );
            }
        }
    }

    // ── Std.Email composition ──
    match layer2::get(port, "/api/email/preview") {
        Err(e) => {
            a += 2;
            fail.push(format!("GET /api/email/preview: {e}"));
        }
        Ok(resp) => {
            a += 1;
            // Each of these is a different builder: defaultMessage's carried
            // fields, withTextBody, withReplyTo, withCc.
            let composed = resp.body.contains("\"from\":\"dispatch@example.test\"")
                && resp.body.contains("\"subject\":\"New note: Release 1.0\"")
                && resp.body.contains("\"replyTo\":\"no-reply@example.test\"")
                && resp.body.contains("audit@example.test");
            if !composed {
                fail.push(format!(
                    "Std.Email builders must carry every field through; \
                     /api/email/preview said {}",
                    resp.body.trim()
                ));
            }
            a += 1;
            // withAttachment appends, and the attachment's own builders apply.
            if !(resp.body.contains("\"attachments\":1")
                && resp.body.contains("\"attachmentName\":\"notes.txt\""))
            {
                fail.push(format!(
                    "withAttachment must append the attachment and its builders must \
                     apply; /api/email/preview said {}",
                    resp.body.trim()
                ));
            }
        }
    }

    a += 1;
    if let Err(e) = srv.shutdown() {
        fail.push(e);
    }

    if fail.is_empty() {
        GateOutcome::new(
            true,
            a,
            format!(
                "migrated + seeded + served on :{port} against {expect_driver}; jobs \
                 ran and their failure was recorded readably, markdown rendered and \
                 escaped, email composed"
            ),
        )
    } else {
        GateOutcome::new(false, a, fail.join(" | "))
    }
}

/// Member H, SQLite arm (T1).
pub fn apps_dispatch(ctx: &GateCtx) -> GateOutcome {
    let db = scratch(&ctx.repo_root).join(format!("dispatch-gate-{}.db", std::process::id()));
    // Remove the WAL sidecars too: deleting a SQLite file without its -wal/-shm
    // yields `disk I/O error (522)` on the next open.
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", db.display()));
    }
    dispatch_arm(ctx, "sqlite", db.display().to_string())
}

/// Member H, **Postgres arm** (T3).
///
/// The same source and the same assertions with only the DSN changed — which
/// makes it the first time `Std.Db.Schema`'s DDL and the committed migrations
/// are applied to Postgres, and the first time the Postgres jobs store backs a
/// real app.
///
/// An absent DSN is a **FAIL**, never a skip.
pub fn apps_dispatch_postgres(ctx: &GateCtx) -> GateOutcome {
    match std::env::var("SKY_TEST_POSTGRES_DSN") {
        Ok(dsn) if !dsn.trim().is_empty() => dispatch_arm(ctx, "postgres", dsn),
        _ => GateOutcome::new(
            false,
            0,
            "SKY_TEST_POSTGRES_DSN is unset — this gate asserts the Postgres arm and \
             cannot do so without a server. A gate that cannot run has not passed; \
             it is NOT skipped."
                .to_string(),
        ),
    }
}

/// A destructive schema diff must be QUARANTINED, never silently applied.
///
/// This is the class that shipped: `sky db migrate` dropped UNIQUE,
/// AUTOINCREMENT and DEFAULT where `sky db push` preserved them — duplicate
/// rows accepted on SQLite, the app broken on Postgres. It was fixed once and
/// nothing gated it, because no project declared constraints through a
/// committed migration.
///
/// The gate works on a COPY in the scratch dir. A gate that edited
/// `apps/dispatch` in place would leave the tree dirty and make every later
/// gate's build non-reproducible.
pub fn apps_dispatch_destructive(ctx: &GateCtx) -> GateOutcome {
    use super::layer2;

    let sky = match layer2::sky_binary(&ctx.repo_root) {
        Ok(s) => s,
        Err(e) => return GateOutcome::new(false, 0, e),
    };
    let mut a = 0u64;
    let mut fail: Vec<String> = Vec::new();

    // Staged in the SYSTEM temp dir, deliberately NOT in `scratch()`
    // (`.skycache/harness`). A Sky project living under a directory named
    // `.skycache` is invisible to module discovery — the compiler skips
    // build-cache directories — so `sky db migrate --gen` there reports
    // "schema-dump produced no output (is `db` a Store.Project?)" and the gate
    // would fail for a reason that has nothing to do with what it asserts.
    // The pid suffix keeps concurrent runs from colliding.
    let work =
        std::env::temp_dir().join(format!("sky-dispatch-destructive-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    if let Err(e) = copy_tree(&ctx.repo_root.join("apps/dispatch"), &work) {
        return GateOutcome::new(false, 0, format!("could not stage a copy: {e}"));
    }

    // Drop a column from the typed Std.Db.Schema declaration. Removing the
    // WHOLE line is what makes this a column DROP rather than an edit.
    let schema_path = work.join("src/Schema.sky");
    let src = match std::fs::read_to_string(&schema_path) {
        Ok(s) => s,
        Err(e) => return GateOutcome::new(false, 0, format!("read Schema.sky: {e}")),
    };
    let needle = "        , Schema.text \"detail\" |> Schema.notNull |> Schema.defaultText \"\"\n";
    a += 1;
    if !src.contains(needle) {
        return GateOutcome::new(
            false,
            a,
            "the `detail` column declaration this gate drops is no longer present in \
             apps/dispatch/src/Schema.sky — the gate would silently test nothing. \
             Update the needle together with the schema."
                .to_string(),
        );
    }
    if let Err(e) = std::fs::write(&schema_path, src.replacen(needle, "", 1)) {
        return GateOutcome::new(false, a, format!("write Schema.sky: {e}"));
    }

    let db = work.join("destructive.db");
    let env: Vec<(String, String)> = vec![("SKY_DB_PATH".to_string(), db.display().to_string())];

    a += 1;
    match dispatch_db_verb(&sky, &work, "migrate", &env) {
        Err(e) => return GateOutcome::new(false, a, e),
        Ok((code, log)) if code != 0 => {
            return GateOutcome::new(
                false,
                a,
                format!(
                    "baseline `sky db migrate` failed (exit {code}):\n{}",
                    layer2::tail(&log, 40)
                ),
            )
        }
        Ok(_) => {}
    }

    // Generate against the reduced schema. Non-interactive (stdin is null), so
    // there is no prompt to answer.
    let before: Vec<PathBuf> = migration_files(&work);
    a += 1;
    let mut cmd = Command::new(&sky);
    cmd.arg("db")
        .arg("migrate")
        .arg("--gen")
        .arg("dropdetail")
        .current_dir(&work)
        .stdin(std::process::Stdio::null());
    for (k, v) in &env {
        cmd.env(k, v);
    }
    let out = match cmd.output() {
        Ok(o) => o,
        Err(e) => return GateOutcome::new(false, a, format!("spawn `sky db migrate --gen`: {e}")),
    };
    if !out.status.success() {
        return GateOutcome::new(
            false,
            a,
            format!(
                "`sky db migrate --gen` failed (exit {:?}):\n{}",
                out.status.code(),
                layer2::tail(&String::from_utf8_lossy(&out.stdout), 10)
            ),
        );
    }

    let after = migration_files(&work);
    let Some(generated) = after.iter().find(|p| !before.contains(p)) else {
        return GateOutcome::new(
            false,
            a,
            "`sky db migrate --gen` wrote no new migration file for a schema change".to_string(),
        );
    };

    let Some(json) = read_json(generated) else {
        return GateOutcome::new(
            false,
            a,
            format!(
                "generated migration {} is not readable JSON",
                generated.display()
            ),
        );
    };

    // The verdict: the drop is recorded as destructive AND is not in `ops`.
    a += 1;
    let destructive = json
        .get("destructive")
        .and_then(|d| d.as_array())
        .cloned()
        .unwrap_or_default();
    if destructive.is_empty() {
        fail.push(format!(
            "dropping a column must be QUARANTINED in the `destructive` array; the \
             generated migration has none: {json}"
        ));
    } else {
        let names: Vec<String> = destructive
            .iter()
            .map(|d| {
                format!(
                    "{}.{}/{}",
                    d.get("table").and_then(|x| x.as_str()).unwrap_or("?"),
                    d.get("column").and_then(|x| x.as_str()).unwrap_or("?"),
                    d.get("kind").and_then(|x| x.as_str()).unwrap_or("?"),
                )
            })
            .collect();
        if !names.iter().any(|n| n == "deliveries.detail/dropColumn") {
            fail.push(format!(
                "the quarantined entry must name the dropped column; got {names:?}"
            ));
        }
    }

    a += 1;
    let ops_len = json
        .get("ops")
        .and_then(|o| o.as_array())
        .map(|o| o.len())
        .unwrap_or(usize::MAX);
    if ops_len != 0 {
        fail.push(format!(
            "a destructive-only diff must produce ZERO active ops — anything in `ops` \
             would be APPLIED by `sky db migrate` and drop user data. Got {ops_len}: \
             {json}"
        ));
    }

    let _ = std::fs::remove_dir_all(&work);

    if fail.is_empty() {
        GateOutcome::new(
            true,
            a,
            "a dropped column is quarantined in `destructive` with zero active ops".to_string(),
        )
    } else {
        GateOutcome::new(false, a, fail.join(" | "))
    }
}

/// `db/migrations/*.json`, sorted.
fn migration_files(project: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(project.join("db/migrations"))
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().and_then(|x| x.to_str()) == Some("json"))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// Recursive copy, skipping build outputs. `sky-out`/`.skycache` must not come
/// along: the copy is built from a wiped slate so the source edit is observable.
fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let name = e.file_name();
        let n = name.to_string_lossy();
        if matches!(n.as_ref(), "sky-out" | ".skycache" | ".skydeps" | "_sky") {
            continue;
        }
        let src = e.path();
        let dst = to.join(&name);
        if src.is_dir() {
            copy_tree(&src, &dst)?;
        } else {
            std::fs::copy(&src, &dst)?;
        }
    }
    Ok(())
}

// sky-suites — the root `tests/` Sky.Test suites
// ---------------------------------------------------------------------------

/// Cases that actually RUN and pass across the root `tests/` suites. Measured:
/// **330**, across all 22 suites — every discovered suite now builds.
///
/// How the number was obtained: `scripts/sky-suites.sh --json <p>` writes one
/// `Sky.Test` report per suite; each report's `total` is that suite's case
/// count, and `Sky/Test.sky:385` emits `"assertions": 1` per case, so cases and
/// assertions are the same number by construction. Summing `total` over the
/// green suites gives 330:
///
/// ```text
///   Auth/AuthTest                 28    Live/PubsubTest                3
///   Core/CoreTest                 30    Live/SessionTest              18
///   Core/DictIntKeyTest            3    Server/HttpServerTest         43
///   Core/WebSocketTest            16    Sky/Core/RandomExtTest         6
///   Db/DbTest                     28    Sky/Core/StringInTest          9
///   Json/PipelinePanic372Test      3    Std/Db/DecoderTest             3
///   Lang/PatternTest              10    Std/UiAspectGridTest          16
///   Live/CounterTest              19    Std/UiInputCheckboxTest        3
///   Live/FormTest                 20    Std/UiMediaQueryTest          17
///   Std/UiPseudoClassTest         21    Std/UiTransitionAnimationTest 24
///   Sky/Core/PointFreePolyTest     4    Sky/Core/PureTest              6
/// ```
///
/// 330 is the count on a tree where [`SKY_SUITES_BLOCKED`] is EMPTY: the two
/// compiler defects that blocked `Sky/Core/PointFreePolyTest` (4 cases) and
/// `Sky/Core/PureTest` (6 cases) are fixed, so their 10 cases are no longer a
/// declared coverage loss and are counted here. When a block is lifted, this
/// constant rises by that suite's cases in the same commit — that is this
/// change: 320 + 4 + 6 = 330.
///
/// 330 -> 384 across the two issue-#174 Dict commits, which this constant had
/// not been raised for:
///
/// * `Core/DictTypedKeyTest` (20) — the typed-key decode. It landed without
///   raising this constant, so the gate was already failing on `main` by 20
///   before the change below; the arithmetic here absorbs it rather than
///   leaving a known-red gate for someone else to trip over.
/// * `Core/DictPolyKeyTest` (34) — the same decode through a key-polymorphic
///   helper, where the key type is erased.
///
/// 330 + 20 + 34 = 384, plus:
///
/// * `Core/KernelQualifierSigsTest` (9) — the RUNTIME leg for the 26 kernel-
///   qualifier members that gained a Sky signature. A signature changes
///   EMISSION, so "the checker now rejects the misuse" is only half a proof;
///   one of those members (`String.fromBytes`) built clean and silently
///   returned `""` until this suite ran it.
///
/// 384 + 9 = 393.
///
/// 393 -> 398:
///
/// * `Std/UiRenderConcatTest` (5) — the byte-identical regression fence for the
///   `renderNodeAs` append-on-empty optimization (Std.Ui Element->Html pass).
///   It pins the exact HTML of the four `++`-on-`[]` code paths the guards
///   touch (allAttrs, attrList, renderedChildren, collectTransitions), so a
///   change to any element's attributes / child order / style bytes turns it
///   red.
///
/// 393 + 5 = 398.
///
/// 398 -> 399:
///
/// * `Std/UiInputCheckboxTest` (+1) — a Std.Ui checkbox renders its model value
///   as the `checked` attribute alone (Elm semantics: the DOM is written only
///   when the rendered value changes; no client re-assert marker).
///
/// 398 + 1 = 399.
///
/// 399 -> 669:
///
/// * `Std/UiParserSafeNestingTest` (+270) — every Std.Ui container against
///   every child primitive, checking that `Ui.layout` output never holds a
///   nesting the HTML parser restructures (a block inside `<p>`, a link inside
///   a link, …), which made Sky.Spa SSR hydration refuse and rebuild the page.
///   The cases are generated from the container × child matrix, so the count is
///   the matrix size.
///
/// 399 + 270 = 669.
///
/// 669 -> 695:
///
/// * `Lang/AdtEqualityTest` (+26) — `==` / `/=` / `Test.equal` /
///   `Test.notEqual` on custom types compare the constructor, then the fields:
///   nullary vs nullary, fields, nested in a record / list / Maybe / Result /
///   tuple, `List.member`, a type from another module, a generic type
///   (v0.27.7). No `Set` case: `coverage-ledger`'s falsifier needs
///   `tests/conformance` to stay the sole Sky importer of `Sky.Core.Set`.
///
/// 669 + 26 = 695.
///
/// 695 -> 712:
///
/// * `Std/Ai/ProviderEndpointTest` (+17) — `Provider.chatWith` options and
///   adapter, `Provider.embed`, `Provider.wire`, the `Std.Ai.Local` values and
///   builders, and the `Std.Ai.Endpoint` resolution a program observes with no
///   engine (NotConfigured, an invalid slot, a redacted remote target, MODE=local
///   with a URL refused, a down remote never falling back to local) (v0.28.0).
///
/// 695 + 17 = 712.
///
/// 712 -> 806 (v0.28.0 phase 1 part B, recorded late: the constant was not
/// moved when these suites landed, so this gate read 806 against 712):
///
/// * `Std/Ai/EvalTest` (+35) and `Std/Ai/FailureTest` (+59).
///
/// 806 -> 862 (v0.28.0 phase 2, the model registry):
///
/// * `Std/Ai/RegistryTest` (+25), `Std/Ai/StoreTest` (+12), and the judge
///   journal, calibration, pairwise and report-codec cases of `EvalTest`
///   (+11) and the registry failures of `FailureTest` (+8).
///
/// 806 + 56 = 862.
///
/// 932 at the merge of the two v0.28.0 phase 2 parts, measured by the
/// `sky-suites` gate (36 suites). The dataset part adds `Std/Ai/DatasetTest`
/// (+25), `Std/Ai/ScrubTest` (+25), `Std/Ai/SyntheticTest` (+17), the bare
/// judge score case of `EvalTest` (+1) and the `DatasetInvalid` cases of
/// `FailureTest` (+2): 862 + 70 = 932.
/// 932 -> 956: measured by the `sky-suites` gate in v0.28.0 phase 2 part C
/// (+13 `tests/Std/Ai/PipelineTest.sky`, +6 `RegistryTest`, +2
/// `SyntheticTest`, +2 `DatasetTest`, +1 `EvalTest`), then 957 (+1
/// `EvalTest`: `JsonShape` reads a fenced answer), then 958 (+1
/// `DatasetTest`: `inspect` finds duplicates through the bounded spill set),
/// measured by the `sky-suites` gate (37 suites).
/// 958 -> 979 at the merge of v0.28.0 phase 3 (+17 `tests/Std/Ai/TrainTest.sky`,
/// +4 `FailureTest`: the round trip and the kind of `TrainingFailed` and
/// `TrainingCancelled`), measured by the `sky-suites` gate.
/// 979 -> 1032 in v0.28.0 phase 5 (+38 `tests/Std/Ai/DeviceTest.sky`, +5
/// `RegistryTest`: `allowOnDevice`, +4 `FailureTest`: the round trip and the
/// kind of `DeviceUnsupported` and `StorageDenied`, +6
/// `ProviderEndpointTest`: `chatStream`, `stream` and `read`), measured by the
/// `sky-suites` gate.
///
/// **1066 at the merge of v0.28.0 phases 4 and 5** (+34: `ServeTest` 9,
/// `TrainCloudTest` 12, `RegistryStoreTest` 5, and the phase 4 cases added to
/// `FailureTest` and `RegistryTest`), measured by the `sky-suites` gate (42
/// suites, every case green).
/// 1066 -> 1068 in the phase 4 live runs (+2 `ServeTest`: the tier image
/// runs the `serve` verb with an executable binary, and the deployed tier
/// stages its base with `SKY_AI_FETCH=on`), measured by the `sky-suites` gate.
/// 1068 -> 1074 with the device engine settings (+6 `DeviceTest`: GPU layers
/// skip a backend with no GPU, go to the server, fail typed for `DeviceOnly`,
/// zero layers run on the CPU; the offer's settings and a backend's `gpu`
/// decode).
/// 1074 -> 1092 with the Trace lifecycle and the local engine's drafts and
/// adapters (+10 `TraceTest`: facts, failed calls, keyed rows, kinds and
/// totals, currencies, the in-place migration, progress, a traced agent, a
/// custom stream's clock; +1 `EvalTest`: a run's candidate and judge rows;
/// +7 `ProviderEndpointTest`: `withDraft`, `withDraftTokens`, `withAdapters`
/// and their settings), measured by the `sky-suites` gate (43 suites).
/// 1092 -> 1109 with typed tools and structured answers (+17
/// `tests/Std/Ai/StructuredTest.sky`: `Codec.jsonSchema`, `Tool.typed`, the
/// tool schemas and `response_format` a provider sends, and a durable agent
/// with a typed tool call and a typed answer), 44 suites.
///
/// 695 -> 879 (v0.27.16):
///
/// * `Std/UiTaggedNodeTest` (+28) — `Ui.TaggedNode` renders a plain tag name as
///   itself and refuses script, embedding, foreign-root, table-internal and
///   void tags.
/// * `Std/UiParserSafeNestingTest` (+156) — the container x child matrix grows
///   from 12 x 22 to 15 x 28 (list item, description term and details
///   containers; details, list, list item, description, fieldset and custom
///   element children).
///
/// 695 + 28 + 156 = 879.
///
/// 1109 + 184 = 1293 at the merge of v0.27.17 into the v0.28.0 line (the
/// v0.27.16 Std.Ui suites above on top of the v0.28.0 count).
///
/// 1293 + 7 = 1300 with the native trainer: `Std/Ai/TrainTest` gains 7 cases
/// (17 -> 24: memory settings with env fallback, the calibrated estimate,
/// chunked loss, eval loss and peak memory per step).
///
/// 1300 + 4 = 1304 with the v0.29.2 Std.Money redesign: `Std/Ai/EvalTest`
/// +2 (a cost budget in another currency fails the gate, a price book in two
/// currencies is an InvalidSetting), `Std/Ai/SyntheticTest` +1 (a budget in
/// another currency than its book), `Std/Ai/TraceTest` +1 (Provider.cost of a
/// mixed book is an Err).
///
/// 1304 + 5 = 1309: `Std/UiCenterYInElTest` (a `centerY` child of a `Ui.el`
/// and of an `Input.button` gets vertical auto margins, a column keeps them,
/// a row keeps `align-self` and gets no auto margins).
///
/// 1309 + 22 = 1331: `Std/UiLayoutAuditTest` (the nearby wrapper is a column,
/// the grid layout context, a row's `height fill` stretch, labelled input
/// fill, `shrink` = `fit-content`, paragraph line spacing, one combined
/// `box-shadow`, no dead `align-self` / `min-width: 0`).
///
/// 1331 + 7 = 1338: `Std/UiFixedSizeTest` (a px width in a row or
/// wrappedRow and a px height in a column or el keep their size; the cross
/// axis and `fill |> maximum n` add nothing).
///
/// 1338 + 2 = 1340: `Std/UiHtmlTest` (`Ui.html` takes an `Html msg` and
/// renders the complete node in place, alone and inside a column).
///
/// 1340 + 11 = 1351: `Sky/Core/TaskTimeoutTest` (v0.30.0 `Task.timeout`,
/// `Task.remaining`, and `Sync.popWithin` under a deadline).
///
/// 1351 + 16 = 1367: `Std/BreakerTest` (v0.30.0 `Std.Breaker`: opens after
/// N, the refusal, a non-counting error, trials, concurrent counts).
///
/// 1367 + 39 = 1406: `Std/I18nTest` (v0.31.0 `Std.I18n` / `Std.I18n.Format`:
/// locales, plural rules, overrides, a `Text` through `Codec.auto`, CLDR
/// formatting, and the LocaleNotCompiled refusal).
///
/// 1406 + 50 = 1456: v0.33.0 auth and crypto suites, `tests/Jwt` (28: strict
/// decode, `decodeWith`, EdDSA, HS256 secret floor), `tests/Crypto` (10:
/// `hmacSha256Verify`, legacy hash names, Argon2id) and
/// `tests/Auth/AuthHardeningTest` (12: one login refusal, limits, rehash).
///
/// 1456 + 3 = 1459: v0.33.0 `tests/Std/Db/InsertRowOnlyTest` (3:
/// `Db.insertRowOnly` drops an unlisted column, a case variant of an allowed
/// name, and plain `insertRow` writing every key).
///
/// 1459 + 9 = 1468: `tests/Pubsub/TopicTest` (v0.33.0 typed pub/sub topics:
/// member names, the codec round trip, a payload in another shape refused).
///
/// 1468 + 12 = 1480: `tests/Core/IntOverflowTest` (v0.33.0 checked Int: the
/// edges of the range, the `Math.wrap*` functions, `String.toInt` past the
/// range, Float-to-Int inside it, `List.range` up to the largest Int).
///
/// 1480 + 15 = 1495: `tests/Crypto/HybridTest` (v0.33.0 `Std.Crypto.Kx.Hybrid`,
/// X-Wing: a draft vector, the round trip, implicit rejection, refusals,
/// redaction).
///
/// 1495 + 10 = 1505: `tests/Crypto/NoiseHybridTest` (v0.33.0 hybrid Noise,
/// IKhfs with X-Wing: round trips on both suites, sizes, names, refusal of a
/// classical peer both ways, of another suite and of a changed message).
///
/// 1505 + 3 = 1508: `tests/Std/SessionTest` (#374 `Std.Session`: `get`,
/// `update` and a `withMaxBytes` state outside a web request are the typed
/// `session` / `NoSession` error).
///
/// 1508 + 4 = 1512: `tests/Std/Db/UpdateByIdOnlyTest` (v0.33.0
/// `Db.updateByIdOnly`: an unlisted column and a case variant of an allowed
/// name are not written, no allowed key fails, plain `updateById` writes
/// every key).
///
/// 1512 + 1 = 1513: the same suite, `updateById` with an empty Dict fails
/// with `InvalidInput` before any SQL and changes nothing.
///
/// 1513 + 3 = 1516: `tests/Sky/Core/SecretEqualityTest` (v0.33.0: a Secret
/// compared through an unannotated generic wrapper that [E2018] cannot see
/// gives the right answer, by the runtime's constant-time `secretEq`).
///
/// 1516 + 13 = 1529: the Std.Audit, Std.Auth.Totp and Std.Auth.Passkey
/// cases (#410, #411), measured by the `sky-suites` gate on 2026-12-11.
/// 1529 + 1 = 1530: v0.34.2 `tests/Std/AuditTest` (a store with
/// `withRetention` / `keepForever` and a file with `withRotation` open,
/// record and verify).
/// 1530 + 2 = 1532: v0.34.2 `tests/Std/AuditTest` (withRetention on a file
/// and withRotation on a store are refused when the log opens).
/// 1532 + 8 = 1540: v0.34.5 `tests/Sky/Core/StringAnyAllTest` (#470,
/// `String.any` / `String.all`).
/// 1540 + 12 = 1552: v0.34.5 `tests/Jwt/JwtEs256Test` (#376, ES256: the
/// RFC 7515 A.3 vector, a round trip, alg confusion, wrong shapes).
/// 1552 + 4 = 1556: v0.34.5 `tests/Sky/Core/SystemExecutableTest`
/// (`System.executable`: a path, absolute, an existing file, stable).
/// 1556 + 8 = 1564: v0.35.6 `tests/Core/Http/OriginTest` (the canonical
/// text of a literal origin, the `Http.atOrigin` URL, `Http.withQuery`).
pub const SKY_SUITES_EXPECTED: u64 = 1564;

/// Suites that are discovered and RUN, but whose failure does not fail the
/// gate, because the defect is in the **compiler**, not in the suite.
///
/// This is a declared block with teeth, modelled on `reject`'s
/// `known_leniency` and on `registry::BLOCKED`, and it is deliberately not a
/// skip:
///
/// * the suite is still discovered and still executed — a block never removes
///   a suite from the run, so the failure stays visible in CI logs;
/// * its cases count as **ZERO**, so blocking can never preserve a coverage
///   number (the loss shows up as a smaller [`SKY_SUITES_EXPECTED`]);
/// * if a blocked suite starts **passing**, the gate FAILS and demands the
///   entry be deleted. A block cannot outlive the bug it names;
/// * it **EXPIRES**. Past the third field's date the gate FAILS with nobody in
///   the loop, exactly as `registry::BLOCKED` does. Without this a block is a
///   parking space: the two compiler defects below are real and fixable, and
///   the only thing that reliably converts "known bug" into "fixed bug" is a
///   date that turns CI red on its own.
///
/// An entry here is a coverage loss that must be declared in the ledger.
///
/// Format: `(suite, reason, expires YYYY-MM-DD)`.
/// EMPTY as of the fix for the two compiler codegen defects these entries
/// named. Both were ONE root cause: `lower_var` stamped the caller's expected
/// type onto a bare `Ident` for a kernel referenced as a VALUE, so
/// `coerce_if_needed` saw `x.ty == expected`, inserted nothing, and the raw
/// `any`-based runtime symbol reached a typed Go slot. `kernel_value_eta`
/// (eta-expansion via `kernel_partial`, arity >= 1) and `nullary_kernel_value`
/// (`any`-typed call + coercion, arity 0) close it; both key on the SLOT, so
/// the `coerce-floor` delta is zero. `Sky/Core/PointFreePolyTest` (4 cases) and
/// `Sky/Core/PureTest` (6 cases) now pass and are counted in
/// [`SKY_SUITES_EXPECTED`], which rose 320 -> 330 in the same commit.
pub const SKY_SUITES_BLOCKED: &[(&str, &str, &str)] = &[];

/// The root `tests/` Sky.Test suites — 22 suites in subdirectories of ONE Sky
/// project (`tests/sky.toml`).
///
/// These had no runner and had NEVER executed. `scripts/conformance.sh` looks
/// like it covered them, but its `PROJ` is `tests/conformance` and its loop
/// globs `tests/*Test.sky` relative to that, so it only ever saw
/// `tests/conformance/tests/`. The root suites live one directory deeper than
/// a flat glob can reach; `scripts/sky-suites.sh` discovers RECURSIVELY.
pub fn sky_suites(ctx: &GateCtx) -> GateOutcome {
    let json = scratch(&ctx.repo_root).join("sky-suites.json");
    let _ = std::fs::remove_file(&json);

    let run = match sh(
        &ctx.repo_root,
        "scripts/sky-suites.sh",
        &["--json".into(), json.display().to_string()],
    ) {
        Ok(r) => r,
        Err(e) => return GateOutcome::new(false, 0, e),
    };

    let Some(v) = read_json(&json) else {
        // The script ran but produced no machine-readable result. That is a
        // FAIL, not a pass-by-exit-code: the verdict comes from the file, never
        // from stdout.
        return GateOutcome::new(
            false,
            0,
            format!(
                "sky-suites.sh produced no JSON at {} (exit {:?}); \
                 verdict refused — the gate asserts on the result file, not on stdout",
                json.display(),
                run.code
            ),
        );
    };

    let suites_run = u(&v, "suites_run");
    let empty = Vec::new();
    let suites = v.get("suites").and_then(|s| s.as_array()).unwrap_or(&empty);

    let mut cases = 0u64;
    let mut failed = 0u64;
    let mut suites_failed = 0u64;
    let mut broken: Vec<String> = Vec::new();
    let mut stale_blocks: Vec<String> = Vec::new();
    let mut seen_blocked: Vec<&str> = Vec::new();

    for s in suites {
        let name = s.get("name").and_then(|n| n.as_str()).unwrap_or("?");
        let exit_code = s.get("exit_code").and_then(|c| c.as_i64()).unwrap_or(-1);
        let report = s.get("report").and_then(|r| r.as_str()).unwrap_or("");
        let rep = read_json(Path::new(report));

        if let Some((blocked_name, _, _)) = SKY_SUITES_BLOCKED.iter().find(|(n, _, _)| *n == name) {
            seen_blocked.push(blocked_name);
            // THE tooth: a block that no longer describes reality is a lie in
            // the ledger. If the suite now runs green, the gate goes red and
            // names the entry to delete — a block cannot outlive its bug.
            let green = exit_code == 0 && rep.as_ref().is_some_and(|r| u(r, "failed") == 0);
            if green {
                stale_blocks.push(name.to_string());
            }
            // Cases count as ZERO either way: blocking must never preserve a
            // coverage number.
            continue;
        }

        // A suite whose per-case report is missing or unreadable contributes
        // ZERO cases and is counted FAILED. Treating it as "skipped" is the
        // silent-shrink path that lets a suite stop running and still pass.
        let Some(rep) = rep else {
            suites_failed += 1;
            broken.push(format!("{name} (no per-case report)"));
            continue;
        };
        cases += u(&rep, "total");
        failed += u(&rep, "failed");
        if exit_code != 0 || u(&rep, "failed") > 0 {
            suites_failed += 1;
            broken.push(name.to_string());
        }
    }

    // A blocked entry naming a suite that was never discovered is a dead block:
    // it silently subtracts from the expected count forever. Same failure mode
    // as a mutation whose `from` string no longer exists.
    // A block that outlived its declared deadline fails, with nobody in the
    // loop. Same contract as `registry::BLOCKED`, and a malformed date reads as
    // expired for the same reason: a typo must not buy an unbounded block.
    let today = crate::harness::registry::today_epoch_day();
    let expired: Vec<String> = SKY_SUITES_BLOCKED
        .iter()
        .filter(|(_, _, exp)| {
            crate::harness::registry::parse_ymd(exp).is_none_or(|day| today >= day)
        })
        .map(|(n, _, exp)| format!("{n} (expired {exp})"))
        .collect();
    if !expired.is_empty() {
        return GateOutcome::new(
            false,
            cases,
            format!(
                "{} suite block(s) EXPIRED: {}. A block is a deadline, not a parking \
                 space: fix the compiler defect and delete the entry (raising \
                 SKY_SUITES_EXPECTED), or re-declare the block with a new date and a \
                 reason that survives review.",
                expired.len(),
                expired.join(", ")
            ),
        );
    }

    let dead: Vec<&str> = SKY_SUITES_BLOCKED
        .iter()
        .map(|(n, _, _)| *n)
        .filter(|n| !seen_blocked.contains(n))
        .collect();
    if !dead.is_empty() {
        return GateOutcome::new(
            false,
            cases,
            format!(
                "SKY_SUITES_BLOCKED names {} suite(s) that discovery did not find: {}. \
                 Delete the dead entry (and raise SKY_SUITES_EXPECTED) or fix discovery.",
                dead.len(),
                preview(&dead)
            ),
        );
    }
    if !stale_blocks.is_empty() {
        let refs: Vec<&str> = stale_blocks.iter().map(String::as_str).collect();
        return GateOutcome::new(
            false,
            cases,
            format!(
                "{} blocked suite(s) now PASS: {}. The compiler defect they name is fixed — \
                 delete the SKY_SUITES_BLOCKED entry and raise SKY_SUITES_EXPECTED by that \
                 suite's case count in the same commit.",
                refs.len(),
                preview(&refs)
            ),
        );
    }

    // EXACT, never `>=`. A suite that stops being discovered, or a case that
    // stops being emitted, shrinks `cases` and fails here.
    if cases != SKY_SUITES_EXPECTED {
        return GateOutcome::new(
            false,
            cases,
            format!(
                "expected EXACTLY {SKY_SUITES_EXPECTED} sky-suite cases, got {cases} \
                 across {suites_run} discovered suite(s). If cases were deliberately added \
                 or removed, update SKY_SUITES_EXPECTED in harness/bodies.rs in the same commit."
            ),
        );
    }
    if failed > 0 || suites_failed > 0 {
        return GateOutcome::new(
            false,
            cases,
            format!(
                "{failed} failing case(s); {suites_failed} suite(s) red: {}",
                preview(&broken.iter().map(String::as_str).collect::<Vec<_>>())
            ),
        );
    }

    // The blocked suites are named in the PASS line ON PURPOSE. A green row
    // that silently omits them would read as "22 of 22 suites green", which is
    // the misreading the whole declared-block design exists to prevent.
    let detail = if SKY_SUITES_BLOCKED.is_empty() {
        format!("{cases} cases across {suites_run} suites, all green")
    } else {
        let names: Vec<String> = SKY_SUITES_BLOCKED
            .iter()
            .map(|(n, _, exp)| format!("{n} (until {exp})"))
            .collect();
        format!(
            "{cases} cases green across {} of {suites_run} discovered suites; \
             {} suite(s) BLOCKED on compiler codegen defects and contributing ZERO cases: {}",
            suites_run as usize - SKY_SUITES_BLOCKED.len(),
            SKY_SUITES_BLOCKED.len(),
            names.join(", ")
        )
    };
    GateOutcome::new(true, cases, detail)
}

// ─────────────────────────────────────────────────────────────────────────────
// lsp — the Neovim editor-parity suite, as a registered gate
// ─────────────────────────────────────────────────────────────────────────────

/// The EXACT number of editor-parity cases: 17 single-fixture symbol-class
/// cases (`scripts/lsp-test-nvim.lua`) + 32 corpus cases across the
/// `multimodule` / `diagnostics` / `realapp` groups (`lsp-corpus-nvim.lua`) +
/// 3 `realffi` cases on `examples/13-skyshop`'s Stripe FFI surface
/// (`lsp-test-skyshop.lua`, wired in v0.29.0: before then the driver existed
/// and `docs/tooling/lsp.md` said this suite ran it, but nothing did).
///
/// `lsp_gate`'s CLI face deliberately does NOT assert a total — the script
/// cross-checks each corpus group against the count that group declares, and a
/// second hardcoded number there would be a second place to forget. The
/// REGISTRY needs one anyway: `expected` is how the harness distinguishes "the
/// suite ran and passed" from "the suite ran three cases and passed", and a
/// gate reporting 0 assertions is a FAIL (vacuous), never a pass.
pub const LSP_EXPECTED: u64 = 52;

/// The Neovim editor-parity suite.
///
/// Registered for one reason: until 2026-08-12 `lsp` was the only gate CI ran
/// under a `Gate —` step that declared no falsifying mutation, because the
/// registry is where mutations live and it was not in the registry. It was
/// therefore the one gate whose assertions nobody had ever proven could bite —
/// and when that question was finally asked, of 18 hover cases **4 passed
/// against a server that merely echoed the identifier under the cursor**. The
/// mutation this gate now declares reproduces exactly that class.
///
/// Two differences from the CLI face, both deliberate:
///
/// * **A missing `nvim` FAILS here.** `xtask lsp` prints a loud skip and exits
///   0 so a contributor without Neovim is not blocked; the harness cannot, and
///   `layer2`'s rule is the one that applies — *"a gate that cannot run has not
///   passed"*. The harness runs in CI and at release, where Neovim is a
///   declared dependency of the job.
/// * **The verdict comes from a FILE.** `--json` writes `{total, failures}`;
///   scraping the script's stdout for a verdict is what v2 §5.3(d) forbids.
pub fn lsp(ctx: &GateCtx) -> GateOutcome {
    use super::layer2;

    let have_nvim = Command::new("nvim")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !have_nvim {
        return GateOutcome::new(
            false,
            0,
            "nvim is not installed. The editor-parity suite did NOT run, so it \
             has not passed — install Neovim on this runner (the CLI face, \
             `xtask lsp`, still skips loudly for contributors without it).",
        );
    }

    // BUILD the compiler under test, and use the path CARGO reports.
    //
    // Not `layer2::sky_binary` (`sky-out/sky`) and not "the binary next to my
    // own executable" (what the CLI face does): both are artefacts somebody
    // else produced, and this gate's subject is the LSP server compiled from
    // the current tree. A gate that drives a prebuilt binary cannot see a
    // change to `sky-lsp` at all — which would also make this gate's declared
    // mutation VACUOUS by construction, certifying a falsifier that never
    // falsified anything.
    //
    // `--message-format=json` is how `scripts/lib/cargo-target.sh` answers the
    // same question: cargo names the executable it produced, so this is correct
    // under any `CARGO_TARGET_DIR`, `.cargo/config.toml` or profile without
    // reimplementing cargo's precedence rules. On an up-to-date tree the build
    // is a no-op and the record still carries the path.
    let built = Command::new("cargo")
        .args(["build", "--locked", "-p", "sky", "--message-format=json"])
        .current_dir(ctx.repo_root.join("rust"))
        .output();
    let sky = match built {
        Ok(o) if o.status.success() => {
            match String::from_utf8_lossy(&o.stdout)
                .lines()
                .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
                .filter_map(|v| v["executable"].as_str().map(PathBuf::from))
                .next_back()
            {
                Some(p) => p,
                None => {
                    return GateOutcome::new(
                        false,
                        0,
                        "cargo built `sky` but reported no executable path",
                    )
                }
            }
        }
        Ok(o) => {
            return GateOutcome::new(
                false,
                0,
                format!(
                    "cargo build -p sky failed: {}",
                    layer2::tail(&String::from_utf8_lossy(&o.stderr), 15)
                ),
            )
        }
        Err(e) => return GateOutcome::new(false, 0, format!("cargo build -p sky: {e}")),
    };
    let sky_dir = match sky.parent() {
        Some(d) => d.to_path_buf(),
        None => return GateOutcome::new(false, 0, "the sky binary has no parent directory"),
    };
    let path = match std::env::var("PATH") {
        Ok(p) => format!("{}:{p}", sky_dir.display()),
        Err(_) => sky_dir.display().to_string(),
    };

    let json = scratch(&ctx.repo_root).join("lsp-nvim.json");
    let _ = std::fs::remove_file(&json);
    let script = ctx.repo_root.join("scripts/lsp-test-nvim.sh");
    if !script.is_file() {
        return GateOutcome::new(false, 0, "missing scripts/lsp-test-nvim.sh");
    }
    let run = Command::new("bash")
        .arg(&script)
        .args(["--json".to_string(), json.display().to_string()])
        .current_dir(&ctx.repo_root)
        .env("PATH", path)
        .status();
    let code = match run {
        Ok(s) => s.code(),
        Err(e) => return GateOutcome::new(false, 0, format!("could not run the suite: {e}")),
    };

    let body = match std::fs::read_to_string(&json) {
        Ok(b) => b,
        Err(e) => {
            return GateOutcome::new(
                false,
                0,
                format!(
                    "the suite exited {code:?} but wrote no {} ({e}) — it died \
                     before reporting, which is not a pass",
                    json.display()
                ),
            )
        }
    };
    let parsed: serde_json::Value = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(e) => return GateOutcome::new(false, 0, format!("suite JSON is not JSON: {e}")),
    };
    let total = parsed["total"].as_u64().unwrap_or(0);
    let failures: Vec<String> = parsed["failures"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|v| v.as_str().unwrap_or_default().to_string())
                .collect()
        })
        .unwrap_or_default();

    if total != LSP_EXPECTED {
        return GateOutcome::new(
            false,
            total,
            format!(
                "the suite ran {total} cases; LSP_EXPECTED is {LSP_EXPECTED}. A case that \
                 stopped running is a case that stopped asserting — raise or lower the \
                 constant in the same commit as the corpus change."
            ),
        );
    }
    if !failures.is_empty() {
        return GateOutcome::new(
            false,
            total,
            format!(
                "{} of {total} editor-parity cases failed: {}",
                failures.len(),
                failures.join(", ")
            ),
        );
    }
    GateOutcome::new(
        true,
        total,
        format!("{total} Neovim editor-parity cases (17 symbol-class + 32 corpus + 3 realffi)"),
    )
}

// ─────────────────────────────────────────────────────────────────────────────
// coverage-ledger — the ratchet over the coverage ledger itself
// ─────────────────────────────────────────────────────────────────────────────

/// The number of checks `coverage_ledger::check_body` performs: one per surface
/// row verified, plus its four ratchet clauses (staleness, `surfaces_covered`
/// non-decreasing, per-surface `cover_new` non-decreasing, and every `weaker`
/// surface accounted by a `[[weakening]]` stanza).
///
/// It is EXACT, never a `>=`, for the same reason every other gate's count is:
/// `ty/tests/reject.rs` asserted `>= 13` against an actual 63, so deleting 50
/// corpus files kept it green. Here the analogous failure would be the ledger
/// silently losing surface rows while still reporting PASS. The constant moves
/// when the surface count moves — which is a real event that should be read,
/// not absorbed.
///
/// 147 -> 148: the checked-in `ledger.json` carries `surfaces_total: 144`
/// (`check_body` returns `surfaces.len() + 4`), but this constant still expected
/// 143. A surface was added and the ledger regenerated without bumping the
/// count here, so the `coverage-ledger` HARNESS gate reported `148/147 FAIL` —
/// invisibly, because only `release.yml`'s `harness --tier t1` runs that face
/// and `config-gates`' `coverage-ledger --check` (the `run()` path) does not
/// assert the count. Exactly the release-only-counting-gate latency this cycle
/// is closing; brought current here.
///
/// 151 -> 153: `sky config migrate` shipped — a new CLI verb and a new
/// registered `config-migrate` gate — which added two surfaces (`surfaces_total`
/// 147 -> 149), so `surfaces.len() + 4` is now 153.
///
/// 154 -> 155: the Sky.Spa partition landed the `Std.Spa` stdlib module
/// (`sky-stdlib/Std/Spa.sky`, config/app), which adds one surface
/// (`surfaces_total` 150 -> 151), so `surfaces.len() + 4` is now 155. The new
/// surface is registered-gate-uncovered by design — `Std.Spa` is config/Task-
/// shaped (see the DARK_MODULE_CEILING note in `corpus/stdlib.rs`) and is
/// covered instead by the Sky.Spa examples (`examples/60-spa-todos` …
/// `64-app-native`, built to wasm) and the kernel-surface gate.
///
/// 155 -> 159: the rest of the v0.22.0 Sky.Spa surface landed — the `Std.Native`
/// and `Std.Bundle` stdlib modules and the `spa-partition` / `spa-split` CLI
/// verbs — adding four surfaces (`surfaces_total` 151 -> 155), so
/// `surfaces.len() + 4` is now 159. The ratchet still holds (138 covered
/// >= Asserted); the new surfaces are example/kernel-covered as above.
///
/// 159 -> 162: the `kernel-members` drift gate registered its coverage surfaces
/// (`meta.kernel-members` CROSS_CUTTING + its GATE_SURFACES + CI_SURFACES entry),
/// adding three surfaces (`surfaces_total` 155 -> 158), so `surfaces.len() + 4`
/// is now 162. The ratchet still holds (139 covered >= Asserted).
///
/// 162 -> 163: the new `stdlib.Std.Image` surface (backend image resize, covered
/// by the `image` corpus battery — credited None -> Falsified). The ratchet still
/// holds (140 covered >= Asserted).
///
/// 163 -> 165: the auto-testing surfaces (`cli.fuzz`, credited None -> Falsified),
/// landed alongside the `sky doc --diagram` work. 161 surfaces verified, 141
/// covered — the ratchet still holds, `weaker` stays 0.
///
/// 165 -> 164: `cli.spa-diff-fuzz` retired — the differential-fuzzer verb folded
/// into `sky fuzz --target web:app` (one fuzz command). The surface is exempted
/// as a deprecated front door (its capability + the T2 `spa-diff-fuzz` gate are
/// unchanged), so it leaves the tally: 160 surfaces verified.
///
/// 164 -> 171: the durable-execution + LLM/agentic stdlib landed seven new
/// modules — `stdlib.Std.Durable` and `stdlib.Std.Ai.{Provider,Agent,Tool,Policy,
/// Trace,Memory.Pg}` — each one a surface (`surfaces_total` 160 -> 167), so
/// `surfaces.len() + 4` is now 171. The ratchet still holds (`weaker` stays 0):
/// every new surface is effect-shaped and registered-gate-uncovered by design
/// (see the `DARK_MODULE_CEILING` 67 -> 74 note in `corpus/stdlib.rs`), covered
/// instead by the Layer-2 integration tests `rust/crates/sky/tests/*_flow.rs`
/// (durable / durable_agent / durable_agent_tools / ai_policy_router / ai_trace /
/// ai_memory_pg / slack_agent) and the `examples/66-slack-agent` capstone.
///
/// 171 -> 172: v0.27.0 adds the `stdlib.Sky.Core.Tuple` module, one new surface
/// (`surfaces_total` 167 -> 168). It is covered by the conformance suite
/// `CoreHelpersConformanceTest.sky` and the Family-S corpus cases.
///
/// 172 -> 178: v0.27.0 phase 5A adds six stdlib modules, one surface each
/// (`surfaces_total` 168 -> 174): `stdlib.Std.Crypto.{Sign,Kx,Kdf,Noise,Cpace}`
/// and `stdlib.Std.Qr`. Each is covered by a conformance suite
/// (`CryptoPrimitives`, `Noise`, `Cpace`, `Qr`), by the Family-S corpus
/// surfaces `sign`/`kx`/`kdf`/`noise`/`cpace`/`qr`, and by Go vector tests in
/// `runtime-go/rt` (RFC 8032, RFC 7748, RFC 5869, cacophony IK, CPace draft
/// Appendix B.1, reference QR matrices).
///
/// 178 -> 179: v0.27.0 phase 5B adds the `stdlib.Std.Watch` module, one new
/// surface (the streaming process API extends the existing
/// `stdlib.Sky.Core.Process` surface, which adds none). It is covered by the
/// conformance suite `ProcessWatchConformanceTest.sky`, the Family-S corpus
/// surface `watch`, and the Go tests in `runtime-go/rt/watch_test.go`.
///
/// 179 -> 180: v0.27.0 phase 6B adds the `sky package` verb, one new surface
/// (`cli.package`; `surfaces_total` 175 -> 176). It is covered by the
/// `cli-verbs` gate (`package_refuses_a_release_it_cannot_ship` in
/// `rust/crates/sky/tests/cli_verb_flow.rs`) and the macOS release gate
/// `gate-native` (`native_shell_flow.rs`). The new `Std.Bundle` / `Std.Native`
/// members extend existing module surfaces and add none.
///
/// 180 -> 182: v0.27.0 phase 6C adds two stdlib modules, one surface each
/// (`surfaces_total` 176 -> 178): `stdlib.Std.Ui.Canvas` and
/// `stdlib.Std.Ui.Terminal`. Each is covered by the conformance suite
/// `UiCanvasConformanceTest.sky` (the exact SVG, the terminal element), the
/// Family-S corpus surfaces `canvas` / `terminal`, Go tests in
/// `runtime-go/rt` (`tui_scene_test.go`, `scene_client_test.go`,
/// `island_terminal_test.go`, `process_terminal_test.go`,
/// `term_screen_test.go`) and the browser e2e
/// `scripts/ui-canvas-terminal-e2e.sh`.
///
/// 182 -> 183: v0.27.0 adds the `stdlib.Std.Sync` module, one surface
/// (`surfaces_total` 178 -> 179), covered by the conformance suite
/// `SyncFileConformanceTest.sky`, the Family-S corpus surface `sync` and
/// `runtime-go/rt/sync_kernel_test.go` (run under `-race`).
///
/// 183 -> 184: v0.27.0 adds the `stdlib.Std.Nav` module, one surface
/// (`surfaces_total` 179 -> 180), covered by `runtime-go/rt/nav_test.go` and
/// `nav_client_test.go` (the URL rule, the Sky.Live tab delivery, the browser
/// client in node), the split tests in `rust/crates/sky/tests/spa_split_flow.rs`
/// (`a_server_arm_navigation_*`) and the browser e2e `scripts/nav-e2e.sh`
/// (Sky.Live and web:app, Chrome and WebKit).
///
/// 184 -> 194: measured by the `coverage-ledger` gate at the merge of the two
/// v0.28.0 phase 2 parts (`surfaces_total` 180 -> 190). The v0.28.0 Std.Ai
/// modules add one surface each, and this count had not recorded them: the
/// phase 1 modules (the ledger at the base of the merge had 185 surfaces),
/// `stdlib.Std.Ai.Registry` and `stdlib.Std.Ai.Store` (phase 2, registry part),
/// and `stdlib.Std.Ai.Dataset`, `stdlib.Std.Ai.Dataset.Scrub` and
/// `stdlib.Std.Ai.Dataset.Synthetic` (phase 2, dataset part). Each is covered
/// by its `tests/Std/Ai/*Test.sky` suite and its Family-S corpus surface.
///
/// 194 -> 195: measured by the `coverage-ledger` gate in v0.28.0 phase 2 part
/// C (`surfaces_total` 190 -> 191, the `stdlib.Std.Ai.Pipeline` surface,
/// covered by `tests/Std/Ai/PipelineTest.sky` and the `aipipeline` corpus
/// surface).
/// 195 -> 196 at the merge of v0.28.0 phase 3: `stdlib.Std.Ai.Train`, covered
/// by `tests/Std/Ai/TrainTest.sky` and the `aitrain` corpus surface.
/// 196 -> 197 in v0.28.0 phase 5: `stdlib.Std.Ai.Device`, covered by
/// `tests/Std/Ai/DeviceTest.sky`, the `aidevice` corpus surface and the
/// `ai-device-*` gates.
/// 197 -> 199 at the merge of v0.28.0 phases 4 and 5, measured by the
/// `coverage-ledger` gate: `stdlib.Std.Ai.Serve` and
/// `stdlib.Std.Ai.Cloud.Google`, covered by `tests/Std/Ai/ServeTest.sky`,
/// `tests/Std/Ai/TrainCloudTest.sky` and the `aiserve` and `aigooglecloud`
/// corpus surfaces.
/// 199 -> 200 in v0.29.0: `stdlib.Sky.Core.Array`, covered by
/// `tests/conformance/tests/ArrayConformanceTest.sky` (the `conformance` gate)
/// and `runtime-go/rt/array_trie_test.go`. 200 -> 204 in v0.29.0: `stdlib.Std.Xml`,
/// `stdlib.Std.Xml.Decode`, `stdlib.Std.Xml.Encode` and `stdlib.Std.Zip`, covered by
/// the Xml, Zip and CodecXml conformance suites, the `xml` and `zip` Family-S
/// surfaces and `runtime-go/rt/xml_kernels_test.go` / `zip_kernels_test.go`.
/// 204 -> 206 in v0.29.0: `stdlib.Std.Office.Xlsx` and `stdlib.Std.Office.Docx`,
/// covered by the OfficeXlsx and OfficeDocx conformance suites, the `office`
/// Family-S surface and `runtime-go/rt/office_xlsx_test.go` /
/// `office_docx_test.go`.
/// 206 -> 207 in v0.29.0: `stdlib.Std.Image.Canvas`, covered by the ImageCanvas
/// conformance suite, the `imagecanvas` Family-S surface and
/// `runtime-go/rt/canvas_kernels_test.go`.
/// 207 -> 210 in v0.30.0, measured by the `coverage-ledger` gate
/// (`surfaces_total` 203 -> 206): `cli.coverage` (`sky test --coverage`,
/// `sky fuzz --coverage`), `stdlib.Std.Admission` and `stdlib.Std.Breaker`,
/// each covered by its own tests and recorded in `docs/coverage/ledger.md`.
/// 210 -> 213 in v0.31.0, measured by the `coverage-ledger` gate
/// (`surfaces_total` 206 -> 209): `stdlib.Std.I18n`, `stdlib.Std.I18n.Format`
/// and `stdlib.Std.Html.Document`, covered by the I18n tests and conformance,
/// the Go document tests and the `i18n-e2e` / `document-e2e` browser gates.
/// 213 -> 216 in v0.33.0, measured by the `coverage-ledger` gate on
/// 2026-12-04 (`surfaces_total` 209 -> 212): `stdlib.Std.Csp`,
/// `stdlib.Std.Hsts` and `stdlib.Std.Crypto.Kx.Hybrid`.
/// 216 -> 217 in v0.33.0, measured by the `coverage-ledger` gate on
/// 2026-12-04 (`surfaces_total` 212 -> 213): `stdlib.Std.Session`.
/// 217 -> 220 in v0.34.0 (`surfaces_total` 213 -> 216): `stdlib.Std.Audit`,
/// `stdlib.Std.Auth.Totp` and `stdlib.Std.Auth.Passkey` (#410, #411).
/// 220 -> 221 in v0.35.6 (`surfaces_total` 216 -> 217):
/// `stdlib.Sky.Core.Http.Origin`.
pub const COVERAGE_LEDGER_EXPECTED: u64 = 221;

/// `xtask coverage-ledger --check`, run in-process.
///
/// In-process rather than shelling out, because the ledger's whole claim is
/// that it is recomputed from the tree; invoking a possibly-stale prebuilt
/// binary would let the gate measure a different tree than the one under test.
/// That is the same reasoning `denominators` records for calling
/// `render_doc_site_export` directly instead of running `sky doc --export`.
pub fn coverage_ledger(ctx: &GateCtx) -> GateOutcome {
    let (passed, assertions, detail) = crate::coverage_ledger::check_body(&ctx.repo_root);
    GateOutcome::new(passed, assertions, detail)
}

// ─────────────────────────────────────────────────────────────────────────────
// config-surface — the configuration surface, and its three defect counts
// ─────────────────────────────────────────────────────────────────────────────

/// One assertion per `sky.toml` key the compiler accepts (30), one per env
/// suffix it seeds into every program's prologue (23), plus the six fixed
/// clauses (staleness, no unresolvable read site, and one ratchet each for
/// `pre_binary_surfaces`, `seeded_without_reader`, `documented_without_reader`
/// and `read_without_doc`).
///
/// EXACT, never a `>=`, for the reason every count here is exact: `reject.rs`
/// asserted `>= 13` against an actual 63, so deleting 50 corpus files kept it
/// green. The analogous failure here is the derivation silently losing keys —
/// which would make the ratchet clauses pass over an empty set — and it is
/// exactly what this constant catches, because a lost key moves the number.
///
/// It MOVES when the configuration surface moves, which is a real event that
/// should be read rather than absorbed: a new `sky.toml` key or a new seeded
/// default is precisely the thing `docs/tooling/config-architecture.md` is
/// trying to stop happening.
/// **52 since v0.33.0**: `[security] csrf` no longer seeds the `CSRF` suffix
/// (turning CSRF off is code only), so one seeded suffix left the census.
pub const CONFIG_SURFACE_EXPECTED: u64 = 52;

/// `xtask config-surface --check`, run in-process.
///
/// In-process rather than shelling out, for the same reason `coverage_ledger`
/// is: the measurement's whole claim is that it was recomputed from THIS tree,
/// and a prebuilt binary might have been built from another one.
pub fn config_surface(ctx: &GateCtx) -> GateOutcome {
    let (passed, assertions, detail) = crate::config_surface::check_body(&ctx.repo_root);
    GateOutcome::new(passed, assertions, detail)
}

/// `xtask kernel-members` — the kernel-metadata drift gate. It proves the
/// compiler's kernel-member tables (`KERNEL_FUNCTIONS` / `PRELUDE_QUALIFIERS`)
/// and the stdlib `.sky` `exposing` lists are a faithful SUPERSET of the
/// runtime's real `rt.<Mod>_<fn>` exports — the invariant the qualified-member
/// reject (`resolve.rs::reject_unknown_kernel_member`) depends on for ZERO false
/// positives. A member added to a table with no runtime symbol (`parallelMap`),
/// or a real runtime member missing from `KERNEL_FUNCTIONS` (which the reject
/// would then wrongly refuse), turns it red. Moves when the kernel surface moves
/// — a real event that must be read, not absorbed.
pub const KERNEL_MEMBERS_EXPECTED: u64 = 116;

/// One assertion per tracked `.sky` file under `sky-stdlib/`, `sky-bundled/`,
/// `apps/`, `examples/` and `templates/`. EXACT: it moves when such a file is
/// added or removed, measured by running the gate. 395 -> 396 in v0.29.0:
/// `sky-stdlib/Sky/Core/Array.sky`. 396 -> 400: `sky-stdlib/Std/Xml.sky`,
/// `Std/Xml/Decode.sky`, `Std/Xml/Encode.sky` and `Std/Zip.sky`. 400 -> 402:
/// `sky-stdlib/Std/Office/Xlsx.sky` and `Std/Office/Docx.sky`. 402 -> 403:
/// `sky-stdlib/Std/Image/Canvas.sky`. 403 -> 401: `examples/simple` and
/// `examples/test_pkg` removed in the v0.29.0 repo tidy.
pub const FMT_CLEAN_EXPECTED: u64 = 419; // 418 -> 419 in v0.35.6: sky-stdlib/Sky/Core/Http/Origin.sky; 415 -> 418 in v0.34.0 (measured 2026-12-11): sky-stdlib/Std/Audit.sky, Std/Auth/Totp.sky, Std/Auth/Passkey.sky; 414 -> 415 in v0.33.0 (measured 2026-12-04): sky-stdlib/Std/Session.sky; 413 -> 414 in v0.33.0 (measured 2026-12-04): sky-stdlib/Std/Crypto/Kx/Hybrid.sky; 411 -> 413 in v0.33.0 (measured 2026-12-03): sky-stdlib/Std/Csp.sky, Std/Hsts.sky; 407 -> 411 in v0.31.0: sky-stdlib/Std/I18n.sky, Std/I18n/Format.sky, Std/Html/Document.sky, examples/78-i18n-booking/src/Main.sky; 405 -> 407 in v0.30.0, measured by the `fmt-clean` gate: sky-stdlib/Std/Admission.sky and Std/Breaker.sky; 401 -> 405: examples/77-demo-expenses (three src modules, one tests suite)

/// Every tracked `.sky` file in scope is already `sky fmt`-clean.
pub fn fmt_clean(ctx: &GateCtx) -> GateOutcome {
    let (passed, assertions, detail) = crate::fmt_gate::check_clean(&ctx.repo_root);
    GateOutcome::new(passed, assertions, detail)
}

/// `xtask kernel-shape` (v0.33.0 P14): each stdlib kernel's Sky annotation
/// against the runtime. One assertion per call case (two per pure first-order
/// kernel the gate can call, one for a kernel with no parameter) and one per
/// typed twin whose result is compared. EXACT: it moves when the kernel
/// surface moves. Measured 2026-12-04 by running the gate (364 since
/// P15a2: `Live.lifecycle` returns its argument and is called). 400 since
/// 2026-12-06: the gate builds a `Secret` argument, so the credential
/// kernels that take one since v0.33.0 (`Auth.hashPassword`,
/// `verifyPassword`, `passwordStrength`, `hashArgon2id`, and the other
/// Secret-keyed kernels) are called again; 168 kernels, 336 cases, 64 twins.
/// 415 since 2026-12-11, measured by the gate (169 kernels, 338 cases, 77
/// twins): `Std.Auth.Totp.codeRaw` (#411) is a pure kernel the gate calls (+2
/// cases), and the typed runtime entry points of #230 (d55a1a367) add 13
/// typed twins. 419 since 2026-12-26 (v0.34.5, measured by the gate: 171
/// kernels, 342 cases, 77 twins): `Crypto.ecdsaP256Sign` and
/// `Crypto.ecdsaP256Verify` (#376) are pure first-order kernels the gate
/// calls (+2 cases each). 421 since v0.35.6 (measured by the gate: 172
/// kernels, 344 cases, 77 twins): a pure `Sky.Core.Http.Origin` kernel the
/// gate calls (+2 cases).
pub const KERNEL_SHAPE_EXPECTED: u64 = 421;

/// Every stdlib kernel returns what its annotation says.
pub fn kernel_shape(ctx: &GateCtx) -> GateOutcome {
    let (passed, assertions, detail) = crate::kernel_shape::check_body(&ctx.repo_root);
    GateOutcome::new(passed, assertions, detail)
}

pub fn kernel_members(ctx: &GateCtx) -> GateOutcome {
    let (passed, assertions, detail) = crate::kernel_members::check_body(&ctx.repo_root);
    GateOutcome::new(passed, assertions, detail)
}

/// One assertion per observed cell, one per census entry the manifest must
/// bucket, three per covered setting (the declared default, the
/// arm-distinguishability check, and — where a builder exists — the
/// `builder_reaches_runtime` verdict), plus the pre-flight sentinel check and
/// the two fixed clauses.
///
/// EXACT, never a `>=`, and it MOVES when the matrix moves. That is the point:
/// a cell quietly disappearing is how a matrix stops protecting a setting while
/// still reporting green, and `reject.rs` shipped exactly that shape — `>= 13`
/// against an actual 63, so deleting 50 corpus files kept it green.
///
/// It also moves when `config-surface`'s census moves, which is deliberate:
/// this gate's coverage claim is stated *against* that census, so a new
/// `sky.toml` key has to be bucketed here before either gate is green again.
/// **91 since v0.33.0**: the `CSRF` suffix left `config-surface`'s census
/// (`[security] csrf` is ignored, not seeded), so its census entry is gone.
pub const CONFIG_MATRIX_EXPECTED: u64 = 91;

/// `xtask config-matrix --check`, run in-process.
///
/// In-process for the same reason `config_surface` is: the measurement's whole
/// claim is that it was observed from binaries THIS tree's compiler built, and
/// a prebuilt xtask might have been built from another one.
pub fn config_matrix(ctx: &GateCtx) -> GateOutcome {
    let (passed, assertions, detail) = crate::config_matrix::check_body(&ctx.repo_root);
    GateOutcome::new(passed, assertions, detail)
}

// ─────────────────────────────────────────────────────────────────────────────
// config-migration — the legacy→withX migration table, cross-checked
// ─────────────────────────────────────────────────────────────────────────────

/// One assertion per Sky.Config env target that must be covered by a migration
/// row (8 `configKeyToEnvSuffix` suffixes + 2 `configKeyToLiteralEnv`
/// literals), one per builder-label coverage direction (8 + 8), and one per
/// migration row that names a legacy `sky.toml` key (18): 8+2+8+8+18 = 44.
///
/// EXACT, never `>=`, and it MOVES when the config surface moves — a new
/// `withX` builder adds a suffix (and its label and its migration row), which
/// is precisely the event this gate exists to force through the migration
/// table. `reject.rs` shipped `>= 13` against an actual 63; an exact count is
/// what stops a shrinking set passing green.
/// **51 since 2026-08-24**: the v0.22.0 Sky.Spa/Bundle config surface added
/// three migration-covered entries (+3), so the exact count moves 48 -> 51 —
/// 9 suffixes + 6 literals covered, 9 builder labels matched, 18 legacy keys
/// classified.
/// **54 since v0.29.1 (2026-10-31)**: the telemetry redaction work added one
/// migration-covered suffix (`TELEMETRY_QUERY_KEYS`, with its
/// `Sky.Config.withTelemetryQueryKeys` builder label). The gate measures +3:
/// 10 suffixes + 6 literals covered, 10 builder
/// labels matched, 18 legacy keys classified.
/// **60 since v0.33.0**: `Sky.Config.withTelemetryUrl` and
/// `withTelemetryClientIp` add two migration-covered suffixes
/// (`TELEMETRY_URL`, `TELEMETRY_CLIENT_IP`), +3 each: 12 suffixes + 6
/// literals covered, 12 builder labels matched, 18 legacy keys classified.
pub const CONFIG_MIGRATION_EXPECTED: u64 = 60;

/// `xtask config-migration`, run in-process. In-process for the same reason
/// `config_surface` is: it recomputes the cross-language coverage from THIS
/// tree's sources (the Go maps + the Rust table), and a prebuilt binary might
/// have read another tree's.
pub fn config_migration(ctx: &GateCtx) -> GateOutcome {
    let (passed, assertions, detail) = crate::config_migration_gate::check_body(&ctx.repo_root);
    GateOutcome::new(passed, assertions, detail)
}

/// One assertion per fixture end-to-end check (17: start-dirty, count, wrote,
/// keys-left, two residual survivals, dropped/kept sections, exposed, imported,
/// binding, four generated `withX`, re-check clean) + 3 for the 19-skyforum
/// real-project plan (keys recognised, builders generated, no write) = 20.
///
/// EXACT: a change that adds or drops one of the migration's observable effects
/// moves this count, which is the event the gate exists to force review of.
pub const CONFIG_MIGRATE_EXPECTED: u64 = 20;

/// `xtask config-migrate`, run in-process — it drives `project::config_migrate`
/// against an in-code fixture and a copy of `examples/19-skyforum`, both read
/// from THIS tree.
pub fn config_migrate(ctx: &GateCtx) -> GateOutcome {
    let (passed, assertions, detail) = crate::config_migrate_gate::check_body(&ctx.repo_root);
    GateOutcome::new(passed, assertions, detail)
}

// ---------------------------------------------------------------------------
// Analytics observability gates.
//
// Four gates over `runtime-go/rt/analytics_observability_gate_test.go`, added
// with the two defects an adversarial review found on 2026-08-17:
//
//   * the analytics retention pruner recovered at its goroutine's TOP LEVEL,
//     so the first panic killed retention for the process lifetime, silently;
//     and it discarded every `Exec` error, so a pruner that had never deleted
//     a row looked identical to a healthy one.
//   * the console's Analytics tab ran unbounded, unindexed scans of
//     `analytics_events` on every load, on a connection pool SHARED with the
//     session store — the observability surface degrading the thing it
//     observes. The right-to-erasure DELETE was a full scan for the same
//     reason: neither subject column was indexed.
//
// Each gate runs ONE Go test and reads the `ASSERTIONS: <n>` line that test
// prints. Counting is delegated to the test rather than to a source scan
// because these assertions are dynamic (three per statement in
// `consoleAnalyticsStatements`), and a source-counted total would go stale the
// moment a statement is added — the failure mode the exact-count rule exists
// to prevent.
// ---------------------------------------------------------------------------

/// Runs one Go test in `runtime-go` and returns its verdict + the assertion
/// count it printed.
///
/// A missing / unrunnable Go toolchain is a **FAIL naming what to install**,
/// never a skip: "a gate that cannot run has not passed". A test that ran but
/// printed no `ASSERTIONS:` line is also a fail — a body that cannot establish
/// a count reports 0, and 0 is vacuous.
fn go_analytics_gate(ctx: &GateCtx, test: &str, expected: u64) -> GateOutcome {
    go_runtime_gate(ctx, "./rt/", test, expected)
}

/// Runs one Go test in a named `runtime-go` package.
///
/// `go_analytics_gate` delegates here rather than the two existing side by
/// side: the periodic-goroutine gates added later live in `./rt/hub/` and
/// `./rt/jobs/`, which cannot import `rt`, so the package had to become a
/// parameter. Everything else about the contract is unchanged — a missing Go
/// toolchain FAILS naming what to install, and a test that printed no
/// `ASSERTIONS:` line fails rather than reporting a vacuous 0.
fn go_runtime_gate(ctx: &GateCtx, pkg: &str, test: &str, expected: u64) -> GateOutcome {
    let dir = ctx.repo_root.join("runtime-go");
    if !dir.is_dir() {
        return GateOutcome::new(false, 0, format!("{} does not exist", dir.display()));
    }
    // `go test -timeout` is the inner bound (it dumps stacks and NAMES the hung
    // test); the harness budget is the outer one.
    let out = Command::new("go")
        .args([
            "test",
            "-count=1",
            "-timeout",
            "300s",
            "-run",
            &format!("^{test}$"),
            "-v",
            pkg,
        ])
        .current_dir(&dir)
        .env_remove("GOFLAGS")
        .stdin(std::process::Stdio::null())
        .output();

    let o = match out {
        Ok(o) => o,
        Err(e) => {
            return GateOutcome::new(
                false,
                0,
                format!(
                    "could not run `go test` for {test}: {e}. Install the Go toolchain \
                     (https://go.dev/dl/) — this gate measures the Go runtime and cannot \
                     be established without it."
                ),
            )
        }
    };
    go_runtime_output(test, expected, o)
}

/// Preserve both diagnostic streams while counting assertions only on stdout.
fn go_runtime_output(test: &str, expected: u64, o: std::process::Output) -> GateOutcome {
    let stdout = String::from_utf8_lossy(&o.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&o.stderr);
    let failure_output = |limit| {
        format!(
            "stdout:\n{}\nstderr:\n{}",
            super::layer2::tail(&stdout, limit),
            super::layer2::tail(&stderr, limit)
        )
    };
    let counted = stdout
        .lines()
        .find_map(|l| l.trim().strip_prefix("ASSERTIONS:"))
        .and_then(|n| n.trim().parse::<u64>().ok());

    let Some(n) = counted else {
        return GateOutcome::new(
            false,
            0,
            format!(
                "{test} printed no `ASSERTIONS: <n>` line, so no count could be \
                 established (exit {:?}):\n{}",
                o.status.code(),
                failure_output(25)
            ),
        );
    };
    if n != expected {
        return GateOutcome::new(
            false,
            n,
            format!(
                "{test} reported {n} assertions, expected EXACTLY {expected}. If an \
                 assertion was deliberately added or removed, update the gate's \
                 `expected` in harness/registry.rs in the same commit.\n{}",
                failure_output(30)
            ),
        );
    }
    if o.status.success() {
        GateOutcome::new(true, n, format!("{test}: {n} assertions green"))
    } else {
        GateOutcome::new(
            false,
            n,
            format!(
                "{test} failed (exit {:?}):\n{}",
                o.status.code(),
                failure_output(30)
            ),
        )
    }
}

/// Two: the loop survived the panic (>= 3 cycles), and the panic was logged.
pub const ANALYTICS_RETENTION_PANIC_EXPECTED: u64 = 2;

pub fn analytics_retention_survives_a_panic(ctx: &GateCtx) -> GateOutcome {
    go_analytics_gate(
        ctx,
        "TestAnalyticsRetentionSurvivesAPanic",
        ANALYTICS_RETENTION_PANIC_EXPECTED,
    )
}

/// Three: exactly one Exec, a warn was emitted, and it carries the driver's
/// message.
pub const ANALYTICS_PRUNE_ERRORS_EXPECTED: u64 = 3;

pub fn analytics_prune_errors_are_reported(ctx: &GateCtx) -> GateOutcome {
    go_analytics_gate(
        ctx,
        "TestAnalyticsPruneErrorsAreReported",
        ANALYTICS_PRUNE_ERRORS_EXPECTED,
    )
}

/// Twenty: the statement list covers the handler (1), three per statement in
/// `consoleAnalyticsStatements` — LIMIT, window, plan — (15), the revenue cap
/// binds and still returns data (2), the total is capped (1), and the tab
/// renders inside its budget (1).
pub const CONSOLE_ANALYTICS_BOUNDED_EXPECTED: u64 = 20;

pub fn console_analytics_queries_are_bounded(ctx: &GateCtx) -> GateOutcome {
    go_analytics_gate(
        ctx,
        "TestConsoleAnalyticsQueriesAreBounded",
        CONSOLE_ANALYTICS_BOUNDED_EXPECTED,
    )
}

/// Five: no full scan, each of the two indexes is in the plan, the shipped
/// schema creates them, and the indexed DELETE still deletes.
pub const ERASURE_INDEX_EXPECTED: u64 = 5;

pub fn erasure_path_uses_an_index(ctx: &GateCtx) -> GateOutcome {
    go_analytics_gate(ctx, "TestErasurePathUsesAnIndex", ERASURE_INDEX_EXPECTED)
}

// ---------------------------------------------------------------------------
// Periodic-goroutine gates.
//
// The class the analytics retention pruner above turned out to be an instance
// of. A background loop that recovers at its GOROUTINE's top level, or
// discards a write's error, fails silently and permanently: one panic and the
// loop is dead for the process lifetime with no log line, and a write that has
// never once succeeded is indistinguishable from one that always does.
//
// Eight sites carried it. The gates registered here are the three that close
// the class rather than one instance of it:
//
//   * the AST audit, which fails on the NEXT one;
//   * the session-mutex discipline, the highest-severity instance — a
//     panicking Time.every tick used to leave `sess.mu` locked forever, so the
//     user's tab froze permanently on Sky's pinned default app shape;
//   * the jobs worker's completion write, whose discarded error turned
//     at-least-once delivery into an INFINITE redelivery loop.
//
// The remaining per-site gates run under `go test ./rt/...`; these three are
// registered because they are the ones whose silent absence would cost most.
// ---------------------------------------------------------------------------

/// Two: the audit found loops at all (non-vacuous), and none was unaccounted.
/// FIXED rather than the number of loops audited — a dynamic count would move
/// with every loop added to the runtime, and the exact-count rule exists to
/// catch a body that stopped asserting, not to track the tree's size.
pub const PERIODIC_LOOP_AUDIT_EXPECTED: u64 = 2;

/// The four counts `tools/stackguard-lint` prints, each of which must be 0.
pub const STACK_GUARD_LINT_EXPECTED: u64 = 4;

/// v0.33.0 C4: every runtime function that can take part in a recursion (in a
/// recursive group of its package's call graph, calling a function value, or
/// handing a function to another package) opens with a stack guard, and every
/// argument of a recursive standard-library walk (fmt, encoding/json, gob,
/// xml, reflect.DeepEqual, templates) that can nest without a bound goes
/// through the depth check. Checked for linux/amd64, darwin/arm64 (cgo),
/// windows/amd64 and js/wasm by `tools/stackguard-lint`, which also caps every
/// runtime stack frame at 64 KiB (the slack the guard leaves under the cap).
pub fn stack_guard_lint(ctx: &GateCtx) -> GateOutcome {
    let tool = ctx.repo_root.join("tools/stackguard-lint");
    let rt = ctx.repo_root.join("runtime-go");
    let out = Command::new("go")
        .arg("run")
        .arg(".")
        .arg(&rt)
        .current_dir(&tool)
        .env_remove("GOFLAGS")
        .stdin(std::process::Stdio::null())
        .output();
    let o = match out {
        Ok(o) => o,
        Err(e) => {
            return GateOutcome::new(
                false,
                0,
                format!(
                    "could not run tools/stackguard-lint: {e}. Install the Go toolchain \
                     (https://go.dev/dl/): this gate type-checks the Go runtime."
                ),
            )
        }
    };
    let stdout = String::from_utf8_lossy(&o.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&o.stderr).into_owned();
    let Some(line) = stdout
        .lines()
        .find_map(|l| l.trim().strip_prefix("STACKGUARD-LINT "))
    else {
        return GateOutcome::new(
            false,
            0,
            format!(
                "tools/stackguard-lint printed no verdict line (exit {:?}):\nstdout:\n{}\nstderr:\n{}",
                o.status.code(),
                super::layer2::tail(&stdout, 40),
                super::layer2::tail(&stderr, 40)
            ),
        );
    };
    let mut counted = 0u64;
    let mut ok = o.status.success();
    for part in line.split_whitespace() {
        if let Some((_, n)) = part.split_once('=') {
            counted += 1;
            if n != "0" {
                ok = false;
            }
        }
    }
    let detail = if ok {
        format!("runtime stack guards complete: {line}")
    } else {
        format!(
            "runtime code that can recurse without a stack guard: {line}\n{}\n\
             Run `go run ./tools/stackguard-lint -fix runtime-go` to insert the guards, \
             or mark a bounded unit `// sky:depth-bound <reason>`.",
            super::layer2::tail(&stdout, 60)
        )
    };
    GateOutcome::new(ok, counted, detail)
}

pub fn periodic_loops_recover_per_cycle(ctx: &GateCtx) -> GateOutcome {
    go_runtime_gate(
        ctx,
        "./rt/",
        "TestPeriodicLoopsRecoverPerCycle",
        PERIODIC_LOOP_AUDIT_EXPECTED,
    )
}

/// Ten: one per strict-narrowing subtest that passed
/// (`runtime-go/rt/coerce_strict_gate_test.go`): Maybe missing or null is
/// Nothing, a required field names itself, the field-case lookup, Ok / Just
/// is not its payload, nothing dropped or printed, the counters, the report
/// mode, Db.query rows, the As* helpers refuse Ok / Just, and they fail on
/// Err / Nothing.
pub const STRICT_NARROWING_EXPECTED: u64 = 10;

pub fn strict_runtime_narrowing(ctx: &GateCtx) -> GateOutcome {
    go_runtime_gate(
        ctx,
        "./rt/",
        "TestStrictNarrowingGate",
        STRICT_NARROWING_EXPECTED,
    )
}

/// Twenty-three: one per `Fuzz*` target of `runtime-go/rt` whose seed corpus
/// (f.Add plus `testdata/fuzz/<Target>/`) ran and passed: the 21 untrusted-
/// input decoder targets of v0.33.0 P15a1 (`rt/fuzz_*_test.go`),
/// `FuzzJsonTreeWriter` and `FuzzSpaTagRoot` (the Sky.Spa signed-value
/// canonical hash, `rt/spa_tags_test.go`). The canary (`rt/fuzz_canary_test.go`, build tag
/// `skyfuzzcanary`) is not built here; the gate's mutation builds it.
pub const FUZZ_DECODER_SEEDS_EXPECTED: u64 = 23;

/// Runs every fuzz target's seeds in `runtime-go/rt` (`go test -run '^Fuzz'`)
/// and counts the targets that passed. A missing Go toolchain FAILS naming
/// what to install; any failed target, or a count other than the expected
/// one, is red.
pub fn fuzz_decoder_seeds(ctx: &GateCtx) -> GateOutcome {
    let dir = ctx.repo_root.join("runtime-go");
    let out = Command::new("go")
        .args([
            "test", "-count=1", "-timeout", "900s", "-run", "^Fuzz", "-v", "./rt/",
        ])
        .current_dir(&dir)
        .env_remove("GOFLAGS")
        .env("SKY_LIVE_TESTS", "skip")
        .stdin(std::process::Stdio::null())
        .output();
    let o = match out {
        Ok(o) => o,
        Err(e) => {
            return GateOutcome::new(
                false,
                0,
                format!(
                    "could not run `go test` for the fuzz seeds: {e}. Install the Go \
                     toolchain (https://go.dev/dl/)."
                ),
            )
        }
    };
    let stdout = String::from_utf8_lossy(&o.stdout);
    let passed = stdout
        .lines()
        .filter(|l| l.starts_with("--- PASS: Fuzz"))
        .count() as u64;
    let failed: Vec<&str> = stdout
        .lines()
        .filter(|l| l.starts_with("--- FAIL: Fuzz"))
        .collect();
    let tail = |s: &str| super::layer2::tail(s, 30);
    if !o.status.success() || !failed.is_empty() {
        return GateOutcome::new(
            false,
            passed,
            format!(
                "fuzz seeds failed (exit {:?}): {failed:?}\n{}\n{}",
                o.status.code(),
                tail(&stdout),
                tail(&String::from_utf8_lossy(&o.stderr))
            ),
        );
    }
    if passed != FUZZ_DECODER_SEEDS_EXPECTED {
        return GateOutcome::new(
            false,
            passed,
            format!(
                "{passed} fuzz targets passed their seeds, expected EXACTLY \
                 {FUZZ_DECODER_SEEDS_EXPECTED}. A target added or removed updates the \
                 count in harness/bodies.rs in the same commit."
            ),
        );
    }
    GateOutcome::new(
        true,
        passed,
        format!("{passed} fuzz targets passed their seeds"),
    )
}

/// Two: the tick fired at all, and `sess.mu` was acquirable afterwards.
pub const TIME_EVERY_MUTEX_EXPECTED: u64 = 2;

pub fn time_every_panic_leaves_the_mutex_acquirable(ctx: &GateCtx) -> GateOutcome {
    go_runtime_gate(
        ctx,
        "./rt/",
        "TestTimeEveryPanicLeavesTheSessionMutexAcquirable",
        TIME_EVERY_MUTEX_EXPECTED,
    )
}

/// Three: dispatch returned an error, it wraps the store's, and Complete was
/// called exactly once.
pub const JOBS_COMPLETE_FAILURE_EXPECTED: u64 = 3;

pub fn jobs_complete_failure_is_reported(ctx: &GateCtx) -> GateOutcome {
    go_runtime_gate(
        ctx,
        "./rt/jobs/",
        "TestJobsCompleteFailureIsReported",
        JOBS_COMPLETE_FAILURE_EXPECTED,
    )
}

/// Eight: the crashed attempt left no terminal line, the checkpoints list
/// newest first, a torn checkpoint is skipped, the relaunch starts (not
/// attaches) from step 4, its hello says so, it finishes, and driver.json
/// names the checkpoint. Fixed by the test, not by the tree's size.
pub const AI_TRAIN_RESUME_EXPECTED: u64 = 8;

pub fn ai_train_resumes_from_the_newest_checkpoint(ctx: &GateCtx) -> GateOutcome {
    go_runtime_gate(
        ctx,
        "./rt/",
        "TestTrainResumesFromNewestVerifiedCheckpoint",
        AI_TRAIN_RESUME_EXPECTED,
    )
}

// ---- Std.Ai.Device (v0.28.0 phase 5) ----------------------------------

/// `TestDeviceWebGpuWithoutAGpuIsDeviceUnsupported`
/// (runtime-go/rt/ai_device_worker_test.go): the browser worker under node
/// with a fake WebGPU engine that registers no GPU device. Five assertions:
/// the call fails, typed DeviceUnsupported, naming webgpu, only the WebGPU
/// engine was loaded, and with a GPU device the same call answers on WebGPU.
pub const AI_DEVICE_NO_SILENT_FALLBACK_EXPECTED: u64 = 5;

pub fn ai_device_no_silent_fallback(ctx: &GateCtx) -> GateOutcome {
    go_runtime_gate(
        ctx,
        "./rt/",
        "TestDeviceWebGpuWithoutAGpuIsDeviceUnsupported",
        AI_DEVICE_NO_SILENT_FALLBACK_EXPECTED,
    )
}

/// `TestDeviceWorkerDigests`: the worker's streaming SHA-256 against the
/// platform's, a verified download, a chunk that does not match (refused, not
/// stored) and a file whose whole digest does not match (refused, not
/// stored). Six assertions, measured by the gate.
pub const AI_DEVICE_DIGEST_EXPECTED: u64 = 6;

pub fn ai_device_digest(ctx: &GateCtx) -> GateOutcome {
    go_runtime_gate(
        ctx,
        "./rt/",
        "TestDeviceWorkerDigests",
        AI_DEVICE_DIGEST_EXPECTED,
    )
}

/// `TestAiStreamPieceByPiece` (ai_stream_test.go): a managed engine's answer
/// arrives in more than one piece, the pieces are the final body's content,
/// the stream ends with its last event, and the browser worker streams. Five
/// assertions, measured by the gate.
pub const AI_STREAM_PIECES_EXPECTED: u64 = 5;

pub fn ai_stream_pieces(ctx: &GateCtx) -> GateOutcome {
    go_runtime_gate(
        ctx,
        "./rt/",
        "TestAiStreamPieceByPiece",
        AI_STREAM_PIECES_EXPECTED,
    )
}

/// `TestWasmClientLinksNoServerOnlyPackage` (wasm_client_deps_test.go): a
/// js/wasm program that references every Xml_, Zip_ and Office_ kernel links
/// none of the 23 server-only packages, neither in its import graph (23) nor
/// among the wasm's function names (23); the native build still imports the
/// five the kernels use (5); and the wasm names the probed kernels (3). 38 -> 54
/// in v0.29.0: the golang.org/x/image packages of Std.Image and
/// Std.Image.Canvas (draw, webp, sfnt, opentype, vector, gofont) and
/// compress/lzw (the GIF writer) joined the list.
/// 54 -> 66 in v0.35.5 (#547 round 2): net/http, crypto/tls, crypto/x509,
/// crypto/rsa and crypto/ecdsa joined the list (two assertions each), and
/// net/http and crypto/tls must be native imports (one each).
pub const SPA_WASM_SERVER_ONLY_EXPECTED: u64 = 66;

pub fn spa_wasm_server_only(ctx: &GateCtx) -> GateOutcome {
    go_runtime_gate(
        ctx,
        "./rt/",
        "TestWasmClientLinksNoServerOnlyPackage",
        SPA_WASM_SERVER_ONLY_EXPECTED,
    )
}

/// `TestDeviceBlobServesOnlyOfferedDigests` (ai_device_serve_test.go): no
/// blob before an offer, the offered one with Range, not a model the host
/// holds that no offer names, three malformed names, and the chunk list.
/// Eight assertions, measured by the gate.
pub const AI_DEVICE_BLOB_ALLOWLIST_EXPECTED: u64 = 8;

pub fn ai_device_blob_allowlist(ctx: &GateCtx) -> GateOutcome {
    go_runtime_gate(
        ctx,
        "./rt/",
        "TestDeviceBlobServesOnlyOfferedDigests",
        AI_DEVICE_BLOB_ALLOWLIST_EXPECTED,
    )
}

/// `TestXWingDraftVectors` (crypto_xwing_test.go): the three vectors of
/// draft-connolly-cfrg-xwing-kem-11 (testdata/xwing), 11 assertions each:
/// sizes, seed = secret key, public key, ciphertext, encapsulated and
/// decapsulated shared secret, and the same through the five kernels.
pub const XWING_VECTORS_EXPECTED: u64 = 33;

pub fn xwing_vectors(ctx: &GateCtx) -> GateOutcome {
    go_runtime_gate(
        ctx,
        "./rt/",
        "TestXWingDraftVectors",
        XWING_VECTORS_EXPECTED,
    )
}

/// `tests/Std/Ai/DeviceTest.sky`, run by itself: every rule of the decision,
/// the status, the wire values, the spec builders, record and replay, and one
/// suite scored on both sides. The count is the suite's passing cases,
/// measured by the gate. 44 with the engine settings (`withThreads`,
/// `withGpuLayers`: four decision cases, two wire cases).
pub const AI_DEVICE_DECIDE_EXPECTED: u64 = 44;

pub fn ai_device_decide(ctx: &GateCtx) -> GateOutcome {
    let sky = match super::layer2::sky_binary(&ctx.repo_root) {
        Ok(s) => s,
        Err(e) => return GateOutcome::new(false, 0, e),
    };
    let out_dir = scratch(&ctx.repo_root).join("ai-device-decide");
    let _ = std::fs::remove_dir_all(&out_dir);
    let out = Command::new(&sky)
        .args(["test", "tests/Std/Ai/DeviceTest.sky", "--out"])
        .arg(&out_dir)
        .current_dir(&ctx.repo_root)
        .stdin(std::process::Stdio::null())
        .output();
    let o = match out {
        Ok(o) => o,
        Err(e) => return GateOutcome::new(false, 0, format!("could not run sky test: {e}")),
    };
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    let passed = text
        .lines()
        .filter(|l| l.trim_start().starts_with("ok "))
        .count() as u64;
    let failed = text
        .lines()
        .filter(|l| l.trim_start().starts_with("FAIL "))
        .count();
    GateOutcome::new(
        o.status.success() && failed == 0,
        passed,
        format!(
            "{passed} Std.Ai.Device cases passed, {failed} failed:\n{}",
            super::layer2::tail(&text, 15)
        ),
    )
}

/// `rust/crates/sky/tests/ai_device_flow.rs`: the build refuses a provider
/// without a server slot and a slot binding with parameters, and a web:app
/// build puts the `AiDevice_` kernels in the client and the registration in
/// the server, and serves the offer and the allow-listed blob. Three tests.
pub const AI_DEVICE_PARTITION_EXPECTED: u64 = 3;

pub fn ai_device_partition(ctx: &GateCtx) -> GateOutcome {
    let out = Command::new("cargo")
        .args(["test", "-p", "sky", "--test", "ai_device_flow"])
        .current_dir(ctx.repo_root.join("rust"))
        .env_remove("CARGO_TARGET_DIR")
        .stdin(std::process::Stdio::null())
        .output();
    cargo_test_outcome(out, "ai_device_flow", AI_DEVICE_PARTITION_EXPECTED)
}

/// `ai_device_native_flow.rs` `ios_simulator_runs_the_slot_on_the_device`:
/// the probe on the iOS simulator reports not-downloaded on the native
/// backend, prepared and ready, and an answer. One test.
pub const AI_DEVICE_IOS_SIM_EXPECTED: u64 = 1;

pub fn ai_device_ios_sim(ctx: &GateCtx) -> GateOutcome {
    let out = Command::new("cargo")
        .args([
            "test",
            "-p",
            "sky",
            "--test",
            "ai_device_native_flow",
            "--",
            "--ignored",
            "--test-threads=1",
            "ios_simulator",
        ])
        .current_dir(ctx.repo_root.join("rust"))
        .env_remove("CARGO_TARGET_DIR")
        // No DEVELOPER_DIR here. This cargo run LINKS the test binary with
        // the caller's C toolchain, and Xcode's SDK under another linker
        // fails: a Nix shell's `ld` rejects Xcode 27's `libSystem.tbd`
        // ("unknown architecture"), so every libc symbol is missing. The
        // steps that need Xcode choose it themselves: `sky build --target
        // mobile:ios` through `ios_developer_dir`, the test's `simctl`.
        .stdin(std::process::Stdio::null())
        .output();
    cargo_test_outcome(
        out,
        "ai_device_native_flow ios_simulator",
        AI_DEVICE_IOS_SIM_EXPECTED,
    )
}

/// A `cargo test` run as a gate outcome: green only when every test passed
/// and exactly `expected` ran.
fn cargo_test_outcome(
    out: std::io::Result<std::process::Output>,
    what: &str,
    expected: u64,
) -> GateOutcome {
    let o = match out {
        Ok(o) => o,
        Err(e) => return GateOutcome::new(false, 0, format!("could not run cargo test: {e}")),
    };
    let stdout = String::from_utf8_lossy(&o.stdout).into_owned();
    let ran = stdout
        .lines()
        .find_map(|l| {
            let l = l.trim();
            let rest = l.strip_prefix("test result: ok. ")?;
            rest.split_whitespace().next()?.parse::<u64>().ok()
        })
        .unwrap_or(0);
    GateOutcome::new(
        o.status.success() && ran == expected,
        ran,
        format!(
            "{what}: {ran} passed (exit {:?}):\n{}",
            o.status.code(),
            // stderr first: the compiler's warnings, then the tests' own
            // output, so the tail shows a failing test, not the build.
            super::layer2::tail(
                &format!("{}{stdout}", String::from_utf8_lossy(&o.stderr)),
                40
            )
        ),
    )
}

/// `scripts/ai-device-e2e.sh --scenarios chromium-cpu`: the probe on the CPU
/// engine in Chromium under the strict policy. Seven checks: the status, the
/// preparation, the device's answer, the answer streamed piece by piece (added
/// with the streaming providers in phase 5), the download from the app's own
/// server, no call reaching the server, and no policy violation.
pub const AI_DEVICE_BROWSER_EXPECTED: u64 = 7;

pub fn ai_device_browser(ctx: &GateCtx) -> GateOutcome {
    // The two mutations edit embedded inputs (`Std.Ai.Device`, the device
    // worker). `sky-out/sky` is never rebuilt under a mutation, so the script's
    // freshness check refused it and the mutated run went red on "older than
    // the source", not on the privacy or policy check: a proof that proved
    // nothing. The compiler comes from the tree under judgement instead,
    // rebuilt when any compiler input is newer.
    let sky = match crate::config_matrix::sky_binary(&ctx.repo_root) {
        Ok(p) => p,
        Err(e) => return GateOutcome::new(false, 0, e),
    };
    let out = Command::new("bash")
        .args(["scripts/ai-device-e2e.sh", "--scenarios", "chromium-cpu"])
        .current_dir(&ctx.repo_root)
        .env("SKY_BIN", &sky)
        .stdin(std::process::Stdio::null())
        .output();
    let o = match out {
        Ok(o) => o,
        Err(e) => {
            return GateOutcome::new(false, 0, format!("could not run ai-device-e2e.sh: {e}"))
        }
    };
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    let ok = text.lines().filter(|l| l.starts_with("ok  ")).count() as u64;
    let pass = text.lines().any(|l| l.trim() == "PASS");
    GateOutcome::new(
        pass && o.status.success(),
        ok,
        format!("{ok} checks green:\n{}", super::layer2::tail(&text, 20)),
    )
}

/// Five: the promotion is read, v1 stays loaded while its requests run, no
/// request failed and none saw its adapter vanish, after the drain only v2 is
/// loaded, and v2 serves. Fixed by the test, not by the tree's size.
pub const AI_SERVE_HOT_LOAD_EXPECTED: u64 = 5;

pub fn ai_serve_hot_loads_without_dropping_a_request(ctx: &GateCtx) -> GateOutcome {
    go_runtime_gate(
        ctx,
        "./rt/",
        "TestAiTierHotLoadsAPromotionWithoutDroppingARequest",
        AI_SERVE_HOT_LOAD_EXPECTED,
    )
}

/// Seventeen: the cases of the Vertex workflow suite
/// (`rust/crates/sky/tests/fixtures/ai-cloud/tests/CloudWorkflowTest.sky`), run
/// against the runtime's Google Cloud emulator. One of them loses the launch's
/// journal row after the job was created and requires exactly one create.
/// 15 -> 17 with the two Std.Ai.Trace cases (a run records its steps and its
/// measured spend; a run stopped by its budget still records what it spent).
/// Measured by this gate.
pub const AI_TRAIN_EXACTLY_ONCE_EXPECTED: u64 = 18;

/// `sky test` of the Vertex workflow suite in place (inside the repo, so the
/// build reads the tree's stdlib and a mutation of it takes effect), in test
/// mode with the emulator's host. Every case must pass, and the count must be
/// exact.
pub fn ai_train_vertex_launches_exactly_once(ctx: &GateCtx) -> GateOutcome {
    use super::layer2;

    const PROJECT: &str = "rust/crates/sky/tests/fixtures/ai-cloud";
    let sky = match layer2::sky_binary(&ctx.repo_root) {
        Ok(s) => s,
        Err(e) => return GateOutcome::new(false, 0, e),
    };
    let out = Command::new(&sky)
        .args(["test", "tests/CloudWorkflowTest.sky"])
        .current_dir(ctx.repo_root.join(PROJECT))
        .env("SKY_TEST_MODE", "1")
        .env("SKY_AI_GCP_ENDPOINT", "http://sky-gcp.invalid")
        .env_remove("GOOGLE_APPLICATION_CREDENTIALS")
        .env_remove("SKY_AI_TRAIN_BACKEND")
        .env_remove("SKY_AI_TRAIN_PROJECT")
        .env_remove("SKY_AI_TRAIN_STAGING")
        .env_remove("SKY_AI_TRAIN_IMAGE")
        .stdin(std::process::Stdio::null())
        .output();
    let o = match out {
        Ok(o) => o,
        Err(e) => return GateOutcome::new(false, 0, format!("could not run `sky test`: {e}")),
    };
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    // The runner's last line: "<p> passed, <f> failed (<t> total)".
    let summary = text.lines().rev().find(|l| l.contains(" passed, "));
    let parse = |l: &str| -> Option<(u64, u64)> {
        let mut it = l.split_whitespace();
        let p = it.next()?.parse().ok()?;
        it.next()?;
        let f = it.next()?.parse().ok()?;
        Some((p, f))
    };
    match summary.and_then(parse) {
        Some((passed, 0)) if o.status.success() && passed == AI_TRAIN_EXACTLY_ONCE_EXPECTED => {
            GateOutcome::new(
                true,
                passed,
                format!("{passed} Vertex workflow cases green, one create per launch"),
            )
        }
        Some((passed, failed)) => GateOutcome::new(
            false,
            passed,
            format!(
                "{passed} passed, {failed} failed (expected exactly \
                 {AI_TRAIN_EXACTLY_ONCE_EXPECTED} passing):\n{}",
                layer2::tail(&text, 25)
            ),
        ),
        None => GateOutcome::new(
            false,
            0,
            format!(
                "no test summary from `sky test`:\n{}",
                layer2::tail(&text, 25)
            ),
        ),
    }
}

#[cfg(test)]
mod corpus_count_sync {
    //! Keep the declared corpus assertion counts in lockstep with what the
    //! generator actually produces, ENFORCED PER-COMMIT.
    //!
    //! Why this exists: the counts are otherwise checked only by the T2 `corpus`
    //! gate and the T1 `corpus-manifest` gate running THROUGH THE HARNESS — and
    //! the harness runs `--tier t2` only in the nightly, `--tier t1` only in the
    //! release gate. Neither runs on a normal push. So on 2026-08-29 the two
    //! `stdlib_edge/*-secret` cases (added 0f53a7dc) moved the corpus 481 → 483 /
    //! behavioural 335 → 337 without the consts moving, per-commit CI stayed
    //! green, and the drift did not surface until that night's `corpus FAIL
    //! 337/335`. These are plain `cargo test` unit tests: `test-rest` runs
    //! `cargo test --workspace` on every push, so the SAME drift now fails the
    //! push that introduces it, a tier earlier and free of any corpus build.

    #[test]
    fn corpus_expected_matches_the_generator() {
        let n = crate::corpus::all_cases().len() as u64;
        assert_eq!(
            super::CORPUS_EXPECTED,
            n,
            "CORPUS_EXPECTED = {} but the generator produces {n} case(s). A corpus \
             case was added or removed without updating the const. Set \
             CORPUS_EXPECTED = {n} in harness/bodies.rs (this is what the release \
             gate's `harness --tier t1` would otherwise reject a tier later).",
            super::CORPUS_EXPECTED
        );
    }

    #[test]
    fn corpus_behavioural_expected_matches_the_generator() {
        let n = crate::corpus::behavioural_cases().len() as u64;
        assert_eq!(
            super::CORPUS_BEHAVIOURAL_EXPECTED,
            n,
            "CORPUS_BEHAVIOURAL_EXPECTED = {} but the generator produces {n} \
             built-and-run case(s). A behavioural corpus case was added or removed \
             without updating the const — the exact drift the nightly T2 `corpus` \
             gate caught late. Set CORPUS_BEHAVIOURAL_EXPECTED = {n} in \
             harness/bodies.rs.",
            super::CORPUS_BEHAVIOURAL_EXPECTED
        );
    }
}

// ---- build speed: counted guards -------------------------------------------

/// Run ONE named `#[test]` of a `sky` integration suite, exactly, and require
/// libtest to report exactly one passed test. A filter that matches nothing
/// exits 0 having run nothing, so the exit status alone cannot be the verdict.
fn one_sky_test(ctx: &GateCtx, suite: &str, test: &str) -> GateOutcome {
    let src = ctx
        .repo_root
        .join("rust/crates/sky/tests")
        .join(format!("{suite}.rs"));
    let Ok(text) = std::fs::read_to_string(&src) else {
        return GateOutcome::new(false, 0, format!("cannot read {}", src.display()));
    };
    if !text.contains(&format!("fn {test}()")) {
        return GateOutcome::new(false, 0, format!("{} has no `fn {test}()`", src.display()));
    }
    // `CARGO_TARGET_DIR` is unset deliberately, as in `cli_verbs`.
    let out = Command::new("cargo")
        .args(["test", "-p", "sky", "--test", suite, "--", "--exact", test])
        .current_dir(ctx.repo_root.join("rust"))
        .env_remove("CARGO_TARGET_DIR")
        .stdin(std::process::Stdio::null())
        .output();
    match out {
        Err(e) => GateOutcome::new(false, 0, format!("could not run cargo test: {e}")),
        Ok(o) => {
            let stdout = String::from_utf8_lossy(&o.stdout);
            let ran_one = stdout.contains("test result: ok. 1 passed;");
            if o.status.success() && ran_one {
                GateOutcome::new(true, 1, format!("{suite}::{test} green"))
            } else {
                GateOutcome::new(
                    false,
                    1,
                    format!(
                        "{suite}::{test} failed or did not run (exit {:?}):\n{}\n{}",
                        o.status.code(),
                        super::layer2::tail(&stdout, 25),
                        super::layer2::tail(&String::from_utf8_lossy(&o.stderr), 15)
                    ),
                )
            }
        }
    }
}

/// One assertion: the benchmark app at N and 2N grows the split's generated
/// Sky and the emitted Go by less than 2.3x (`build_growth_flow.rs`).
pub const BUILD_GROWTH_LINEAR_EXPECTED: u64 = 1;

pub fn build_growth_linear(ctx: &GateCtx) -> GateOutcome {
    one_sky_test(
        ctx,
        "build_growth_flow",
        "generated_sky_and_emitted_go_grow_linearly",
    )
}

/// One assertion: a copy of a built project in a new directory compiles zero
/// Go packages (`go_build_cache_flow.rs`).
pub const BUILD_NEW_DIR_EXPECTED: u64 = 1;

pub fn build_new_dir_compiles_nothing(ctx: &GateCtx) -> GateOutcome {
    one_sky_test(
        ctx,
        "go_build_cache_flow",
        "a_copy_in_a_new_directory_compiles_nothing",
    )
}

/// `xtask stdlib-bodies`: every stdlib module BODY type-checks, under the
/// checker a user module gets. A build trusts stdlib signatures and never
/// checks the bodies, so this gate is what holds them.
pub const STDLIB_BODIES_EXPECTED: u64 = crate::stdlib_bodies_gate::EXPECTED_MODULES;

pub fn stdlib_bodies(ctx: &GateCtx) -> GateOutcome {
    let (passed, assertions, detail) = crate::stdlib_bodies_gate::check_body(&ctx.repo_root);
    GateOutcome::new(passed, assertions, detail)
}

#[cfg(test)]
mod spa_diff_fuzz_dir {
    use super::*;

    // Two processes running the gate at once must not share a directory: the
    // shared `<tmp>/sky-spa-diff-fuzz/<fixture>` let one run wipe and rewrite
    // the other's harness (a clean baseline went red once, then green alone).
    #[test]
    fn two_processes_never_share_a_fuzz_directory() {
        let a = spa_diff_fuzz_out_dir_for(100, "fixture");
        let b = spa_diff_fuzz_out_dir_for(101, "fixture");
        assert_ne!(a, b);
        assert_ne!(a.parent(), b.parent());
        assert!(spa_diff_fuzz_out_dir("fixture")
            .to_string_lossy()
            .contains(&std::process::id().to_string()));
    }
}

#[cfg(test)]
mod go_runtime_diagnostic_tests {
    use super::*;

    #[test]
    fn failing_runtime_subprocess_reports_both_streams_without_counting_stderr() {
        for (script, stdout_marker, stderr_marker, expected_count) in [
            (
                "printf 'build-start\\n'; printf 'compile-error-sentinel\\n' >&2; exit 1",
                "build-start", "compile-error-sentinel", 0,
            ),
            (
                "printf 'ASSERTIONS: 3\\n'; printf 'runtime-error-sentinel\\n' >&2; exit 1",
                "ASSERTIONS: 3", "runtime-error-sentinel", 3,
            ),
            (
                "printf 'ASSERTIONS: 2\\n'; printf 'count-error-sentinel\\n' >&2; exit 1",
                "ASSERTIONS: 2", "count-error-sentinel", 2,
            ),
            (
                "printf 'build-start\\n'; printf 'ASSERTIONS: 3\\ncompile-error-sentinel\\n' >&2; exit 1",
                "build-start", "compile-error-sentinel", 0,
            ),
        ] {
            let output = Command::new("sh").args(["-c", script]).output()
                .expect("run synthetic failing subprocess");
            assert!(!output.status.success());
            assert!(!output.stderr.is_empty(), "exercise real captured stderr");
            let result = go_runtime_output("SyntheticRuntimeTest", 3, output);
            assert!(!result.passed);
            assert_eq!(result.assertions, expected_count);
            assert!(result.detail.contains(stdout_marker), "preserve stdout diagnostics");
            assert!(result.detail.contains(stderr_marker), "preserve stderr diagnostics");
        }
        let output = Command::new("sh")
            .args([
                "-c",
                "printf 'ASSERTIONS: 3\\n'; printf 'ASSERTIONS: 99\\n' >&2; exit 0",
            ])
            .output()
            .unwrap();
        let result = go_runtime_output("SyntheticRuntimeTest", 3, output);
        assert!(result.passed);
        assert_eq!(result.assertions, 3);
        assert_eq!(result.detail, "SyntheticRuntimeTest: 3 assertions green");
    }
}

/// `leak-idle` — the memory and CPU leak gate, short profile
/// (`crate::leak_gate`, docs/tooling/leak-gate.md). Six built Sky apps, five
/// assertions each: traffic, goroutines, fds, heap plateau and idle CPU.
pub const LEAK_IDLE_EXPECTED: u64 = crate::leak_gate::EXPECTED;

pub fn leak_idle(ctx: &GateCtx) -> GateOutcome {
    let rep = crate::leak_gate::run_gate(&ctx.repo_root, crate::leak_gate::Profile::Short, &[]);
    let mut detail = rep.failures.join("\n");
    if !detail.is_empty() {
        detail.push('\n');
    }
    detail.push_str(&rep.lines.join("\n"));
    GateOutcome::new(rep.failures.is_empty(), rep.assertions, detail)
}

/// `emit-diff` — the tree's compiler emits the Go of the base compiler, byte
/// for byte (`crate::emit_diff`, docs/tooling/gate-harness.md). One assertion
/// per project.
pub const EMIT_DIFF_EXPECTED: u64 = crate::emit_diff::EXPECTED;

pub fn emit_diff(ctx: &GateCtx) -> GateOutcome {
    let rep = crate::emit_diff::run_gate(&ctx.repo_root, &crate::emit_diff::Options::default());
    let mut detail = rep.failures.join("\n");
    if !detail.is_empty() {
        detail.push('\n');
    }
    detail.push_str(&rep.lines.join("\n"));
    GateOutcome::new(rep.failures.is_empty(), rep.assertions, detail)
}

/// Programs the per-change `illtyped` gate checks (20 per mutation class).
pub const ILLTYPED_COUNT: usize = 140;
/// Two assertions per program: the well-typed control is accepted, and its
/// mutant is rejected with the class's code.
pub const ILLTYPED_EXPECTED: u64 = 2 * ILLTYPED_COUNT as u64;
/// Programs the nightly and release `illtyped-deep` gate checks (200 per
/// class). Fixed, so the release checks the same programs every time.
pub const ILLTYPED_DEEP_COUNT: usize = 1400;
pub const ILLTYPED_DEEP_EXPECTED: u64 = 2 * ILLTYPED_DEEP_COUNT as u64;

fn illtyped_n(ctx: &GateCtx, count: usize) -> GateOutcome {
    match crate::illtyped::run_cases(&ctx.repo_root, count) {
        Err(e) => GateOutcome::new(false, 0, e),
        Ok(out) => {
            if out.failures.is_empty() {
                GateOutcome::new(
                    true,
                    out.assertions,
                    format!(
                        "{count} generated programs accepted, each mutant rejected with its code"
                    ),
                )
            } else {
                let shown: Vec<&str> = out.failures.iter().take(8).map(String::as_str).collect();
                GateOutcome::new(
                    false,
                    out.assertions,
                    format!("{} finding(s): {}", out.failures.len(), shown.join("; ")),
                )
            }
        }
    }
}

/// The ill-typed generator gate (`crate::illtyped`), per change.
pub fn illtyped(ctx: &GateCtx) -> GateOutcome {
    illtyped_n(ctx, ILLTYPED_COUNT)
}

/// The ill-typed generator gate (`crate::illtyped`), nightly and release.
pub fn illtyped_deep(ctx: &GateCtx) -> GateOutcome {
    illtyped_n(ctx, ILLTYPED_DEEP_COUNT)
}

/// The `oracle` gate (`crate::oracle`, v0.33.0 P16): every fixture, and a
/// fixed number of in-subset programs from the well-typed generator and from
/// the corpus, each compared with the compiled Go. One assertion per program.
pub const ORACLE_EXPECTED: u64 = (crate::oracle::fixtures::FIXTURES.len()
    + crate::oracle::RELEASE_WELLTYPED
    + crate::oracle::RELEASE_CORPUS) as u64;
/// The nightly and release `oracle-deep` gate.
pub const ORACLE_DEEP_EXPECTED: u64 = (crate::oracle::fixtures::FIXTURES.len()
    + crate::oracle::DEEP_WELLTYPED
    + crate::oracle::DEEP_CORPUS) as u64;

fn oracle_n(ctx: &GateCtx, n_wt: usize, n_corpus: usize, tag: &str) -> GateOutcome {
    let scratch = std::env::temp_dir().join(format!("sky-{tag}-{}", std::process::id()));
    let r = crate::oracle::differential(&ctx.repo_root, n_wt, n_corpus, &scratch);
    let _ = std::fs::remove_dir_all(&scratch);
    match r {
        Err(e) => GateOutcome::new(false, 0, e),
        Ok(r) if r.divergences.is_empty() => GateOutcome::new(
            true,
            r.compared as u64,
            format!(
                "{} programs: the oracle and the compiled Go agree ({} build(s), {} left out of the subset)",
                r.compared,
                r.builds,
                r.outside.len()
            ),
        ),
        Ok(r) => {
            let shown: Vec<&str> = r.divergences.iter().take(8).map(String::as_str).collect();
            GateOutcome::new(
                false,
                r.compared as u64,
                format!("{} divergence(s): {}", r.divergences.len(), shown.join("; ")),
            )
        }
    }
}

/// The partial reference oracle against the compiled Go, per change and release.
pub fn oracle(ctx: &GateCtx) -> GateOutcome {
    oracle_n(
        ctx,
        crate::oracle::RELEASE_WELLTYPED,
        crate::oracle::RELEASE_CORPUS,
        "oracle",
    )
}

/// The partial reference oracle, nightly and release (more programs).
pub fn oracle_deep(ctx: &GateCtx) -> GateOutcome {
    oracle_n(
        ctx,
        crate::oracle::DEEP_WELLTYPED,
        crate::oracle::DEEP_CORPUS,
        "oracle-deep",
    )
}

/// The projects `spa-forge` sends forged RPCs to, with the (route, caller,
/// round) checks each one makes: the fixture with a signed session and a
/// guard (3 routes x 2 callers x 3 rounds), two Sky.Spa examples with no
/// session (62-app-notes: 4 routes x the signed-out caller x 3 rounds;
/// 61-app-kanban has no server route), and the signed-value fixture (v0.33.0
/// P1: 4 routes x 2 callers x 3 rounds, the genuine call of each of its 2
/// signed fields, and 10 tag mutations, each refused), and the IDOR fixture
/// (v0.33.0 P2: its routes from the signed-out caller, its signed values'
/// tag mutations, and the reach checks: an unsent Msg, a Delete id with no
/// witness and with a forged one, and three values outside a literal set,
/// one of them another constructor of its type), and the guard fixture
/// (v0.33.0 P3: 3 routes x 2 callers x 3 rounds, and the 2 routes its source
/// marks as refused for a signed-out caller, each checked for the guard's 403
/// and no effect).
pub const SPA_FORGE_PROJECTS: &[(&str, u64)] = &[
    ("rust/crates/sky/tests/fixtures/spa-forge", 18),
    ("examples/61-app-kanban", 0),
    ("examples/62-app-notes", 12),
    ("rust/crates/sky/tests/fixtures/spa-signed-forge", 36),
    ("rust/crates/sky/tests/fixtures/spa-idor", 48),
    ("rust/crates/sky/tests/fixtures/spa-forge-guard", 20),
];
pub const SPA_FORGE_EXPECTED: u64 = 134;

/// `sky fuzz --target web:app --forge` over [`SPA_FORGE_PROJECTS`]. Each
/// project is copied to a fresh directory under `rust/target` and built from a
/// wiped slate, so a mutation of its source, or of the tree's runtime, is what
/// the forge sees. The verdict is the exit
/// status; the check count read from its summary line is the assertion count.
pub fn spa_forge(ctx: &GateCtx) -> GateOutcome {
    let sky = match super::layer2::sky_binary(&ctx.repo_root) {
        Ok(s) => s,
        Err(e) => return GateOutcome::new(false, 0, e),
    };
    // Under the repo tree (rust/target, ignored by git), so the build reads
    // the tree's own runtime-go and stdlib, not the copy embedded in the
    // compiler: a runtime mutation (spa-forge.tag-mac-ignored) must reach the
    // backend it builds.
    let base = ctx
        .repo_root
        .join("rust/target")
        .join(format!("sky-spa-forge-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let mut assertions = 0u64;
    let mut notes = Vec::new();
    for (rel, want) in SPA_FORGE_PROJECTS {
        let name = Path::new(rel)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("app");
        let dir = base.join(name);
        if let Err(e) = copy_source_tree(&ctx.repo_root.join(rel), &dir) {
            let _ = std::fs::remove_dir_all(&base);
            return GateOutcome::new(false, assertions, format!("{rel}: copy: {e}"));
        }
        let out = Command::new(&sky)
            .current_dir(&dir)
            .args([
                "fuzz",
                "--target",
                "web:app",
                "--forge",
                "--forge-budget",
                "240",
                "src/Main.sky",
            ])
            .output();
        let out = match out {
            Ok(o) => o,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&base);
                return GateOutcome::new(false, assertions, format!("{rel}: run sky: {e}"));
            }
        };
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let checks: u64 = text
            .lines()
            .find_map(|l| {
                let rest = l.strip_prefix("sky fuzz --forge: ")?;
                let (_, after) = rest.split_once(" route(s), ")?;
                after.split_whitespace().next()?.parse().ok()
            })
            .unwrap_or(0);
        assertions += checks;
        if !out.status.success() {
            let tail: Vec<&str> = text.lines().rev().take(6).collect();
            let _ = std::fs::remove_dir_all(&base);
            return GateOutcome::new(
                false,
                assertions,
                format!(
                    "{rel}: {}",
                    tail.into_iter().rev().collect::<Vec<_>>().join(" | ")
                ),
            );
        }
        notes.push(format!("{name} {checks}/{want}"));
    }
    let _ = std::fs::remove_dir_all(&base);
    GateOutcome::new(
        true,
        assertions,
        format!("forged RPCs refused: {}", notes.join(", ")),
    )
}

/// Copy a project's sources: everything but build outputs and the
/// directories a split, a fuzz run or a check leaves.
fn copy_source_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let name = e.file_name();
        let n = name.to_string_lossy();
        if matches!(
            n.as_ref(),
            "sky-out"
                | ".skycache"
                | ".skydeps"
                | ".skyapp"
                | ".split"
                | ".difffuzz"
                | ".modelfuzz"
        ) {
            continue;
        }
        let src = e.path();
        let dst = to.join(&name);
        if src.is_dir() {
            copy_source_tree(&src, &dst)?;
        } else {
            std::fs::copy(&src, &dst)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod conformance_count_tests {
    use super::*;

    /// A manifest of one suite whose report holds `total` cases.
    fn manifest(tag: &str, total: u64, failed: u64) -> serde_json::Value {
        let dir = std::env::temp_dir().join(format!(
            "xtask-conformance-count-{tag}-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let report = dir.join("Suite.json");
        std::fs::write(&report, format!(r#"{{"total":{total},"failed":{failed}}}"#)).unwrap();
        serde_json::json!({
            "suites_run": 1,
            "suites": [ { "name": "Suite", "exit_code": 0, "report": report.display().to_string() } ]
        })
    }

    /// #533: the per-commit check fails on a case count that differs from
    /// CONFORMANCE_EXPECTED, with the harness gate's message.
    #[test]
    fn a_case_count_that_moved_fails_with_the_gate_message() {
        let more = conformance_verdict(&manifest("more", CONFORMANCE_EXPECTED + 3, 0));
        assert!(!more.passed);
        assert!(
            more.detail.contains(&format!(
                "expected EXACTLY {CONFORMANCE_EXPECTED} conformance cases, got {}",
                CONFORMANCE_EXPECTED + 3
            )),
            "{}",
            more.detail
        );
        let exact = conformance_verdict(&manifest("exact", CONFORMANCE_EXPECTED, 0));
        assert!(exact.passed, "{}", exact.detail);
        let red = conformance_verdict(&manifest("red", CONFORMANCE_EXPECTED, 1));
        assert!(!red.passed, "{}", red.detail);
    }
}
