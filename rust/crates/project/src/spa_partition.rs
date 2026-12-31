//! `sky spa-partition <entry.sky>` — Phase 1 (Phase 2 in the doc's revised
//! phasing) of the Sky.Spa auto-split: a **read-only** analysis that infers,
//! and prints, which `update` branches of a single Sky.Spa project would run
//! **client-side** vs **server-side**. No codegen, no IR change, no emission —
//! it reads the resolved + typed HIR and prints a report.
//!
//! The inference (design doc `docs/skyspa/auto-split.md` §11-§12). A branch (or
//! any binding) is **SERVER** iff it transitively:
//!   1. reaches a **server effect kernel** — `Db.*` / `File.*` / `Auth.*` /
//!      server `Http` / `System.*` (env/secret) / `Process.*` / `Io.*`; or
//!   2. references a **server-tainted top-level binding** — a top-level def
//!      whose own initialiser reaches (1) (a `Task.run` CAF, an env read).
//! Both seeds propagate transitively over the call/reference graph to a
//! fixpoint. The analysis **over-approximates to server on any ambiguity**
//! (`Http` it cannot prove is external → server; an unresolvable callee / a Go
//! FFI reference → server). Sound direction: a needless server classification
//! is fine; classifying a real server effect as client would leak the DB /
//! secret to the browser, and is a bug the over-approximation forbids.
//!
//! Pure crypto (hashing, a constant-time compare, verification with a public
//! key, QR encoding, `Bytes`, `Decimal`, time formatting) stays CLIENT. The
//! clock, random draws (`Time.now`, `Random.*`, `Uuid.*`,
//! `Crypto.randomBytes`) and every function that holds a secret key go to the
//! SERVER (see [`EFFECT_KERNELS`] and [`MIXED_KERNELS`]).
//!
//! This file walks each body as `ty::TyDb::elaborated_body_of` gives it (a bind line with its
//! chosen `andThen`) and reads the typed HIR
//! (`ty::Typer::body_types`, whose `BodyTypes.exprs` is the same table the
//! lowerer consumes) — it never re-implements resolution or inference.

mod provenance;
pub use provenance::{ArmWrites, Provenance};

use base::{DefId, FileId, ModuleId};
use hir::{Body, Expr, ExprId, LocalDef, LocalId, PatId, Pattern, Res, SkyDb};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use syntax::SyntaxKind;
use ty::TyDb;

/// A `diagnostics::SourceProvider` over an already-loaded source db, keyed the
/// same way the build driver keys its own (`FileId(module_id.index())`), so a
/// re-rendered type-check diagnostic shows the offending source line + caret and
/// a `<Module>:line:col` header instead of a bare error count (BUG-3). Path is
/// the module's dotted name (the analysis has no on-disk path map; the name is
/// enough to identify the file that failed).
struct SpaSources {
    text: HashMap<FileId, String>,
    paths: HashMap<FileId, String>,
}

impl SpaSources {
    fn from_db(db: &skydb::SkyDatabase, check_ids: &[ModuleId]) -> Self {
        let mut text = HashMap::new();
        let mut paths = HashMap::new();
        for m in check_ids {
            let fid = FileId(m.index());
            text.insert(fid, db.module_parse(*m).syntax().text().to_string());
            paths.insert(fid, db.module_name(*m).to_string());
        }
        SpaSources { text, paths }
    }
}

impl diagnostics::SourceProvider for SpaSources {
    fn text(&self, file: FileId) -> Option<&str> {
        self.text.get(&file).map(String::as_str)
    }
    fn path(&self, file: FileId) -> Option<&str> {
        self.paths.get(&file).map(String::as_str)
    }
}

// ---------------------------------------------------------------------------
// Kernel classification (design §3) — key off the `Res::Kernel` pseudo-module.
// ---------------------------------------------------------------------------

/// The target a reached effect kernel runs on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum KernelClass {
    /// An EFFECT — runs on the server. v1 rule: **any** effect is server-side,
    /// so the client stays 100% pure. That includes not just the physically
    /// server-only families (DB, files, auth, secrets, the socket, process/stdio,
    /// env) but also the client-*capable* ones (`Http`, `Time`, `Random`, `Uuid`)
    /// — an Http call routes through the backend, a uuid/timestamp is a server
    /// round-trip. The trust model this buys: the client has NO effects, so no
    /// secret / DB handle / env value can ever reach it — auditable at a glance,
    /// and no env/CORS/CSP semantics for the author to learn.
    ServerOnly,
    /// A client-side effect — an effect that PHYSICALLY belongs in the browser /
    /// webview and must run in the wasm client, never behind an RPC. Routing one
    /// to the server would call its `//go:build !js` stub, which returns `Err`
    /// (there is no clipboard / geolocation / share sheet on the server). The
    /// first real inhabitant is [`CLIENT_EFFECT_KERNELS`] — `Std.Native.*`. A
    /// branch whose only effect refs are `ClientEffect` has no
    /// `direct_server_reason`, so it stays in the frontend and its kernel runs in
    /// wasm.
    ClientEffect,
    /// Pure / plumbing — irrelevant to the partition.
    Neutral,
}

/// **EFFECT** kernel pseudo-modules — every one runs on the **SERVER** under the
/// v1 rule "any effect -> server" (the client is 100% pure UI). This list is one
/// half of the exhaustive classification the `classification_is_exhaustive`
/// completeness test enforces against the compiler's real kernel-module table
/// (`hir::kernel::KERNEL_MODULES`): a kernel pseudo-module MUST appear here or in
/// [`KNOWN_PURE_KERNELS`], or the build fails. Defaulting an unclassified kernel
/// to client/pure would leak a real effect into the wasm frontend.
///
/// Two sub-groups, both server under the v1 rule:
///   * physically server-only — the browser cannot reach them at all:
///     `Db`/`Auth`/`File`/`Server`/`Process`/`Io`/`System`/`RateLimit`/
///     `Middleware`, plus the shell/host loops `Log`/`Live`/`Jobs`/`Cli`/`Tui`/
///     `Webview` and the effect-plumbing `Context` (cancellation/deadline).
///   * client-*capable* but routed to the server for the v1 secure-by-default
///     model — `Http` (routes through the backend), `Time`/`Random`/`Uuid`
///     (a client-local timestamp/uuid is a documented *later* optimisation).
///
/// `System.*` env reads are the SEED-2b "pure-typed" case: `getenvOr`/`getenvInt`
/// are typed `String -> String -> String` (NOT `Task`), so they are caught ONLY
/// by kernel identity, here — never by a Task-type check.
///
/// **`Ffi` is deliberately NOT here** — see [`KNOWN_PURE_KERNELS`]: it is the
/// universal implementation mechanism of *every* kernel (pure and effect), so
/// the effect lives in the symbol string, not the bare `Ffi` reference.
const EFFECT_KERNELS: &[&str] = &[
    "Db",
    "Auth",
    "File",
    "Server",
    "Process",
    "Io",
    "System",
    "RateLimit",
    "Middleware",
    "Http",
    // v0.33.0: `Egress_requestMetadata`, the stdlib-only path to a cloud
    // metadata server (Std.Ai.Cloud.Google, Std.Ai.Store). Server only.
    "Egress",
    // v0.35.6: `Sky.Core.Http.Origin` (`Origin_fromEnv` reads the server's
    // environment; `Origin_url` / `Origin_appendQuery` build an
    // `Http.atOrigin` request, whose origin check runs in the server runtime
    // only). Server only, so an `Http.atOrigin` call in a web:app runs on the
    // server.
    "Origin",
    "Random",
    "Uuid",
    "Log",
    "Live",
    "Jobs",
    "Cli",
    "Tui",
    "Webview",
    "Context",
    "Image",
    // v0.27.0 crypto protocols: every member holds or derives secret key
    // material (HKDF input, Noise handshake state, the CPace password), and
    // the Noise/CPace constructors draw randomness.
    "Kdf",
    "Noise",
    "Cpace",
    // v0.27.0 streaming child processes (Sky.Core.Process spawn & co, kernel
    // prefix `Subprocess_`) and file watching (Std.Watch): host effects a
    // browser cannot perform at all.
    "Subprocess",
    "Watch",
    // `Ffi.kernel` symbol families with no `hir::KERNEL_MODULES` pseudo-module
    // (audited v0.27.0; `ffi_symbol_families_are_all_decided` keeps the list
    // complete). Each is an effect or process state the client cannot share:
    //   * `Schema` — DDL run on a `Db` handle (`createTable`, `createSchema`);
    //   * `Analytics` — the server's event store and sinks;
    //   * `Cache` — a process-wide cache, one per server;
    //   * `Email` — sends mail with the server's credentials;
    //   * `PubSub` — the server's topic broker;
    //   * `HttpStream`, `ServerStream`, `ServerWebSocket` — an outbound HTTP
    //     stream and the server side of a response stream / WebSocket;
    //   * `Trace` — spans and events for the server's collector.
    "Schema",
    "Analytics",
    "Cache",
    "Email",
    "PubSub",
    "HttpStream",
    "ServerStream",
    "ServerWebSocket",
    "Trace",
    // v0.27.0 Std.Sync (Ref / Mutex / Queue): process-local shared state for
    // Task programs and servers. Fail-closed to the server: a cell a client
    // Task touched would otherwise live in one browser tab, not beside the
    // server state it coordinates.
    "Sync",
    // v0.28.0 Std.Ai.Endpoint / Std.Ai.Local: a model slot resolves server
    // settings and secrets, and a local engine is a child process. Neither
    // can run in a browser, and a slot's key must never reach one.
    "Ai",
    // v0.29.0 Std.Xml (parse, Decode, Encode) and Std.Zip: server-side
    // parsing of untrusted documents and archives under limits. `Std.Codec`
    // imports `Std.Xml` and is compiled for the client, so this per-symbol
    // rule is what keeps `Codec.toXml` / `Codec.fromXml` branches on the
    // server while the rest of Codec stays client (`record_ffi_symbol`).
    "Xml",
    "Zip",
    // v0.29.0 Std.Office.Xlsx and Std.Office.Docx: reading and writing
    // workbooks and documents is ZIP and XML work over untrusted bytes under
    // limits, the same server-side class as Xml and Zip.
    "Office",
    // v0.30.0 Std.Admission: the server's admission gate (a per-process
    // limit and hook in front of `/_rpc` and api routes). Server only.
    "Admission",
    // v0.33.0 Std.Auth kernels (Argon2id hashing, `loginWith`, login limits,
    // checked token verify), prefix `AuthK_`: server-only, like `Auth`.
    "AuthK",
    // v0.33.0 Std.Session (#374): `Session.get` / `Session.update` read and
    // write the session's server-only state in the session store. An arm
    // that calls one runs on the server, so the state never reaches the
    // client. Exempt from the authorisation gate (spa_trust UNGUARDED_EFFECTS):
    // the state is the caller's own session.
    "Session",
    // v0.34.0 Std.Audit (#410): an audit log writes to the server's database
    // or a file on the server, and its queue is per process. Server only.
    "Audit",
    // v0.34.0 Std.Auth.Totp and Std.Auth.Passkey (#411): second factors kept
    // in the server's database, sealed under a server key. Server only.
    "Totp",
    "Passkey",
];

/// **KNOWN-PURE** kernel pseudo-modules — pure computation / pure TEA plumbing
/// that is safe on the **CLIENT** (maps to [`KernelClass::Neutral`]). The other
/// half of the exhaustive classification (see [`EFFECT_KERNELS`]).
///
/// `Task` is here because `Task.succeed`/`map`/`andThen` merely *build* a task;
/// the effect is the `Ffi.kernel "<Symbol>"` inside it (classified by symbol
/// prefix) and the force site is `Task.run` (tracked separately as an inline
/// effect). `Cmd`/`Sub` are pure descriptions in the TEA loop. `Crypto` is NOT
/// here: it is classified per function ([`MIXED_KERNELS`]). `Qr` (Std.Qr) is a
/// pure encoder with no secret.
///
/// **`Ffi` is here, not in [`EFFECT_KERNELS`], and this is load-bearing.** A bare
/// `Ffi.*` reference (`Ffi.kernel`, `Ffi.call`, …) is the compiler's universal
/// kernel-implementation plumbing: EVERY kernel — pure (`String.isEmpty`,
/// `List.filter`, `Codec.*`) and effectful (`Db.query`) alike — has a body of
/// `Ffi.kernel "<Symbol>"`, so treating the bare `Ffi` module as an effect would
/// mark the entire stdlib server and leak nothing but false positives. The real
/// effect is the **symbol prefix**, classified by [`record_ffi_symbol`] (which is
/// itself fail-closed: an unknown prefix → server). Raw Go FFI is caught
/// separately as a `Res::Foreign` reference (`Refs::foreign` → server).
///
/// `Bytes` (Sky.Core.Bytes), `Decimal` (Std.Decimal), `Compression`
/// (Std.Compression) and `DbDec` (Std.Db.Decode, decoder values only) are
/// `Ffi.kernel` symbol families with no pseudo-module: pure computations that
/// hold no secret and build for wasm (no build tag in `runtime-go/rt`). Until
/// v0.27.0 they fell to the fail-closed default and sent a pure branch to the
/// server. `Spa` (Std.Spa) is the client framework itself; its defs are
/// short-circuited as client leaves in [`build_graph`], and the prefix agrees.
const KNOWN_PURE_KERNELS: &[&str] = &[
    "Basics",
    // `Debug_show` / `Debug_toString`: pure formatting of a value (the v0.27.0
    // Sky value printer); no effect, no secret, builds for wasm.
    "Debug",
    // `Error_isRetryable` / `Error_domain` / `Error_retryAfter`: pure reads of
    // a `Sky.Core.Error` value (runtime-go/rt/error_kernels.go); an `Error`
    // crosses the RPC, so a client branch reads it too. Builds for wasm.
    "Error",
    "String",
    "List",
    "Dict",
    // v0.29.0: Sky.Core.Array, a persistent vector (pure).
    "Array",
    "Set",
    "Maybe",
    "Result",
    "Task",
    "Math",
    "Regex",
    "Encoding",
    "Char",
    "Path",
    "Cmd",
    "Sub",
    "JsonEnc",
    "JsonDec",
    "JsonDecP",
    "Fmt",
    "Ffi",
    "Codec",
    "Qr",
    "Bytes",
    "Decimal",
    "Compression",
    "DbDec",
    // v0.31.0: Std.I18n / Std.I18n.Format (`I18n_*`, runtime-go/rt/i18n_kernels.go):
    // pure locale, plural, message and CLDR formatting kernels. They build for
    // wasm, and a client view must format as the server's first paint did.
    "I18n",
    "Spa",
    // `Std.Html` rendering helpers called as `Ffi.callPure "<name>"` (no
    // family prefix): pure string builders for a view.
    "htmlRender",
    "htmlEscapeText",
    "htmlEscapeAttr",
    "htmlAttrToString",
];

/// **MIXED** kernel families — classified per FUNCTION. Only the members listed
/// here are client-safe ([`KernelClass::Neutral`]); every other member of the
/// family, including one added later, is a SERVER effect (fail-closed within the
/// family).
///
/// `Crypto` was in [`KNOWN_PURE_KERNELS`] as a whole until v0.27.0, on the
/// grounds that "a client-side hash is pure UI". That also put key derivation,
/// keyed MACs, the AEAD ciphers (secret key + random nonce), `randomBytes` and
/// `rsaSha256Sign` on the client. A function belongs here only when it is pure,
/// needs no secret, and works in wasm: hashing, a constant-time compare, and
/// verification with a PUBLIC key. `Sign` / `Kx` (Std.Crypto.Sign/Kx) follow the
/// same rule: public-key handling and `verify` are client-safe; key generation,
/// signing and key agreement are not.
const MIXED_KERNELS: &[(&str, &[&str])] = &[
    (
        "Crypto",
        &[
            "sha256",
            "sha512",
            "sha1",
            "md5",
            "constantTimeEqual",
            "rsaSha256Verify",
        ],
    ),
    (
        "Sign",
        &["verify", "publicKeyFromBytes", "publicKeyToBytes"],
    ),
    (
        "Kx",
        &[
            "publicKeyFromBytes",
            "publicKeyToBytes",
            "hybridPublicKeyFromBytes",
            "hybridPublicKeyToBytes",
        ],
    ),
    // `Sky.Core.Secret`: wrapping a string the client already holds
    // (`fromString` / `unsafeFromString`, both `Secret_fromString`) and
    // revealing a Secret the client already holds are pure and work in wasm.
    // A client Secret comes from the device (`Native.secureGet`), never from
    // the server: a Secret has no codec, so none crosses the wire. `fromEnv`
    // reads the SERVER's environment and stays server (fail-closed).
    ("Secret", &["fromString", "reveal"]),
    // `Sky.Core.Time` / `Std.Time`: reading the clock (`now`, `unixMillis`),
    // `sleep` and `every` stay server (the v1 rule for effects). Formatting,
    // parsing and calendar arithmetic are pure: every formatter pins UTC or
    // takes a named zone, and the runtime embeds `time/tzdata`, so the client
    // computes what the server computes. Until v0.27.0 the whole family was
    // server, so a branch that formatted a timestamp became an RPC.
    (
        "Time",
        &[
            "timeString",
            "format",
            "formatHTTP",
            "formatISO8601",
            "formatRFC3339",
            "parse",
            "parseISO8601",
            "addMillis",
            "diffMillis",
            "addDays",
            "addHours",
            "addMinutes",
            "addMonths",
            "addSeconds",
            "addYears",
            "day",
            "dayOfWeek",
            "dayOfYear",
            "daysInMonth",
            "diffDays",
            "diffHours",
            "diffMinutes",
            "diffSeconds",
            "endOfDay",
            "endOfMonth",
            "endOfYear",
            "inZone",
            "isLeapYear",
            "isWeekend",
            "month",
            "startOfDay",
            "startOfMonth",
            "startOfWeek",
            "startOfYear",
            "weekOfYear",
            "year",
            "zoneName",
            "zoneOffset",
        ],
    ),
    // `Std.Csv`: parsing and encoding text are pure; `parseStreamFromFile`
    // reads the server's file system.
    (
        "Csv",
        &[
            "parse",
            "parseWithDelimiter",
            "encode",
            "encodeWithDelimiter",
        ],
    ),
    // `Std.Money`: formatting and allocation are pure. Exchange rates are an
    // explicit `Money.Rates` value (v0.29.2), so no Money kernel holds
    // process state.
    (
        "Money",
        &[
            "allocate",
            "currencyName",
            "format",
            "formatWithCode",
            "minorUnits",
            "symbol",
        ],
    ),
    // `Std.Config` decoders and the pure `decodeJson` / `decodeToml` /
    // `decodeYaml`. `loadFromFile` reads a file; the `Sky.Config` runtime
    // builders (`default`, `apply`, `with*`) configure the server process.
    (
        "Config",
        &[
            "andThen",
            "at",
            "bool",
            "decodeJson",
            "decodeToml",
            "decodeYaml",
            "fail",
            "field",
            "float",
            "int",
            "list",
            "map",
            "nullable",
            "string",
            "succeed",
        ],
    ),
    // `Std.Db.Table` table descriptions are pure values; every member that
    // takes a `Db` handle runs a query on the server.
    (
        "Table",
        &["codec", "enum", "index", "primaryKey", "table", "unique"],
    ),
    // `Std.App` view conversions are pure, and so are the Msg-type witness
    // kernels every `App.app` value carries (`std_app_live_msg.go`);
    // `Std_App_livePort` reads the server's environment and `sky.toml`.
    (
        "Std",
        &[
            "App_asElement",
            "App_htmlDocOrDefault",
            "App_liveWithMsgType",
            "App_noLiveMsgType",
        ],
    ),
];

/// The client-safe members of a [`MIXED_KERNELS`] family, or `None` when
/// `module` is not a mixed family.
fn mixed_client_safe(module: &str) -> Option<&'static [&'static str]> {
    MIXED_KERNELS
        .iter()
        .find(|(m, _)| *m == module)
        .map(|(_, fs)| *fs)
}

/// **CLIENT-HELD CRYPTO** — the `Std.Crypto` members that hold, derive or use
/// secret key material, keyed by runtime symbol `(prefix, rest)`. By default
/// every one is a SERVER effect ([`EFFECT_KERNELS`] / [`MIXED_KERNELS`]). An app
/// that opts in with `Spa.withClientCrypto` / `App.withClientCrypto`
/// ([`detect_client_crypto`]) runs these in the wasm CLIENT instead
/// ([`KernelClass::ClientEffect`]), so the device holds its own keys. A member
/// of these families that is NOT listed (one added later) stays a server
/// effect even with the opt-in: fail-closed within the family.
///
/// The public-key members that are already client-safe ([`MIXED_KERNELS`]) are
/// not repeated. `Secret.fromEnv` and every `Crypto_*` member are unchanged.
const CLIENT_CRYPTO_MEMBERS: &[(&str, &[&str])] = &[
    (
        "Noise",
        &[
            "initiator",
            "responder",
            "initiatorSuite",
            "responderSuite",
            // The hybrid IKhfs handshake (v0.33.0, #375).
            "initiatorHybrid",
            "responderHybrid",
            "writeMessage",
            "readMessage",
            "isComplete",
            "peer",
            "transport",
            "transportPeer",
            "handshakeHash",
            "encrypt",
            "decrypt",
            "rekeySend",
            "rekeyReceive",
        ],
    ),
    ("Cpace", &["start", "respond", "finish", "messageData"]),
    (
        "Kx",
        &[
            "generate",
            "publicKey",
            "sharedSecret",
            "secretKeyFromBytes",
            "secretKeyToBytes",
            "secretKeyFromBase64",
            "secretKeyToBase64",
            // Std.Crypto.Kx.Hybrid (X-Wing, v0.33.0).
            "hybridGenerate",
            "hybridPublicKey",
            "hybridEncapsulate",
            "hybridDecapsulate",
            "hybridSecretKeyFromBytes",
            "hybridSecretKeyToBytes",
        ],
    ),
    (
        "Sign",
        &[
            "generate",
            "sign",
            "publicKey",
            "secretKeyFromBytes",
            "secretKeyToBytes",
            "secretKeyFromBase64",
            "secretKeyToBase64",
        ],
    ),
    ("Kdf", &["extract", "expand"]),
];

/// **CLIENT-CRYPTO PURE** — `Sky.Core.Crypto` members that are pure over a
/// key the caller holds: the AEAD ciphers (explicit nonce, and the
/// random-nonce seals, which draw the nonce from `crypto/rand`; Go's wasm
/// port reads `crypto.getRandomValues`), the keyed MACs, the password KDFs and
/// RSA signing. By default they are SERVER effects ([`MIXED_KERNELS`]): without
/// the opt-in the client holds no key material, so the key they take is a
/// server secret (`Secret.fromEnv`, a server constant), and running them in the
/// client would compile that key, and the code that obtains it, into the wasm
/// bundle. With the opt-in the device holds its own keys, so these members may
/// run on either side ([`KernelClass::Neutral`]): a client arm seals under a
/// `Kdf` key, and a server arm may still MAC with a server key. The key itself
/// never crosses (the key-type refusals in the split).
///
/// `randomBytes` / `randomToken` are not listed: a nonce is not secret, and the
/// random-nonce seals cover the case where the client needs a fresh one.
const CLIENT_CRYPTO_PURE_MEMBERS: &[(&str, &[&str])] = &[(
    "Crypto",
    &[
        "hmacSha256",
        "hmacSha512",
        "chacha20Poly1305Seal",
        "chacha20Poly1305Open",
        "xchacha20Poly1305Seal",
        "xchacha20Poly1305Open",
        "xchachaSeal",
        "xchachaSealWith",
        "xchachaOpen",
        "xchachaOpenWith",
        "aesGcmEncrypt",
        "aesGcmDecrypt",
        "chacha20Encrypt",
        "chacha20Decrypt",
        "aesKeyFromPassword",
        "chachaKeyFromPassword",
        "rsaSha256Sign",
    ],
)];

fn is_client_crypto_pure_member(module: &str, func: &str) -> bool {
    CLIENT_CRYPTO_PURE_MEMBERS
        .iter()
        .any(|(m, fs)| *m == module && fs.contains(&func))
}

/// The families of [`CLIENT_CRYPTO_MEMBERS`] (for the mixed-branch refusal).
const CLIENT_CRYPTO_FAMILIES: &[&str] = &["Noise", "Cpace", "Kx", "Sign", "Kdf"];

fn is_client_crypto_member(module: &str, func: &str) -> bool {
    CLIENT_CRYPTO_MEMBERS
        .iter()
        .any(|(m, fs)| *m == module && fs.contains(&func))
}

/// [`classify_kernel`] under the app's split policy: with the client-crypto
/// opt-in, a [`CLIENT_CRYPTO_MEMBERS`] member is a client effect; everything
/// else is classified exactly as without it.
fn classify_kernel_in(client_crypto: bool, module: &str, func: &str) -> KernelClass {
    if client_crypto && is_client_crypto_member(module, func) {
        return KernelClass::ClientEffect;
    }
    if client_crypto && is_client_crypto_pure_member(module, func) {
        return KernelClass::Neutral;
    }
    classify_kernel(module, func)
}

/// **CLIENT-EFFECT** kernel families — effects that must run in the wasm CLIENT,
/// never behind an RPC (maps to [`KernelClass::ClientEffect`]). These reach a
/// browser/webview-only platform API (`navigator.clipboard`, `navigator.share`,
/// `navigator.vibrate`, the Geolocation API); their `//go:build !js` counterpart
/// is an `Err` stub, so routing them to the server — the fail-closed default for
/// an unknown effect — would make every call fail. `Std.Native.*` is emitted as
/// raw `Ffi.kernel "Native_<cap>"` symbols, so the family is the `Native_` symbol
/// PREFIX, classified by [`record_ffi_symbol`] — "Native" is NOT a registered
/// `hir::KERNEL_MODULES` pseudo-module, so it is not (and need not be) in the
/// EFFECT/PURE exhaustiveness lists. Adding a family here is a deliberate
/// statement that its effect is safe + correct to run client-side.
///
/// `WebSocket` (`Sky.Core.WebSocket`, kernel prefix `WebSocket_`) is here since
/// v0.27.0: a Sky.Spa client holds its own socket over the browser WebSocket
/// API (runtime-go websocket_wasm.go), so a live connection to the backend (or
/// any peer) is not a chain of short RPCs. The native client (websocket.go)
/// stays for Live, Task programs and the backend itself. Its Subs
/// (`Sub_subscribeWebSocket`) are `Sub` plumbing, already neutral.
///
/// `Nav` (`Std.Nav`, kernel prefix `Nav_`) is here since v0.27.0: a
/// navigation moves the browser's address bar, so it runs in the wasm client.
/// An arm that reaches one is never settled on the server; a server arm's
/// navigation leaf is run by the client when it sends the RPC
/// (`spa_split::nav_residual`).
///
/// `AiDevice` (`Std.Ai.Device`, kernel prefix `AiDevice_`) is here since
/// v0.28.0: a device model runs in the client (the browser worker or the
/// native shell), and its fallback to the server is the client's own call to
/// `/_sky/ai/device/<slot>/call`, never a server arm.
const CLIENT_EFFECT_KERNELS: &[&str] = &["Native", "WebSocket", "Nav", "AiDevice"];

/// The [`CLIENT_EFFECT_KERNELS`] families whose server side is a real
/// implementation, not an `Err` stub. `Std.Ai.Device` on the server answers
/// on the slot itself (runtime-go/rt/ai_device_serve.go), as it does in
/// Sky.Live. A task that reaches one of these together with a server effect
/// runs on the server ([`task_refs_client_effect`]). A task that reaches only
/// them stays a client effect.
const SERVER_CAPABLE_CLIENT_EFFECTS: &[&str] = &["AiDevice"];

/// `true` when `family` (an entry of `BranchVerdict::effect_families`) runs
/// in the wasm client only, never as server work: a [`CLIENT_EFFECT_KERNELS`]
/// family whose server side is an `Err` stub. Every other family a branch
/// reaches is server work. The Sky.Spa trust gate (`spa_trust`) guards
/// every server family by default, so this is the one place that decides
/// what a server effect is.
pub fn is_client_only_effect_family(family: &str) -> bool {
    CLIENT_EFFECT_KERNELS.contains(&family) && !SERVER_CAPABLE_CLIENT_EFFECTS.contains(&family)
}

/// Every effect family the split classifies as server work: the
/// [`EFFECT_KERNELS`], the [`MIXED_KERNELS`] families (their members outside
/// the client-safe list are server), and the
/// [`SERVER_CAPABLE_CLIENT_EFFECTS`]. An unknown family is server too
/// (fail-closed, [`classify_kernel`]). Sorted.
pub fn server_effect_families() -> Vec<&'static str> {
    let mut v: Vec<&'static str> = EFFECT_KERNELS
        .iter()
        .copied()
        .chain(MIXED_KERNELS.iter().map(|(m, _)| *m))
        .chain(SERVER_CAPABLE_CLIENT_EFFECTS.iter().copied())
        .collect();
    v.sort();
    v.dedup();
    v
}

/// Classify a kernel pseudo-module + function. `module` is the pseudo name
/// (`Db`, `Http`, `System`, …) as produced by the resolver's `Res::Kernel`, or
/// an `Ffi.kernel "<Symbol>"` prefix (`Db`, `Http`, …).
///
/// **FAIL-CLOSED.** A module in neither [`EFFECT_KERNELS`] nor
/// [`KNOWN_PURE_KERNELS`] is treated as a SERVER effect — never Neutral/client.
/// Defaulting an unrecognised kernel to client would leak it into the wasm
/// frontend. The `classification_is_exhaustive` test makes an unclassified
/// *known* kernel a BUILD FAILURE; this branch is the runtime defense-in-depth
/// for a family added ahead of the lists (or an unexpected FFI-symbol prefix).
/// Members of an otherwise client-safe (`KNOWN_PURE_KERNELS`) family that
/// read the server's session store, secret or request: the v0.27.0 Sky.Spa
/// session and wire-handshake kernels the generated backend calls
/// (runtime-go/rt/spa_session_legacy.go, spa_wire.go). Never client-side.
const SERVER_ONLY_MEMBERS: &[(&str, &str)] = &[
    ("Spa", "sessionToken"),
    ("Spa", "sessionCookies"),
    ("Spa", "sessionBoot"),
    ("Spa", "setWireHash"),
    ("Spa", "isLegacyRpc"),
    ("Spa", "applyServerSettings"),
    ("Spa", "sessionCookieAttrs"),
];

const SCROLL_KERNELS: &[&str] = &[
    "Nav_scrollToTop",
    "Nav_scrollIntoView",
    "Nav_scrollIntoViewIfNeeded",
    "Spa_scrollCommands",
];
fn scroll_member(module: &str, func: &str) -> bool {
    module == "Nav"
        && matches!(
            func,
            "scrollToTop" | "scrollIntoView" | "scrollIntoViewIfNeeded"
        )
}

fn classify_kernel(module: &str, func: &str) -> KernelClass {
    // Constructing a scroll Cmd is pure data on BOTH legs. Its effect runs only
    // after the corresponding client render, including server-returned Cmds.
    if scroll_member(module, func) {
        return KernelClass::Neutral;
    }
    if SERVER_ONLY_MEMBERS.contains(&(module, func)) {
        return KernelClass::ServerOnly;
    }
    if let Some(client_safe) = mixed_client_safe(module) {
        // Per-function: only a listed member stays on the client.
        return if client_safe.contains(&func) {
            KernelClass::Neutral
        } else {
            KernelClass::ServerOnly
        };
    }
    if EFFECT_KERNELS.contains(&module) {
        KernelClass::ServerOnly
    } else if CLIENT_EFFECT_KERNELS.contains(&module) {
        // A browser/webview-only effect — runs in the wasm client, not via RPC.
        KernelClass::ClientEffect
    } else if KNOWN_PURE_KERNELS.contains(&module) {
        KernelClass::Neutral
    } else {
        // Unknown family → conservative server (fail-closed).
        KernelClass::ServerOnly
    }
}

/// The kernel pseudo-modules the compiler knows (`hir::kernel::KERNEL_MODULES`)
/// that are classified for the Sky.Spa auto-split in **neither** [`EFFECT_KERNELS`]
/// **nor** [`KNOWN_PURE_KERNELS`]. The completeness invariant is that this is
/// **empty** (enforced by `classification_is_exhaustive`). The generator
/// (`spa_split::generate`) calls this and refuses to emit when it is non-empty —
/// a kernel whose split side has not been decided must not silently default to
/// client. Sorted + deduped; distinct pseudo-module names only.
pub fn unclassified_kernel_families() -> Vec<String> {
    let mut gaps: BTreeSet<String> = BTreeSet::new();
    for (_import_path, pseudo) in hir::KERNEL_MODULES {
        if !EFFECT_KERNELS.contains(pseudo)
            && !KNOWN_PURE_KERNELS.contains(pseudo)
            && mixed_client_safe(pseudo).is_none()
        {
            gaps.insert((*pseudo).to_string());
        }
    }
    gaps.into_iter().collect()
}

// ---------------------------------------------------------------------------
// Per-subtree reference collection.
// ---------------------------------------------------------------------------

#[derive(Default, Clone)]
struct Refs {
    /// Server-only / Http kernel references reached, as `(module, func, class)`.
    server_kernels: Vec<(String, String, KernelClass)>,
    /// Client-effect kernel references reached (for the CLIENT-effect label).
    client_kernels: Vec<(String, String)>,
    /// Callee top-level defs referenced (`Res::Def`).
    callees: HashSet<DefId>,
    /// A Go-FFI (`Res::Foreign`) reference — opaque, conservatively server.
    foreign: bool,
    /// Saw an inline effect-execution site: `Task.run …` or a `let _ = <expr>`
    /// empty-binder auto-force (`lower.rs:2708`). Enriches the reason only.
    inline_force: bool,
    /// Msg-constant precision (arm analysis ONLY): scoped `update <LiteralMsg> …`
    /// calls found in this subtree, recorded by the literal Msg ctor's NAME. A
    /// scoped call does NOT record `update` as a generic callee — the composing
    /// arm inherits the *composed* arm's verdict via the arm-level fixpoint,
    /// keyed by name. Populated only when `CollectCtx::update_def` is set.
    scoped_updates: Vec<String>,
    /// A NON-scoped use of the `update` def within this subtree: `update` with no
    /// args, a dynamic (non-literal) first arg, or `update` referenced as a
    /// value. Forces the arm conservatively to server (update-as-a-whole reaches
    /// server). Populated only when `CollectCtx::update_def` is set.
    generic_update: bool,
}

/// Context for `collect`. Empty (`default()`) reproduces the conservative walk
/// used everywhere except an `update` arm: `update` is recorded as an ordinary
/// callee, so any def (including a helper) that calls it is forced to server.
///
/// The Msg-constant precision applies ONLY to `update`'s own arms: when
/// `update_def` (and `db`, for ctor-name lookup) are set, a direct
/// `update <LiteralMsg> …` call is recorded as a *scoped* composition instead of
/// a generic callee, so composing a PURE arm no longer over-marks the composer
/// server. A NON-arm helper that calls `update` never sets this — it keeps the
/// conservative treatment. Never under-marks: a non-literal / dynamic-Msg / value
/// use of `update` sets `generic_update` → server.
#[derive(Clone, Copy, Default)]
struct CollectCtx<'a> {
    db: Option<&'a dyn TyDb>,
    update_def: Option<DefId>,
    /// The client-crypto opt-in ([`detect_client_crypto`]). `false` (the
    /// default) classifies every kernel exactly as before the opt-in existed.
    client_crypto: bool,
    /// Sub-expressions the walk does not enter (ids of the body being walked):
    /// the parts of a server arm the client does not run (see
    /// [`client_model_plan`]). `None` walks everything.
    skip: Option<&'a HashSet<ExprId>>,
}

impl Refs {
    /// Does this subtree DIRECTLY hit a server kernel or a Go FFI reference?
    fn direct_server_reason(&self) -> Option<String> {
        if let Some((m, f, _class)) = self.server_kernels.first() {
            let how = if self.inline_force {
                "inline effect "
            } else {
                ""
            };
            return Some(format!("{how}reaches server kernel {m}.{f}"));
        }
        if self.foreign {
            return Some("reaches a Go FFI reference (opaque -> conservative server)".into());
        }
        None
    }
    fn client_effect_note(&self) -> Option<String> {
        self.client_kernels
            .first()
            .map(|(m, f)| format!("client effect {m}.{f}"))
    }
}

/// Walk one expression subtree, accumulating references into `acc`. `ctx` is
/// `default()` everywhere except the Msg-constant-precision arm walk (see
/// `CollectCtx`).
fn collect(body: &Body, e: ExprId, acc: &mut Refs, ctx: &CollectCtx) {
    // One level per level of the tree it walks: grow the stack on demand.
    base::ensure_stack(|| {
        if ctx.skip.is_some_and(|s| s.contains(&e)) {
            return;
        }
        match &body.exprs[e] {
            Expr::Int(_)
            | Expr::Float(_)
            | Expr::Str(_)
            | Expr::Chr(_)
            | Expr::Bool(_)
            | Expr::Unit
            | Expr::Accessor(_)
            | Expr::Error => {}
            Expr::List(xs) | Expr::Tuple(xs) => {
                for x in xs {
                    collect(body, *x, acc, ctx);
                }
            }
            Expr::Record(fields) => {
                for (_, x) in fields {
                    collect(body, *x, acc, ctx);
                }
            }
            Expr::Update { base, fields } => {
                collect(body, *base, acc, ctx);
                for (_, x) in fields {
                    collect(body, *x, acc, ctx);
                }
            }
            Expr::Var(res) => {
                // Msg-constant precision: `update` referenced as a VALUE (not the
                // callee of a `update <LiteralMsg> …` call) is a GENERIC use →
                // conservative server. Never record `update` as a callee here.
                if let (Some(update_def), Res::Def(d)) = (ctx.update_def, res) {
                    if *d == update_def {
                        acc.generic_update = true;
                        return;
                    }
                }
                record_res(res, acc, ctx);
            }
            Expr::Negate(x) => collect(body, *x, acc, ctx),
            Expr::Lambda { body: b, .. } => collect(body, *b, acc, ctx),
            Expr::Call(callee, args) => {
                // Msg-constant precision (arm analysis only): a direct
                // `update <LiteralMsg> …` call composes another arm. Record it as a
                // SCOPED call keyed by the Msg ctor name — NOT as a generic `update`
                // callee — so composing a pure arm does not force this arm server.
                if let (Some(update_def), Some(db)) = (ctx.update_def, ctx.db) {
                    if let Expr::Var(Res::Def(d)) = &body.exprs[*callee] {
                        if *d == update_def {
                            match args.first().and_then(|a| literal_ctor_name(body, db, *a)) {
                                Some(name) => acc.scoped_updates.push(name),
                                // No args, or a dynamic / non-literal first arg →
                                // GENERIC use → conservative server.
                                None => acc.generic_update = true,
                            }
                            // Descend into the ARGS (a payload may carry its own
                            // effect) but NOT the callee — `update` stays off the
                            // callee set for this scoped/generic use.
                            for a in args {
                                collect(body, *a, acc, ctx);
                            }
                            return;
                        }
                    }
                }
                if let Expr::Var(Res::Kernel { module, func }) = &body.exprs[*callee] {
                    let m = module
                        .as_str()
                        .rsplit('.')
                        .next()
                        .unwrap_or(module.as_str());
                    // `Task.run <arg>` — an inline effect-execution site.
                    if m == "Task" && func.as_str() == "run" {
                        acc.inline_force = true;
                    }
                    // `Ffi.kernel "<Symbol>"` — the REAL effect origin. The stdlib
                    // effect modules (Sky.Core.Http, Sky.Core.System, Std.Db,
                    // Std.Auth, Sky.Core.File, …) are ordinary Sky SOURCE whose
                    // functions are `Ffi.kernel "Db_query"` etc., so they resolve to
                    // `Res::Def`, NOT `Res::Kernel` — the consult's "key off
                    // Res::Kernel.module" would miss every one. The identity is the
                    // symbol string's prefix (`Db_`, `Http_`, `System_`, …).
                    // `Ffi.callPure "<Symbol>" [ args ]` / `Ffi.call` name a
                    // runtime symbol the same way; before v0.27.0 they were not
                    // read, so a process-state kernel ran in the client.
                    if m == "Ffi"
                        && matches!(func.as_str(), "kernel" | "callPure" | "call" | "callTask")
                    {
                        if let Some(first) = args.first() {
                            if let Expr::Str(sym) = &body.exprs[*first] {
                                record_ffi_symbol(sym, acc, ctx.client_crypto);
                            }
                        }
                    }
                }
                collect(body, *callee, acc, ctx);
                for a in args {
                    collect(body, *a, acc, ctx);
                }
            }
            Expr::Binop { res, lhs, rhs, .. } => {
                record_res(res, acc, ctx);
                collect(body, *lhs, acc, ctx);
                collect(body, *rhs, acc, ctx);
            }
            Expr::If { arms, els } => {
                for (c, t) in arms {
                    collect(body, *c, acc, ctx);
                    collect(body, *t, acc, ctx);
                }
                collect(body, *els, acc, ctx);
            }
            Expr::Let { defs, body: b } => {
                for d in defs {
                    collect_localdef(body, d, acc, ctx);
                }
                collect(body, *b, acc, ctx);
            }
            Expr::Case { subject, branches } => {
                collect(body, *subject, acc, ctx);
                for br in branches {
                    collect(body, br.body, acc, ctx);
                }
            }
            Expr::Access(x, _) => collect(body, *x, acc, ctx),
        }
    })
}

/// The literal Msg ctor NAME of an `update` call's first argument, if it is one:
/// a nullary ctor (`Expr::Var(Res::Ctor _)`) or an applied ctor
/// (`Expr::Call(Var(Res::Ctor _), …)`). `None` for a dynamic / non-ctor arg.
fn literal_ctor_name(body: &Body, db: &dyn TyDb, e: ExprId) -> Option<String> {
    let cref = match &body.exprs[e] {
        Expr::Var(Res::Ctor(c)) => c,
        Expr::Call(callee, _) => match &body.exprs[*callee] {
            Expr::Var(Res::Ctor(c)) => c,
            _ => return None,
        },
        _ => return None,
    };
    db.def_loc(cref.def).map(|l| l.name.as_str().to_string())
}

fn collect_localdef(body: &Body, d: &LocalDef, acc: &mut Refs, ctx: &CollectCtx) {
    // `let _ = <expr>` — an empty-binder, non-destructuring def is the auto-force
    // site (`lower.rs:2708-2711`); the effect it forces is executed inline.
    if d.binders.is_empty() && d.pat.is_none() {
        acc.inline_force = true;
    }
    collect(body, d.body, acc, ctx);
}

/// Classify an `Ffi.kernel "<Symbol>"` string by its `<Prefix>_` — the runtime
/// symbol's family (`Db_query` → Db, `Http_post` → Http, `System_getenvOr` →
/// System). This is the actual effect origin under the Sky-source stdlib.
fn record_ffi_symbol(sym: &str, acc: &mut Refs, client_crypto: bool) {
    // `Task_run` is the FORCE primitive — the Sky-source stdlib defines
    // `Task.run = Ffi.kernel "Task_run"`, so a `Task.run <task>` call resolves to
    // this def, NOT to `Res::Kernel{Task, run}` (the arm at the `Expr::Call` site
    // never matches real code). Reaching this symbol means an effect is FORCED in
    // a run position — the phase-2 differential fuzzer's fence keys on it (a
    // branch that transitively forces an effect is not deterministic under
    // identical stubs and is deferred to the phase-3 effect-mock harness). It is
    // effect-NEUTRAL for the server/client taint (the forced task's OWN symbols
    // decide the side), so we only flip `inline_force` here.
    if sym == "Task_run" {
        acc.inline_force = true;
    }
    let prefix = sym.split('_').next().unwrap_or(sym);
    let rest = sym
        .strip_prefix(prefix)
        .unwrap_or("")
        .trim_start_matches('_');
    let rest = if rest.is_empty() { sym } else { rest };
    match classify_kernel_in(client_crypto, prefix, rest) {
        KernelClass::Neutral => {}
        KernelClass::ClientEffect => acc
            .client_kernels
            .push((prefix.to_string(), rest.to_string())),
        class => acc
            .server_kernels
            .push((prefix.to_string(), rest.to_string(), class)),
    }
}

fn record_res(res: &Res, acc: &mut Refs, ctx: &CollectCtx) {
    match res {
        Res::Kernel { module, func } => {
            let m = module
                .as_str()
                .rsplit('.')
                .next()
                .unwrap_or(module.as_str());
            let f = func.as_str();
            match classify_kernel_in(ctx.client_crypto, m, f) {
                KernelClass::Neutral => {}
                KernelClass::ClientEffect => {
                    acc.client_kernels.push((m.to_string(), f.to_string()))
                }
                class => acc
                    .server_kernels
                    .push((m.to_string(), f.to_string(), class)),
            }
        }
        Res::Def(d) => {
            acc.callees.insert(*d);
        }
        Res::Foreign { .. } => acc.foreign = true,
        // The partition reads elaborated bodies (`TyDb::elaborated_body_of`):
        // a bind line's chosen `andThen` arrives as the `Res::Def` above
        // (docs/design/let-bind-lines.md §5). A placeholder here is a bug.
        Res::BindAndThen => ty::unchosen_bind("the Sky.Spa partition"),
        Res::Local(_) | Res::Ctor(_) | Res::Error => {}
    }
}

/// The top-level defs (`Res::Def`) referenced by `def`'s body — the raw
/// material the `spa-split` generator uses to copy a user codec's transitive
/// helper closure into the generated `Shared` module. Read-only walk over the
/// resolved HIR; conservative `default()` context (no Msg-precision needed here).
/// Returns the callee `DefId`s (deduped, sorted for determinism).
pub fn body_def_callees(db: &dyn TyDb, module: ModuleId, def: DefId) -> Vec<DefId> {
    let Some(body) = db.elaborated_body_of(module, def) else {
        return Vec::new();
    };
    let body: &Body = &body;
    let mut acc = Refs::default();
    if let Some(root) = body.root {
        collect(body, root, &mut acc, &CollectCtx::default());
    }
    let mut out: Vec<DefId> = acc.callees.into_iter().collect();
    out.sort();
    out
}

/// Read-only companion to [`body_def_callees`]: the effect-kernel families a
/// def's OWN body references directly — `Res::Kernel` effect families and
/// `Ffi.kernel "<Prefix>_…"` symbol prefixes — classified through the SAME
/// [`classify_kernel`] the auto-split uses, together with the top-level defs it
/// calls. Pure families (`String`, `List`, `Codec`, …) are dropped; server-only
/// and client-effect families are returned by their prefix name (`Db`, `Http`,
/// `System`, `Time`, `Native`, …).
///
/// `sky doc --diagram components` (see [`crate::diagram`]) builds its transitive
/// capability graph from these two channels, so it reuses this crate's
/// classification and can NEVER drift from the split's — the
/// `classification_is_exhaustive` completeness test keeps guarding the
/// underlying kernel tables, and a new effect family flows into the diagram for
/// free. Families + callees are each deduped + sorted for deterministic output.
/// Never lowers, emits, or writes.
pub fn body_effects_and_callees(
    db: &dyn TyDb,
    module: ModuleId,
    def: DefId,
) -> (Vec<String>, Vec<DefId>) {
    let Some(body) = db.elaborated_body_of(module, def) else {
        return (Vec::new(), Vec::new());
    };
    let body: &Body = &body;
    let mut acc = Refs::default();
    if let Some(root) = body.root {
        collect(body, root, &mut acc, &CollectCtx::default());
    }
    let mut fams: BTreeSet<String> = BTreeSet::new();
    for (m, _f, _class) in &acc.server_kernels {
        fams.insert(m.clone());
    }
    for (m, _f) in &acc.client_kernels {
        fams.insert(m.clone());
    }
    let mut callees: Vec<DefId> = acc.callees.into_iter().collect();
    callees.sort();
    (fams.into_iter().collect(), callees)
}

/// The exact symbol of a direct resolved `Ffi.kernel "<sym>"` alias.
/// The same recognition serves feature reachability and init-effect routing;
/// neither path grants kernel identity from a source-level function name.
fn def_kernel_alias_symbol(db: &dyn TyDb, def: DefId) -> Option<String> {
    let Some(loc) = db.def_loc(def) else {
        return None;
    };
    let Some(body) = db.elaborated_body_of(loc.module, def) else {
        return None;
    };
    let body: &Body = &body;
    let Some(root) = body.root else {
        return None;
    };
    if let Expr::Call(callee, args) = &body.exprs[root] {
        if args.len() == 1 {
            if let Expr::Var(Res::Kernel { module, func }) = &body.exprs[*callee] {
                // Only `Ffi.kernel` binds a kernel (see `hir::FFI_PLUMBING`).
                if module.as_str() == "Ffi" && func.as_str() == "kernel" {
                    if let Expr::Str(sym) = &body.exprs[args[0]] {
                        return Some(sym.to_string());
                    }
                }
            }
        }
    }
    None
}

fn def_is_kernel_alias_to(db: &dyn TyDb, def: DefId, targets: &[&str]) -> bool {
    def_kernel_alias_symbol(db, def).is_some_and(|symbol| targets.contains(&symbol.as_str()))
}

/// Direct kernel references and canonical Sky-source kernel aliases are absent
/// from the app-only tainted binding report. Init planning must still route
/// their server effects using exactly the partition's existing policy.
pub(crate) fn reference_is_server_kernel(
    db: &dyn TyDb,
    reference: &Res,
    client_crypto: bool,
) -> bool {
    match reference {
        Res::Kernel { module, func } => {
            classify_kernel_in(client_crypto, module.as_str(), func.as_str())
                == KernelClass::ServerOnly
        }
        Res::Def(def) => {
            let Some(symbol) = def_kernel_alias_symbol(db, *def) else {
                return false;
            };
            let mut refs = Refs::default();
            record_ffi_symbol(&symbol, &mut refs, client_crypto);
            !refs.server_kernels.is_empty()
        }
        Res::BindAndThen => ty::unchosen_bind("the Sky.Spa init planner"),
        Res::Local(_) | Res::Ctor(_) | Res::Foreign { .. } | Res::Error => false,
    }
}

/// Whether the app reaches ANY def that is a kernel alias to one of `targets`,
/// scanning every def in the reachability graph (app top-defs + their transitive
/// callees, which is where `Sub.subscribeTopic` / `Cmd.publish` land when used).
/// Opt in to the changed wire only when the actual entry reaches a scroll
/// constructor, through resolved defs (CAF/function aliases/helpers included).
fn resolved_kernel_reachable(db: &dyn TyDb, start: DefId, targets: &[&str]) -> bool {
    let mut work = vec![start];
    let mut seen = HashSet::new();
    while let Some(def) = work.pop() {
        if !seen.insert(def) {
            continue;
        }
        if def_is_kernel_alias_to(db, def, targets) {
            return true;
        }
        if let Some(loc) = db.def_loc(def) {
            work.extend(body_def_callees(db, loc.module, def));
        }
    }
    false
}
pub(crate) fn returned_scrolls_reachable(db: &dyn TyDb, entry: ModuleId) -> bool {
    def_by_name(db, entry, "main")
        .is_some_and(|main| resolved_kernel_reachable(db, main, SCROLL_KERNELS))
}
pub(crate) fn init_reaches_url_navigation(db: &dyn TyDb, module: ModuleId) -> bool {
    def_by_name(db, module, "init")
        .is_some_and(|init| resolved_kernel_reachable(db, init, URL_NAV_KERNELS))
}
const URL_NAV_KERNELS: &[&str] = &["Nav_pushUrl", "Nav_replaceUrl"];

fn app_reaches_kernel(db: &dyn TyDb, graph: &Graph, targets: &[&str]) -> bool {
    graph
        .nodes
        .keys()
        .any(|d| def_is_kernel_alias_to(db, *d, targets))
}

// ---------------------------------------------------------------------------
// The report.
// ---------------------------------------------------------------------------

/// The RPC read-set / write-set of a SERVER branch (B1). Client branches carry
/// no I/O (`BranchVerdict::io == None`) — they run locally with no round-trip.
///
/// The read-set (Model fields read + Msg args bound) becomes the RPC *request*;
/// the write-set (Model fields written) becomes the RPC *response*. Both are
/// **over-approximated to the whole Model** when the branch uses `model`
/// opaquely (threads it into a helper, returns a fresh record, …) — a bigger
/// payload, never a wrong value. Under-approximating reads/writes would be a
/// correctness bug, so on any ambiguity we include MORE (`*_whole_model`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BranchIo {
    /// The branch reads `model` opaquely → the request must carry EVERY field.
    pub reads_whole_model: bool,
    /// Model fields read via `model.field` (sorted, deduped). Ignored for the
    /// request shape when `reads_whole_model` is set (whole model subsumes them).
    pub read_fields: Vec<String>,
    /// Msg args the arm pattern binds (`ToggleTodo id` → `["id"]`) — RPC inputs
    /// that are NOT model fields. In source (binding) order.
    pub msg_args: Vec<String>,
    /// The branch's returned model flows out opaquely (a helper call / a fresh
    /// record) → the response must carry EVERY field.
    pub writes_whole_model: bool,
    /// Model fields written via `{ model | f = … }` in tail position (sorted,
    /// deduped). Ignored for the response shape when `writes_whole_model` is set.
    pub write_fields: Vec<String>,
    /// Model fields the branch assigns a FRESH value (a constant, a Msg arg, or a
    /// server-computed effect result) on EVERY response-producing leaf — the
    /// intersection of the per-leaf assigned sets. Such a field is never
    /// preserved from the client model, so the server reproduces it itself and it
    /// need NOT ride the request. A field in `write_fields` but NOT here is
    /// written on some leaves and PRESERVED (`{ model | … }` keeps it) on others,
    /// so its client value must be sent (see [`request_fields`], soundness bug
    /// #1). Empty (send every written field, the sound over-approximation) when a
    /// leaf shape could not be modelled. Meaningful only when
    /// `writes_whole_model` is false.
    pub always_written: Vec<String>,
    /// Every response leaf builds a FRESH model (a record literal, or an update
    /// of a top-level constant such as `{ emptyModel | … }`, directly or through
    /// helpers) — no leaf preserves a field of the client model. Only then may a
    /// whole-model response go with a narrow request (see
    /// [`request_whole_model`]). `false` (the sound default) whenever a leaf
    /// could not be proven fresh.
    pub fresh_response: bool,
}

impl BranchIo {
    /// The RPC request shape (`in: …`) — the true wire request, `read ∪ write`
    /// fields ∪ Msg args (see [`request_fields`]); a preserved-and-returned field
    /// rides the request so the server does not default it.
    fn render_in(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        let req_fields = self.request_fields();
        if self.request_whole_model() {
            parts.push("<whole model>".to_string());
        } else if !req_fields.is_empty() {
            parts.push(fmt_set(&req_fields));
        }
        if !self.msg_args.is_empty() {
            parts.push(fmt_set(&self.msg_args));
        }
        if parts.is_empty() {
            "{}".to_string()
        } else {
            parts.join(" + ")
        }
    }
    /// The RPC response shape (`out: …`) — write-set fields.
    fn render_out(&self) -> String {
        if self.writes_whole_model {
            "<whole model>".to_string()
        } else {
            fmt_set(&self.write_fields)
        }
    }

    /// Whether the request carries the whole model. This tracks the READ side
    /// only: an opaque `model` use forces every field into the request. A
    /// whole-model RESPONSE does NOT by itself force a whole-model request — a
    /// fresh-record response (`writes_whole_model` via a `{ a = model.x, b = "" }`
    /// rebuild) assigns every field server-side, echoing only the model fields it
    /// explicitly READS (which are in `read_fields`), so those reads suffice —
    /// but only when EVERY response leaf is fresh (`fresh_response`). A
    /// whole-model response with one leaf that PRESERVES the client model (a
    /// failed sign-in's `{ model | error = … }` beside a success leaf that
    /// rebuilds the model) ships every field of the server's model back, so the
    /// request must carry every field, or the preserving leaf answers with
    /// `init`'s defaults (R3: the page moved to "/").
    pub fn request_whole_model(&self) -> bool {
        self.reads_whole_model || (self.writes_whole_model && !self.fresh_response)
    }

    /// The request field set: `read_fields ∪ (write_fields − always_written)`
    /// (sorted, deduped). A response field the executed path PRESERVES from the
    /// client model (in `write_fields`, not in `always_written`) must ride the
    /// request, or the server rebuilds it as the model DEFAULT and ships that
    /// back, clobbering the client's value (soundness bug #1, silent data loss).
    /// A field assigned fresh on every leaf (`always_written` — a constant, a Msg
    /// arg, or a server-computed effect result) is reproduced server-side and is
    /// left out, so the client never has to send a value it does not own (a
    /// file-loaded list, a chain result). Only meaningful when
    /// [`request_whole_model`] is false.
    pub fn request_fields(&self) -> Vec<String> {
        let mut v = self.read_fields.clone();
        for f in &self.write_fields {
            if !self.always_written.contains(f) && !v.contains(f) {
                v.push(f.clone());
            }
        }
        v.sort();
        v.dedup();
        v
    }
}

fn fmt_set(items: &[String]) -> String {
    format!("{{{}}}", items.join(", "))
}

/// The effect FAMILIES a branch's refs directly reach, as sorted+deduped kernel
/// module names (element 0 of every `server_kernels` / `client_kernels` entry:
/// `"Db"`, `"Http"`, `"Auth"`, `"System"`, `"Time"`, `"Native"`, …). Empty for a
/// pure branch. Populates [`BranchVerdict::effect_families`].
fn refs_effect_families(acc: &Refs) -> Vec<String> {
    let mut fams: Vec<String> = Vec::new();
    for (m, _f, _class) in &acc.server_kernels {
        fams.push(m.clone());
    }
    for (m, _f) in &acc.client_kernels {
        fams.push(m.clone());
    }
    fams.sort();
    fams.dedup();
    fams
}

/// What a branch does with the `Std.Session` state (#374).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionUse {
    /// It reaches `Session.get`.
    pub reads: bool,
    /// It reaches `Session.update`.
    pub writes: bool,
}

impl SessionUse {
    /// Both uses together.
    pub fn or(self, other: SessionUse) -> SessionUse {
        SessionUse {
            reads: self.reads || other.reads,
            writes: self.writes || other.writes,
        }
    }

    /// `reads`, `writes`, `reads and writes` or `none`, for the trust report.
    pub fn words(self) -> &'static str {
        match (self.reads, self.writes) {
            (true, true) => "reads and writes",
            (true, false) => "reads",
            (false, true) => "writes",
            (false, false) => "none",
        }
    }
}

/// One `update` branch's verdict.
pub struct BranchVerdict {
    pub msg: String,
    pub server: bool,
    pub reason: String,
    /// The RPC read-set / write-set — `Some` for SERVER branches (the derived
    /// RPC I/O), `None` for CLIENT branches (no round-trip, so no I/O sets).
    pub io: Option<BranchIo>,
    /// The write-set of a CLIENT branch (what the pure arm writes locally) —
    /// `Some` only where the arm was analysed (the main `case msg of` walk);
    /// `None` for SERVER branches and for a client branch whose writes are
    /// unknown. The split uses it to find the fields ONLY server branches write
    /// (their reload value comes from the SSR seed, not localStorage — K5); an
    /// unknown client write-set disables that (every field restores).
    pub client_io: Option<BranchIo>,
    /// The Msg args this branch's pattern binds, with their **types** (parallel
    /// to `io.msg_args` by name+order) — the raw material the `spa-split`
    /// generator uses to give each Msg-arg Req field a real codec. Empty for a
    /// nullary branch or a CLIENT branch. Kept off [`BranchIo`] so that type
    /// stays `Eq` (the typed `ty::Ty` is not).
    pub msg_arg_tys: Vec<ModelFieldTy>,
    /// TRANSITIVE forces-effect: this branch's `update` body — or any def it
    /// reaches — FORCES a side effect in a run position (`Task.run …` or a
    /// `let _ = <task>` auto-force). This is the phase-2 differential fuzzer's
    /// fence: a branch that forces an effect during `update` is NOT deterministic
    /// under identical stubs (it reaches a DB read / a fresh Uuid / the clock),
    /// so it is deferred to the phase-3 effect-mock harness rather than diffed.
    /// A pure-typed kernel like `System.getenvOr` (String -> String -> String,
    /// never wrapped in `Task.run`) does not set this — it is deterministic and
    /// stays checkable. Distinct from `server`: a branch can be server (reads a
    /// server kernel) yet force NOTHING at update time (it returns a `Cmd` value
    /// the runtime runs later) — that branch IS phase-2 checkable.
    pub forces_effect: bool,
    /// The effect FAMILIES this branch reaches — the kernel module names
    /// (`"Db"`, `"Http"`, `"Auth"`, `"System"`, `"Time"`, `"Native"`, …),
    /// sorted and deduped. Empty for a pure branch. This is the branch's
    /// TRANSITIVE reach: the arm's own kernels ∪ the families of every def it
    /// calls, so a branch that reaches `Db` only through a `Std.Db` wrapper
    /// (a Sky-source def, not a raw kernel) still lists `Db`. It is the
    /// structured shape `sky doc --diagram` renders per branch (the Pure /
    /// Effectful journey split, the components buckets). Diagram rendering reads
    /// it, and so does the client-crypto refusal (a server branch that reaches a
    /// client-held crypto family); the split and the fuzzer never do.
    pub effect_families: Vec<String>,
    /// What the branch does with the `Std.Session` state (#374): reads it
    /// (`Session.get`), writes it (`Session.update`), both or neither. The
    /// trust report prints it per arm.
    pub session_state: SessionUse,
    /// Where this arm sits in `update`'s `case msg of` and how its Msg pattern
    /// reads. `None` for a verdict that is not a case arm (a whole-`update`
    /// verdict). The split routes each ARM, not each constructor: see
    /// [`server_routes`].
    pub arm: Option<ArmShape>,
    /// A SERVER arm that returns a direct `( model, cmd )` tuple whose MODEL
    /// half reaches no server effect and no server-tainted value: the client can
    /// compute that model write itself, when the Msg runs, exactly as Sky.Live
    /// does, and only the command needs the round trip. The split then emits
    /// the model half in the client and an async `Spa.rpc`; otherwise the arm's
    /// own write needs the server, and its RPC holds later Msgs until it
    /// answers (`Spa.rpcHold`, runtime-go spa_rpcqueue.go). `false` for a
    /// client arm and for every shape the analysis cannot read.
    pub own_model_client: bool,
    /// How the client runs this server arm's own model write (see
    /// [`client_model_plan`]): `Ok` when it can (then `own_model_client`),
    /// `Err` with the reason it cannot, which the split reports in a build
    /// note. `Err` for a client arm too (never read there).
    pub client_model: Result<ClientModelPlan, ClientModelHold>,
}

/// What a server arm's client copy changes in the source: each command half
/// that needs the server becomes the RPC, and each helper on the path that
/// holds one becomes that helper's client copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanSpliceKind {
    /// A `( model', cmd )` leaf's command half that is not `Cmd.none`: the
    /// client sends the RPC there (`spaRpc_`).
    Rpc,
    /// The callee name of a saturated helper call on the arm's tail path whose
    /// own tail holds an [`PlanSpliceKind::Rpc`] leaf: the client calls the
    /// helper's client copy, which takes the RPC as its first argument.
    Callee(DefId),
}

/// One source edit of a [`ClientModelPlan`]: a trimmed `[start, end)` byte
/// range into the source of the module the code lives in, the text found
/// there when the plan was made (a fail-closed check for the split), and what
/// replaces it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanSplice {
    pub span: (u32, u32),
    pub text: String,
    pub kind: PlanSpliceKind,
}

/// A helper on a planned arm's path whose client copy the split emits: the
/// module that declares it, its name and its splices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HelperPlan {
    pub module: ModuleId,
    pub module_name: String,
    pub name: String,
    pub splices: Vec<PlanSplice>,
}

/// How the client runs a server arm whose own model write reads no server
/// data (see [`client_model_plan`]): the arm as written, with each splice
/// applied. The arm then runs ASYNC (`Spa.rpc`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientModelPlan {
    /// The arm body is a direct `( model, cmd )` tuple (the split's original
    /// emission, byte for byte).
    pub direct: bool,
    /// The arm body's trimmed byte range in the module that declares `update`.
    pub arm_span: (u32, u32),
    /// The arm body's splices, in source order.
    pub splices: Vec<PlanSplice>,
    /// The helpers on the path that need a client copy, each once.
    pub helpers: BTreeMap<DefId, HelperPlan>,
}

/// Why a server arm's own model write needs the server (so the arm holds
/// later Msgs while its request runs), and what change would let the client
/// compute it. The split prints both in a build note.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientModelHold {
    pub reason: String,
    pub suggestion: String,
}

impl ClientModelHold {
    fn new(reason: impl Into<String>, suggestion: impl Into<String>) -> Self {
        ClientModelHold {
            reason: reason.into(),
            suggestion: suggestion.into(),
        }
    }
}

/// One `case msg of` arm's position and pattern, for routing it (see
/// [`server_routes`]).
#[derive(Clone, Debug, Default)]
pub struct ArmShape {
    /// The arm's index in `update`'s `case msg of` (source order).
    pub index: usize,
    /// The pattern as written (`Report (Ok line)`).
    pub pat_src: String,
    /// Every argument of the Msg constructor is a plain name (`Report line`):
    /// the split can send the bound names and rebuild the Msg from them.
    pub plain_args: bool,
    /// The pattern with each constructor argument also bound to a positional
    /// name (`Report ((Ok line) as spaArg0_)`), so the arm keeps its match and
    /// also holds each whole argument to send. `None` when the pattern is not a
    /// constructor with arguments, or its source could not be read.
    pub positional_pat: Option<String>,
    /// The constructor's declared argument types, named positionally
    /// (`spaArg0_ : Result Error String`). Only for a SERVER arm; empty when a
    /// type could not be read (the split then reports the unwireable field).
    pub ctor_args: Vec<ModelFieldTy>,
}

/// The source text [`classify_case_arms`] needs beside the HIR: the module
/// source (pattern text), the typed locals, the `case` subject's type (to
/// instantiate a polymorphic Msg constructor) and the typer (constructor
/// schemes).
struct ArmCtx<'a> {
    src: &'a str,
    locals: &'a ty::BodyTypes,
    subject_ty: Option<ty::Ty>,
    typer: ty::Typer<'a>,
}

/// The wire name of a Msg constructor's `i`-th argument when the split sends
/// whole arguments ([`ArmShape::positional_pat`]).
pub fn positional_arg_name(i: usize) -> String {
    format!("spaArg{i}_")
}

fn pat_text(body: &Body, pat: PatId, src: &str) -> Option<String> {
    let (start, end) = pat_range(body, pat, src)?;
    let t = src.get(start..end)?;
    (!t.is_empty()).then(|| t.to_string())
}

fn is_trivia(k: SyntaxKind) -> bool {
    matches!(
        k,
        SyntaxKind::Whitespace
            | SyntaxKind::Newline
            | SyntaxKind::LineComment
            | SyntaxKind::BlockComment
    )
}

/// The byte range of a pattern WITHOUT the trivia its CST node carries. A
/// pattern node can own the comment lines above it (`-- the relay step (a
/// server arm)` before `Fetch (Ok url) ->`), so its raw span starts at the
/// comment. The range is cut at the first and last non-trivia token, read with
/// the Sky lexer, so a comment never changes how an arm is read (before
/// v0.27.0 a parenthesis in such a comment made the split refuse the arm).
fn pat_range(body: &Body, pat: PatId, src: &str) -> Option<(usize, usize)> {
    let span = body.pat_span(pat)?;
    let (start, end) = (span.range.0 as usize, span.range.1 as usize);
    let text = src.get(start..end)?;
    let toks: Vec<_> = syntax::lex(text)
        .into_iter()
        .filter(|t| !is_trivia(t.kind))
        .collect();
    let first = toks.first()?;
    let last = toks.last()?;
    Some((start + first.start as usize, start + last.end as usize))
}

/// The constructor of a constructor pattern as written (`Report`,
/// `Msg.Report`), read from the tokens between the pattern's start and its
/// first argument: optional opening parentheses, then a dotted `UpperIdent`
/// path. `None` for anything else.
fn ctor_head_text(src: &str, start: usize, first_arg: usize) -> Option<String> {
    let text = src.get(start..first_arg)?;
    let mut head = String::new();
    let mut toks = syntax::lex(text)
        .into_iter()
        .filter(|t| !is_trivia(t.kind))
        .peekable();
    while toks.peek().is_some_and(|t| t.kind == SyntaxKind::LParen) {
        toks.next();
    }
    let mut want_ident = true;
    for t in toks {
        let piece = &text[t.start as usize..t.end as usize];
        match t.kind {
            SyntaxKind::UpperIdent if want_ident => {
                head.push_str(piece);
                want_ident = false;
            }
            SyntaxKind::Dot if !want_ident => {
                head.push('.');
                want_ident = true;
            }
            // The first argument's own opening parenthesis.
            SyntaxKind::LParen if !want_ident => break,
            _ => return None,
        }
    }
    (!head.is_empty() && !want_ident).then_some(head)
}

/// Replace each type variable of `t` by its binding in `sub`.
fn subst_ty(t: &ty::Ty, sub: &HashMap<String, ty::Ty>) -> ty::Ty {
    // The shared substitution: it binds a record's row variable too.
    t.subst_vars(&|n: &str| sub.get(n).cloned())
}

/// The declared argument types of the constructor `ctor`, instantiated at the
/// `case` subject's type (`Msg a` at `Msg Int`).
fn ctor_arg_types(actx: &ArmCtx<'_>, ctor: &hir::CtorRef) -> Option<Vec<ty::Ty>> {
    let scheme = actx.typer.ctor_sig_by_def(ctor.def)?;
    let mut args = Vec::new();
    let mut t = scheme.ty.clone();
    loop {
        match t.into_fun() {
            Ok((a, b)) => {
                args.push(a);
                t = b;
            }
            Err(rest) => {
                t = rest;
                break;
            }
        }
    }
    if args.len() != ctor.arity as usize {
        return None;
    }
    let mut sub: HashMap<String, ty::Ty> = HashMap::new();
    if let (ty::Ty::App(_, formal), Some(ty::Ty::App(_, actual))) = (&t, &actx.subject_ty) {
        for (f, a) in formal.iter().zip(actual) {
            if let ty::Ty::Var(v) = f {
                sub.insert(v.as_str().to_string(), a.clone());
            }
        }
    }
    let args: Vec<ty::Ty> = args.iter().map(|a| subst_ty(a, &sub)).collect();
    // A variable left free is a type the wire cannot carry.
    if args.iter().any(|a| !a.free_vars().is_empty()) {
        return None;
    }
    Some(args)
}

/// One `/_rpc/<Ctor>` route of the Sky.Spa split: the SERVER arms of one Msg
/// constructor, sent as one request.
///
/// The split routes each ARM. A client arm stays in the wasm client; a server
/// arm sends the message to the backend, which runs the app's own `update` on
/// it. Sky patterns are pure, so the backend takes the same arm the client
/// took: every arm before it failed to match on the client and fails on the
/// backend too. The route's I/O is the union over the constructor's server
/// arms, as any of them can be the one that runs.
#[derive(Clone, Debug)]
pub struct ServerRoute {
    pub ctor: String,
    /// The union of the server arms' I/O. `msg_args` is the positional names
    /// when [`ServerRoute::positional`].
    pub io: BranchIo,
    /// The request's Msg-argument fields, with their types.
    pub msg_arg_tys: Vec<ModelFieldTy>,
    /// The request carries each whole constructor argument under a positional
    /// name ([`positional_arg_name`]), not the names an arm binds. Set when an
    /// arm matches inside an argument or the constructor has more than one
    /// server arm.
    pub positional: bool,
    pub effect_families: Vec<String>,
    /// The `Std.Session` state use of the route's server arms, together.
    pub session_state: SessionUse,
    pub forces_effect: bool,
    /// Every arm of the constructor, client and server, in `case` order.
    pub arms: Vec<RouteArm>,
}

/// One arm of a [`ServerRoute`]'s constructor.
#[derive(Clone, Debug)]
pub struct RouteArm {
    /// The arm's index in `update`'s `case msg of`.
    pub index: Option<usize>,
    pub server: bool,
    /// The pattern to write for this arm in a generated `case`: the positional
    /// form for a server arm of a positional route, else the source pattern.
    pub pat: String,
}

fn union_sorted(a: &[String], b: &[String]) -> Vec<String> {
    let mut v: Vec<String> = a.iter().chain(b).cloned().collect();
    v.sort();
    v.dedup();
    v
}

/// The server routes of `branches`, one per constructor with a server arm, in
/// order of the first server arm. Constructors in `skip` (server-internal Msgs,
/// which have no route) are left out. An error names an arm the split cannot
/// send (its constructor's argument types could not be read).
pub fn server_routes(
    branches: &[BranchVerdict],
    skip: &HashSet<String>,
) -> Result<Vec<ServerRoute>, String> {
    let ctor_of = |b: &BranchVerdict| -> String {
        b.msg
            .split_whitespace()
            .next()
            .unwrap_or(&b.msg)
            .to_string()
    };
    let mut order: Vec<String> = Vec::new();
    for b in branches.iter().filter(|b| b.server) {
        let c = ctor_of(b);
        if !skip.contains(&c) && !order.contains(&c) {
            order.push(c);
        }
    }
    let mut routes = Vec::new();
    for ctor in order {
        let all: Vec<&BranchVerdict> = branches.iter().filter(|b| ctor_of(b) == ctor).collect();
        let servers: Vec<&BranchVerdict> = all.iter().copied().filter(|b| b.server).collect();
        let positional = servers.len() > 1
            || servers
                .iter()
                .any(|b| b.arm.as_ref().is_some_and(|a| !a.plain_args));
        let mut io: Option<BranchIo> = None;
        for b in &servers {
            let bio =
                b.io.clone()
                    .ok_or_else(|| format!("server branch `{ctor}` has no derived RPC I/O"))?;
            io = Some(match io {
                None => bio,
                Some(acc) => BranchIo {
                    reads_whole_model: acc.reads_whole_model || bio.reads_whole_model,
                    read_fields: union_sorted(&acc.read_fields, &bio.read_fields),
                    msg_args: acc.msg_args,
                    writes_whole_model: acc.writes_whole_model || bio.writes_whole_model,
                    write_fields: union_sorted(&acc.write_fields, &bio.write_fields),
                    always_written: acc
                        .always_written
                        .iter()
                        .filter(|f| bio.always_written.contains(f))
                        .cloned()
                        .collect(),
                    fresh_response: acc.fresh_response && bio.fresh_response,
                },
            });
        }
        let mut io = io.expect("a route has a server arm");
        let mut msg_arg_tys = servers[0].msg_arg_tys.clone();
        if positional {
            let first = servers[0].arm.as_ref();
            let args = first.map(|a| a.ctor_args.clone()).unwrap_or_default();
            for b in &servers {
                let ok = b
                    .arm
                    .as_ref()
                    .is_some_and(|a| a.positional_pat.is_some() && !a.ctor_args.is_empty());
                if !ok {
                    return Err(format!(
                        "the SERVER branch `{}` of `update`: the split sends each argument of \
                         `{ctor}` whole, and could not read the argument types or the pattern \
                         of this branch. Give the arguments concrete types, or move the \
                         branch's work into a named function.\n{}",
                        b.msg,
                        crate::migration_see(crate::spa_split::SPLIT_REFUSALS)
                    ));
                }
            }
            io.msg_args = args.iter().map(|a| a.name.clone()).collect();
            msg_arg_tys = args;
        }
        let mut effect_families: Vec<String> = servers
            .iter()
            .flat_map(|b| b.effect_families.iter().cloned())
            .collect();
        effect_families.sort();
        effect_families.dedup();
        let arms = all
            .iter()
            .map(|b| {
                let a = b.arm.as_ref();
                let pat = match a {
                    Some(a) if b.server && positional => a
                        .positional_pat
                        .clone()
                        .unwrap_or_else(|| a.pat_src.clone()),
                    Some(a) => a.pat_src.clone(),
                    None => b.msg.clone(),
                };
                RouteArm {
                    index: a.map(|a| a.index),
                    server: b.server,
                    pat,
                }
            })
            .collect();
        let session_state = servers
            .iter()
            .fold(SessionUse::default(), |a, b| a.or(b.session_state));
        routes.push(ServerRoute {
            forces_effect: servers.iter().any(|b| b.forces_effect),
            ctor,
            io,
            msg_arg_tys,
            positional,
            effect_families,
            session_state,
            arms,
        });
    }
    Ok(routes)
}

/// The [`ArmShape`] of arm `index` (`server`: also read the constructor's
/// argument types).
fn arm_shape(body: &Body, index: usize, pat: PatId, actx: &ArmCtx<'_>, server: bool) -> ArmShape {
    let pat_src = pat_text(body, pat, actx.src).unwrap_or_default();
    let plain_args = msg_args_are_plain_names(body, pat);
    let mut positional_pat = None;
    let mut ctor_args = Vec::new();
    if let Pattern::Ctor { ctor, args, .. } = &body.pats[pat] {
        if !args.is_empty() {
            let texts: Option<Vec<String>> =
                args.iter().map(|a| pat_text(body, *a, actx.src)).collect();
            let start = pat_range(body, pat, actx.src).map(|r| r.0);
            let first = pat_range(body, args[0], actx.src).map(|r| r.0);
            if let (Some(texts), Some(start), Some(first)) = (texts, start, first) {
                // `(Report (Ok line))`: an arg span may start inside its own
                // parentheses, and the whole pattern may be parenthesised; the
                // head is the constructor alone, read token by token.
                if let Some(head) = ctor_head_text(actx.src, start, first) {
                    let wrapped: Vec<String> = texts
                        .iter()
                        .enumerate()
                        .map(|(i, t)| format!("({t} as {})", positional_arg_name(i)))
                        .collect();
                    positional_pat = Some(format!("{head} {}", wrapped.join(" ")));
                }
            }
            if server {
                if let Some(tys) = ctor.as_ref().and_then(|c| ctor_arg_types(actx, c)) {
                    ctor_args = tys
                        .iter()
                        .enumerate()
                        .map(|(i, t)| {
                            let mut f = field_ty_codec(t);
                            f.name = positional_arg_name(i);
                            f
                        })
                        .collect();
                }
            }
        }
    }
    ArmShape {
        index,
        pat_src,
        plain_args,
        positional_pat,
        ctor_args,
    }
}

/// A server-tainted top-level binding (excluded from the client build).
pub struct TaintedBinding {
    pub module: String,
    pub name: String,
    pub reason: String,
}

/// One Model field with its rendered Sky type name and the `Std.Codec`
/// combinator that encodes it — the raw material the `spa-split` generator uses
/// to synthesise the shared wire records (`<Msg>Req` / `<Msg>Resp`). Populated
/// for primitive field types (`Int` / `String` / `Bool` / `Float`); `codec` is
/// `None` for a field whose type the generator does not know how to encode
/// (the generator then notes it as a deferred shape rather than guessing).
#[derive(Clone, Debug)]
pub struct ModelFieldTy {
    pub name: String,
    /// The rendered type name (`Int`), tail-segment of a folded nominal name.
    /// For a non-primitive type this is a best-effort surface rendering
    /// (`List Todo`) — the authoritative shape for codec resolution is [`ty`].
    pub ty_name: String,
    /// The `Std.Codec` combinator for a primitive field (`SpaCodec_.int`, under
    /// the alias the split reserves), or `None`
    /// when the field's type is non-primitive. The `spa-split` generator resolves
    /// the non-primitive case against the project's own `Codec <T>` bindings /
    /// `Codec.list`, using [`ty`].
    pub codec: Option<String>,
    /// The field's fully-resolved type, when recoverable — the raw material the
    /// generator's codec resolver consumes (`List Todo`, a user record/union,
    /// …). `None` only when the type could not be read from the typed HIR.
    ///
    /// Shared, not owned (#350 C6b): every whole-model wire of the split
    /// carries each Model field, so an owned type here was a copy of every
    /// field type per whole-model branch (N branches × N fields).
    pub ty: Option<std::sync::Arc<ty::Ty>>,
}

/// Map a solved field type to its `(type name, codec combinator)` — the four
/// JSON primitives the generator can wire. Keys off the nominal tail so a
/// home-folded `Sky.Core.Basics.Int` still reads as `Int`.
fn field_ty_codec(t: &ty::Ty) -> ModelFieldTy {
    if let ty::Ty::App(name, args) = t {
        if args.is_empty() {
            let tail = name.as_str().rsplit('.').next().unwrap_or(name.as_str());
            let codec = match tail {
                "Int" => Some("SpaCodec_.int"),
                "String" => Some("SpaCodec_.string"),
                "Bool" => Some("SpaCodec_.bool"),
                "Float" => Some("SpaCodec_.float"),
                _ => None,
            };
            return ModelFieldTy {
                name: String::new(),
                ty_name: tail.to_string(),
                codec: codec.map(str::to_string),
                ty: Some(std::sync::Arc::new(t.clone())),
            };
        }
    }
    // Non-primitive (a `List X`, a user record/union, …). Carry the full type so
    // the generator's codec resolver can wire it against the project's codecs;
    // render a best-effort surface name for display.
    ModelFieldTy {
        name: String::new(),
        ty_name: render_ty_name(t),
        codec: None,
        ty: Some(std::sync::Arc::new(t.clone())),
    }
}

/// A best-effort surface rendering of a type for a generated `type alias` field
/// (`List Todo`, `Todo`, `Int`). Tail-normalises folded nominal names. Falls
/// back to `any` for shapes the generator cannot spell as a field type.
fn render_ty_name(t: &ty::Ty) -> String {
    match t {
        ty::Ty::App(name, args) => {
            let tail = name.as_str().rsplit('.').next().unwrap_or(name.as_str());
            if args.is_empty() {
                tail.to_string()
            } else {
                let inner: Vec<String> = args.iter().map(render_ty_name).collect();
                format!("{} {}", tail, inner.join(" "))
            }
        }
        _ => "any".to_string(),
    }
}

/// The Model's fields — name + type + codec — recovered from the `update`
/// result type `( Model, Cmd msg )`. Empty when the shape is not the TEA tuple.
/// The one wire field that carries a model which is NOT a record (a `String`,
/// a union, a `List`, …). The split's wire contract is per model field; a
/// non-record model is carried whole under this name (`{ spaModel_ = model }`),
/// and every server branch reads and writes it whole. Before v0.27.0 such a
/// model reached the generated backend as an empty record (`[macHandler] type
/// mismatch: String vs record`).
pub const BOXED_MODEL_FIELD: &str = "spaModel_";

/// The boxed-model pseudo field when `update`'s model type is not a record.
fn boxed_model_field(result: &Option<ty::Ty>) -> Option<ModelFieldTy> {
    let Some(ty::Ty::Tuple(xs)) = result else {
        return None;
    };
    if xs.len() != 2 {
        return None;
    }
    match &xs[0] {
        ty::Ty::Record(..) | ty::Ty::Var(_) => None,
        t => {
            let mut f = field_ty_codec(t);
            f.name = BOXED_MODEL_FIELD.to_string();
            Some(f)
        }
    }
}

/// A server branch of a boxed (non-record) model reads and writes the model
/// whole, through [`BOXED_MODEL_FIELD`].
fn box_branch_io(io: &mut BranchIo) {
    io.reads_whole_model = false;
    io.read_fields = vec![BOXED_MODEL_FIELD.to_string()];
    io.writes_whole_model = false;
    io.write_fields = vec![BOXED_MODEL_FIELD.to_string()];
    io.always_written = Vec::new();
    io.fresh_response = false;
}

fn model_fields_typed(result: &Option<ty::Ty>) -> Vec<ModelFieldTy> {
    if let Some(ty::Ty::Tuple(xs)) = result {
        if xs.len() == 2 {
            if let ty::Ty::Record(fields, _) = &xs[0] {
                let mut out: Vec<ModelFieldTy> = fields
                    .iter()
                    .map(|(n, t)| {
                        let mut f = field_ty_codec(t);
                        f.name = n.as_str().to_string();
                        f
                    })
                    .collect();
                out.sort_by(|a, b| a.name.cmp(&b.name));
                return out;
            }
        }
    }
    Vec::new()
}

/// The full partition report for one project.
pub struct SpaPartitionReport {
    pub project: String,
    pub entry_module: String,
    pub update_name: Option<String>,
    /// The name of the module that DECLARES `update` (`"Update"`, `"Main"`, …),
    /// resolved cross-module via the `Spa.config` graph — the raw material the
    /// `spa-split` generator needs to regenerate the partitioned `update` in its
    /// OWN module copy when `update` is factored into a sibling (GAP-1), rather
    /// than assuming it lives in the entry. `None` when `update` was not resolved
    /// to a named def (a lambda / partial-application shape).
    pub update_module_name: Option<String>,
    /// Present when per-branch analysis was possible.
    pub branches: Vec<BranchVerdict>,
    /// Set when the `update` body is not a resolvable `case msg of` (a lambda /
    /// partial-app / delegating shape) — the whole-update verdict, no per-branch.
    pub whole_update: Option<BranchVerdict>,
    pub tainted: Vec<TaintedBinding>,
    /// The Model's fields with their types + codecs (for the `spa-split`
    /// generator's shared wire records). Empty when the Model shape could not
    /// be recovered from `update`'s result type.
    pub model_fields: Vec<ModelFieldTy>,
    /// The app reaches `Sub.subscribeTopic` (a server→client PUSH consumer) —
    /// the `spa-split` generator mounts the SSE push endpoint when set.
    pub subscribes_topics: bool,
    /// The app reaches `Cmd.publish` / `Cmd.publishNoEcho` (a server→client
    /// PUSH producer) — the generator wires publish-interpreting RPC handlers +
    /// the broker when set. Either flag turns on the auto-split's push mode.
    pub publishes: bool,
    /// Non-fatal notes (why a branch was conservatively marked server, etc.).
    pub notes: Vec<String>,
    /// G5 refusal input: the server reads embedded in `init`'s returned MODEL
    /// (the first `( model, cmd )` element — NOT the command), each named
    /// `Module.name (origin)`. The wasm client cannot reproduce these values, so
    /// the `spa-split` generator REFUSES to emit when this is non-empty. Empty
    /// for the supported pattern (a server read deferred to `init`'s COMMAND).
    pub init_model_server_reads: Vec<String>,
    /// SERVER-INTERNAL Msgs (server-internal effect chaining). A Msg dispatched
    /// ONLY from a server arm's `Cmd.perform`/`Cmd.batch` toMsg — never a view
    /// event, a client arm, a subscription, nor its own wire branch. It has no
    /// `/_rpc/<Msg>` route, no `Applied<Msg>` variant, and its client `update`
    /// arm is DROPPED (the whole chain settles server-side in the triggering
    /// branch's RPC). Sorted + deduped.
    pub server_internal: Vec<String>,
    /// The SERVER branch ctor names whose RPC handler settles a `Cmd.perform`
    /// chain server-side (binds the returned command + runs
    /// `Spa_settleServerChain`), rather than discarding it. Their write/read
    /// sets already carry the UNION over every server-internal continuation arm.
    pub chaining_branches: Vec<String>,
    /// PATTERN-2 client-result performs (docs/skyspa/auto-split.md). Each
    /// `(root, result_msg)`: a SERVER branch `root` whose command (directly or
    /// through a guard/HOF wrapper) is a single `Cmd.perform serverTask result_msg` with a
    /// server task and a CLIENT-pure `result_msg`. The `root` RPC runs the task
    /// and returns its RESULT; the frontend `Applied<root>` dispatches
    /// `result_msg result` client-side. `result_msg` stays a client arm.
    pub client_result: Vec<(String, String)>,
    /// G5 fail-closed warnings — a server branch returns a `Cmd.perform` the
    /// analysis refused to chain (a client `Std.Native` effect, an ambiguous
    /// continuation, or an opaque command). The follow-up runs nowhere; surfaced
    /// prominently by the `spa-split` CLI.
    pub server_chain_warnings: Vec<String>,
    /// SPA-3 follow-up branches: a SERVER branch whose returned command holds
    /// `Cmd.perform` leaves the analysis did not settle server-side (not a
    /// chaining root, not a client-result root). Its RPC runs every server
    /// perform leaf, returns the resulting follow-up Msgs, and the client
    /// dispatches them; a `Std.Native` leaf (`native`) runs in the client.
    pub follow_up: Vec<FollowUpBranch>,
    /// What the SSR settle can write, the raw material of the reload rule (R2):
    /// on a full load the client keeps the SSR seed only for the fields the
    /// server settled for THIS page, and restores every other field.
    pub settle: SettleFacts,
    /// The app opted in to client-held crypto (`Spa.withClientCrypto` /
    /// `App.withClientCrypto`, [`detect_client_crypto`]). The split reads it to
    /// refuse every flow that would move a device-held key to the server.
    pub client_crypto: bool,
    /// The app's `Std.Session` state (`App.withSessionState st`), when it
    /// declares one (#374). The split then scopes each server handler to the
    /// request's session and refuses the state type on every wire.
    pub session_state: Option<SessionStateDecl>,
    /// The model fields the CLIENT reads (the configured `view`, `head`,
    /// `document`, `subscriptions` and every client arm) and writes (every
    /// client arm). `None` when any of them uses the model opaquely. Feeds
    /// the server-only field warning of the trust gate (#374).
    pub client_model_use: Option<ClientModelUse>,
    /// v0.33.0 P0: the provenance facts the trust report classifies input
    /// classes from (design v2).
    pub provenance: Provenance,
    /// v0.33.0 P2: the client arms this analysis ran on the server
    /// (promoted), each with the server-read field it computes.
    pub promoted: BTreeMap<String, String>,
}

/// The model fields client code reads and writes (see
/// [`SpaPartitionReport::client_model_use`]).
#[derive(Clone, Debug, Default)]
pub struct ClientModelUse {
    pub reads: BTreeSet<String>,
    pub writes: BTreeSet<String>,
}

/// The session state an app declares with `App.withSessionState st` (#374).
#[derive(Clone, Debug)]
pub struct SessionStateDecl {
    /// `s` of `Session.State s`, as the typer solved it.
    pub ty: ty::Ty,
    /// The type as the program names it (`Basket`), for the trust report.
    pub type_name: String,
}

/// The static facts the reload rule (R2) is built from. A `None` list means
/// "could not be read": the split then claims nothing for that command, and
/// the client falls back to running it (never a stale value painted as fresh).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SettleFacts {
    /// Per `update` head constructor: the Msg constructors its returned command
    /// dispatches (every `Cmd.perform _ Ctor` leaf, through helpers, `let`
    /// names and batches). `None` when a leaf cannot be read.
    pub continuations: BTreeMap<String, Option<Vec<String>>>,
    /// The Msg constructors `init`'s command dispatches.
    pub init_continuations: Option<Vec<String>>,
    /// The Msg constructors the `onNavigate` hook can build (the Msgs the SSR
    /// dispatches for a page). `None` when the app has no hook or it cannot be
    /// read.
    pub nav_ctors: Option<Vec<String>>,
    /// The `withRequest` hook: the model fields it writes (`None` = unknown,
    /// or it rebuilds the model) and the Msgs its command dispatches.
    pub request_writes: Option<Vec<String>>,
    pub request_continuations: Option<Vec<String>>,
    /// Whether the app declares a `withRequest` hook at all.
    pub has_request_hook: bool,
    /// The `update` head constructors whose every arm returns `Cmd.none` on
    /// every command leaf (no perform, no publish, no navigation). The
    /// hold-free table ([`hold_free_pairs`]) lets only such a Msg run during a
    /// hold: a Msg with a command would start its effect ahead of the hold.
    pub quiet: BTreeSet<String>,
    /// The model fields `subscriptions` reads, `None` when it cannot be read
    /// (an inline lambda, an opaque use of the model). [`hold_free_pairs`]
    /// needs it: a Msg that runs during a hold must not change which
    /// subscriptions are live in a way Sky.Live never shows.
    pub subscriptions_reads: Option<BTreeSet<String>>,
}

/// One SPA-3 follow-up branch (see [`SpaPartitionReport::follow_up`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FollowUpBranch {
    /// The server branch's Msg constructor.
    pub branch: String,
    /// The follow-up Msg constructors its perform leaves can produce, when every
    /// leaf's `toMsg` resolves to a constructor; `None` when any cannot be read
    /// (the wire then covers every Msg constructor).
    pub ctors: Option<Vec<String>>,
    /// A perform leaf reaches a `Std.Native` client effect.
    pub native: bool,
}

impl SpaPartitionReport {
    /// Plain-text rendering for the CLI.
    pub fn render(&self) -> String {
        let mut o = String::new();
        o.push_str(&format!("Sky.Spa partition report — {}\n", self.project));
        o.push_str(&format!("entry module: {}\n", self.entry_module));
        match (&self.update_name, self.whole_update.is_some()) {
            (Some(u), false) => o.push_str(&format!(
                "update: {u}  ({} branch(es))\n\n",
                self.branches.len()
            )),
            (Some(u), true) => o.push_str(&format!("update: {u}  (per-branch unavailable)\n\n")),
            (None, _) => o.push_str("update: <not found>\n\n"),
        }

        if let Some(w) = &self.whole_update {
            o.push_str("Whole-update classification (no resolvable `case msg of`):\n");
            let tag = if w.server { "SERVER" } else { "CLIENT" };
            o.push_str(&format!("  {tag}  {}  — {}\n\n", w.msg, w.reason));
        } else if !self.branches.is_empty() {
            o.push_str("Per-branch classification:\n");
            let w = self
                .branches
                .iter()
                .map(|b| b.msg.len())
                .max()
                .unwrap_or(0)
                .max(4);
            for b in &self.branches {
                let tag = if b.server { "SERVER" } else { "CLIENT" };
                match &b.io {
                    // SERVER branch: lead with the derived RPC I/O, reason below.
                    Some(io) => {
                        o.push_str(&format!(
                            "  {tag}  {:<width$}  in: {:<24}  out: {}\n",
                            b.msg,
                            io.render_in(),
                            io.render_out(),
                            width = w
                        ));
                        o.push_str(&format!(
                            "          {:<width$}  {}\n",
                            "",
                            b.reason,
                            width = w
                        ));
                    }
                    None => o.push_str(&format!(
                        "  {tag}  {:<width$}  {}\n",
                        b.msg,
                        b.reason,
                        width = w
                    )),
                }
            }
            o.push('\n');
        }

        o.push_str("Server-tainted top-level bindings:\n");
        if self.tainted.is_empty() {
            o.push_str("  (none)\n");
        } else {
            let w = self
                .tainted
                .iter()
                .map(|t| t.name.len())
                .max()
                .unwrap_or(0)
                .max(4);
            for t in &self.tainted {
                o.push_str(&format!("  {:<width$}  {}\n", t.name, t.reason, width = w));
            }
        }
        o.push('\n');

        let (s, c) =
            self.branches.iter().fold(
                (0, 0),
                |(s, c), b| if b.server { (s + 1, c) } else { (s, c + 1) },
            );
        if self.whole_update.is_none() {
            o.push_str(&format!(
                "Summary: {s} SERVER, {c} CLIENT branch(es); {} tainted binding(s).\n",
                self.tainted.len()
            ));
        }

        if !self.notes.is_empty() {
            o.push_str("\nNotes:\n");
            for n in &self.notes {
                o.push_str(&format!("  - {n}\n"));
            }
        }
        o
    }
}

// ---------------------------------------------------------------------------
// Analysis entry point.
// ---------------------------------------------------------------------------

/// Analyse a single Sky.Spa project and return its partition report. Read-only:
/// loads the same source db the build driver assembles (stdlib + `.skydeps` +
/// project `src/`), resolves + type-checks, then walks the typed HIR. Never
/// writes, lowers, or emits.
pub fn analyze(
    repo_root: &Path,
    project_dir: &Path,
    entry_module: Option<&str>,
) -> Result<SpaPartitionReport, String> {
    let (db, entry, check_ids) =
        crate::build::load_source_db(repo_root, project_dir, entry_module)?;
    let project = project_dir
        .strip_prefix(repo_root)
        .unwrap_or(project_dir)
        .to_string_lossy()
        .to_string();
    analyze_loaded(&db, entry, &check_ids, project)
}

/// The analysis over an already-loaded source db. `analyze` is the thin wrapper
/// that assembles the db from a project dir; the `spa-split` generator calls
/// this directly so it can reuse the SAME db for its CST slicing + type reads.
pub fn analyze_loaded(
    db: &skydb::SkyDatabase,
    entry: ModuleId,
    check_ids: &[ModuleId],
    project: String,
) -> Result<SpaPartitionReport, String> {
    analyze_loaded_keeping(db, entry, check_ids, project, &BTreeSet::new())
}

/// [`analyze_loaded`], with `keep_on_server`: the continuation Msgs whose CLIENT
/// arm may still settle inside a server chain (§18). A continuation whose arm
/// is client runs in the client when its task's result arrives (the
/// client-result / follow-up paths), so its argument crosses the wire. The
/// `spa-split` generator names here the ones whose argument has no wire codec,
/// and they settle on the server as before, in a hold RPC.
pub fn analyze_loaded_keeping(
    db: &skydb::SkyDatabase,
    entry: ModuleId,
    check_ids: &[ModuleId],
    project: String,
    keep_on_server: &BTreeSet<String>,
) -> Result<SpaPartitionReport, String> {
    let checked = check_program(db, check_ids);
    analyze_checked(db, entry, check_ids, project, keep_on_server, &checked)
}

/// The type check [`analyze_loaded_keeping`] gates on: `ty::check_modules` over
/// `check_ids`, counted in the `SKY_TIMINGS` front-end note.
pub fn check_program(db: &skydb::SkyDatabase, check_ids: &[ModuleId]) -> ty::CheckOutput {
    crate::timings::count_type_check();
    ty::check_modules(db, check_ids)
}

/// [`analyze_loaded_keeping`] over a check already run. `checked` MUST be
/// `check_program(db, check_ids)` for this same `db` and this same
/// `check_ids` (the db is never written between the two, so the value is the
/// one a second check would compute). The `spa-split` generator analyses a
/// program twice when a continuation must stay on the server, and the build
/// has checked it once already; both reuse that one check.
pub fn analyze_checked(
    db: &skydb::SkyDatabase,
    entry: ModuleId,
    check_ids: &[ModuleId],
    project: String,
    keep_on_server: &BTreeSet<String>,
    checked: &ty::CheckOutput,
) -> Result<SpaPartitionReport, String> {
    analyze_checked_promoting(
        db,
        entry,
        check_ids,
        project,
        keep_on_server,
        checked,
        &BTreeMap::new(),
    )
}

/// [`analyze_checked`] with the client arms the trust classes promote
/// (v0.33.0 P2, `promoted`: Msg constructor to the server-read field the arm
/// computes). Each promoted arm is a server arm that holds later Msgs.
pub fn analyze_checked_promoting(
    db: &skydb::SkyDatabase,
    entry: ModuleId,
    check_ids: &[ModuleId],
    project: String,
    keep_on_server: &BTreeSet<String>,
    checked: &ty::CheckOutput,
    promoted: &BTreeMap<String, String>,
) -> Result<SpaPartitionReport, String> {
    let check_ids = check_ids.to_vec();
    let entry_module_name = db.module_name(entry).to_string();

    // Type-check first — the report is only meaningful for a program that
    // `sky check`s clean (mirrors the build's accept/reject gate). When it does
    // NOT check, re-render the ACTUAL diagnostics with file:line + caret (BUG-3)
    // — a bare `1 type error(s)` count discarded exactly the information a user
    // needs, and on the `--target web:app` path the failing entry is a
    // SYNTHESISED file they never wrote, so the count alone is undiagnosable.
    if checked.type_errors > 0 || checked.name_errors > 0 {
        let sources = SpaSources::from_db(db, &check_ids);
        // Surface the error/exhaustiveness diagnostics (the `E1…`/`E2…`/`E3001`
        // classes the build's accept/reject gate keys on), rendered Elm-style.
        let ds: Vec<String> = checked
            .diagnostics
            .iter()
            .filter(|d| crate::build::is_build_rejection(d))
            .map(|d| crate::build::as_build_error(d).render_cli(&sources))
            .collect();
        let rendered = if ds.is_empty() {
            String::new()
        } else {
            format!("\n\n{}", ds.join("\n"))
        };
        return Err(format!(
            "project does not type-check ({} type error(s), {} name error(s)):{}",
            checked.type_errors, checked.name_errors, rendered
        ));
    }

    // Identify the app's config builder (Std.Spa.config OR Std.App.app/web), then
    // the `update` it was given. Accepting the Std.App builders lets the analysis
    // read an App.app/App.web app directly (the differential fuzzer path), not
    // only a direct Sky.Spa entry.
    let config_defs = app_config_defs(db);
    if config_defs.is_empty() {
        return Err(
            "not a Sky.Spa / Std.App project: neither Std.Spa.config nor Std.App.app/web is available".to_string(),
        );
    }

    let mut notes: Vec<String> = Vec::new();
    let update_field = find_config_update_field(db, &check_ids, entry, &config_defs);

    // Build the reachability + taint graph over every def reachable from the
    // app modules (pulls in only the stdlib defs actually referenced).
    // The client-crypto opt-in is read from the typed program itself, so every
    // caller of the analysis (the split, the fuzzer, `sky doc --diagram`) sees
    // the same policy.
    let client_crypto = detect_client_crypto(db, entry, &check_ids);
    let mut graph = build_graph(db, &check_ids, client_crypto);
    graph.promoted = promoted.clone();
    if let Some(err) = spa_unsupported_module(db, &graph) {
        return Err(err);
    }

    // ---- server-tainted top-level bindings (app modules only) ----
    // The structural TEA entry points the app is CONFIGURED with (its `update`,
    // `init`, `subscriptions`) and the entry's `main` are server only by
    // virtue of *containing* a server branch, and are not standalone helpers
    // that leak to the client build. They are skipped by DefId, never by bare
    // name: a sibling module's own `update` that the app does not configure is
    // an ordinary binding, tainted by the normal rule, so the client copy of its
    // module drops it together with the server helpers it reaches.
    //
    // The configured `view` is NOT skipped. A view has no server branch to
    // split out: one that reaches a server effect cannot run in the wasm
    // client at all. It must stay tainted so the client entry drops it and
    // `enforce_client_builder_invariant` refuses the build with its
    // diagnostic (for a `Std.App` app the configured view is the generated
    // `spaView_` wrapper; skipping it left `spaView_` in the client calling a
    // dropped `View.view`, `[E1001]` in generated code).
    let mut entry_points: HashSet<DefId> = HashSet::new();
    if let UpdateField::Def(d) = &update_field {
        entry_points.insert(*d);
    }
    for field in ["init", "subscriptions"] {
        if let Some(d) = find_config_field_def(db, &check_ids, entry, field) {
            entry_points.insert(d);
        }
    }
    if let Some(d) = def_by_name(db, entry, "main") {
        entry_points.insert(d);
    }
    let mut tainted: Vec<TaintedBinding> = Vec::new();
    for mid in &check_ids {
        let resolved = db.resolve(*mid);
        let mname = db.module_name(*mid).to_string();
        for td in &resolved.top_defs {
            if graph.server.contains(&td.def) {
                // The interesting members here are effectful-origin CAFs (a
                // `Task.run` binding, an env read) and server helper fns.
                let n = td.name.as_str();
                if entry_points.contains(&td.def) {
                    continue;
                }
                tainted.push(TaintedBinding {
                    module: mname.clone(),
                    name: n.to_string(),
                    reason: graph.reason_for(db, td.def),
                });
            }
        }
    }
    tainted.sort_by(|a, b| {
        (a.module.clone(), a.name.clone()).cmp(&(b.module.clone(), b.name.clone()))
    });
    tainted.dedup_by(|a, b| a.module == b.module && a.name == b.name);

    // ---- per-branch classification ----
    let mut branches: Vec<BranchVerdict> = Vec::new();
    let mut whole_update: Option<BranchVerdict> = None;
    let mut update_name: Option<String> = None;
    let mut update_module_name: Option<String> = None;
    let mut model_fields: Vec<ModelFieldTy> = Vec::new();
    let mut server_internal: Vec<String> = Vec::new();
    let mut internal_ctors: HashSet<DefId> = HashSet::new();
    let mut chaining_branches: Vec<String> = Vec::new();
    let mut client_result: Vec<(String, String)> = Vec::new();
    let mut server_chain_warnings: Vec<String> = Vec::new();
    let mut follow_up: Vec<FollowUpBranch> = Vec::new();
    let mut msg_continuations: BTreeMap<String, Option<Vec<String>>> = BTreeMap::new();
    let mut quiet_heads: BTreeSet<String> = BTreeSet::new();
    let mut subscriptions_reads: Option<BTreeSet<String>> = None;
    let mut provenance = Provenance::default();

    match update_field {
        UpdateField::Def(update_def) => {
            let loc = db.def_loc(update_def);
            let (umod, uname) = loc
                .map(|l| (l.module, l.name.as_str().to_string()))
                .unwrap_or((entry, "update".to_string()));
            update_name = Some(format!("{}.{}", db.module_name(umod), uname));
            update_module_name = Some(db.module_name(umod).to_string());
            if let Some(body) = db.elaborated_body_of(umod, update_def) {
                let body: &Body = &body;
                // Recover the Model field list + types from `update`'s result
                // type — the raw material for the generator's wire records.
                let types = ty::Typer::new(db).body_types(umod, update_def, body);
                let result = types.result();
                model_fields = model_fields_typed(&result);
                let boxed = boxed_model_field(&result);
                if let Some(f) = &boxed {
                    model_fields = vec![f.clone()];
                }
                classify_update_body(
                    db,
                    &graph,
                    umod,
                    update_def,
                    body,
                    &mut branches,
                    &mut whole_update,
                    &mut notes,
                );
                // Server-internal effect chaining (Phase 1 + Phase 2). Resolve
                // `view`/`subscriptions` for the client-construction scan, then
                // classify the server-internal Msgs + widen the chaining
                // branches' RPC I/O to the union over their continuation arms.
                let view_def = find_config_field_def(db, &check_ids, entry, "view");
                let subs_def = find_config_field_def(db, &check_ids, entry, "subscriptions");
                let extra_client = client_hook_ctors(db, &check_ids, entry);
                let chaining = compute_server_chaining(
                    db,
                    &graph,
                    umod,
                    body,
                    view_def,
                    subs_def,
                    &extra_client,
                    keep_on_server,
                    &mut branches,
                );
                server_internal = chaining.server_internal;
                internal_ctors = server_internal_ctor_defs(body, &server_internal);
                chaining_branches = chaining.chaining_branches;
                client_result = chaining.client_result;
                server_chain_warnings = chaining.warnings;
                follow_up = chaining.follow_up;
                msg_continuations = chaining.continuations;
                quiet_heads = chaining.quiet;
                subscriptions_reads = subs_def.and_then(|d| helper_readset(db, d, 0, 0));
                let case_expr = body.root.and_then(|r| {
                    find_top_case(body, r, &mut Refs::default(), &CollectCtx::default())
                });
                let src = db.module_parse(umod).syntax().text().to_string();
                provenance = provenance::compute(
                    db, body, &src, case_expr, &branches, view_def, subs_def, &check_ids,
                );
                if boxed.is_some() {
                    for b in branches.iter_mut() {
                        if let Some(io) = b.io.as_mut() {
                            box_branch_io(io);
                        }
                        if let Some(io) = b.client_io.as_mut() {
                            box_branch_io(io);
                        }
                    }
                }
            } else {
                return Err("update def has no body".into());
            }
        }
        UpdateField::Lambda(umod, body, root) => {
            update_name = Some(format!("{}.<lambda update>", db.module_name(umod)));
            update_module_name = Some(db.module_name(umod).to_string());
            // A lambda update: analyse its body as one unit (no stable Msg
            // pattern names unless it is itself a `case`).
            classify_lambda_update(
                db,
                &graph,
                umod,
                &body,
                root,
                &mut branches,
                &mut whole_update,
            );
            notes.push(
                "update is an inline lambda; per-branch names taken from its `case` if present."
                    .into(),
            );
        }
        UpdateField::Unavailable(why) => {
            notes.push(format!("branch analysis unavailable: {why}"));
        }
    }

    // A top-level def that builds a server-internal Msg is server-only code,
    // even when it reaches no server effect itself (its task is a parameter).
    // The client Msg union has no such constructor, so the client copy of its
    // module must drop it, and every def that calls it, like any tainted def.
    taint_server_internal_builders(
        db,
        &graph,
        &check_ids,
        entry,
        &entry_points,
        &internal_ctors,
        &mut tainted,
    )?;

    // The rule, stated on every report so the model is never a mystery:
    // pure → client, ANY effect → server. Secure by default — an effectful
    // value/function (DB, files, auth, secrets, env, Http, time, random) never
    // reaches client code, so the client is 100% pure UI.
    if !branches.is_empty() {
        notes.push(
            "Rule: pure -> client, any effect -> server. The client is 100% pure UI; effectful values/functions (Db/File/Auth/System/Http/Time/Random/…) never reach it — secure by default."
                .to_string(),
        );
    }

    // Fail-closed defense-in-depth: if the compiler knows a kernel pseudo-module
    // the auto-split classification lists have not caught up to, say so loudly.
    // `classify_kernel` already treats such a family as SERVER (conservative), so
    // the report stays sound; this note names it so the omission gets fixed.
    let gaps = unclassified_kernel_families();
    if !gaps.is_empty() {
        notes.push(format!(
            "FAIL-CLOSED: kernel module(s) {} are not classified for the Sky.Spa auto-split (neither EFFECT nor KNOWN_PURE in spa_partition); treated conservatively as SERVER. Add each to EFFECT (server) or KNOWN_PURE (client) in spa_partition::classify_kernel.",
            gaps.join(", ")
        ));
    }

    // Server→client PUSH detection (docs/skyspa/auto-split.md §16). The generator
    // turns on push mode (broker + publish-interpreting handlers + the SSE
    // endpoint) when the app produces or consumes topic broadcasts.
    let subscribes_topics = app_reaches_kernel(db, &graph, &["Sub_subscribeTopic"]);
    let publishes = app_reaches_kernel(db, &graph, &["Cmd_publish", "Cmd_publishNoEcho"]);

    // G5: `init`'s returned MODEL embedding a server read (Db/File/…) is
    // unreproducible in the wasm client — the generator refuses on it.
    let init_model_server_reads = init_model_server_reads(db, &graph, &check_ids, entry);
    if !init_model_server_reads.is_empty() {
        notes.push(format!(
            "`init`'s returned model embeds server read(s) [{}] the wasm client cannot reproduce; the auto-split refuses. Defer the read to `init`'s command and fold it in via a `Got<Field>` update arm.",
            init_model_server_reads.join(", ")
        ));
    }

    let crypto_refusals = client_crypto_refusals(
        db,
        &graph,
        &check_ids,
        entry,
        &branches,
        whole_update.as_ref(),
    );
    if !crypto_refusals.is_empty() {
        return Err(crypto_refusals.join("\n\n"));
    }
    let session_state = detect_session_state(db, entry, &check_ids);
    let client_model_use = client_model_use(
        db,
        &check_ids,
        entry,
        &branches,
        subscriptions_reads.as_ref(),
    );
    let state_refusals = session_state_client_refusals(db, &graph, &check_ids, entry);
    if !state_refusals.is_empty() {
        return Err(state_refusals.join("\n\n"));
    }

    Ok(SpaPartitionReport {
        project,
        entry_module: entry_module_name,
        update_name,
        update_module_name,
        branches,
        whole_update,
        tainted,
        model_fields,
        subscribes_topics,
        publishes,
        notes,
        init_model_server_reads,
        server_internal,
        chaining_branches,
        client_result,
        server_chain_warnings,
        follow_up,
        settle: SettleFacts {
            continuations: msg_continuations,
            quiet: quiet_heads,
            subscriptions_reads,
            ..settle_hook_facts(db, &check_ids, entry)
        },
        client_crypto,
        session_state,
        client_model_use,
        provenance,
        promoted: graph.promoted.clone(),
    })
}

/// The model fields client code reads and writes, or `None` when a part of
/// it uses the model opaquely (or cannot be read).
fn client_model_use(
    db: &skydb::SkyDatabase,
    check_ids: &[ModuleId],
    entry: ModuleId,
    branches: &[BranchVerdict],
    subscriptions_reads: Option<&BTreeSet<String>>,
) -> Option<ClientModelUse> {
    let mut out = ClientModelUse::default();
    let view = find_config_field_def(db, check_ids, entry, "view")?;
    out.reads.extend(helper_readset(db, view, 0, 0)?);
    for name in ["spaHead_", "spaDocument_"] {
        if let Some(d) = def_by_name(db, entry, name) {
            out.reads.extend(helper_readset(db, d, 0, 0)?);
        }
    }
    if find_config_field_def(db, check_ids, entry, "subscriptions").is_some() {
        out.reads.extend(subscriptions_reads?.iter().cloned());
    }
    for b in branches.iter().filter(|b| !b.server) {
        let io = b.client_io.as_ref()?;
        if io.reads_whole_model || io.writes_whole_model {
            return None;
        }
        out.reads.extend(io.read_fields.iter().cloned());
        out.writes.extend(io.write_fields.iter().cloned());
    }
    Some(out)
}

/// The project defs reachable from the entry's `main` (through project defs
/// only), with the first one whose body names a marker def. Dead code and
/// dependencies do not count, as for [`detect_client_crypto`]. The Std.App
/// synthesis of a client build carries the app's server builders in the
/// `spaServerConfig_` boot task, which the backend's `main` runs: it is a
/// root too.
fn reachable_marker_user(
    db: &dyn TyDb,
    entry: ModuleId,
    check_ids: &[ModuleId],
    markers: &HashSet<DefId>,
) -> Option<(DefId, DefId)> {
    let project: HashSet<ModuleId> = check_ids.iter().copied().collect();
    let mut seen: HashSet<DefId> = HashSet::new();
    let mut work: Vec<DefId> = ["main", "spaServerConfig_"]
        .iter()
        .filter_map(|n| def_by_name(db, entry, n))
        .collect();
    while let Some(d) = work.pop() {
        if !seen.insert(d) {
            continue;
        }
        let Some(loc) = db.def_loc(d) else {
            continue;
        };
        if !project.contains(&loc.module) {
            continue;
        }
        for c in body_def_callees(db, loc.module, d) {
            if markers.contains(&c) {
                return Some((d, c));
            }
            work.push(c);
        }
    }
    None
}

/// The app's session state (#374): `Some` when a `withSessionState` builder
/// of `Std.App` or `Std.Live` (matched by `DefId`) is reachable from the
/// entry's `main` through the project's own defs. The type is read from the
/// builder's solved type at that use (`Session.State s -> …`).
pub fn detect_session_state(
    db: &dyn TyDb,
    entry: ModuleId,
    check_ids: &[ModuleId],
) -> Option<SessionStateDecl> {
    let mut markers: HashSet<DefId> = HashSet::new();
    for m in ["Std.App", "Std.Live"] {
        if let Some(mid) = db.module_by_name(m) {
            if let Some(d) = def_by_name(db, mid, "withSessionState") {
                markers.insert(d);
            }
        }
    }
    if markers.is_empty() {
        return None;
    }
    let (user, marker) = reachable_marker_user(db, entry, check_ids, &markers)?;
    let loc = db.def_loc(user)?;
    let body = db.elaborated_body_of(loc.module, user)?;
    let body: &Body = &body;
    let types = ty::Typer::new(db).body_types(loc.module, user, body);
    let mut found: Option<ty::Ty> = None;
    let mut handle: Option<DefId> = None;
    for (eid, e) in body.exprs.iter() {
        match e {
            Expr::Var(Res::Def(d)) if *d == marker && found.is_none() => {
                if let Some(ty::Ty::Fun(a, _)) = &types.expr(eid) {
                    if let ty::Ty::App(_, args) = &**a {
                        found = args.first().cloned();
                    }
                }
            }
            Expr::Call(f, args) if matches!(&body.exprs[*f], Expr::Var(Res::Def(d)) if *d == marker) => {
                if let Some(Expr::Var(Res::Def(h))) = args.first().map(|a| &body.exprs[*a]) {
                    handle = Some(*h);
                }
            }
            _ => {}
        }
    }
    let ty = found.unwrap_or(ty::Ty::Error);
    let type_name = handle
        .and_then(|h| annotated_state_name(db, h))
        .unwrap_or_else(|| ty.render_pretty());
    Some(SessionStateDecl { ty, type_name })
}

/// `Basket` from the annotation `basket : Session.State Basket` of the
/// top-level handle `h`, as written.
fn annotated_state_name(db: &dyn TyDb, h: DefId) -> Option<String> {
    let loc = db.def_loc(h)?;
    let src = db.module_parse(loc.module).syntax().text().to_string();
    let head = format!("{} :", loc.name.as_str());
    let line = src.lines().find(|l| l.starts_with(&head))?;
    let t = line[head.len()..].trim();
    let rest = t
        .strip_prefix("Session.State ")
        .or_else(|| t.strip_prefix("Std.Session.State "))
        .or_else(|| t.strip_prefix("State "))?;
    Some(rest.trim().to_string())
}

/// `src/Foo/Bar.sky:12` for a top-level def, for refusals that name a place.
/// The entry of a `Std.App` client build is the synthesised copy of the
/// app's entry (it adds import lines, so its line numbers are not the
/// user's): there the place is the file and the definition's name.
fn def_place(db: &dyn TyDb, d: DefId) -> String {
    let Some(loc) = db.def_loc(d) else {
        return "the app".to_string();
    };
    let path = format!("src/{}.sky", db.module_name(loc.module).replace('.', "/"));
    if def_by_name(db, loc.module, "spaView_").is_some() {
        return format!("{path}, the definition `{}`", loc.name.as_str());
    }
    let resolved = db.resolve(loc.module);
    let line = resolved
        .def_spans
        .iter()
        .find(|(x, _)| *x == d)
        .map(|(_, sp)| {
            let src = db.module_parse(loc.module).syntax().text().to_string();
            let at = (sp.range.0 as usize).min(src.len());
            src[..at].matches('\n').count() + 1
        });
    match line {
        Some(l) => format!("{path}:{l}"),
        None => path,
    }
}

/// The client-side refusals for `Std.Session` (#374). The configured `view`
/// and `subscriptions` run in the wasm client, which has no session state
/// (the client build answers `NoSession`): one that reaches `Session.get` or
/// `Session.update` is refused, naming the place. A branch of `update` that
/// reaches it runs on the server (Session is an effect family), so it is
/// not refused.
fn session_state_client_refusals(
    db: &skydb::SkyDatabase,
    graph: &Graph,
    check_ids: &[ModuleId],
    entry: ModuleId,
) -> Vec<String> {
    let mut out = Vec::new();
    for field in ["view", "subscriptions"] {
        let Some(d) = find_config_field_def(db, check_ids, entry, field) else {
            continue;
        };
        let reaches = graph
            .trans_fams
            .get(&d)
            .is_some_and(|fs| fs.iter().any(|f| f == "Session"));
        if !reaches {
            continue;
        }
        // Name the program's own def: from a generated wrapper (`spaView_`)
        // down to the first project def whose callees no longer reach it.
        let project: HashSet<ModuleId> = check_ids.iter().copied().collect();
        let reaches_state = |c: &DefId| {
            graph
                .trans_fams
                .get(c)
                .is_some_and(|fs| fs.iter().any(|f| f == "Session"))
        };
        let mut d = d;
        let mut seen: HashSet<DefId> = HashSet::new();
        while seen.insert(d) {
            let next = graph.nodes.get(&d).and_then(|n| {
                let mut cs: Vec<DefId> = n
                    .callees
                    .iter()
                    .copied()
                    .filter(|c| {
                        db.def_loc(*c).is_some_and(|l| project.contains(&l.module))
                            && reaches_state(c)
                    })
                    .collect();
                cs.sort();
                cs.into_iter().next()
            });
            match next {
                Some(c) => d = c,
                None => break,
            }
        }
        let name = db
            .def_loc(d)
            .map(|l| l.name.as_str().to_string())
            .unwrap_or_else(|| field.to_string());
        out.push(format!(
            "sky.spa: `{name}` ({}) is used by the app's `{field}` and reaches `Session.get` \
             or `Session.update`. It runs in the browser, which never holds the session state. \
             Read the state in a server branch of `update` and put what the page shows in the \
             model.",
            def_place(db, d)
        ));
    }
    out
}

/// Did the app opt in to client-held crypto? True when a `withClientCrypto`
/// builder of `Std.Spa` or `Std.App` (matched by `DefId`, so an import alias
/// or a same-named user function cannot trigger it) is reachable from the entry
/// module's `main` through the PROJECT's own defs. Reachability means dead code
/// does not turn the opt-in on, and walking only project modules means a
/// dependency cannot turn it on for the app.
pub fn detect_client_crypto(db: &dyn TyDb, entry: ModuleId, check_ids: &[ModuleId]) -> bool {
    let mut markers: HashSet<DefId> = HashSet::new();
    for m in ["Std.Spa", "Std.App"] {
        if let Some(mid) = db.module_by_name(m) {
            if let Some(d) = def_by_name(db, mid, "withClientCrypto") {
                markers.insert(d);
            }
        }
    }
    if markers.is_empty() {
        return false;
    }
    let Some(main) = def_by_name(db, entry, "main") else {
        return false;
    };
    let project: HashSet<ModuleId> = check_ids.iter().copied().collect();
    let mut seen: HashSet<DefId> = HashSet::new();
    let mut work = vec![main];
    while let Some(d) = work.pop() {
        if !seen.insert(d) {
            continue;
        }
        let Some(loc) = db.def_loc(d) else {
            continue;
        };
        if !project.contains(&loc.module) {
            continue;
        }
        for c in body_def_callees(db, loc.module, d) {
            if markers.contains(&c) {
                return true;
            }
            work.push(c);
        }
    }
    false
}

/// The client-crypto refusals the partition itself can decide (the wire and
/// model-field refusals are in the split, which owns the codecs):
///
///   * a SERVER branch that reaches a client-crypto family: its key operation
///     would run on the server, which would then hold the device's key;
///   * `init`, the navigation hook or the request hook reaching a
///     client-crypto family: each also runs on the server for the first paint,
///     so the server would create or hold the key.
///
/// Empty when the app did not opt in.
fn client_crypto_refusals(
    db: &skydb::SkyDatabase,
    graph: &Graph,
    check_ids: &[ModuleId],
    entry: ModuleId,
    branches: &[BranchVerdict],
    whole_update: Option<&BranchVerdict>,
) -> Vec<String> {
    if !graph.client_crypto {
        return Vec::new();
    }
    let crypto_of = |fams: &[String]| -> Vec<String> {
        fams.iter()
            .filter(|f| CLIENT_CRYPTO_FAMILIES.contains(&f.as_str()))
            .cloned()
            .collect()
    };
    let mut out = Vec::new();
    for b in branches.iter().chain(whole_update) {
        if !b.server {
            continue;
        }
        let crypto = crypto_of(&b.effect_families);
        if crypto.is_empty() {
            continue;
        }
        out.push(format!(
            "sky.spa: branch `{}` uses client-held crypto ({}) and a server effect ({}). With \
             `withClientCrypto` its key material stays on the device, so the branch can run on \
             neither side. Do the key operation in this client arm, and dispatch a Msg whose \
             server arm does the server work with public values only (ciphertext, a public key).",
            b.msg,
            crypto.join(", "),
            b.reason
        ));
    }
    let mut hooks: Vec<(&str, DefId)> = Vec::new();
    if let Some(d) = find_config_field_def(db, check_ids, entry, "init") {
        hooks.push(("init", d));
    }
    if let Some(d) = def_by_name(db, entry, "spaOnNavigate_")
        .or_else(|| find_config_field_def(db, check_ids, entry, "onNavigate"))
    {
        hooks.push(("the navigation hook (withOnNavigate)", d));
    }
    if let Some(d) = def_by_name(db, entry, "spaOnRequest_") {
        hooks.push(("the request hook (withRequest)", d));
    }
    for (what, d) in hooks {
        let fams = graph.trans_fams.get(&d).cloned().unwrap_or_default();
        let crypto = crypto_of(&fams);
        if crypto.is_empty() {
            continue;
        }
        out.push(format!(
            "sky.spa: {what} reaches client-held crypto ({}). With `withClientCrypto` keys are \
             created and used on the device, but {what} also runs on the server for the first \
             paint. Create the key in a client arm (for example a `Connect` Msg), or load it \
             with `Native.secureGet`.",
            crypto.join(", ")
        ));
    }
    out
}

/// The Msg constructors a command-valued tail expression dispatches: every
/// perform leaf's constructor, through the tail scaffolding and whole-arm
/// helper delegates. `None` when a leaf cannot be read (an opaque command, a
/// perform whose `toMsg` is not a constructor).
fn tail_continuations(db: &dyn TyDb, body: &Body, e: ExprId) -> Option<Vec<String>> {
    let mut leaves: Vec<(CmdLeaf, bool)> = Vec::new();
    let mut visited: HashSet<DefId> = HashSet::new();
    collect_tail_cmd_leaves_tagged(db, body, e, false, &mut leaves, 0, &mut visited);
    let mut out: BTreeSet<String> = BTreeSet::new();
    for (leaf, _) in leaves {
        match leaf {
            CmdLeaf::Perform {
                to_msg: Some(m), ..
            } => {
                out.insert(m);
            }
            CmdLeaf::Perform { to_msg: None, .. } | CmdLeaf::Unresolvable => return None,
            CmdLeaf::NoneCmd | CmdLeaf::Publish | CmdLeaf::Nav | CmdLeaf::Scroll => {}
        }
    }
    Some(out.into_iter().collect())
}

/// Whether a command-valued tail expression is `Cmd.none` on every leaf: it
/// reads, it starts no effect, publishes nothing and navigates nowhere. `false`
/// when a leaf cannot be read.
fn tail_cmd_quiet(db: &dyn TyDb, body: &Body, e: ExprId) -> bool {
    let mut leaves: Vec<(CmdLeaf, bool)> = Vec::new();
    let mut visited: HashSet<DefId> = HashSet::new();
    collect_tail_cmd_leaves_tagged(db, body, e, false, &mut leaves, 0, &mut visited);
    !leaves.is_empty() && leaves.iter().all(|(l, _)| matches!(l, CmdLeaf::NoneCmd))
}

/// The model parameter local and body expression of a hook `f a0 … model …`
/// whose model parameter is at `idx`: a lambda value (`\req model -> …`), a
/// function def, or a value def naming another def. `None` when unreadable.
fn hook_body(db: &dyn TyDb, d: DefId, idx: usize, depth: usize) -> Option<(Body, LocalId, ExprId)> {
    if depth > FRESH_DEPTH {
        return None;
    }
    let (b, root) = def_root(db, d)?;
    if !b.params.is_empty() {
        let l = param_local_at(&b, idx)?;
        // A wrapper that forwards its parameters to the real hook
        // (`spaOnRequest_ req_ model_ = (\_ model -> …) req_ model_`, the App→Spa
        // synthesis): follow the call when the model parameter lands at `idx`.
        if let Expr::Call(callee, args) = &b.exprs[root] {
            let forwards = args
                .get(idx)
                .is_some_and(|a| matches!(&b.exprs[*a], Expr::Var(Res::Local(x)) if *x == l));
            if forwards {
                match &b.exprs[*callee] {
                    Expr::Lambda { params, body: lb } => {
                        let pat = *params.get(idx)?;
                        let inner = match &b.pats[pat] {
                            Pattern::Var(x) | Pattern::Alias(_, x) => *x,
                            _ => return None,
                        };
                        let lb = *lb;
                        return Some((b, inner, lb));
                    }
                    Expr::Var(Res::Def(g)) => {
                        let g = *g;
                        return hook_body(db, g, idx, depth + 1);
                    }
                    _ => {}
                }
            }
        }
        return Some((b, l, root));
    }
    let mut e = root;
    // Parenthesised / let-wrapped values reduce to the lambda or name.
    loop {
        match &b.exprs[e] {
            Expr::Let { body: inner, .. } => e = *inner,
            _ => break,
        }
    }
    match &b.exprs[e] {
        Expr::Lambda { params, body: lb } => {
            let pat = *params.get(idx)?;
            let l = match &b.pats[pat] {
                Pattern::Var(l) => *l,
                Pattern::Alias(_, l) => *l,
                _ => return None,
            };
            let lb = *lb;
            Some((b, l, lb))
        }
        Expr::Var(Res::Def(g)) => {
            let g = *g;
            hook_body(db, g, idx, depth + 1)
        }
        _ => None,
    }
}

/// The init / onNavigate / withRequest facts of [`SettleFacts`] (the
/// per-constructor continuations come from the `update` walk).
fn settle_hook_facts(
    db: &skydb::SkyDatabase,
    check_ids: &[ModuleId],
    entry: ModuleId,
) -> SettleFacts {
    let mut out = SettleFacts::default();
    // init: its command's continuations.
    if let Some(i) = find_config_field_def(db, check_ids, entry, "init") {
        out.init_continuations = def_root(db, i).and_then(|(b, root)| {
            let e = match &b.exprs[root] {
                Expr::Lambda { body: lb, .. } => *lb,
                _ => root,
            };
            tail_continuations(db, &b, e)
        });
    }
    // onNavigate: the Msg constructors the hook builds. The App→Spa synthesis
    // names it `spaOnNavigate_` in the entry; a hand-written Spa app passes it
    // to `Spa.withOnNavigate`.
    let nav_def = def_by_name(db, entry, "spaOnNavigate_")
        .or_else(|| find_config_field_def(db, check_ids, entry, "onNavigate"));
    if let Some(n) = nav_def {
        let mut ctors: BTreeSet<String> = BTreeSet::new();
        let mut vis: HashSet<DefId> = HashSet::new();
        collect_constructed_ctors(db, n, &mut ctors, &mut vis);
        out.nav_ctors = Some(ctors.into_iter().collect());
    }
    // withRequest: the hook `\req model -> ( model', cmd )`.
    if let Some(r) = def_by_name(db, entry, "spaOnRequest_") {
        out.has_request_hook = true;
        if let Some((b, model_local, e)) = hook_body(db, r, 1, 0) {
            let mut writes: BTreeSet<String> = BTreeSet::new();
            let mut whole = false;
            let mut allowed: HashSet<ExprId> = HashSet::new();
            collect_writes_tail(
                db,
                &b,
                e,
                Some(model_local),
                &HashMap::new(),
                &mut writes,
                &mut whole,
                &mut allowed,
                0,
                None,
            );
            if !whole {
                out.request_writes = Some(writes.into_iter().collect());
            }
            out.request_continuations = tail_continuations(db, &b, e);
        }
    }
    out
}

/// G5 refusal input: the server reads embedded in `init`'s returned MODEL — the
/// FIRST element of the `( model, cmd )` tuple, NOT the command. Returns each
/// offending read named `Module.name (origin)` (server kernels reached directly
/// plus server-tainted callees the model expression reaches), sorted + deduped.
///
/// Empty when `init` is not a resolvable named def, when its model expression is
/// not isolable, or when the model is pure. The COMMAND is deliberately never
/// walked: a server read placed in `init`'s command is the SUPPORTED pattern (it
/// runs server-side and the client hydrates from the SSR result), so it must
/// never trip this refusal — the isolation to the tuple's first element is what
/// keeps the deferred pattern free of false positives.
fn init_model_server_reads(
    db: &skydb::SkyDatabase,
    graph: &Graph,
    check_ids: &[ModuleId],
    entry: ModuleId,
) -> Vec<String> {
    let Some(init_def) = find_config_field_def(db, check_ids, entry, "init") else {
        return Vec::new();
    };
    let Some(loc) = db.def_loc(init_def) else {
        return Vec::new();
    };
    let Some(body) = db.elaborated_body_of(loc.module, init_def) else {
        return Vec::new();
    };
    let body: &Body = &body;
    let Some(root) = body.root else {
        return Vec::new();
    };
    // Isolate the returned MODEL (first tuple element), never the command.
    let mut model_exprs: Vec<ExprId> = Vec::new();
    collect_init_model_exprs(body, root, &mut model_exprs);
    if model_exprs.is_empty() {
        // Could not isolate the model — do not risk a false positive.
        return Vec::new();
    }
    let mut acc = Refs::default();
    for m in model_exprs {
        collect(body, m, &mut acc, &CollectCtx::default());
    }

    // The refusal fires only on a GENUINE server EFFECT the client cannot
    // reproduce — a read whose origin is an [`EFFECT_KERNELS`] kernel (`Db` /
    // `File` / `System` / `Http` / `Auth` / …) or a Go FFI reference. A callee is
    // server-tainted for MANY reasons under the fail-closed model: a
    // pure-but-unclassified kernel (`Secret.unsafeFromString "x"` bottoms out at
    // the fail-closed `Secret_fromString`, a PURE construction the wasm client can
    // reproduce) is marked server for SECURITY, not because it is a read. Keying
    // the refusal on the ultimate EFFECT kernel — not on the coarse `graph.server`
    // taint — is what excludes those pure constructions and keeps the deferred
    // pattern free of false positives.
    let name_of = |c: &DefId| -> String {
        let name = db
            .def_loc(*c)
            .map(|l| format!("{}.{}", db.module_name(l.module), l.name.as_str()))
            .unwrap_or_else(|| "a server-tainted binding".into());
        let origin = graph
            .root_reason
            .get(c)
            .cloned()
            .unwrap_or_else(|| "server".into());
        format!("{name} ({origin})")
    };
    let mut offenders: BTreeSet<String> = BTreeSet::new();
    // A genuine effect kernel named directly in the model expression.
    for (m, f, _class) in &acc.server_kernels {
        if EFFECT_KERNELS.contains(&m.as_str()) {
            offenders.insert(format!("{m}.{f}"));
        }
    }
    // A callee whose value requires running a genuine server effect (`loadAll` ->
    // `Db.query`, a `db` connection CAF -> `Db.open`, an env-reading CAF).
    let mut visited: HashSet<DefId> = HashSet::new();
    for c in &acc.callees {
        if def_reaches_genuine_effect(db, *c, &mut visited) {
            offenders.insert(name_of(c));
        }
    }
    if acc.foreign {
        offenders.insert("a Go FFI reference (opaque -> server)".into());
    }
    offenders.into_iter().collect()
}

/// Whether evaluating `d`'s body requires running a GENUINE server effect — a
/// kernel in [`EFFECT_KERNELS`] (`Db` / `File` / `System` / `Http` / `Auth` / …)
/// or a Go FFI reference — reached transitively through its callees. This is the
/// discriminator between a real server READ (unreproducible in the wasm client)
/// and a callee that is merely fail-closed to `server` under the taint model
/// because it touches a pure-but-unclassified kernel (e.g. `Secret`). `Std.Spa`'s
/// own client-boundary helpers are pure client leaves (mirrors `build_graph`).
fn def_reaches_genuine_effect(
    db: &skydb::SkyDatabase,
    d: DefId,
    visited: &mut HashSet<DefId>,
) -> bool {
    if !visited.insert(d) {
        return false;
    }
    let Some(loc) = db.def_loc(d) else {
        return false;
    };
    if db.module_name(loc.module) == "Std.Spa" {
        return false;
    }
    let Some(body) = db.elaborated_body_of(loc.module, d) else {
        return false;
    };
    let body: &Body = &body;
    let Some(root) = body.root else {
        return false;
    };
    let mut acc = Refs::default();
    collect(body, root, &mut acc, &CollectCtx::default());
    if acc
        .server_kernels
        .iter()
        .any(|(m, _, _)| EFFECT_KERNELS.contains(&m.as_str()))
    {
        return true;
    }
    if acc.foreign {
        return true;
    }
    acc.callees
        .iter()
        .any(|c| def_reaches_genuine_effect(db, *c, visited))
}

/// The candidate MODEL expressions of an `init` body — the FIRST element of every
/// `( model, cmd )` tuple the body can evaluate to (walking the `let`/`if`/`case`
/// spine). The command element is never collected. Empty when the tail is not a
/// recognisable pair.
fn collect_init_model_exprs(body: &Body, e: ExprId, out: &mut Vec<ExprId>) {
    // One level per level of the tree it walks: grow the stack on demand.
    base::ensure_stack(|| match &body.exprs[e] {
        Expr::Tuple(xs) if xs.len() == 2 => out.push(xs[0]),
        Expr::Let { body: b, .. } => collect_init_model_exprs(body, *b, out),
        Expr::If { arms, els } => {
            for (_, t) in arms {
                collect_init_model_exprs(body, *t, out);
            }
            collect_init_model_exprs(body, *els, out);
        }
        Expr::Case { branches, .. } => {
            for br in branches {
                collect_init_model_exprs(body, br.body, out);
            }
        }
        _ => {}
    })
}

/// What the `config` record's `update` field pointed at.
enum UpdateField {
    Def(DefId),
    Lambda(ModuleId, Body, ExprId),
    Unavailable(String),
}

/// Find the def named `name` in module `m`.
fn def_by_name(db: &dyn TyDb, m: ModuleId, name: &str) -> Option<DefId> {
    db.resolve(m)
        .top_defs
        .iter()
        .find(|td| td.name.as_str() == name)
        .map(|td| td.def)
}

/// Resolve the `DefId` a `Spa.config { <field> = … }` field points at, when the
/// field is a plain top-level name reference (the common shape — `init`,
/// `view`, `subscriptions`). Searches every project module for the config call.
/// Returns `None` for a lambda / partial-application / kernel field, or when no
/// `Spa.config { … }` call is found. Used by the auto-split generator to resolve
/// the DECLARING module of `init`/`view` (which may be factored into a sibling
/// module — the sky-lang.org shape) via the import graph, rather than scanning
/// the entry source text (which would miss them).
pub fn find_config_field_def(
    db: &skydb::SkyDatabase,
    check_ids: &[ModuleId],
    entry: ModuleId,
    field: &str,
) -> Option<DefId> {
    let config_defs = app_config_defs(db);
    if config_defs.is_empty() {
        return None;
    }
    let mut order = vec![entry];
    order.extend(check_ids.iter().copied().filter(|m| *m != entry));
    for mid in order {
        for body in ty::elaborated_bodies(db, mid) {
            let body: &Body = &body;
            if let Some(f) = find_config_field(body, &config_defs, field) {
                if let Expr::Var(Res::Def(d)) = &body.exprs[f] {
                    return Some(*d);
                }
            }
        }
    }
    None
}

/// What the synthesised `spaGuard_` (the carried `App.withGuard`) reads of its
/// MODEL argument. The generated backend runs the guard on the model it
/// rebuilds from the request, so every field the guard reads must ride every
/// server-branch request — else the guard sees `init ()`'s default and rejects
/// (or admits) on a value the client never had (SPA-4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardReads {
    /// The app declares no guard.
    NoGuard,
    /// The guard reads exactly these model fields (precise `model.field` uses).
    Fields(BTreeSet<String>),
    /// The guard uses the model opaquely (or could not be resolved): send the
    /// whole model — the sound over-approximation.
    Whole,
}

/// Resolve [`GuardReads`] for the entry's `spaGuard_` binding. `spaGuard_ =
/// (guard)` aliases the user's guard function; a guard written inline (a
/// lambda) or anything else that cannot be read precisely is `Whole`.
pub fn guard_readset(db: &skydb::SkyDatabase, entry: ModuleId) -> GuardReads {
    let resolved = db.resolve(entry);
    let Some(td) = resolved
        .top_defs
        .iter()
        .find(|t| t.name.as_str() == "spaGuard_")
    else {
        return GuardReads::NoGuard;
    };
    let def = td.def;
    let target = db.elaborated_body_of(entry, def).and_then(|body| {
        if body.params.len() >= 2 {
            return Some(def);
        }
        match &body.exprs[body.root?] {
            Expr::Var(Res::Def(d)) => Some(*d),
            _ => None,
        }
    });
    match target.and_then(|f| helper_readset(db, f, 1, 0)) {
        Some(fields) => GuardReads::Fields(fields),
        None => GuardReads::Whole,
    }
}

/// The model fields one `update` head constructor reads and writes, over all
/// its arms. `None` from [`head_sets`] when an arm's sets are unknown or cover
/// the whole model.
struct HeadSets {
    server: bool,
    reads: BTreeSet<String>,
    writes: BTreeSet<String>,
}

fn head_sets(report: &SpaPartitionReport) -> Option<BTreeMap<String, Option<HeadSets>>> {
    if report.whole_update.is_some() {
        return None;
    }
    let mut out: BTreeMap<String, Option<HeadSets>> = BTreeMap::new();
    for b in &report.branches {
        let head = pattern_head_ctor(&b.msg);
        // A catch-all arm (`_ ->`, a variable) answers for constructors this
        // table cannot name: then nothing is listed.
        if !head.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
            return None;
        }
        let io = if b.server {
            b.io.as_ref()
        } else {
            b.client_io.as_ref()
        };
        let entry = out.entry(head).or_insert_with(|| {
            Some(HeadSets {
                server: false,
                reads: BTreeSet::new(),
                writes: BTreeSet::new(),
            })
        });
        match (entry.as_mut(), io) {
            (Some(h), Some(io)) if !io.reads_whole_model && !io.writes_whole_model => {
                h.server |= b.server;
                h.reads.extend(io.read_fields.iter().cloned());
                h.writes.extend(io.write_fields.iter().cloned());
            }
            // Unknown or whole-model sets: this constructor is neither a hold
            // nor an input nor a follow-up of any pair.
            _ => *entry = None,
        }
    }
    Some(out)
}

/// v0.29.0: the `(hold, input)` constructor pairs whose input Msg may run
/// while that hold RPC is in flight (`Spa.withHoldFree`), instead of waiting
/// behind it.
///
/// The client holds every later Msg while a hold RPC runs, which is Sky.Live's
/// order (spa_rpcqueue.go). Running a Msg `C` early instead is the same order
/// whenever `C` COMMUTES with everything it overtakes, and the pair is listed
/// only when the analysis proves it does:
///
/// - `C`'s every arm is client code (not a server branch) whose command is
///   `Cmd.none` on every leaf ([`SettleFacts::quiet`]), with read and write
///   sets that do not cover the whole model;
/// - the hold `H` is a server branch whose write-set (what its `Applied<H>`
///   arm writes) does not cover the whole model, and whose follow-up Msgs
///   ([`SettleFacts::continuations`], less the server-internal ones whose
///   sets are already in `H`'s) are all client arms with known sets;
/// - `C` writes no field that `H` writes or a follow-up reads or writes, and
///   reads no field that `H` or a follow-up writes;
/// - `subscriptions` can be read, and does not read both a field `C` writes
///   and a field `H` or a follow-up writes (else a model state Sky.Live never
///   has could start or stop a subscription);
/// - the app has no guard (`App.withGuard` reads the model before each Msg)
///   and no `App.withRpcError` (its handler runs in `Applied<H>` and reads the
///   model).
///
/// The runtime adds the last condition: `C` runs early only when no other Msg
/// waits ahead of it, so it never overtakes a Msg this table did not check.
/// Anything this analysis cannot read lists nothing, and that Msg waits as
/// before.
///
/// The split writes the table from [`hold_free_table`], the same relation
/// held as bits. This pair list is its reference (the differential test
/// compares them) and the form the analysis tests read.
pub fn hold_free_pairs(
    report: &SpaPartitionReport,
    guard: &GuardReads,
    has_rpc_error: bool,
) -> Vec<(String, String)> {
    if !matches!(guard, GuardReads::NoGuard) || has_rpc_error {
        return Vec::new();
    }
    let Some(subs) = report.settle.subscriptions_reads.as_ref() else {
        return Vec::new();
    };
    let Some(heads) = head_sets(report) else {
        return Vec::new();
    };
    let internal: BTreeSet<&str> = report.server_internal.iter().map(|s| s.as_str()).collect();
    let mut out = Vec::new();
    for (h, hs) in &heads {
        let Some(hs) = hs.as_ref() else { continue };
        if !hs.server {
            continue;
        }
        let Some(Some(conts)) = report.settle.continuations.get(h) else {
            continue;
        };
        // The fields H's result and follow-ups write, and the fields the
        // follow-ups read.
        let mut w_after: BTreeSet<&str> = hs.writes.iter().map(|s| s.as_str()).collect();
        let mut r_after: BTreeSet<&str> = BTreeSet::new();
        let mut ok = true;
        for f in conts {
            if internal.contains(f.as_str()) {
                continue;
            }
            match heads.get(f) {
                Some(Some(fs)) if !fs.server => {
                    w_after.extend(fs.writes.iter().map(|s| s.as_str()));
                    r_after.extend(fs.reads.iter().map(|s| s.as_str()));
                }
                _ => {
                    ok = false;
                    break;
                }
            }
        }
        if !ok {
            continue;
        }
        let subs_meet_after = subs.iter().any(|f| w_after.contains(f.as_str()));
        for (c, cs) in &heads {
            let Some(cs) = cs.as_ref() else { continue };
            if cs.server
                || c == h
                || internal.contains(c.as_str())
                || !report.settle.quiet.contains(c)
            {
                continue;
            }
            let writes_clash = cs
                .writes
                .iter()
                .any(|f| w_after.contains(f.as_str()) || r_after.contains(f.as_str()));
            let reads_clash = cs.reads.iter().any(|f| w_after.contains(f.as_str()));
            let subs_clash = subs_meet_after && cs.writes.iter().any(|f| subs.contains(f));
            if !writes_clash && !reads_clash && !subs_clash {
                out.push((h.clone(), c.clone()));
            }
        }
    }
    out
}

/// The hold-free relation of [`hold_free_pairs`], held compactly (#350 C7):
/// the constructor heads once, and for each hold one bit per head. The pair
/// list grows with holds × inputs (about 11600 pairs, 0.9 MB of `String`
/// pairs, for the build memory gate's app at N = 320), and the split only
/// writes it out once, as the `Spa.withHoldFree` list.
///
/// [`HoldFreeTable::pairs`] gives the pairs in the order [`hold_free_pairs`]
/// lists them: holds in head order, each hold's inputs in head order.
/// `hold_free_table_matches_the_pair_list` (sky tests) checks the two agree.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HoldFreeTable {
    /// The constructor heads of `update`, in order ([`head_sets`]).
    heads: Vec<String>,
    /// For each hold with at least one input: the hold's head index and a
    /// bitset over the head indices of its inputs.
    rows: Vec<(usize, Vec<u64>)>,
}

impl HoldFreeTable {
    /// No pair: every Msg waits behind a hold.
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// How many `(hold, input)` pairs the table holds.
    pub fn len(&self) -> usize {
        self.rows
            .iter()
            .map(|(_, bits)| bits.iter().map(|w| w.count_ones() as usize).sum::<usize>())
            .sum()
    }

    /// A table of the given heads and, per hold head index, its input head
    /// indices (tests).
    #[cfg(test)]
    pub(crate) fn from_rows(heads: &[&str], rows: &[(usize, &[usize])]) -> Self {
        let words = heads.len().div_ceil(64);
        HoldFreeTable {
            heads: heads.iter().map(|h| h.to_string()).collect(),
            rows: rows
                .iter()
                .map(|(h, cs)| {
                    let mut bits = vec![0u64; words];
                    for c in *cs {
                        bits[c / 64] |= 1u64 << (c % 64);
                    }
                    (*h, bits)
                })
                .collect(),
        }
    }

    /// The `Spa.withHoldFree` entries the split writes (#350 C8): one
    /// `"<Hold> … | <Input> …"` string per set of holds whose inputs are the
    /// same, listing those holds and those inputs. The client
    /// (`spaSched.setHoldFree`) allows each listed input during each listed
    /// hold, which is exactly [`HoldFreeTable::pairs`]: an entry stands for
    /// holds × inputs pairs, and each hold is in one entry only.
    ///
    /// Groups are in the order of their first hold, holds and inputs in head
    /// order. A list of pairs grows with holds × inputs (11626 pairs, 225 KB
    /// of client source, for the build memory gate's app at N = 320); this
    /// list grows with holds plus inputs per distinct input set (9 entries,
    /// 9.5 KB there).
    pub fn entries(&self) -> Vec<String> {
        let mut groups: Vec<(&[u64], Vec<&str>)> = Vec::new();
        let mut by_bits: HashMap<&[u64], usize> = HashMap::new();
        for (h, bits) in &self.rows {
            let at = *by_bits.entry(bits.as_slice()).or_insert_with(|| {
                groups.push((bits.as_slice(), Vec::new()));
                groups.len() - 1
            });
            groups[at].1.push(self.heads[*h].as_str());
        }
        groups
            .into_iter()
            .map(|(bits, holds)| {
                let mut out = holds.join(" ");
                out.push_str(" |");
                for (wi, word) in bits.iter().enumerate() {
                    for b in 0..64usize {
                        if word & (1u64 << b) != 0 {
                            out.push(' ');
                            out.push_str(&self.heads[wi * 64 + b]);
                        }
                    }
                }
                out
            })
            .collect()
    }

    /// The `(hold, input)` pairs, in [`hold_free_pairs`] order.
    pub fn pairs(&self) -> impl Iterator<Item = (&str, &str)> + '_ {
        self.rows.iter().flat_map(move |(h, bits)| {
            let hold = self.heads[*h].as_str();
            bits.iter().enumerate().flat_map(move |(wi, word)| {
                (0..64usize)
                    .filter(move |b| word & (1u64 << b) != 0)
                    .map(move |b| (hold, self.heads[wi * 64 + b].as_str()))
            })
        })
    }
}

/// The `(hold, input)` pairs the Sky.Spa client allows for a
/// `Spa.withHoldFree` list: the Rust form of `spaSched.setHoldFree`
/// (runtime-go/rt/spa_rpcqueue.go), rule for rule, for the tests that check
/// [`HoldFreeTable::entries`] against [`hold_free_pairs`].
///
/// An entry with a `|` lists holds before it and inputs after it, and allows
/// every input during every hold; it is ignored when either side is empty or
/// it has a second `|`. An entry without one is a `"<Hold> <Input>"` pair,
/// ignored unless it has exactly two names.
pub fn hold_free_allowed(entries: &[String]) -> BTreeSet<(String, String)> {
    let mut out = BTreeSet::new();
    for e in entries {
        let (holds, inputs): (Vec<&str>, Vec<&str>) = match e.split_once('|') {
            Some((h, c)) => {
                if c.contains('|') {
                    continue;
                }
                (
                    h.split_whitespace().collect(),
                    c.split_whitespace().collect(),
                )
            }
            None => {
                let f: Vec<&str> = e.split_whitespace().collect();
                if f.len() != 2 {
                    continue;
                }
                (vec![f[0]], vec![f[1]])
            }
        };
        if holds.is_empty() || inputs.is_empty() {
            continue;
        }
        for h in &holds {
            for c in &inputs {
                out.insert((h.to_string(), c.to_string()));
            }
        }
    }
    out
}

/// [`hold_free_pairs`] as a [`HoldFreeTable`]: the same pairs, the same
/// order, one bit per pair. The split writes `Spa.withHoldFree` from this.
pub fn hold_free_table(
    report: &SpaPartitionReport,
    guard: &GuardReads,
    has_rpc_error: bool,
) -> HoldFreeTable {
    if !matches!(guard, GuardReads::NoGuard) || has_rpc_error {
        return HoldFreeTable::default();
    }
    let Some(subs) = report.settle.subscriptions_reads.as_ref() else {
        return HoldFreeTable::default();
    };
    let Some(heads) = head_sets(report) else {
        return HoldFreeTable::default();
    };
    let internal: BTreeSet<&str> = report.server_internal.iter().map(|s| s.as_str()).collect();
    let words = heads.len().div_ceil(64);
    let mut rows: Vec<(usize, Vec<u64>)> = Vec::new();
    for (hi, (h, hs)) in heads.iter().enumerate() {
        let Some(hs) = hs.as_ref() else { continue };
        if !hs.server {
            continue;
        }
        let Some(Some(conts)) = report.settle.continuations.get(h) else {
            continue;
        };
        let mut w_after: BTreeSet<&str> = hs.writes.iter().map(|s| s.as_str()).collect();
        let mut r_after: BTreeSet<&str> = BTreeSet::new();
        let mut ok = true;
        for f in conts {
            if internal.contains(f.as_str()) {
                continue;
            }
            match heads.get(f) {
                Some(Some(fs)) if !fs.server => {
                    w_after.extend(fs.writes.iter().map(|s| s.as_str()));
                    r_after.extend(fs.reads.iter().map(|s| s.as_str()));
                }
                _ => {
                    ok = false;
                    break;
                }
            }
        }
        if !ok {
            continue;
        }
        let subs_meet_after = subs.iter().any(|f| w_after.contains(f.as_str()));
        let mut bits: Vec<u64> = Vec::new();
        for (ci, (c, cs)) in heads.iter().enumerate() {
            let Some(cs) = cs.as_ref() else { continue };
            if cs.server
                || c == h
                || internal.contains(c.as_str())
                || !report.settle.quiet.contains(c)
            {
                continue;
            }
            let writes_clash = cs
                .writes
                .iter()
                .any(|f| w_after.contains(f.as_str()) || r_after.contains(f.as_str()));
            let reads_clash = cs.reads.iter().any(|f| w_after.contains(f.as_str()));
            let subs_clash = subs_meet_after && cs.writes.iter().any(|f| subs.contains(f));
            if !writes_clash && !reads_clash && !subs_clash {
                if bits.is_empty() {
                    bits = vec![0u64; words];
                }
                bits[ci / 64] |= 1u64 << (ci % 64);
            }
        }
        if !bits.is_empty() {
            rows.push((hi, bits));
        }
    }
    if rows.is_empty() {
        return HoldFreeTable::default();
    }
    HoldFreeTable {
        heads: heads.into_keys().collect(),
        rows,
    }
}

/// Search the app modules for the `Spa.config { … }` call and read its `update`
/// field. Returns the update DefId (the common case), a lambda body, or an
/// "unavailable" reason for a non-name shape (partial app).
fn find_config_update_field(
    db: &dyn TyDb,
    check_ids: &[ModuleId],
    entry: ModuleId,
    config_defs: &[DefId],
) -> UpdateField {
    // Entry module first, then the rest.
    let mut order = vec![entry];
    order.extend(check_ids.iter().copied().filter(|m| *m != entry));
    for mid in order {
        for body in ty::elaborated_bodies(db, mid) {
            let body: &Body = &body;
            if let Some(field) = find_config_field(body, config_defs, "update") {
                return match &body.exprs[field] {
                    Expr::Var(Res::Def(d)) => UpdateField::Def(*d),
                    Expr::Lambda { body: b, .. } => UpdateField::Lambda(mid, body.clone(), *b),
                    Expr::Var(Res::Kernel { module, func }) => UpdateField::Unavailable(format!(
                        "`update` field is a kernel reference {}.{}",
                        module.as_str(),
                        func.as_str()
                    )),
                    other => UpdateField::Unavailable(format!(
                        "`update` field is a non-name expression ({})",
                        expr_kind(other)
                    )),
                };
            }
        }
    }
    UpdateField::Unavailable(
        "no `Spa.config { … }` / `App.app { … }` / `App.web { … }` call found in the project"
            .into(),
    )
}

/// The record-config builder defs a Sky app entry may call: `Std.Spa.config`
/// (the direct Sky.Spa entry) plus `Std.App.app` / `Std.App.web` (the Std.App
/// builders, whose first arg is the SAME `{ init, update, view, subscriptions }`
/// record). Recognising all three lets the auto-split analysis (and the
/// differential fuzzer) read `update` straight from an `App.app`/`App.web` app
/// without the `App -> Spa` source synthesis the build path performs.
fn app_config_defs(db: &dyn TyDb) -> Vec<DefId> {
    let mut out = Vec::new();
    if let Some(m) = db.module_by_name("Std.Spa") {
        if let Some(d) = def_by_name(db, m, "config") {
            out.push(d);
        }
    }
    if let Some(m) = db.module_by_name("Std.App") {
        for name in ["app", "web"] {
            if let Some(d) = def_by_name(db, m, name) {
                out.push(d);
            }
        }
    }
    out
}

/// Within one body, find a `Call(Var(Res::Def(config_def)), [Record …])` for ANY
/// of the config builder defs and return the named field's ExprId.
fn find_config_field(body: &Body, config_defs: &[DefId], field: &str) -> Option<ExprId> {
    for (id, expr) in body.exprs.iter() {
        if let Expr::Call(callee, args) = expr {
            if let Expr::Var(Res::Def(d)) = &body.exprs[*callee] {
                if config_defs.contains(d) {
                    if let Some(first) = args.first() {
                        if let Expr::Record(fields) = &body.exprs[*first] {
                            for (n, v) in fields {
                                if n.as_str() == field {
                                    return Some(*v);
                                }
                            }
                        }
                    }
                }
            }
        }
        let _ = id;
    }
    None
}

fn expr_kind(e: &Expr) -> &'static str {
    match e {
        Expr::Call(..) => "call / partial application",
        Expr::Lambda { .. } => "lambda",
        Expr::Var(_) => "variable",
        _ => "other",
    }
}

// ---------------------------------------------------------------------------
// The reachability + taint graph.
// ---------------------------------------------------------------------------

struct DefNode {
    /// Direct server reason from this def's OWN body (kernel / FFI), if any.
    direct: Option<String>,
    callees: HashSet<DefId>,
    /// The effect FAMILIES this def's OWN body reaches directly (`Db`, `Http`, …).
    /// Seeds the transitive-families fixpoint that `BranchVerdict::effect_families`
    /// reads — so a branch whose only kernel reach is through an `Std.*` wrapper
    /// (e.g. `File.readFile`, a Sky-source def, not a raw kernel) still surfaces
    /// its `File` family.
    fams: Vec<String>,
    /// This def's OWN body forces an effect in a run position (`Task.run …` /
    /// `let _ = <task>`). Seeds the `forces_effect` fixpoint (parallel to
    /// `server`). An opaque / body-less def is conservatively `true` — it MIGHT
    /// force, and the phase-2 fence must exclude a branch that might, never
    /// under-mark. A `Std.Spa` client leaf is `false` (a pure fetch, no run-time
    /// force — the same decision the taint walk already makes for it).
    forces: bool,
}

struct Graph {
    nodes: HashMap<DefId, DefNode>,
    /// The taint fixpoint.
    server: HashSet<DefId>,
    /// Ultimate origin reason per server def (the kernel it bottoms out at).
    root_reason: HashMap<DefId, String>,
    /// The forces-effect fixpoint: defs that force a run-position effect
    /// transitively. The phase-2 differential fuzzer's fence (see
    /// [`BranchVerdict::forces_effect`]).
    forces_effect: HashSet<DefId>,
    /// Transitive effect families per def (its own ∪ every reachable callee's).
    /// Diagram rendering reads it (via [`Graph::families_for`]), and so does
    /// the client-crypto refusal of `init` and the hooks.
    trans_fams: HashMap<DefId, Vec<String>>,
    /// The client-crypto opt-in the graph was built under.
    client_crypto: bool,
    /// v0.33.0 P2: the client arms the trust classes promote (Msg constructor
    /// to the server-read field it computes). Each runs on the server, as a
    /// hold arm, on verified inputs (docs/skyspa/auto-split.md §30).
    promoted: BTreeMap<String, String>,
}

impl Graph {
    /// Does `d` — or any def it reaches — force a run-position effect?
    fn forces(&self, d: DefId) -> bool {
        self.forces_effect.contains(&d)
    }

    /// The effect families a branch reaches: its arm's OWN direct families ∪ the
    /// transitive families of every def it calls. Sorted + deduped. This is the
    /// data `BranchVerdict::effect_families` carries for the diagram.
    /// Does a client arm with these references reach work only the client
    /// can run: a client-only effect family ([`is_client_only_effect_family`])
    /// or, under the client-crypto opt-in, a client-held crypto family? Such
    /// an arm is never promoted to the server.
    fn reaches_client_only(&self, acc: &Refs) -> bool {
        self.families_for(acc).iter().any(|f| {
            is_client_only_effect_family(f)
                || (self.client_crypto && CLIENT_CRYPTO_FAMILIES.contains(&f.as_str()))
        })
    }

    fn families_for(&self, acc: &Refs) -> Vec<String> {
        let mut set: std::collections::BTreeSet<String> =
            refs_effect_families(acc).into_iter().collect();
        for c in &acc.callees {
            if let Some(f) = self.trans_fams.get(c) {
                set.extend(f.iter().cloned());
            }
        }
        set.into_iter().collect()
    }

    /// What a branch does with the `Std.Session` state: the
    /// `Session_get` / `Session_update` kernel aliases it reaches through its
    /// callees. No walk unless the branch reaches the `Session` family.
    fn session_use(&self, db: &dyn TyDb, acc: &Refs) -> SessionUse {
        let mut out = SessionUse::default();
        for (m, f, _) in &acc.server_kernels {
            if m == "Session" {
                out.reads |= f == "get";
                out.writes |= f == "update";
            }
        }
        if !self.families_for(acc).iter().any(|f| f == "Session") {
            return out;
        }
        let mut seen: HashSet<DefId> = HashSet::new();
        let mut work: Vec<DefId> = acc.callees.iter().copied().collect();
        while let Some(d) = work.pop() {
            if !seen.insert(d) {
                continue;
            }
            if !self
                .trans_fams
                .get(&d)
                .is_some_and(|fs| fs.iter().any(|f| f == "Session"))
            {
                continue;
            }
            out.reads |= def_is_kernel_alias_to(db, d, &["Session_get"]);
            out.writes |= def_is_kernel_alias_to(db, d, &["Session_update"]);
            if let Some(n) = self.nodes.get(&d) {
                work.extend(n.callees.iter().copied());
            }
        }
        out
    }

    /// A human reason for why `d` is server-tainted.
    fn reason_for(&self, db: &dyn TyDb, d: DefId) -> String {
        if let Some(node) = self.nodes.get(&d) {
            if let Some(r) = &node.direct {
                return format!("seed: {r}");
            }
            // Point at the first server callee.
            for c in &node.callees {
                if self.server.contains(c) {
                    let cn = db
                        .def_loc(*c)
                        .map(|l| format!("{}.{}", db.module_name(l.module), l.name.as_str()))
                        .unwrap_or_else(|| "<callee>".into());
                    let origin = self
                        .root_reason
                        .get(c)
                        .cloned()
                        .unwrap_or_else(|| "server".into());
                    return format!("via {cn} ({origin})");
                }
            }
        }
        "server".into()
    }
}

/// Build the taint graph over every def reachable from the app modules.
/// Stdlib modules a Sky.Spa program cannot use yet, with the reason the
/// build states. `Std.Ui.Terminal` binds a widget to a server PTY: its output
/// loop sends `Cmd.toIsland` from the branch that reads the process, which is
/// a server branch under the split, and Sky.Spa does not deliver a widget
/// command from a server branch (the backend logs `SpaIslandCommandOnServer`).
/// The split would build and show a terminal that never prints, so it is
/// refused up front instead.
const SPA_UNSUPPORTED_MODULES: &[(&str, &str)] = &[(
    "Std.Ui.Terminal",
    "Std.Ui.Terminal is not available on a Sky.Spa target (web:app and the native \
     client targets): the terminal's process runs on the server, and Sky.Spa cannot \
     send its output to the widget from a server branch. Build this app for Sky.Live \
     (--target web, or desktop) to use a terminal element.",
)];

/// The refusal for a program that reaches a module in
/// [`SPA_UNSUPPORTED_MODULES`], or `None`.
fn spa_unsupported_module(db: &dyn TyDb, graph: &Graph) -> Option<String> {
    let mut hits: Vec<&str> = Vec::new();
    for def in graph.nodes.keys() {
        let Some(loc) = db.def_loc(*def) else {
            continue;
        };
        let name = db.module_name(loc.module);
        for (module, reason) in SPA_UNSUPPORTED_MODULES {
            if name == *module && !hits.contains(reason) {
                hits.push(reason);
            }
        }
    }
    if hits.is_empty() {
        None
    } else {
        Some(hits.join("\n"))
    }
}

fn build_graph(db: &dyn TyDb, check_ids: &[ModuleId], client_crypto: bool) -> Graph {
    let mut nodes: HashMap<DefId, DefNode> = HashMap::new();
    let mut work: Vec<DefId> = Vec::new();
    let mut seen: HashSet<DefId> = HashSet::new();

    // Seed with all app top-level defs.
    for mid in check_ids {
        for def in db.resolve(*mid).bodies.keys() {
            if seen.insert(*def) {
                work.push(*def);
            }
        }
    }

    while let Some(def) = work.pop() {
        let Some(loc) = db.def_loc(def) else {
            // No location — treat as opaque/server.
            nodes.insert(
                def,
                DefNode {
                    direct: Some("unresolvable definition (opaque -> conservative server)".into()),
                    callees: HashSet::new(),
                    fams: Vec::new(),
                    // Opaque: might force. Fail the fence closed (never checkable).
                    forces: true,
                },
            );
            continue;
        };
        // `Std.Spa`'s client-boundary helpers (`getJson` / `postJson`) are
        // ordinary Sky over `Cmd.perform` + `Http` + `Codec`
        // (sky-stdlib/Std/Spa.sky), so the taint walk would otherwise follow them
        // into `Http_*` and mark every branch that issues an explicit RPC SERVER
        // (issue #195). But `Std.Spa` IS the wasm-client framework — an explicit
        // `Spa.postJson`/`getJson` is the client SIDE of an author-drawn boundary
        // (the same fetch the generated frontend performs), not a server effect to
        // lift into a synthesized whole-model RPC. Treat every `Std.Spa` def as a
        // pure client leaf: a branch whose only server reach is `Spa.*` stays
        // CLIENT and its body is copied verbatim. This is SOUND — nothing in
        // `Std.Spa` touches a secret / DB / env; it only sends user data to a
        // URL. Raw `Http.*` (or `Db.*`, …) used DIRECTLY in `update` is unaffected
        // — that taints via the arm's own refs, never through this module.
        if db.module_name(loc.module) == "Std.Spa" {
            nodes.insert(
                def,
                DefNode {
                    direct: None,
                    callees: HashSet::new(),
                    fams: Vec::new(),
                    // A pure client leaf — no run-time force (see the taint note).
                    forces: false,
                },
            );
            continue;
        }
        let Some(body) = db.elaborated_body_of(loc.module, def) else {
            // A referenced def with no body in its module — opaque, conservative.
            nodes.insert(
                def,
                DefNode {
                    direct: Some("no body found (opaque -> conservative server)".into()),
                    callees: HashSet::new(),
                    fams: Vec::new(),
                    // Body-less: might force. Fail the fence closed.
                    forces: true,
                },
            );
            continue;
        };
        let body: &Body = &body;
        let mut acc = Refs::default();
        if let Some(root) = body.root {
            // Conservative ctx: `update` is an ordinary callee here, so a helper
            // that calls `update` is forced to server (soundness — never under-
            // mark). Msg-constant precision applies ONLY to update's own arms.
            let ctx = CollectCtx {
                client_crypto,
                ..CollectCtx::default()
            };
            collect(body, root, &mut acc, &ctx);
        }
        let direct = acc.direct_server_reason();
        let forces = acc.inline_force;
        let fams = refs_effect_families(&acc);
        for c in &acc.callees {
            if seen.insert(*c) {
                work.push(*c);
            }
        }
        nodes.insert(
            def,
            DefNode {
                direct,
                callees: acc.callees,
                forces,
                fams,
            },
        );
    }

    // Fixpoint: a def is server iff its own body is a seed OR any callee is server.
    let mut server: HashSet<DefId> = nodes
        .iter()
        .filter(|(_, n)| n.direct.is_some())
        .map(|(d, _)| *d)
        .collect();
    loop {
        let mut changed = false;
        for (d, n) in &nodes {
            if server.contains(d) {
                continue;
            }
            if n.callees.iter().any(|c| server.contains(c)) {
                server.insert(*d);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // Root reason per server def: propagate the seed reason along callee edges.
    let mut root_reason: HashMap<DefId, String> = HashMap::new();
    for (d, n) in &nodes {
        if let Some(r) = &n.direct {
            root_reason.insert(*d, r.clone());
        }
    }
    // Iteratively fill in by-reference reasons.
    loop {
        let mut changed = false;
        for (d, n) in &nodes {
            if root_reason.contains_key(d) || !server.contains(d) {
                continue;
            }
            if let Some(c) = n.callees.iter().find(|c| root_reason.contains_key(*c)) {
                let r = root_reason[c].clone();
                root_reason.insert(*d, r);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // forces-effect fixpoint (parallel to `server`): a def forces iff its OWN
    // body forces (`Task.run` / `let _ =`) OR any callee forces. Seeds on the
    // per-node `forces` flag. Same monotone least-fixpoint as `server`.
    let mut forces_effect: HashSet<DefId> = nodes
        .iter()
        .filter(|(_, n)| n.forces)
        .map(|(d, _)| *d)
        .collect();
    loop {
        let mut changed = false;
        for (d, n) in &nodes {
            if forces_effect.contains(d) {
                continue;
            }
            if n.callees.iter().any(|c| forces_effect.contains(c)) {
                forces_effect.insert(*d);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // Transitive effect-families fixpoint (parallel to `server`): a def's families
    // = its OWN direct families ∪ every callee's families. This is what lets a
    // branch that calls `File.readFile` (a Sky-source wrapper, not a raw kernel)
    // surface the `File` family. Only diagram rendering reads it; the split /
    // fuzzer never do, so it cannot affect their behaviour.
    let mut trans_fams: HashMap<DefId, Vec<String>> =
        nodes.iter().map(|(d, n)| (*d, n.fams.clone())).collect();
    loop {
        let mut changed = false;
        for (d, n) in &nodes {
            let mut set: std::collections::BTreeSet<String> = trans_fams
                .get(d)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .collect();
            let before = set.len();
            for c in &n.callees {
                if let Some(cf) = trans_fams.get(c) {
                    set.extend(cf.iter().cloned());
                }
            }
            if set.len() != before {
                trans_fams.insert(*d, set.into_iter().collect());
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    Graph {
        promoted: BTreeMap::new(),
        nodes,
        server,
        root_reason,
        forces_effect,
        trans_fams,
        client_crypto,
    }
}

// ---------------------------------------------------------------------------
// Branch classification.
// ---------------------------------------------------------------------------

/// Classify each arm of `update msg model = case msg of …`.
fn classify_update_body(
    db: &skydb::SkyDatabase,
    graph: &Graph,
    module: ModuleId,
    def: DefId,
    body: &Body,
    branches: &mut Vec<BranchVerdict>,
    whole_update: &mut Option<BranchVerdict>,
    notes: &mut Vec<String>,
) {
    // Read the typed HIR table for this def (the same `BodyTypes.exprs` the
    // lowerer consumes) — proves the analysis runs over TYPED hir, lets the
    // inline-force reason be precise, and gives the Model field list (from the
    // `( Model, Cmd msg )` result type) for the whole-model I/O over-approx.
    let types = ty::Typer::new(db).body_types(module, def, body);
    let model_fields = model_fields_from_result(&types.result());
    let model_local = model_param_local(body);
    // Source text of the update module, for slicing Msg-arg binder names out of
    // their pattern spans (a `Pattern::Var` carries a `LocalId`, not a name).
    let src = db.module_parse(module).syntax().text().to_string();
    if model_local.is_none() {
        notes.push(
            "could not identify `update`'s `model` parameter — server-branch read/write sets are over-approximated to the whole model.".into(),
        );
    }
    if model_fields.is_none() {
        notes.push(
            "could not recover the Model field list — whole-model I/O is shown without enumerating fields.".into(),
        );
    }

    let Some(root) = body.root else {
        return;
    };
    // Shared context along the spine above the case (top-level `let`s). The
    // conservative ctx here means a `let` above the case using `update` is
    // treated conservatively (server) — sound; precision is per-arm below.
    let mut shared = Refs::default();
    let policy = CollectCtx {
        client_crypto: graph.client_crypto,
        ..CollectCtx::default()
    };
    let case_expr = find_top_case(body, root, &mut shared, &policy);

    let Some(case_expr) = case_expr else {
        // No `case msg of` — classify the whole update as one unit.
        let mut acc = Refs::default();
        collect(body, root, &mut acc, &policy);
        *whole_update = Some(verdict(db, "(whole update)", &acc, graph));
        notes
            .push("update has no top-level `case msg of` — showing a whole-update verdict.".into());
        return;
    };

    if !shared.server_kernels.is_empty() || shared.foreign {
        notes.push(
            "a `let` above `case msg of` reaches a server effect; every branch inherits it.".into(),
        );
    }

    if let Expr::Case {
        subject,
        branches: arms,
    } = &body.exprs[case_expr]
    {
        // Msg-constant precision. `def` IS the `update` DefId — thread it in so a
        // direct `update <LiteralMsg> …` call in an arm composes another arm
        // (scoped) rather than dragging in `update`-as-a-whole (server). Helpers
        // keep the conservative treatment (build_graph uses `default()`), so this
        // never under-marks (§ soundness).
        let ctx = CollectCtx {
            db: Some(db),
            update_def: Some(def),
            client_crypto: graph.client_crypto,
            skip: None,
        };
        let arm_ctx = ArmCtx {
            src: &src,
            locals: &types,
            subject_ty: types.expr(*subject),
            typer: ty::Typer::new(db),
        };
        classify_case_arms(
            db,
            graph,
            body,
            arms,
            &shared,
            &ctx,
            model_local,
            &arm_ctx,
            branches,
        );
    }
}

/// One arm's collected facts, before the arm-level fixpoint.
struct ArmFacts {
    /// Full pattern label for display (`GotTodos (Ok _)`).
    label: String,
    /// The arm's head Msg-ctor NAME, for keying composition. `None` for a
    /// non-ctor pattern (`_`, literal) — such an arm can never be a compose
    /// TARGET (a scoped call naming it would not resolve → conservative server).
    key: Option<String>,
    refs: Refs,
}

/// Classify each `case` arm with the arm-level server fixpoint (Msg-constant
/// precision). An arm is server iff it has a DIRECT server reason (own kernel /
/// FFI / non-`update` server callee / a generic `update` use) OR it scoped-calls
/// `update <S>` where arm `S` is server. Iterated to a fixpoint (arms compose
/// arms; cycles terminate). Match scoped-call names to arm keys by name.
#[allow(clippy::too_many_arguments)]
fn classify_case_arms(
    db: &dyn TyDb,
    graph: &Graph,
    body: &Body,
    arms: &[hir::CaseBranch],
    shared: &Refs,
    ctx: &CollectCtx,
    model_local: Option<LocalId>,
    actx: &ArmCtx<'_>,
    out: &mut Vec<BranchVerdict>,
) {
    let src = actx.src;
    let locals = actx.locals;
    let facts: Vec<ArmFacts> = arms
        .iter()
        .map(|arm| {
            let mut acc = shared.clone();
            collect(body, arm.body, &mut acc, ctx);
            ArmFacts {
                label: pattern_label(body, arm.pat),
                key: arm_ctor_key(body, arm.pat),
                refs: acc,
            }
        })
        .collect();

    // Name → arm index (first wins; Msg ctors are unique per union anyway).
    let mut by_name: HashMap<String, usize> = HashMap::new();
    for (i, f) in facts.iter().enumerate() {
        if let Some(k) = &f.key {
            by_name.entry(k.clone()).or_insert(i);
        }
    }

    // Direct (non-compose) server reason per arm — independent of composition.
    // v0.33.0 P2: a promoted arm (see [`Graph::promoted`]) is server too, unless
    // it reaches a client effect, which the server cannot run: directly or
    // through a helper, and under `withClientCrypto` a client-held crypto
    // family (its keys stay on the device, so the server cannot run it).
    let direct: Vec<Option<String>> = facts
        .iter()
        .map(|f| {
            arm_direct_reason(db, &f.refs, graph).or_else(|| {
                let field = graph.promoted.get(f.key.as_deref()?)?;
                if f.refs.client_effect_note().is_some() || graph.reaches_client_only(&f.refs) {
                    return None;
                }
                Some(format!(
                    "promoted: it computes `{field}`, which a server arm reads, so it runs on \
                     the server on verified values (docs/skyspa/auto-split.md §30)"
                ))
            })
        })
        .collect();
    let promoted_arm: Vec<bool> = facts
        .iter()
        .zip(&direct)
        .map(|(f, d)| {
            d.as_deref().is_some_and(|r| r.starts_with("promoted:"))
                && f.key
                    .as_ref()
                    .is_some_and(|k| graph.promoted.contains_key(k))
        })
        .collect();

    // Fixpoint: seed with direct-server arms, then propagate scoped composition.
    let n = facts.len();
    let mut server: Vec<bool> = direct.iter().map(|d| d.is_some()).collect();
    loop {
        let mut changed = false;
        for i in 0..n {
            if server[i] {
                continue;
            }
            let force = facts[i]
                .refs
                .scoped_updates
                .iter()
                .any(|s| match by_name.get(s) {
                    Some(&j) => server[j],
                    // A scoped Msg name that matches no arm → cannot resolve → be
                    // conservative (server). Never under-mark.
                    None => true,
                });
            if force {
                server[i] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // forces-effect per arm (the phase-2 fence). Seed: the arm's own body forces
    // (`inline_force`) OR a reachable callee forces (graph fixpoint). Then
    // propagate through scoped `update <LiteralMsg>` composition, exactly as the
    // `server` fixpoint above — composing an arm that forces means this arm forces
    // when it runs. An unresolved scoped name is conservatively a force (never
    // under-mark, mirroring the `server` treatment).
    let mut forces: Vec<bool> = facts
        .iter()
        .map(|f| f.refs.inline_force || f.refs.callees.iter().any(|c| graph.forces(*c)))
        .collect();
    loop {
        let mut changed = false;
        for i in 0..n {
            if forces[i] {
                continue;
            }
            let f = facts[i]
                .refs
                .scoped_updates
                .iter()
                .any(|s| match by_name.get(s) {
                    Some(&j) => forces[j],
                    None => true,
                });
            if f {
                forces[i] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // How the client runs each server arm's own model write (or why it
    // cannot): computed once per arm.
    let plans: Vec<Result<ClientModelPlan, ClientModelHold>> = (0..n)
        .map(|i| {
            if promoted_arm[i] {
                // The point of the promotion: the model write runs on the
                // server, never in the client.
                Err(ClientModelHold::new(
                    "it is promoted: it computes a value a server arm reads, so the server \
                     computes it from verified values (docs/skyspa/auto-split.md §30)",
                    "",
                ))
            } else if direct[i].is_some() || server[i] {
                client_model_plan(db, graph, body, arms[i].body, shared, ctx, src)
            } else {
                Err(ClientModelHold::new("a client arm", ""))
            }
        })
        .collect();

    // Emit verdicts with a helpful reason. SERVER branches also carry their
    // derived RPC read-set / write-set (B1); CLIENT branches need no I/O.
    for i in 0..n {
        let f = &facts[i];
        if let Some(r) = &direct[i] {
            out.push(BranchVerdict {
                msg: f.label.clone(),
                server: true,
                reason: r.clone(),
                io: Some(compute_branch_io(
                    db,
                    body,
                    arms[i].body,
                    arms[i].pat,
                    model_local,
                    src,
                )),
                msg_arg_tys: msg_arg_field_tys(body, arms[i].pat, src, locals),
                client_io: None,
                forces_effect: forces[i],
                effect_families: graph.families_for(&f.refs),
                session_state: graph.session_use(db, &f.refs),
                arm: Some(arm_shape(body, i, arms[i].pat, actx, true)),
                own_model_client: plans[i].is_ok(),
                client_model: plans[i].clone(),
            });
        } else if server[i] {
            out.push(BranchVerdict {
                msg: f.label.clone(),
                server: true,
                reason: compose_reason(&f.refs.scoped_updates, &by_name, &server, &direct),
                io: Some(compute_branch_io(
                    db,
                    body,
                    arms[i].body,
                    arms[i].pat,
                    model_local,
                    src,
                )),
                msg_arg_tys: msg_arg_field_tys(body, arms[i].pat, src, locals),
                client_io: None,
                forces_effect: forces[i],
                effect_families: graph.families_for(&f.refs),
                session_state: graph.session_use(db, &f.refs),
                arm: Some(arm_shape(body, i, arms[i].pat, actx, true)),
                own_model_client: plans[i].is_ok(),
                client_model: plans[i].clone(),
            });
        } else {
            let reason = match f.refs.client_effect_note() {
                Some(note) => format!("client — {note}, no server reach"),
                None => "pure — no server effect or tainted value".to_string(),
            };
            out.push(BranchVerdict {
                msg: f.label.clone(),
                server: false,
                reason,
                io: None,
                client_io: Some(compute_branch_io(
                    db,
                    body,
                    arms[i].body,
                    arms[i].pat,
                    model_local,
                    src,
                )),
                msg_arg_tys: Vec::new(),
                forces_effect: forces[i],
                effect_families: graph.families_for(&f.refs),
                session_state: graph.session_use(db, &f.refs),
                arm: Some(arm_shape(body, i, arms[i].pat, actx, false)),
                own_model_client: false,
                client_model: Err(ClientModelHold::new("a client arm", "")),
            });
        }
    }
}

// ---------------------------------------------------------------------------
// Server-internal effect chaining (Phase 1 classification + Phase 2 I/O union).
// ---------------------------------------------------------------------------

/// The result of the server-chaining analysis over `update`. Consumed by the
/// `spa-split` generator to (a) chain the triggering branches' RPC handlers,
/// (b) prune the server-internal Msgs from the frontend.
#[derive(Default)]
pub struct ServerChaining {
    /// Msgs to DROP from the frontend (client arm + union variant). See
    /// [`SpaPartitionReport::server_internal`].
    pub server_internal: Vec<String>,
    /// Server branch ctor names whose handler settles a chain server-side.
    pub chaining_branches: Vec<String>,
    /// PATTERN-2 client-result performs: `(root, result_msg)` pairs. See
    /// [`SpaPartitionReport::client_result`].
    pub client_result: Vec<(String, String)>,
    /// G5 fail-closed warnings — a branch with a `Cmd.perform` the analysis
    /// refused to chain (client effect, ambiguous ownership, opaque command).
    pub warnings: Vec<String>,
    /// SPA-3 follow-up branches (see [`SpaPartitionReport::follow_up`]).
    pub follow_up: Vec<FollowUpBranch>,
    /// R2: per head constructor, the Msgs its command dispatches (see
    /// [`SettleFacts::continuations`]).
    pub continuations: BTreeMap<String, Option<Vec<String>>>,
    /// The head constructors whose every arm's command is `Cmd.none` (see
    /// [`SettleFacts::quiet`]).
    pub quiet: BTreeSet<String>,
}

/// One leaf of a statically-resolved `Cmd` tree returned by an `update` arm.
#[derive(Clone, Debug)]
enum CmdLeaf {
    /// `Cmd.none` — no effect.
    NoneCmd,
    /// `Cmd.perform task toMsg`. `to_msg` is the toMsg's ctor NAME (`None` when
    /// it is not a resolvable single ctor); `task_client_effect` is true when the
    /// task reaches a `Std.Native` client effect (must run in the wasm client, so
    /// the branch cannot be chained server-side — fail closed).
    Perform {
        to_msg: Option<String>,
        task_client_effect: bool,
        /// The leaf runs once PER ELEMENT of a list
        /// (`Cmd.batch (List.map (\x -> Cmd.perform … ToMsg) xs)`): its
        /// constructor is exact, but how many times it runs is known only at run
        /// time. The follow-up wire needs only the constructor. The patterns that
        /// need exactly one perform (server chaining, the client-result perform)
        /// treat a repeated leaf as unresolved (fail closed).
        repeated: bool,
        /// The toMsg is a constructor applied to arguments the arm captures
        /// (`Cmd.perform task (Got url)`): the result Msg is `Got url result`,
        /// so the task result alone does not rebuild it.
        captures: bool,
    },
    /// `Cmd.publish` / `Cmd.publishNoEcho` — a server→client push leaf (not a
    /// server-runnable read; a chain containing one is not chained).
    Publish,
    /// A `Std.Nav` navigation (`pushUrl` / `replaceUrl` / `clearFragment`): it
    /// moves the browser, produces no Msg, and runs in the client (a chain
    /// containing one is not chained; a server arm's leaf is the client's
    /// residual).
    Nav,
    /// Post-render client data, carried back in the actual RPC response.
    Scroll,
    /// A shape the static resolver could not read (an opaque let-bound Cmd, a
    /// helper returning a Cmd, a non-list batch). Forces fail-closed.
    Unresolvable,
}

/// The `Cmd` constructor a def is a kernel alias to.
enum CmdDefKind {
    Perform,
    Batch,
    NoneCmd,
    Publish,
    Nav,
    Scroll,
    Other,
}

/// The `Cmd` constructor a KERNEL reference names. `Cmd.perform` / `Cmd.batch`
/// / `Cmd.none` / `Cmd.publish` reached through the prelude (no `import Std.Cmd`)
/// resolve to `Res::Kernel { Cmd, … }`, not to a `Std.Cmd` def, so
/// [`cmd_def_kind`] never sees them; without this an app written that way had
/// every server command read as opaque (and every `Msg` treated as a possible
/// follow-up).
fn cmd_kernel_kind(module: &str, func: &str) -> Option<CmdDefKind> {
    if scroll_member(module, func) {
        return Some(CmdDefKind::Scroll);
    }
    if module.rsplit('.').next() != Some("Cmd") {
        return None;
    }
    match func {
        "perform" => Some(CmdDefKind::Perform),
        "batch" => Some(CmdDefKind::Batch),
        "none" => Some(CmdDefKind::NoneCmd),
        "publish" | "publishNoEcho" => Some(CmdDefKind::Publish),
        _ => None,
    }
}

fn cmd_def_kind(db: &dyn TyDb, d: DefId) -> CmdDefKind {
    if def_is_kernel_alias_to(db, d, SCROLL_KERNELS) {
        CmdDefKind::Scroll
    } else if def_is_kernel_alias_to(db, d, &["Cmd_perform"]) {
        CmdDefKind::Perform
    } else if def_is_kernel_alias_to(db, d, &["Cmd_batch"]) {
        CmdDefKind::Batch
    } else if def_is_kernel_alias_to(db, d, &["Cmd_none"]) {
        CmdDefKind::NoneCmd
    } else if def_is_kernel_alias_to(db, d, &["Cmd_publish", "Cmd_publishNoEcho"]) {
        CmdDefKind::Publish
    } else if let Some(kind) = db
        .def_loc(d)
        .and_then(|loc| cmd_named_def_kind(db.module_name(loc.module), loc.name.as_str()))
    {
        kind
    } else {
        CmdDefKind::Other
    }
}

/// The `Cmd` kind of a stdlib definition that is not a kernel alias, by its
/// module and name:
///
/// * `Cmd.publishTo` / `publishToNoEcho` (v0.33.0 typed topics) publish, like
///   `Cmd.publish`: a server→client push leaf. They are Sky definitions over
///   `publish`, so they used to read as `Other` and were resolved through
///   their body, spending resolution depth on every typed publish.
/// * `Nav.pushUrl` / `replaceUrl` / `clearFragment`: URL operations only
///   (`clearFragment` is `replaceUrl "#"`, not a kernel alias). Scroll
///   constructors are classified before this.
fn cmd_named_def_kind(module: &str, name: &str) -> Option<CmdDefKind> {
    match (module, name) {
        ("Std.Cmd", "publishTo" | "publishToNoEcho") => Some(CmdDefKind::Publish),
        ("Std.Nav", "pushUrl" | "replaceUrl" | "clearFragment") => Some(CmdDefKind::Nav),
        _ => None,
    }
}

/// Looks THROUGH a guard/HOF wrapper —
/// the `requireAdmin model (\_ -> ( model, cmd ))` shape (shop-app), where
/// the `( model, cmd )` pair is returned from the LAST-argument thunk rather than
/// the arm's own tail. This walk is used ONLY by the pattern-2 (client-result)
/// detection, so the direct-tuple chaining analysis (pattern-1) is untouched: a
/// branch pattern-1 already settles keeps its exact classification. FAIL-CLOSED:
/// only a `Call` whose FINAL argument is a `\… -> …` lambda is treated as a
/// wrapper (its body walked); any other call shape contributes nothing (the
/// branch stays a plain wire branch).
fn collect_guarded_tail_cmd_exprs(body: &Body, e: ExprId, out: &mut Vec<ExprId>) {
    // One level per level of the tree it walks: grow the stack on demand.
    base::ensure_stack(|| {
        match &body.exprs[e] {
            Expr::Tuple(xs) if xs.len() == 2 => out.push(xs[1]),
            Expr::Let { body: b, .. } => collect_guarded_tail_cmd_exprs(body, *b, out),
            Expr::If { arms, els } => {
                for (_, t) in arms {
                    collect_guarded_tail_cmd_exprs(body, *t, out);
                }
                collect_guarded_tail_cmd_exprs(body, *els, out);
            }
            Expr::Case { branches, .. } => {
                for br in branches {
                    collect_guarded_tail_cmd_exprs(body, br.body, out);
                }
            }
            // A guard/HOF wrapper: `guard model (\_ -> ( model, cmd ))`. The returned
            // pair lives in the LAST argument's thunk body — walk it.
            Expr::Call(_, args) => {
                if let Some(last) = args.last() {
                    if let Expr::Lambda { body: lb, .. } = &body.exprs[*last] {
                        collect_guarded_tail_cmd_exprs(body, *lb, out);
                    }
                }
            }
            Expr::Lambda { body: b, .. } => collect_guarded_tail_cmd_exprs(body, *b, out),
            _ => {}
        }
    })
}

/// Statically resolve a command expression into its leaves. FAIL-CLOSED: any
/// shape the resolver cannot read becomes [`CmdLeaf::Unresolvable`], which stops
/// the triggering branch from being chained (never a silently-dropped write).
fn resolve_cmd_leaves(db: &dyn TyDb, body: &Body, e: ExprId, out: &mut Vec<CmdLeaf>) {
    let mut visited: HashSet<DefId> = HashSet::new();
    resolve_cmd_leaves_rec(db, body, e, out, 0, &mut visited);
}

/// The follow-up Msg constructor names an `update` arm's returned command
/// dispatches — every `Cmd.perform task ToMsg` reachable from the arm's tail
/// pair (through `let` / `if` / `case` / guard-wrapper / `Cmd.batch`). This is
/// the GENERAL continuation edge for the behaviour graph (`--diagram flow`), not
/// the narrow pattern-2 `client_result` subset: it reports every resolvable
/// `ToMsg` regardless of whether the branch is auto-split-chainable. Sorted +
/// deduped; empty for a branch with no resolvable continuation.
pub(crate) fn arm_continuation_msgs(db: &dyn TyDb, body: &Body, arm_body: ExprId) -> Vec<String> {
    let mut cmd_exprs: Vec<ExprId> = Vec::new();
    collect_guarded_tail_cmd_exprs(body, arm_body, &mut cmd_exprs);
    let mut out: Vec<String> = Vec::new();
    for ce in cmd_exprs {
        let mut leaves: Vec<CmdLeaf> = Vec::new();
        resolve_cmd_leaves(db, body, ce, &mut leaves);
        for leaf in leaves {
            if let CmdLeaf::Perform {
                to_msg: Some(m), ..
            } = leaf
            {
                out.push(m);
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// The recursion ceiling for command resolution through helper defs (a chain of
/// `Cmd`-returning helpers). Deeper than this falls back to `Unresolvable`.
const CMD_RESOLVE_DEPTH: usize = 12;

fn resolve_cmd_leaves_rec(
    db: &dyn TyDb,
    body: &Body,
    e: ExprId,
    out: &mut Vec<CmdLeaf>,
    depth: usize,
    visited: &mut HashSet<DefId>,
) {
    if depth > CMD_RESOLVE_DEPTH {
        out.push(CmdLeaf::Unresolvable);
        return;
    }
    match &body.exprs[e] {
        Expr::Call(callee, args) => {
            let kind_and_def = match &body.exprs[*callee] {
                Expr::Var(Res::Def(d)) => Some((cmd_def_kind(db, *d), Some(*d))),
                Expr::Var(Res::Kernel { module, func }) => {
                    cmd_kernel_kind(module.as_str(), func.as_str()).map(|k| (k, None))
                }
                _ => None,
            };
            if let Some((kind, def)) = kind_and_def {
                match kind {
                    CmdDefKind::Perform => {
                        if args.len() == 2 {
                            let to_msg = literal_ctor_name(body, db, args[1]);
                            let captures = matches!(
                                &body.exprs[args[1]],
                                Expr::Call(_, captured) if !captured.is_empty()
                            );
                            let mut tref = Refs::default();
                            collect(body, args[0], &mut tref, &CollectCtx::default());
                            let client = task_refs_client_effect(db, &tref);
                            out.push(CmdLeaf::Perform {
                                to_msg,
                                task_client_effect: client,
                                repeated: false,
                                captures,
                            });
                        } else {
                            out.push(CmdLeaf::Unresolvable);
                        }
                    }
                    CmdDefKind::Batch => {
                        if args.len() == 1 {
                            // A literal list, a let-bound list, a `List.map` over
                            // a lambda, `xs ++ ys`, `c :: cs` (see the fn).
                            resolve_cmd_list_leaves(db, body, args[0], out, depth, visited);
                        } else {
                            out.push(CmdLeaf::Unresolvable);
                        }
                    }
                    CmdDefKind::NoneCmd => out.push(CmdLeaf::NoneCmd),
                    CmdDefKind::Publish => out.push(CmdLeaf::Publish),
                    CmdDefKind::Nav => out.push(CmdLeaf::Nav),
                    CmdDefKind::Scroll => out.push(CmdLeaf::Scroll),
                    // A HELPER returning a `Cmd` (e.g. `shippedCmd o = Cmd.perform
                    // (Mailer.sendShipped o) EmailSent`) — resolve INTO its body so
                    // the perform edge is seen, not treated as opaque.
                    CmdDefKind::Other => match def {
                        Some(d) => resolve_helper_cmd(db, d, out, depth + 1, visited),
                        None => out.push(CmdLeaf::Unresolvable),
                    },
                }
                return;
            }
            // A call to a `let`-bound local function returning a `Cmd`: its
            // command is its body's. Chasing it spends depth (a recursive local
            // ends as `Unresolvable`).
            if let Expr::Var(Res::Local(l)) = &body.exprs[*callee] {
                if let Some(fb) = let_bound_fn_body(body, *l) {
                    resolve_cmd_leaves_rec(db, body, fb, out, depth + 1, visited);
                    return;
                }
            }
            out.push(CmdLeaf::Unresolvable);
        }
        // A prelude `Cmd.none` resolves to the kernel, not to a `Std.Cmd` def.
        Expr::Var(Res::Kernel { module, func }) => {
            match cmd_kernel_kind(module.as_str(), func.as_str()) {
                Some(CmdDefKind::NoneCmd) => out.push(CmdLeaf::NoneCmd),
                Some(CmdDefKind::Scroll) => out.push(CmdLeaf::Scroll),
                _ => out.push(CmdLeaf::Unresolvable),
            }
        }
        // A bare reference: `Cmd.none`, or a nullary `Cmd`-returning helper.
        Expr::Var(Res::Def(d)) => match cmd_def_kind(db, *d) {
            CmdDefKind::NoneCmd => out.push(CmdLeaf::NoneCmd),
            CmdDefKind::Nav => out.push(CmdLeaf::Nav),
            CmdDefKind::Scroll => out.push(CmdLeaf::Scroll),
            CmdDefKind::Other => resolve_helper_cmd(db, *d, out, depth + 1, visited),
            _ => out.push(CmdLeaf::Unresolvable),
        },
        // Control flow that a `Cmd`-returning helper body threads through: resolve
        // every tail branch as a command.
        Expr::Case { branches, .. } => {
            for br in branches {
                resolve_cmd_leaves_rec(db, body, br.body, out, depth, visited);
            }
        }
        Expr::If { arms, els } => {
            for (_, t) in arms {
                resolve_cmd_leaves_rec(db, body, *t, out, depth, visited);
            }
            resolve_cmd_leaves_rec(db, body, *els, out, depth, visited);
        }
        Expr::Let { body: b, .. } => resolve_cmd_leaves_rec(db, body, *b, out, depth, visited),
        // A let-bound command returned or batched BY NAME (`let sends = … in
        // ( m, sends )`): resolve the bound expression. Chasing a name spends
        // depth, so a cyclic or runaway alias chain ends as `Unresolvable`.
        Expr::Var(Res::Local(l)) => match let_bound_expr(body, *l) {
            Some(bound) => resolve_cmd_leaves_rec(db, body, bound, out, depth + 1, visited),
            None => out.push(CmdLeaf::Unresolvable),
        },
        _ => out.push(CmdLeaf::Unresolvable),
    }
}

/// The expression a plain single-binder, parameterless `let` binds to local `l`
/// (`x = expr`), searched over every `let` in `body` (a `LocalId` is unique in
/// its body). `None` for a lambda / case / function parameter, a destructure,
/// or a local function (`f x = …`).
fn let_bound_expr(body: &Body, l: LocalId) -> Option<ExprId> {
    for (_, expr) in body.exprs.iter() {
        if let Expr::Let { defs, .. } = expr {
            for d in defs {
                if d.params.is_empty()
                    && d.pat.is_none()
                    && d.binders.len() == 1
                    && d.binders[0].1 == l
                {
                    return Some(d.body);
                }
            }
        }
    }
    None
}

/// The body of the local FUNCTION a `let` binds to `l`: `refuse msg = …` (a
/// let def with parameters) or `refuse = \msg -> …` (a parameterless let bound
/// to a lambda). A call `refuse "x"` then returns what that body returns, so a
/// reader of the call's command reads the body. The body's references to the
/// function's parameters stay unresolved (a parameter is not a `let`), so a
/// `Cmd.perform task toMsg` whose `toMsg` is a parameter is still read as an
/// unknown constructor (fail closed). `None` for anything else.
fn let_bound_fn_body(body: &Body, l: LocalId) -> Option<ExprId> {
    for (_, expr) in body.exprs.iter() {
        if let Expr::Let { defs, .. } = expr {
            for d in defs {
                if d.pat.is_none() && d.binders.len() == 1 && d.binders[0].1 == l {
                    if !d.params.is_empty() {
                        return Some(d.body);
                    }
                    if let Expr::Lambda { body: lb, .. } = &body.exprs[d.body] {
                        return Some(*lb);
                    }
                    return None;
                }
            }
        }
    }
    None
}

/// Is `callee` the stdlib list function whose kernel symbol is `sym`
/// (`List.map` → `List_map`)? Matches both a `Sky.Core.List` def (a
/// `Ffi.kernel` alias) and a direct kernel reference.
fn is_list_kernel(db: &dyn TyDb, body: &Body, callee: ExprId, sym: &str) -> bool {
    match &body.exprs[callee] {
        Expr::Var(Res::Def(d)) => def_is_kernel_alias_to(db, *d, &[sym]),
        Expr::Var(Res::Kernel { module, func }) => {
            module.as_str().rsplit('.').next() == Some("List")
                && format!("List_{}", func.as_str()) == sym
        }
        _ => false,
    }
}

/// Resolve a `List (Cmd msg)` expression — the argument of `Cmd.batch` — into
/// its command leaves. A literal list resolves element by element; a let-bound
/// list follows its binding; `xs ++ ys` and `c :: cs` resolve both sides; and
/// `List.map f xs` / `List.indexedMap f xs` resolve `f`'s body (a lambda or a
/// top-level helper) as ONE command whose perform leaves are marked
/// `repeated` (they run once per element). Any other shape is `Unresolvable`
/// (fail closed).
fn resolve_cmd_list_leaves(
    db: &dyn TyDb,
    body: &Body,
    e: ExprId,
    out: &mut Vec<CmdLeaf>,
    depth: usize,
    visited: &mut HashSet<DefId>,
) {
    if depth > CMD_RESOLVE_DEPTH {
        out.push(CmdLeaf::Unresolvable);
        return;
    }
    match &body.exprs[e] {
        Expr::List(xs) => {
            for x in xs {
                resolve_cmd_leaves_rec(db, body, *x, out, depth, visited);
            }
        }
        Expr::Var(Res::Local(l)) => match let_bound_expr(body, *l) {
            Some(bound) => resolve_cmd_list_leaves(db, body, bound, out, depth + 1, visited),
            None => out.push(CmdLeaf::Unresolvable),
        },
        Expr::Let { body: b, .. } => resolve_cmd_list_leaves(db, body, *b, out, depth, visited),
        // A list chosen by a condition (`ownerAlert = if owner then [ … ] else
        // []`): the commands are the union of every branch's list. The reader
        // claims constructors, not counts, so a branch that does not run only
        // widens the set (a superset is sound for the follow-up wire).
        Expr::If { arms, els } => {
            for (_, t) in arms {
                resolve_cmd_list_leaves(db, body, *t, out, depth, visited);
            }
            resolve_cmd_list_leaves(db, body, *els, out, depth, visited);
        }
        Expr::Case { branches, .. } => {
            for br in branches {
                resolve_cmd_list_leaves(db, body, br.body, out, depth, visited);
            }
        }
        // A list returned by a `let`-bound local function (`alerts owner`).
        Expr::Call(callee, _)
            if matches!(&body.exprs[*callee], Expr::Var(Res::Local(l))
                if let_bound_fn_body(body, *l).is_some()) =>
        {
            let Expr::Var(Res::Local(l)) = &body.exprs[*callee] else {
                unreachable!("guarded above")
            };
            let fb = let_bound_fn_body(body, *l).expect("guarded above");
            resolve_cmd_list_leaves(db, body, fb, out, depth + 1, visited);
        }
        Expr::Binop { op, lhs, rhs, .. } if op.as_str() == "++" => {
            resolve_cmd_list_leaves(db, body, *lhs, out, depth, visited);
            resolve_cmd_list_leaves(db, body, *rhs, out, depth, visited);
        }
        Expr::Binop { op, lhs, rhs, .. } if op.as_str() == "::" => {
            resolve_cmd_leaves_rec(db, body, *lhs, out, depth, visited);
            resolve_cmd_list_leaves(db, body, *rhs, out, depth, visited);
        }
        Expr::Call(callee, args)
            if args.len() == 2
                && (is_list_kernel(db, body, *callee, "List_map")
                    || is_list_kernel(db, body, *callee, "List_indexedMap")) =>
        {
            let mut inner: Vec<CmdLeaf> = Vec::new();
            match &body.exprs[args[0]] {
                Expr::Lambda { body: lb, .. } => {
                    resolve_cmd_leaves_rec(db, body, *lb, &mut inner, depth + 1, visited)
                }
                Expr::Var(Res::Def(d)) => {
                    resolve_helper_cmd(db, *d, &mut inner, depth + 1, visited)
                }
                _ => inner.push(CmdLeaf::Unresolvable),
            }
            for leaf in inner {
                out.push(match leaf {
                    CmdLeaf::Perform {
                        to_msg,
                        task_client_effect,
                        captures,
                        ..
                    } => CmdLeaf::Perform {
                        to_msg,
                        task_client_effect,
                        repeated: true,
                        captures,
                    },
                    other => other,
                });
            }
        }
        _ => out.push(CmdLeaf::Unresolvable),
    }
}

/// Resolve a helper def `d` (whose result is a `Cmd msg`) into its command
/// leaves, by walking its own body. Cycle- and depth-bounded (fail-closed to
/// `Unresolvable`). `Std.Cmd` / `Std.Spa` helpers are not walked here — those are
/// caught by `cmd_def_kind` (the kernel aliases) before reaching this.
fn resolve_helper_cmd(
    db: &dyn TyDb,
    d: DefId,
    out: &mut Vec<CmdLeaf>,
    depth: usize,
    visited: &mut HashSet<DefId>,
) {
    if !visited.insert(d) || depth > CMD_RESOLVE_DEPTH {
        out.push(CmdLeaf::Unresolvable);
        return;
    }
    let Some(loc) = db.def_loc(d) else {
        out.push(CmdLeaf::Unresolvable);
        return;
    };
    let Some(hbody) = db.elaborated_body_of(loc.module, d) else {
        out.push(CmdLeaf::Unresolvable);
        return;
    };
    let hbody: &Body = &hbody;
    let Some(root) = hbody.root else {
        out.push(CmdLeaf::Unresolvable);
        return;
    };
    resolve_cmd_leaves_rec(db, hbody, root, out, depth, visited);
    // Path-scoped cycle guard: a sibling call to the SAME helper (a `Cmd.batch`
    // with two `shippedCmd` calls) must still resolve — only a self-referential
    // cycle is blocked.
    visited.remove(&d);
}

/// Collect the tail-position command LEAVES of an arm/helper body, each TAGGED
/// with whether it was reached THROUGH a higher-order guard wrapper. This is the
/// TRANSITIVE twin of [`collect_tail_cmd_exprs_tagged`] + [`resolve_cmd_leaves`]:
/// it follows the SAME tail scaffolding (tuple / let / if / case / guard-wrapper
/// lambda) AND, additionally, a WHOLE-ARM helper delegate `f a0 … an` that returns
/// `( model, cmd )` — crossing INTO `f`'s body to find its OWN tail command. That
/// last case is what lets a continuation whose arm delegates to a helper (the
/// shop-app `handleFinalize` / `createOrder` shape, the `record v model`
/// fixture) contribute its FURTHER perform continuations, so a 3+-hop all-server
/// chain settles transitively. Depth- and cycle-bounded (a helper already on the
/// path, or a delegation chain deeper than `CMD_RESOLVE_DEPTH`, yields
/// [`CmdLeaf::Unresolvable`] — fail-closed). FAIL-CLOSED on every unrecognised
/// shape: it contributes NOTHING, so the caller sees no leaf and treats the arm
/// as dirty, exactly as before this change. The guard-wrapper branch is checked
/// BEFORE the whole-arm-delegate branch, so a `guard model (\_ -> …)` keeps its
/// stricter (guarded) treatment and a plain delegate `record v model` is crossed.
fn collect_tail_cmd_leaves_tagged(
    db: &dyn TyDb,
    body: &Body,
    e: ExprId,
    guarded: bool,
    out: &mut Vec<(CmdLeaf, bool)>,
    depth: usize,
    visited: &mut HashSet<DefId>,
) {
    if depth > CMD_RESOLVE_DEPTH {
        out.push((CmdLeaf::Unresolvable, guarded));
        return;
    }
    match &body.exprs[e] {
        // A DIRECT `( model, cmd )` tail — resolve the command's leaves (which
        // already follows `Cmd`-returning helpers + literal-list batches), each
        // tagged with the current guarded state.
        Expr::Tuple(xs) if xs.len() == 2 => {
            let mut leaves: Vec<CmdLeaf> = Vec::new();
            resolve_cmd_leaves(db, body, xs[1], &mut leaves);
            for l in leaves {
                out.push((l, guarded));
            }
        }
        Expr::Let { body: b, .. } => {
            collect_tail_cmd_leaves_tagged(db, body, *b, guarded, out, depth, visited)
        }
        Expr::If { arms, els } => {
            for (_, t) in arms {
                collect_tail_cmd_leaves_tagged(db, body, *t, guarded, out, depth, visited);
            }
            collect_tail_cmd_leaves_tagged(db, body, *els, guarded, out, depth, visited);
        }
        Expr::Case { branches, .. } => {
            for br in branches {
                collect_tail_cmd_leaves_tagged(db, body, br.body, guarded, out, depth, visited);
            }
        }
        Expr::Lambda { body: b, .. } => {
            collect_tail_cmd_leaves_tagged(db, body, *b, guarded, out, depth, visited)
        }
        // A let-bound `( model, cmd )` pair returned BY NAME (`badCreds`):
        // resolve its binding. Chasing a name spends depth (a cycle ends as
        // `Unresolvable`); a name that is not a plain `let` (a parameter)
        // contributes nothing, as before.
        Expr::Var(Res::Local(l)) => {
            if let Some(bound) = let_bound_expr(body, *l) {
                collect_tail_cmd_leaves_tagged(db, body, bound, guarded, out, depth + 1, visited)
            }
        }
        Expr::Call(callee, args) => {
            // A guard/HOF wrapper: `guard model (\_ -> ( model, cmd ))` — the pair
            // lives in the LAST argument's thunk body; walk it, TAGGED guarded.
            if let Some(last) = args.last() {
                if let Expr::Lambda { body: lb, .. } = &body.exprs[*last] {
                    collect_tail_cmd_leaves_tagged(db, body, *lb, true, out, depth, visited);
                    return;
                }
            }
            // A WHOLE-ARM delegate `f a0 … an` returning `( model, cmd )` — cross
            // INTO `f`'s body and resolve ITS tail command. Preserves `guarded`:
            // a delegate reached from inside a guard thunk stays guarded.
            if let Expr::Var(Res::Def(d)) = &body.exprs[*callee] {
                collect_delegate_tail_cmd_leaves(db, *d, guarded, out, depth + 1, visited);
                return;
            }
            // A `let`-bound local function returning `( model, cmd )` (`refuse
            // msg = ( { model | … }, Cmd.none )`, then `refuse "…"` in a tail):
            // its body's tail command is the call's. It contributed nothing
            // before, so a perform inside such a helper was never seen.
            if let Expr::Var(Res::Local(l)) = &body.exprs[*callee] {
                if let Some(fb) = let_bound_fn_body(body, *l) {
                    collect_tail_cmd_leaves_tagged(db, body, fb, guarded, out, depth + 1, visited);
                    return;
                }
            }
            // Any other call shape contributes nothing (fail-closed).
        }
        _ => {}
    }
}

/// Cross into a WHOLE-ARM delegate helper `d` (which returns `( model, cmd )`) and
/// resolve its OWN tail command leaves. Path-scoped cycle guard + depth ceiling
/// mirror [`resolve_helper_cmd`]; a body we cannot read yields
/// [`CmdLeaf::Unresolvable`] (fail-closed).
fn collect_delegate_tail_cmd_leaves(
    db: &dyn TyDb,
    d: DefId,
    guarded: bool,
    out: &mut Vec<(CmdLeaf, bool)>,
    depth: usize,
    visited: &mut HashSet<DefId>,
) {
    if !visited.insert(d) || depth > CMD_RESOLVE_DEPTH {
        out.push((CmdLeaf::Unresolvable, guarded));
        return;
    }
    let hbody = db
        .def_loc(d)
        .and_then(|loc| db.elaborated_body_of(loc.module, d));
    match hbody.as_ref().and_then(|b| b.root.map(|root| (&**b, root))) {
        Some((hbody, root)) => {
            collect_tail_cmd_leaves_tagged(db, hbody, root, guarded, out, depth, visited)
        }
        None => out.push((CmdLeaf::Unresolvable, guarded)),
    }
    // Path-scoped: a sibling delegate to the SAME helper still resolves.
    visited.remove(&d);
}

/// Whether an `update` arm reaches code that runs only in the client: a
/// client-effect kernel (`Std.Native`, and with `withClientCrypto` the
/// device-key members), directly or through a callee.
fn arm_reaches_client_only(db: &dyn TyDb, graph: &Graph, body: &Body, e: ExprId) -> bool {
    let mut acc = Refs::default();
    let ctx = CollectCtx {
        client_crypto: graph.client_crypto,
        ..CollectCtx::default()
    };
    collect(body, e, &mut acc, &ctx);
    if !acc.client_kernels.is_empty() {
        return true;
    }
    if graph.families_for(&acc).iter().any(|f| {
        CLIENT_EFFECT_KERNELS.contains(&f.as_str())
            || (graph.client_crypto && CLIENT_CRYPTO_FAMILIES.contains(&f.as_str()))
    }) {
        return true;
    }
    let mut visited: HashSet<DefId> = HashSet::new();
    acc.callees
        .iter()
        .any(|c| def_reaches_client_effect(db, *c, &mut visited))
}

/// Whether a task's collected refs reach a `Std.Native` CLIENT effect — directly
/// (`client_kernels`) or transitively through a callee. A client effect cannot
/// run server-side (its `!js` stub returns `Err`), so a chain containing one is
/// NOT chained (G5 fail-closed).
///
/// A task that also reaches a SERVER effect runs on the server as a whole, so
/// a client-effect family with a real server side
/// ([`SERVER_CAPABLE_CLIENT_EFFECTS`]) does not make it a client task: there
/// the family answers as the server does in Sky.Live. `Suites.score` in
/// examples/75-ai-everywhere opens the database and replays a device
/// recording through `Device.provider`, and its server arm's follow-up was
/// read as a `Std.Native` residual the split could not extract.
fn task_refs_client_effect(db: &dyn TyDb, tref: &Refs) -> bool {
    let mut families: BTreeSet<String> = BTreeSet::new();
    let mut server = false;
    let mut visited: HashSet<DefId> = HashSet::new();
    task_effect_sides(db, tref, &mut families, &mut server, &mut visited);
    if families.is_empty() {
        return false;
    }
    !(server
        && families
            .iter()
            .all(|f| SERVER_CAPABLE_CLIENT_EFFECTS.contains(&f.as_str())))
}

/// The client-effect families a task reaches, and whether it reaches a server
/// effect, directly or through its callees.
fn task_effect_sides(
    db: &dyn TyDb,
    acc: &Refs,
    families: &mut BTreeSet<String>,
    server: &mut bool,
    visited: &mut HashSet<DefId>,
) {
    for (m, _) in &acc.client_kernels {
        families.insert(m.clone());
    }
    if !acc.server_kernels.is_empty() || acc.foreign {
        *server = true;
    }
    for c in &acc.callees {
        if !visited.insert(*c) {
            continue;
        }
        let Some(loc) = db.def_loc(*c) else {
            continue;
        };
        if db.module_name(loc.module) == "Std.Spa" {
            continue;
        }
        let Some(body) = db.elaborated_body_of(loc.module, *c) else {
            continue;
        };
        let body: &Body = &body;
        let Some(root) = body.root else {
            continue;
        };
        let mut inner = Refs::default();
        collect(body, root, &mut inner, &CollectCtx::default());
        task_effect_sides(db, &inner, families, server, visited);
    }
}

/// Whether evaluating `d`'s body reaches a `Std.Native` CLIENT effect through its
/// callees — the client-effect twin of [`def_reaches_genuine_effect`].
fn def_reaches_client_effect(db: &dyn TyDb, d: DefId, visited: &mut HashSet<DefId>) -> bool {
    if !visited.insert(d) {
        return false;
    }
    let Some(loc) = db.def_loc(d) else {
        return false;
    };
    // `Std.Spa`'s client-boundary helpers are pure client leaves (mirrors
    // build_graph) — never a Native effect.
    if db.module_name(loc.module) == "Std.Spa" {
        return false;
    }
    let Some(body) = db.elaborated_body_of(loc.module, d) else {
        return false;
    };
    let body: &Body = &body;
    let Some(root) = body.root else {
        return false;
    };
    let mut acc = Refs::default();
    collect(body, root, &mut acc, &CollectCtx::default());
    if !acc.client_kernels.is_empty() {
        return true;
    }
    acc.callees
        .iter()
        .any(|c| def_reaches_client_effect(db, *c, visited))
}

/// v0.33.0 P2: every constructor name an app definition builds, with the
/// definitions that build it: an
/// expression that names it (`Delete id`, `onClick Save`, `List.map Pick xs`,
/// `Cmd.perform t Loaded`), anywhere in the app's modules (the view, the
/// subscriptions, `init`, the hooks, every `update` arm and every helper).
/// A pattern is not a use. A server Msg outside this set is sent by nothing
/// the page runs, so the backend refuses it (docs/skyspa/auto-split.md §30).
pub fn constructed_anywhere(
    db: &dyn TyDb,
    check_ids: &[ModuleId],
) -> BTreeMap<String, BTreeSet<DefId>> {
    let mut out: BTreeMap<String, BTreeSet<DefId>> = BTreeMap::new();
    for m in check_ids {
        let resolved = db.resolve(*m);
        for td in &resolved.top_defs {
            let Some(body) = db.elaborated_body_of(*m, td.def) else {
                continue;
            };
            for (_, x) in body.exprs.iter() {
                if let Expr::Var(Res::Ctor(c)) = x {
                    if let Some(l) = db.def_loc(c.def) {
                        out.entry(l.name.as_str().to_string())
                            .or_default()
                            .insert(td.def);
                    }
                }
            }
        }
    }
    out
}

/// Record every constructor NAME (`Res::Ctor`) built directly in `e`'s subtree.
fn walk_ctor_names(db: &dyn TyDb, body: &Body, e: ExprId, out: &mut BTreeSet<String>) {
    // One level per level of the tree it walks: grow the stack on demand.
    base::ensure_stack(|| match &body.exprs[e] {
        Expr::Var(Res::Ctor(c)) => {
            if let Some(l) = db.def_loc(c.def) {
                out.insert(l.name.as_str().to_string());
            }
        }
        Expr::List(xs) | Expr::Tuple(xs) => {
            for x in xs {
                walk_ctor_names(db, body, *x, out);
            }
        }
        Expr::Record(fields) => {
            for (_, x) in fields {
                walk_ctor_names(db, body, *x, out);
            }
        }
        Expr::Update { base, fields } => {
            walk_ctor_names(db, body, *base, out);
            for (_, x) in fields {
                walk_ctor_names(db, body, *x, out);
            }
        }
        Expr::Negate(x) | Expr::Access(x, _) => walk_ctor_names(db, body, *x, out),
        Expr::Lambda { body: b, .. } => walk_ctor_names(db, body, *b, out),
        Expr::Call(callee, args) => {
            walk_ctor_names(db, body, *callee, out);
            for a in args {
                walk_ctor_names(db, body, *a, out);
            }
        }
        Expr::Binop { lhs, rhs, .. } => {
            walk_ctor_names(db, body, *lhs, out);
            walk_ctor_names(db, body, *rhs, out);
        }
        Expr::If { arms, els } => {
            for (c, t) in arms {
                walk_ctor_names(db, body, *c, out);
                walk_ctor_names(db, body, *t, out);
            }
            walk_ctor_names(db, body, *els, out);
        }
        Expr::Let { defs, body: b } => {
            for d in defs {
                walk_ctor_names(db, body, d.body, out);
            }
            walk_ctor_names(db, body, *b, out);
        }
        Expr::Case { subject, branches } => {
            walk_ctor_names(db, body, *subject, out);
            for br in branches {
                walk_ctor_names(db, body, br.body, out);
            }
        }
        _ => {}
    })
}

/// Every constructor a top-level def BUILDS, transitively through its callees.
/// Over-approximates (follows every reachable def) — the set is used to KEEP a
/// Msg client-side, so including more only keeps more (never drops a live arm).
/// Msg constructors the CLIENT builds outside `view` / `subscriptions` / the
/// client `update` arms: `init` (its first-load command, e.g.
/// `Cmd.perform (File.readFile …) GotItems`) and the argument of
/// `App.withOnNavigate` / `Spa.withOnNavigate`. A Msg built there reaches the
/// client `update`, so it must never be pruned as server-internal: before this,
/// a chain whose continuation `init` also dispatched was pruned from the client
/// `Msg`, and the synthesised client `init` failed with an undefined name.
fn client_hook_ctors(
    db: &skydb::SkyDatabase,
    check_ids: &[ModuleId],
    entry: ModuleId,
) -> BTreeSet<String> {
    let mut out: BTreeSet<String> = BTreeSet::new();
    let mut vis: HashSet<DefId> = HashSet::new();
    if let Some(i) = find_config_field_def(db, check_ids, entry, "init") {
        collect_constructed_ctors(db, i, &mut out, &mut vis);
    }
    let mut hooks: Vec<DefId> = Vec::new();
    for m in ["Std.App", "Std.Spa"] {
        if let Some(mid) = db.module_by_name(m) {
            if let Some(d) = def_by_name(db, mid, "withOnNavigate") {
                hooks.push(d);
            }
        }
    }
    if hooks.is_empty() {
        return out;
    }
    for mid in check_ids {
        for body in ty::elaborated_bodies(db, *mid) {
            let body: &Body = &body;
            for (_, expr) in body.exprs.iter() {
                if let Expr::Call(callee, args) = expr {
                    if let Expr::Var(Res::Def(d)) = &body.exprs[*callee] {
                        if hooks.contains(d) {
                            if let Some(a) = args.first() {
                                expr_constructed_ctors(db, body, *a, &mut out);
                            }
                        }
                    }
                }
            }
        }
    }
    out
}

fn collect_constructed_ctors(
    db: &dyn TyDb,
    def: DefId,
    out: &mut BTreeSet<String>,
    visited: &mut HashSet<DefId>,
) {
    // One level per level of the tree it walks: grow the stack on demand.
    base::ensure_stack(|| {
        if !visited.insert(def) {
            return;
        }
        let Some(loc) = db.def_loc(def) else {
            return;
        };
        let Some(body) = db.elaborated_body_of(loc.module, def) else {
            return;
        };
        let body: &Body = &body;
        let Some(root) = body.root else {
            return;
        };
        walk_ctor_names(db, body, root, out);
        let mut acc = Refs::default();
        collect(body, root, &mut acc, &CollectCtx::default());
        for c in acc.callees {
            collect_constructed_ctors(db, c, out, visited);
        }
    })
}

/// The constructor `DefId`s of the server-internal Msgs, read from the
/// `update` case arms that match them (identity, never a bare name: another
/// union may have a constructor of the same name).
fn server_internal_ctor_defs(body: &Body, server_internal: &[String]) -> HashSet<DefId> {
    let mut out = HashSet::new();
    if server_internal.is_empty() {
        return out;
    }
    for (_, p) in body.pats.iter() {
        if let Pattern::Ctor {
            ctor: Some(c),
            name,
            ..
        } = p
        {
            if server_internal.iter().any(|s| s == name.as_str()) {
                out.insert(c.def);
            }
        }
    }
    out
}

/// Taint every app top-level def that builds a server-internal Msg
/// (`internal`), and every def that calls one, to a fixpoint. Such a def can
/// only run inside a server chain: the client `Msg` union has no
/// server-internal constructor, so a client copy of it would not build
/// (`[E1001]` in generated code). The configured entry points are skipped as in
/// the main taint pass (their server arms are split out). A client entry point
/// (`init`, `subscriptions`) that still reaches such a def is refused here,
/// naming the def and the constructor.
fn taint_server_internal_builders(
    db: &skydb::SkyDatabase,
    graph: &Graph,
    check_ids: &[ModuleId],
    entry: ModuleId,
    entry_points: &HashSet<DefId>,
    internal: &HashSet<DefId>,
    tainted: &mut Vec<TaintedBinding>,
) -> Result<(), String> {
    if internal.is_empty() {
        return Ok(());
    }
    let ctor_name = |c: DefId| {
        db.def_loc(c)
            .map(|l| l.name.as_str().to_string())
            .unwrap_or_else(|| "<constructor>".into())
    };
    let def_name = |d: DefId| {
        db.def_loc(d)
            .map(|l| format!("{}.{}", db.module_name(l.module), l.name.as_str()))
            .unwrap_or_else(|| "<def>".into())
    };
    // Seeds: a def whose own body names a server-internal constructor.
    let mut builds: HashMap<DefId, String> = HashMap::new();
    let mut top: Vec<(ModuleId, DefId)> = Vec::new();
    for mid in check_ids {
        for td in &db.resolve(*mid).top_defs {
            top.push((*mid, td.def));
        }
    }
    for (mid, d) in &top {
        if entry_points.contains(d) {
            continue;
        }
        let Some(body) = db.elaborated_body_of(*mid, *d) else {
            continue;
        };
        let hit = body.exprs.iter().find_map(|(_, e)| match e {
            Expr::Var(Res::Ctor(c)) if internal.contains(&c.def) => Some(c.def),
            _ => None,
        });
        if let Some(c) = hit {
            builds.insert(*d, ctor_name(c));
        }
    }
    if builds.is_empty() {
        return Ok(());
    }
    // Callers, to a fixpoint (a pure wrapper of the helper is server-only too).
    loop {
        let mut changed = false;
        for (_, d) in &top {
            if entry_points.contains(d) || builds.contains_key(d) {
                continue;
            }
            let Some(n) = graph.nodes.get(d) else {
                continue;
            };
            if let Some(c) = n.callees.iter().find(|c| builds.contains_key(*c)) {
                let ctor = builds[c].clone();
                builds.insert(*d, ctor);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    // A client entry point must not reach one.
    for field in ["init", "subscriptions"] {
        let Some(d) = find_config_field_def(db, check_ids, entry, field) else {
            continue;
        };
        let Some(n) = graph.nodes.get(&d) else {
            continue;
        };
        let mut hits: Vec<&DefId> = n
            .callees
            .iter()
            .filter(|c| builds.contains_key(*c))
            .collect();
        hits.sort_by_key(|c| def_name(**c));
        if let Some(c) = hits.first() {
            return Err(format!(
                "sky.spa: `{}` calls `{}`, which builds the Msg `{}`. That Msg runs only on the \
                 server, inside a server chain, so the client has no such constructor and cannot \
                 run `{}`. Call it only from a server `update` arm, or dispatch the Msg from the \
                 client so it stays a client Msg.",
                def_name(d),
                def_name(**c),
                builds[*c],
                def_name(**c),
            ));
        }
    }
    let have: HashSet<(String, String)> = tainted
        .iter()
        .map(|t| (t.module.clone(), t.name.clone()))
        .collect();
    for (mid, d) in &top {
        let Some(ctor) = builds.get(d) else {
            continue;
        };
        let Some(loc) = db.def_loc(*d) else {
            continue;
        };
        let module = db.module_name(*mid).to_string();
        let name = loc.name.as_str().to_string();
        if have.contains(&(module.clone(), name.clone())) {
            continue;
        }
        tainted.push(TaintedBinding {
            module,
            name,
            reason: format!(
                "builds the server-internal Msg `{ctor}` (it runs only inside a server chain)"
            ),
        });
    }
    tainted.sort_by(|a, b| {
        (a.module.clone(), a.name.clone()).cmp(&(b.module.clone(), b.name.clone()))
    });
    Ok(())
}

/// Every constructor built by an EXPRESSION (a client arm body), transitively.
fn expr_constructed_ctors(db: &dyn TyDb, body: &Body, e: ExprId, out: &mut BTreeSet<String>) {
    walk_ctor_names(db, body, e, out);
    let mut acc = Refs::default();
    collect(body, e, &mut acc, &CollectCtx::default());
    let mut visited: HashSet<DefId> = HashSet::new();
    for c in acc.callees {
        collect_constructed_ctors(db, c, out, &mut visited);
    }
}

/// Phase 1 + Phase 2: classify the server-internal Msgs and widen the chaining
/// branches' RPC I/O to the UNION over their server-internal continuation arms.
///
/// A Msg is SERVER-INTERNAL iff it is the `toMsg` of a server arm's
/// `Cmd.perform`/`Cmd.batch` AND it is constructed NOWHERE on the client (not
/// in `view`, `subscriptions`, nor any client arm) AND it is not itself a wire
/// (server RPC) branch. A server branch CHAINS iff its whole transitive command
/// chain is statically resolvable, contains ≥1 perform, and contains no publish
/// leaf, no client-effect perform, and no ambiguous continuation (a toMsg that
/// is a wire branch or is also client-constructed). FAIL-CLOSED throughout: any
/// shape the analysis cannot fully resolve leaves the branch UNCHAINED (today's
/// behaviour) with a loud warning, and keeps every Msg it could not prove
/// server-internal OUT of the drop set.
#[allow(clippy::too_many_arguments)]
fn compute_server_chaining(
    db: &skydb::SkyDatabase,
    graph: &Graph,
    umod: ModuleId,
    body: &Body,
    view_def: Option<DefId>,
    subs_def: Option<DefId>,
    extra_client: &BTreeSet<String>,
    keep_on_server: &BTreeSet<String>,
    branches: &mut [BranchVerdict],
) -> ServerChaining {
    let mut out = ServerChaining::default();
    let Some(root) = body.root else {
        return out;
    };
    // Locate the update's `case msg of` (same spine walk classify uses).
    let mut throwaway = Refs::default();
    let Some(case_expr) = find_top_case(body, root, &mut throwaway, &CollectCtx::default()) else {
        return out;
    };
    let Expr::Case { branches: arms, .. } = &body.exprs[case_expr] else {
        return out;
    };
    let model_local = model_param_local(body);
    let src = db.module_parse(umod).syntax().text().to_string();

    // Head ctor → arm indices (a Msg like `Reloaded` owns its Ok/Err arms).
    let mut arms_by_ctor: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, arm) in arms.iter().enumerate() {
        if let Some(k) = arm_ctor_key(body, arm.pat) {
            arms_by_ctor.entry(k).or_default().push(i);
        }
    }

    // Every Msg head that has ≥1 `update` arm.
    let all_heads: Vec<String> = arms_by_ctor.keys().cloned().collect();

    // `client_dispatched` — every Msg the CLIENT can construct: built by `view`,
    // `subscriptions`, or a CLIENT-classified arm body (all transitive). This is
    // the authority on "the client dispatches this Msg". Over-approximated, so a
    // Msg wrongly kept out of the drop set is safe; a Msg wrongly pruned would
    // break client dispatch, so we include MORE here, never fewer.
    let server_head_set: HashSet<String> = branches
        .iter()
        .filter(|b| b.server)
        .map(|b| pattern_head_ctor(&b.msg))
        .collect();
    let mut client_dispatched: BTreeSet<String> = BTreeSet::new();
    let mut vis: HashSet<DefId> = HashSet::new();
    if let Some(v) = view_def {
        collect_constructed_ctors(db, v, &mut client_dispatched, &mut vis);
    }
    if let Some(s) = subs_def {
        collect_constructed_ctors(db, s, &mut client_dispatched, &mut vis);
    }
    // `init` and the navigation hook also construct Msgs in the CLIENT (the
    // first-load command, a route change); see [`client_hook_ctors`].
    client_dispatched.extend(extra_client.iter().cloned());
    for arm in arms.iter() {
        let head = arm_ctor_key(body, arm.pat);
        let is_server = head
            .as_ref()
            .map(|h| server_head_set.contains(h))
            .unwrap_or(false);
        if !is_server {
            // A CLIENT arm (or a non-ctor arm) — the Msgs it constructs are
            // client-dispatched (a client re-dispatch).
            expr_constructed_ctors(db, body, arm.body, &mut client_dispatched);
        }
    }

    // Per-head command shape: the clean perform continuations, and whether the
    // head is "dirty" (a shape that cannot fully settle server-side).
    struct HeadInfo {
        clean_conts: Vec<String>,
        dirty: bool,
        has_perform: bool,
    }
    // `mid_chain` — the server heads that a SERVER arm performs into and the
    // client never dispatches: the hops of a multi-hop chain (`Navigated` ->
    // `GotIndex`, where `GotIndex` reads a file). Such a chain's root is a hold
    // RPC (§20): nothing runs on the client between its hops, so a client-pure
    // continuation of a mid-chain hop reads no stale model when it settles on
    // the server, and settling it there keeps the whole chain in ONE round trip.
    // Only a ROOT's own client-pure continuation runs in the client (the rule in
    // the DIRECT arm below), where it arrives while other Msgs may have run.
    let mut mid_chain: HashSet<String> = HashSet::new();
    for h in server_head_set.iter() {
        let Some(idxs) = arms_by_ctor.get(h) else {
            continue;
        };
        for &ai in idxs {
            let mut leaves: Vec<(CmdLeaf, bool)> = Vec::new();
            let mut visited: HashSet<DefId> = HashSet::new();
            collect_tail_cmd_leaves_tagged(
                db,
                body,
                arms[ai].body,
                false,
                &mut leaves,
                0,
                &mut visited,
            );
            for (leaf, _) in leaves {
                if let CmdLeaf::Perform {
                    to_msg: Some(m), ..
                } = leaf
                {
                    if server_head_set.contains(&m) && !client_dispatched.contains(&m) {
                        mid_chain.insert(m);
                    }
                }
            }
        }
    }
    let head_info = |head: &str| -> HeadInfo {
        let mut clean_conts: Vec<String> = Vec::new();
        let mut dirty = false;
        let mut has_perform = false;
        if let Some(idxs) = arms_by_ctor.get(head) {
            for &ai in idxs {
                // Tagged tail-cmd walk: a DIRECT `( model, cmd )` pair is tagged
                // `false`; a pair returned THROUGH a guard/HOF wrapper (`GUARD
                // model (\_ -> …)`) is tagged `true`. A direct perform keeps
                // today's exact rule; a guarded perform feeds the chain ONLY when
                // its continuation is a SERVER head, so an all-server guard-wrapped
                // chain settles while a guard-wrapped CLIENT-result perform is
                // left untouched for pattern-2.
                // TRANSITIVE tail-cmd resolution: follows the SAME tail
                // scaffolding as the direct walk PLUS a whole-arm helper delegate
                // `record v model` returning `( model, cmd )` — crossing into the
                // helper so a continuation whose own arm spawns further performs
                // (a 3+-hop chain) contributes its leaves rather than reading as
                // an empty (dirty) pair. Fail-closed: an unresolvable delegate
                // yields `Unresolvable`, still dirty.
                let mut cmd_leaves: Vec<(CmdLeaf, bool)> = Vec::new();
                let mut cmd_visited: HashSet<DefId> = HashSet::new();
                collect_tail_cmd_leaves_tagged(
                    db,
                    body,
                    arms[ai].body,
                    false,
                    &mut cmd_leaves,
                    0,
                    &mut cmd_visited,
                );
                if cmd_leaves.is_empty() {
                    dirty = true; // no isolable `( model, cmd )` pair
                    continue;
                }
                // `arm_contributed` — the arm fed at least one leaf into the
                // pattern-1 analysis. `arm_guarded_skip` — the arm had a guarded
                // perform we deliberately left for pattern-2. A guarded-only arm
                // that contributes nothing keeps the pre-change `dirty`: the
                // direct walk saw no pair before this change, so it was dirty.
                let mut arm_contributed = false;
                let mut arm_guarded_skip = false;
                {
                    for (leaf, guarded) in cmd_leaves {
                        match leaf {
                            CmdLeaf::NoneCmd => arm_contributed = true,
                            // A per-element perform (`Cmd.batch (List.map …)`) runs
                            // an unknown number of times: not a chain step, exactly
                            // as the opaque batch it was read as before.
                            CmdLeaf::Publish
                            | CmdLeaf::Nav
                            | CmdLeaf::Scroll
                            | CmdLeaf::Unresolvable
                            | CmdLeaf::Perform { repeated: true, .. } => {
                                dirty = true;
                                arm_contributed = true;
                            }
                            CmdLeaf::Perform {
                                to_msg,
                                task_client_effect,
                                ..
                            } if !guarded => {
                                // DIRECT perform — today's rule, unchanged.
                                has_perform = true;
                                arm_contributed = true;
                                match to_msg {
                                    _ if task_client_effect => dirty = true,
                                    None => dirty = true,
                                    Some(m) => {
                                        // A perform to a client-dispatched Msg is
                                        // ambiguous ownership — the chain escapes to
                                        // the client, so it cannot settle server-side.
                                        //
                                        // A perform to a Msg whose arm is CLIENT
                                        // (reaches no server effect) does not join
                                        // the chain either: that arm must run in the
                                        // client, when the task's result arrives, on
                                        // the model the client holds then — Sky.Live
                                        // runs it at that time. Settled on the
                                        // server it would read the send-time
                                        // snapshot and overwrite what the client
                                        // did meanwhile. The branch goes to the
                                        // client-result (pattern-2) or follow-up
                                        // path, whose result Msg runs in the client
                                        // — unless its argument cannot cross the
                                        // wire (`keep_on_server`, named by the
                                        // generator), or the head is a hop in the
                                        // middle of a server chain (`mid_chain`,
                                        // above): then it settles here.
                                        if client_dispatched.contains(&m)
                                            || (!server_head_set.contains(&m)
                                                && !keep_on_server.contains(&m)
                                                && !mid_chain.contains(head))
                                        {
                                            dirty = true;
                                        } else {
                                            clean_conts.push(m);
                                        }
                                    }
                                }
                            }
                            CmdLeaf::Perform {
                                to_msg,
                                task_client_effect,
                                ..
                            } => {
                                // GUARDED perform. It joins the server-side chain
                                // ONLY when the continuation is a resolvable,
                                // unambiguous SERVER head (reaches a server effect).
                                // Any other guarded shape — a client-pure result
                                // Msg, a client `Std.Native` task, a client-
                                // dispatched (ambiguous) Msg, or an opaque `toMsg`
                                // — is left EXACTLY as before this change: invisible
                                // to pattern-1, so a client-result guarded perform
                                // still reaches pattern-2 and a fail-closed shape
                                // stays a wire branch.
                                match to_msg {
                                    Some(m)
                                        if !task_client_effect
                                            && !client_dispatched.contains(&m)
                                            && server_head_set.contains(&m) =>
                                    {
                                        has_perform = true;
                                        arm_contributed = true;
                                        clean_conts.push(m);
                                    }
                                    _ => arm_guarded_skip = true,
                                }
                            }
                        }
                    }
                }
                // Preserve the pre-change classification for a guarded-only arm
                // whose perform we deliberately skipped: the direct walk saw no
                // pair, so it was `dirty`.
                if !arm_contributed && arm_guarded_skip {
                    dirty = true;
                }
            }
        }
        HeadInfo {
            clean_conts,
            dirty,
            has_perform,
        }
    };
    let mut info: HashMap<String, HeadInfo> = HashMap::new();
    for h in &all_heads {
        info.insert(h.clone(), head_info(h));
    }

    // `is_continuation` — a Msg dispatched by SOME head's clean perform. Reload is
    // NOT a continuation (nothing performs to it), so it stays a wire entry;
    // EmailSent IS (Cmd.perform … EmailSent), so it can become server-internal.
    let mut is_continuation: HashSet<String> = HashSet::new();
    for hi in info.values() {
        for c in &hi.clean_conts {
            is_continuation.insert(c.clone());
        }
    }

    // `client_only` — a Msg whose arm reaches code that runs only in the client:
    // a `Std.Native` effect, or, with `withClientCrypto`, a device-key
    // operation (`Noise.decrypt` on the model's transport). Such an arm cannot
    // run inside a server chain: the server would need the device's key or a
    // device API. It stays a client arm, and the Msg that performs to it answers
    // the client with the result (pattern-2), as `SendHello` → `GotMsg2` does.
    // Before this, a continuation that happened not to perform a
    // client-dispatched Msg (`GotEcho`, which ends with `Cmd.none`) was settled
    // on the server, and the build then refused the root because the chain's
    // I/O held the key field.
    let client_only: HashSet<String> = all_heads
        .iter()
        .filter(|h| {
            arms_by_ctor.get(*h).is_some_and(|idxs| {
                idxs.iter()
                    .any(|&ai| arm_reaches_client_only(db, graph, body, arms[ai].body))
            })
        })
        .cloned()
        .collect();

    // `settleable` (S) — the greatest set of Msgs that fully settle server-side: a
    // continuation, not client-dispatched, not client-only, not dirty, and whose
    // own clean continuations are all settleable. Iterative removal to the
    // fixpoint.
    let mut settleable: HashSet<String> = all_heads
        .iter()
        .filter(|h| {
            is_continuation.contains(*h)
                && !client_dispatched.contains(*h)
                && !client_only.contains(*h)
                && info.get(*h).map(|i| !i.dirty).unwrap_or(false)
        })
        .cloned()
        .collect();
    loop {
        let mut changed = false;
        let current: Vec<String> = settleable.iter().cloned().collect();
        for h in current {
            let escapes = info
                .get(&h)
                .map(|i| i.clean_conts.iter().any(|c| !settleable.contains(c)))
                .unwrap_or(true);
            if escapes {
                settleable.remove(&h);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // Chain ROOTS = wire entries (a server head that is client-dispatched OR is
    // not a clean continuation of any head) whose whole chain settles. From each
    // root, every reachable continuation is server-internal.
    let mut server_internal: BTreeSet<String> = BTreeSet::new();
    let mut io_updates: HashMap<String, BranchIo> = HashMap::new();
    for bn in server_head_set.iter() {
        let is_wire_entry = client_dispatched.contains(bn) || !is_continuation.contains(bn);
        if !is_wire_entry {
            // A mid-chain server head (server-internal, reached via a root's BFS).
            continue;
        }
        let hi = match info.get(bn) {
            Some(i) => i,
            None => continue,
        };
        if !hi.has_perform {
            continue; // a plain server RPC — nothing to chain.
        }
        let clean = !hi.dirty && hi.clean_conts.iter().all(|c| settleable.contains(c));
        if !clean {
            // SPA-3: not settled server-side — a FOLLOW-UP branch (below): its
            // RPC runs the command's server performs and returns the follow-up
            // Msgs for the client to dispatch. No discard floor.
            continue;
        }
        // Chainable root: BFS its clean continuations (all in `settleable`),
        // collecting the server-internal set + the reachable arms for the I/O union.
        out.chaining_branches.push(bn.clone());
        let mut reachable_arms: BTreeSet<usize> = arms_by_ctor
            .get(bn)
            .map(|v| v.iter().copied().collect())
            .unwrap_or_default();
        let mut visited: HashSet<String> = HashSet::new();
        visited.insert(bn.clone());
        let mut queue: Vec<String> = hi.clean_conts.clone();
        while let Some(m) = queue.pop() {
            if !visited.insert(m.clone()) {
                continue;
            }
            server_internal.insert(m.clone());
            if let Some(idxs) = arms_by_ctor.get(&m) {
                for &j in idxs {
                    reachable_arms.insert(j);
                }
            }
            if let Some(mi) = info.get(&m) {
                for c in &mi.clean_conts {
                    queue.push(c.clone());
                }
            }
        }
        // Union the I/O over every reachable arm (the root PLUS every reachable
        // server-internal continuation arm). Widen to whole model on any opaque
        // use — never narrow (soundness): a dropped write is a correctness bug.
        let mut io = BranchIo::default();
        // Per-arm `always_written`, kept for the terminal-leaf intersection below.
        let mut arm_always: HashMap<usize, Vec<String>> = HashMap::new();
        for &j in &reachable_arms {
            let arm_io = compute_branch_io(db, body, arms[j].body, arms[j].pat, model_local, &src);
            io.reads_whole_model |= arm_io.reads_whole_model;
            io.writes_whole_model |= arm_io.writes_whole_model;
            for f in arm_io.read_fields {
                if !io.read_fields.contains(&f) {
                    io.read_fields.push(f);
                }
            }
            for f in &arm_io.write_fields {
                if !io.write_fields.contains(f) {
                    io.write_fields.push(f.clone());
                }
            }
            arm_always.insert(j, arm_io.always_written);
        }
        io.read_fields.sort();
        io.write_fields.sort();
        // `always_written` for the chain = fields assigned fresh on EVERY TERMINAL
        // response leaf. The response is produced by the terminal continuation(s)
        // (a ctor with no further clean continuation), NOT by the head (whose
        // writes are intermediate, overwritten by the continuation it triggers).
        // Intersect the terminal arms' own `always_written`. A field assigned on
        // every terminal leaf (a chain's server-computed result) is reproduced
        // server-side and stays out of the request; a field written on one
        // terminal but preserved on another must ride it (bug #1 in a chain).
        let terminal_arms: Vec<usize> = reachable_arms
            .iter()
            .copied()
            .filter(|&j| match arm_ctor_key(body, arms[j].pat) {
                Some(ctor) => info
                    .get(&ctor)
                    .map(|mi| mi.clean_conts.is_empty())
                    .unwrap_or(true),
                None => true,
            })
            .collect();
        io.always_written = if io.writes_whole_model || terminal_arms.is_empty() {
            Vec::new()
        } else {
            let mut acc: Option<BTreeSet<String>> = None;
            for j in &terminal_arms {
                let s: BTreeSet<String> = arm_always
                    .get(j)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .collect();
                acc = Some(match acc {
                    None => s,
                    Some(a) => a.intersection(&s).cloned().collect(),
                });
            }
            acc.unwrap_or_default().into_iter().collect()
        };
        io_updates.insert(bn.clone(), io);
    }

    // Apply the widened I/O to the chaining server branches (preserving their own
    // msg_args — the request inputs; a continuation's args come from the task
    // result, not the client).
    for b in branches.iter_mut() {
        if !b.server {
            continue;
        }
        let head = pattern_head_ctor(&b.msg);
        if let Some(io) = io_updates.get(&head) {
            if let Some(existing) = &mut b.io {
                existing.reads_whole_model = io.reads_whole_model;
                existing.writes_whole_model = io.writes_whole_model;
                existing.read_fields = io.read_fields.clone();
                existing.write_fields = io.write_fields.clone();
                existing.always_written = io.always_written.clone();
            }
        }
    }

    // PATTERN-2 (client-result perform). A server branch pattern-1 did NOT settle
    // (its `Cmd.perform` is returned directly or THROUGH a guard/HOF wrapper, to
    // a Msg whose arm is CLIENT — pattern-1 leaves those, see the DIRECT perform
    // rule above) whose single command is `Cmd.perform serverTask ResultMsg`
    // with a SERVER task and a CLIENT-pure `ResultMsg`. The `ResultMsg` result
    // must cross to the client and be dispatched there — the effect runs
    // server-side inside the root's RPC, its RESULT is returned, and the frontend
    // `Applied<root>` dispatches `ResultMsg result`, which runs on the model the
    // client holds when it arrives. FAIL-CLOSED: any shape that is not a single
    // clean server perform to a client-pure result Msg is left to the follow-up
    // path below.
    // PATTERN-2 and the FOLLOW-UP branches, to a fixpoint with `server_internal`.
    // A Msg that a root hands to the client (a client-result Msg or a known
    // follow-up) must reach the client, so it can never be server-internal —
    // even when a server chain also reaches it (`Save` -> `Saved` -> `Tracked`
    // while `Bump` returns `Tracked` as a follow-up). Pruned, it had no client
    // arm and no wire codec, the backend encoded it as an empty tag, and the
    // client dropped the root's whole write. The chain still settles it on the
    // server (the settle folds every server-runnable perform); only the prune is
    // withdrawn. Withdrawing a server head from `server_internal` makes it a wire
    // entry whose own command must be classified, so the pass re-runs until no
    // delivered Msg is server-internal (the set only shrinks, so it terminates).
    loop {
        out.client_result.clear();
        out.follow_up.clear();
        let already_owned: HashSet<String> = out
            .chaining_branches
            .iter()
            .cloned()
            .chain(server_internal.iter().cloned())
            .collect();
        for bn in server_head_set.iter() {
            if already_owned.contains(bn) {
                continue; // pattern-1 (chaining root or mid-chain continuation) owns it.
            }
            // The command, seen through a guard/HOF wrapper. Empty (or a non-wrapper
            // shape) → nothing to reclassify.
            let idxs = match arms_by_ctor.get(bn) {
                Some(v) => v,
                None => continue,
            };
            let mut cmd_exprs: Vec<ExprId> = Vec::new();
            for &ai in idxs {
                collect_guarded_tail_cmd_exprs(body, arms[ai].body, &mut cmd_exprs);
            }
            if cmd_exprs.is_empty() {
                continue;
            }
            let mut leaves: Vec<CmdLeaf> = Vec::new();
            for ce in &cmd_exprs {
                resolve_cmd_leaves(db, body, *ce, &mut leaves);
            }
            // Require EXACTLY ONE perform, every other leaf a no-op. A publish, an
            // unresolvable shape, a second perform, or a client-`Std.Native` task →
            // fail closed (not a clean single server perform).
            let mut result_msg: Option<String> = None;
            let mut clean = true;
            let mut perform_count = 0usize;
            for leaf in &leaves {
                match leaf {
                    CmdLeaf::NoneCmd => {}
                    CmdLeaf::Perform {
                        to_msg,
                        task_client_effect,
                        repeated,
                        captures,
                    } => {
                        perform_count += 1;
                        if *repeated {
                            clean = false; // runs once per element: not ONE perform.
                        }
                        if *captures {
                            // `Cmd.perform task (Got url)`: the answer must carry
                            // `url` too. The follow-up path (SPA-3) returns the
                            // whole Msg `Got url result`, captured arguments
                            // included; the client-result answer is the task
                            // result alone (v0.27.0: the client called
                            // `update (Got resp.result)` without `url`).
                            clean = false;
                        }
                        if *task_client_effect {
                            clean = false; // a client Std.Native task cannot run server-side.
                        }
                        match to_msg {
                            Some(m) => result_msg = Some(m.clone()),
                            None => clean = false,
                        }
                    }
                    CmdLeaf::Publish | CmdLeaf::Nav | CmdLeaf::Scroll | CmdLeaf::Unresolvable => {
                        clean = false
                    }
                }
            }
            if !clean || perform_count != 1 {
                continue;
            }
            let rm = match result_msg {
                Some(m) => m,
                None => continue,
            };
            // The result Msg must be a real arm.
            if !arms_by_ctor.contains_key(&rm) {
                continue;
            }
            // FAIL-CLOSED: a result Msg whose OWN arm reaches a server effect is a
            // DEEPER chain (out of pattern-2's scope). Handing its RESULT to the
            // client would run that server effect in the wasm client — forbidden. Keep
            // today's behaviour and warn.
            if server_head_set.contains(&rm) {
                // SPA-3: a deeper chain — the FOLLOW-UP path returns `rm result` to
                // the client, whose `rm` arm then runs as its own RPC.
                continue;
            }
            // The pattern-2 answer is the task result alone: the client dispatches
            // `rm result` on the model it holds. A root arm that also writes the
            // model (`{ model | status = "sending" }`) would lose that write, so it
            // takes the follow-up path (SPA-3), which applies the write-set and
            // then dispatches `rm result`.
            let root_writes = branches.iter().any(|b| {
                b.server
                    && pattern_head_ctor(&b.msg) == *bn
                    && b.io
                        .as_ref()
                        .is_none_or(|io| io.writes_whole_model || !io.write_fields.is_empty())
            });
            if root_writes {
                continue;
            }
            out.client_result.push((bn.clone(), rm));
        }
        out.client_result.sort();
        out.client_result.dedup();

        // SPA-3 FOLLOW-UP branches: every wire server head whose command holds a
        // `Cmd.perform` leaf and that neither pattern-1 (chaining) nor pattern-2
        // (client-result) owns. Its RPC must still RUN that command (Sky.Live does):
        // the generated handler runs each server perform leaf and returns the
        // follow-up Msgs; a `Std.Native` leaf runs in the client. The follow-up
        // constructor set is read from each leaf's `toMsg` when resolvable.
        let owned: HashSet<String> = out
            .chaining_branches
            .iter()
            .cloned()
            .chain(server_internal.iter().cloned())
            .chain(out.client_result.iter().map(|(r, _)| r.clone()))
            .collect();
        let mut heads: Vec<&String> = server_head_set.iter().collect();
        heads.sort();
        for bn in heads {
            if owned.contains(bn) {
                continue;
            }
            let Some(idxs) = arms_by_ctor.get(bn) else {
                continue;
            };
            let mut ctors: Option<BTreeSet<String>> = Some(BTreeSet::new());
            let mut has_perform = false;
            let mut native = false;
            for &ai in idxs {
                let mut leaves: Vec<(CmdLeaf, bool)> = Vec::new();
                let mut visited: HashSet<DefId> = HashSet::new();
                collect_tail_cmd_leaves_tagged(
                    db,
                    body,
                    arms[ai].body,
                    false,
                    &mut leaves,
                    0,
                    &mut visited,
                );
                for (leaf, _) in leaves {
                    match leaf {
                        CmdLeaf::Perform {
                            to_msg,
                            task_client_effect,
                            ..
                        } => {
                            has_perform = true;
                            native |= task_client_effect;
                            match (to_msg, ctors.as_mut()) {
                                (Some(m), Some(set)) => {
                                    set.insert(m);
                                }
                                _ => ctors = None,
                            }
                        }
                        // An opaque command may hold performs: treat it as one whose
                        // follow-up constructors are unknown.
                        CmdLeaf::Unresolvable => {
                            has_perform = true;
                            ctors = None;
                        }
                        CmdLeaf::NoneCmd | CmdLeaf::Publish | CmdLeaf::Nav | CmdLeaf::Scroll => {}
                    }
                }
            }
            if has_perform {
                out.follow_up.push(FollowUpBranch {
                    branch: bn.clone(),
                    ctors: ctors.map(|s| s.into_iter().collect()),
                    native,
                });
            }
        }
        let delivered: Vec<String> = out
            .client_result
            .iter()
            .map(|(_, m)| m.clone())
            .chain(
                out.follow_up
                    .iter()
                    .flat_map(|f| f.ctors.clone().unwrap_or_default()),
            )
            .filter(|m| server_internal.contains(m))
            .collect();
        if delivered.is_empty() {
            break;
        }
        for m in delivered {
            server_internal.remove(&m);
        }
    }

    // R2: every head's continuations (all its arms), for the reload rule.
    for (head, idxs) in &arms_by_ctor {
        let mut acc: Option<BTreeSet<String>> = Some(BTreeSet::new());
        for &ai in idxs {
            match (tail_continuations(db, body, arms[ai].body), acc.as_mut()) {
                (Some(cs), Some(set)) => set.extend(cs),
                _ => acc = None,
            }
        }
        out.continuations
            .insert(head.clone(), acc.map(|s| s.into_iter().collect()));
        if idxs
            .iter()
            .all(|&ai| tail_cmd_quiet(db, body, arms[ai].body))
        {
            out.quiet.insert(head.clone());
        }
    }

    out.server_internal = server_internal.into_iter().collect();
    out.chaining_branches.sort();
    out.chaining_branches.dedup();
    out
}

/// The head constructor name of a branch label (`"Reloaded (Ok raw)"` →
/// `"Reloaded"`), the first whitespace-delimited token.
fn pattern_head_ctor(label: &str) -> String {
    label.split_whitespace().next().unwrap_or(label).to_string()
}

// ---------------------------------------------------------------------------
// B1 — per-server-branch read-set / write-set (the RPC I/O).
// ---------------------------------------------------------------------------

/// The recursion ceiling for cross-def I/O inference (field-preserving-helper
/// resolution, whole-arm delegation, let-alias chasing). A chain deeper than this
/// falls back to the sound over-approximation (whole model) rather than looping
/// on a mutually recursive helper.
const IO_DELEGATE_DEPTH: usize = 8;

/// Compute the RPC read-set / write-set for ONE `update` arm (§13-§14). Walks
/// the arm body over the SAME HIR the verdict used:
///   * read-set  = every `field` in `Access(Var(model), field)`, PLUS the Msg
///     args the arm pattern binds, PLUS the read-set a pure `Model -> X` helper
///     the arm passes the bare model to reads (inherited, e.g. an accessor).
///   * write-set = every `field` key of a tail `Update { base = <field-preserving>,
///     … }`. A tail model built by a chain of field-preserving `Model -> Model`
///     helpers (`noteLog (stamp { model | … })`) narrows to the UNION of the
///     fields each link rewrites; a whole-arm delegate `handle model` inherits the
///     helper's tail write-set; a let-bound `(model', cmd)` returned by name is
///     resolved to its binding.
///   * OVER-APPROXIMATE to the whole Model (sound) when `model` is used opaquely
///     — any `Var(model)` that is NOT the base of an `Access`/`Update`, not a
///     provable field-preserving transform, nor a bare model returned in the final
///     `(model, cmd)` tuple ⇒ `reads_whole_model`; a returned model that is a
///     FRESH `Record` or flows through a helper that is NOT provably
///     field-preserving ⇒ `writes_whole_model`. Under-approximating (dropping a
///     real write) is a correctness bug — on any doubt we send MORE (§14 B1).
fn compute_branch_io(
    db: &dyn TyDb,
    body: &Body,
    arm_body: ExprId,
    pat: PatId,
    model_local: Option<LocalId>,
    src: &str,
) -> BranchIo {
    // Writes first — the tail walk also records the bare-model returns that the
    // read walk must NOT count as opaque uses.
    let mut write_fields: BTreeSet<String> = BTreeSet::new();
    let mut writes_whole = false;
    let mut allowed_bare: HashSet<ExprId> = HashSet::new();
    let let_locals: HashMap<LocalId, ExprId> = HashMap::new();
    collect_writes_tail(
        db,
        body,
        arm_body,
        model_local,
        &let_locals,
        &mut write_fields,
        &mut writes_whole,
        &mut allowed_bare,
        0,
        None,
    );

    let mut read_fields: BTreeSet<String> = BTreeSet::new();
    let mut reads_whole = false;
    let rc = ReadCtx {
        db,
        body,
        model_local,
        allowed_bare: &allowed_bare,
        destr: destructure_locals(body),
    };
    // The arm's value is its `( model', cmd )` result: a flow position.
    collect_reads(
        &rc,
        arm_body,
        &let_locals,
        true,
        &mut read_fields,
        &mut reads_whole,
        0,
    );

    // If we could not identify the `model` parameter at all, we cannot bound the
    // read/write sets — over-approximate BOTH to the whole model (sound).
    if model_local.is_none() {
        reads_whole = true;
        writes_whole = true;
    }

    // The request needs a written field only when it is PRESERVED from the client
    // model on some leaf (bug #1). A field assigned fresh on every leaf is
    // reproduced server-side, so leave it out. Moot when the response is the whole
    // model (write_fields unused) or the model param is unknown.
    let always_written = if writes_whole || model_local.is_none() {
        Vec::new()
    } else {
        always_written_of(db, body, arm_body, model_local, &let_locals)
    };

    BranchIo {
        reads_whole_model: reads_whole,
        read_fields: read_fields.into_iter().collect(),
        msg_args: msg_arg_names(body, pat, src),
        writes_whole_model: writes_whole,
        write_fields: write_fields.into_iter().collect(),
        always_written,
        fresh_response: writes_whole && tail_is_fresh(db, body, arm_body, 0),
    }
}

/// The ceiling for the fresh-response proof through helper defs and let names.
const FRESH_DEPTH: usize = 8;

/// Does every `( model', cmd )` leaf of the tail expression `e` build a FRESH
/// model (see [`model_is_fresh`])? Walks `let` / `if` / `case`, a let-bound
/// pair returned by name, and a whole-arm helper delegate. Anything else (a
/// guard wrapper, a parameter, an opaque call) is not proven: `false`.
fn tail_is_fresh(db: &dyn TyDb, body: &Body, e: ExprId, depth: usize) -> bool {
    if depth > FRESH_DEPTH {
        return false;
    }
    match &body.exprs[e] {
        Expr::Tuple(xs) if xs.len() == 2 => model_is_fresh(db, body, xs[0], depth),
        Expr::Let { body: b, .. } => tail_is_fresh(db, body, *b, depth),
        Expr::If { arms, els } => {
            arms.iter().all(|(_, t)| tail_is_fresh(db, body, *t, depth))
                && tail_is_fresh(db, body, *els, depth)
        }
        Expr::Case { branches, .. } => branches
            .iter()
            .all(|br| tail_is_fresh(db, body, br.body, depth)),
        Expr::Var(Res::Local(l)) => match let_bound_expr(body, *l) {
            Some(bound) => tail_is_fresh(db, body, bound, depth + 1),
            None => false,
        },
        Expr::Call(callee, _) => match &body.exprs[*callee] {
            Expr::Var(Res::Def(d)) => {
                def_root(db, *d).is_some_and(|(hb, root)| tail_is_fresh(db, &hb, root, depth + 1))
            }
            _ => false,
        },
        _ => false,
    }
}

/// Is the model-valued expression `e` a FRESH model — one that keeps no field
/// of the client model? A record literal is; so is an update of a top-level
/// constant (`{ emptyModel | … }`), and a helper whose body is. An update of a
/// parameter or local (`{ model | … }`), a bare parameter, or an opaque value is
/// not proven: `false`.
fn model_is_fresh(db: &dyn TyDb, body: &Body, e: ExprId, depth: usize) -> bool {
    if depth > FRESH_DEPTH {
        return false;
    }
    match &body.exprs[e] {
        Expr::Record(_) => true,
        Expr::Update { base, .. } => match &body.exprs[*base] {
            // A top-level constant with no parameters (`emptyModel`).
            Expr::Var(Res::Def(d)) => def_root(db, *d).is_some_and(|(hb, root)| {
                hb.params.is_empty() && model_is_fresh(db, &hb, root, depth + 1)
            }),
            _ => model_is_fresh(db, body, *base, depth + 1),
        },
        Expr::Let { body: b, .. } => model_is_fresh(db, body, *b, depth),
        Expr::If { arms, els } => {
            arms.iter()
                .all(|(_, t)| model_is_fresh(db, body, *t, depth))
                && model_is_fresh(db, body, *els, depth)
        }
        Expr::Case { branches, .. } => branches
            .iter()
            .all(|br| model_is_fresh(db, body, br.body, depth)),
        Expr::Var(Res::Local(l)) => match let_bound_expr(body, *l) {
            Some(bound) => model_is_fresh(db, body, bound, depth + 1),
            None => false,
        },
        Expr::Var(Res::Def(d)) => def_root(db, *d).is_some_and(|(hb, root)| {
            hb.params.is_empty() && model_is_fresh(db, &hb, root, depth + 1)
        }),
        Expr::Call(callee, _) => match &body.exprs[*callee] {
            Expr::Var(Res::Def(d)) => {
                def_root(db, *d).is_some_and(|(hb, root)| model_is_fresh(db, &hb, root, depth + 1))
            }
            _ => false,
        },
        _ => false,
    }
}

/// A top-level def's resolved body and root expression.
fn def_root(db: &dyn TyDb, d: DefId) -> Option<(Body, ExprId)> {
    let loc = db.def_loc(d)?;
    let b = db.elaborated_body_of(loc.module, d)?;
    let b: &Body = &b;
    let root = b.root?;
    Some((b.clone(), root))
}

/// Is expression `e` the bare model parameter (`Var(Res::Local(model))`)?
fn is_model_var(body: &Body, e: ExprId, model_local: Option<LocalId>) -> bool {
    matches!(&body.exprs[e], Expr::Var(Res::Local(l)) if Some(*l) == model_local)
}

/// What a value holds of the model, for the read walk.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ModelShape {
    /// Holds no model data the walk has not recorded already.
    Not,
    /// A field-preserving transform of the model (the model itself, a
    /// `{ model | … }` update, a field-preserving helper chain, a `let` alias of
    /// such) that writes these fields. Its field `f` is `model.f` or a value the
    /// walk has already read the inputs of.
    Narrow(BTreeSet<String>),
    /// May hold model data the walk cannot map back to fields (a tuple that
    /// holds the model, a destructured binder of one, a value a helper built
    /// from it): any use reads the whole model.
    Opaque,
}

/// The `let` destructure binders of `body` (`( m2, note ) = …`): binder →
/// the destructured expression. A `LocalId` is unique in its body, so one map
/// serves the whole walk.
fn destructure_locals(body: &Body) -> HashMap<LocalId, ExprId> {
    let mut m = HashMap::new();
    for (_, expr) in body.exprs.iter() {
        if let Expr::Let { defs, .. } = expr {
            for d in defs {
                if let (Some(pat), true) = (d.pat, d.params.is_empty()) {
                    // A destructure carries its binders in its pattern, not in
                    // `binders` (hir resolve: `binders: Vec::new(), pat`).
                    let mut ls = Vec::new();
                    pattern_locals(body, pat, &mut ls);
                    ls.extend(d.binders.iter().map(|(_, l)| *l));
                    for l in ls {
                        m.insert(l, d.body);
                    }
                }
            }
        }
    }
    m
}

/// Every local a pattern binds.
fn pattern_locals(body: &Body, pat: PatId, out: &mut Vec<LocalId>) {
    match &body.pats[pat] {
        Pattern::Var(l) => out.push(*l),
        Pattern::Alias(p, l) => {
            out.push(*l);
            pattern_locals(body, *p, out);
        }
        Pattern::Record(fields) => out.extend(fields.iter().map(|(_, l)| *l)),
        Pattern::Tuple(ps) | Pattern::List(ps) => {
            for p in ps {
                pattern_locals(body, *p, out);
            }
        }
        Pattern::Cons(a, b) => {
            pattern_locals(body, *a, out);
            pattern_locals(body, *b, out);
        }
        Pattern::Ctor { args, .. } => {
            for p in args {
                pattern_locals(body, *p, out);
            }
        }
        Pattern::Anything
        | Pattern::Unit
        | Pattern::Bool(_)
        | Pattern::Chr(_)
        | Pattern::Str(_)
        | Pattern::Int(_)
        | Pattern::Float(_)
        | Pattern::Error => {}
    }
}

/// The context of one read walk: the body, its model parameter, the bare-model
/// tail returns the write walk recorded, and the destructure binders.
struct ReadCtx<'a> {
    db: &'a dyn TyDb,
    body: &'a Body,
    model_local: Option<LocalId>,
    allowed_bare: &'a HashSet<ExprId>,
    destr: HashMap<LocalId, ExprId>,
}

impl ReadCtx<'_> {
    /// What local `l` holds of the model.
    fn local_shape(
        &self,
        l: LocalId,
        let_locals: &HashMap<LocalId, ExprId>,
        depth: usize,
    ) -> ModelShape {
        if Some(l) == self.model_local {
            return ModelShape::Narrow(BTreeSet::new());
        }
        if depth > IO_DELEGATE_DEPTH {
            return ModelShape::Opaque;
        }
        if let Some(bound) = let_locals.get(&l) {
            return self.expr_shape(*bound, let_locals, depth + 1);
        }
        if let Some(bound) = self.destr.get(&l) {
            return if self.carries(*bound, let_locals, depth + 1) {
                ModelShape::Opaque
            } else {
                ModelShape::Not
            };
        }
        ModelShape::Not
    }

    /// What the value of expression `e` holds of the model.
    fn expr_shape(
        &self,
        e: ExprId,
        let_locals: &HashMap<LocalId, ExprId>,
        depth: usize,
    ) -> ModelShape {
        if let Expr::Var(Res::Local(l)) = &self.body.exprs[e] {
            return self.local_shape(*l, let_locals, depth);
        }
        if let Some(w) =
            model_write_shape(self.db, self.body, e, self.model_local, let_locals, depth)
        {
            return ModelShape::Narrow(w);
        }
        if self.carries(e, let_locals, depth) {
            ModelShape::Opaque
        } else {
            ModelShape::Not
        }
    }

    /// May the value of `e` hold model data that the read walk has not
    /// recorded as a field read? A `model.f` access does not (the walk records
    /// `f`). The model itself, an update of it, a tuple, list or record holding
    /// it, and a call whose result can hold its argument do. Sound: on any
    /// doubt, `true`.
    fn carries(&self, e: ExprId, let_locals: &HashMap<LocalId, ExprId>, depth: usize) -> bool {
        if depth > IO_DELEGATE_DEPTH {
            return true;
        }
        let body = self.body;
        let go = |x: ExprId| self.carries(x, let_locals, depth);
        match &body.exprs[e] {
            Expr::Int(_)
            | Expr::Float(_)
            | Expr::Str(_)
            | Expr::Chr(_)
            | Expr::Bool(_)
            | Expr::Unit
            | Expr::Accessor(_)
            | Expr::Error => false,
            Expr::Var(Res::Local(l)) => self.local_shape(*l, let_locals, depth) != ModelShape::Not,
            Expr::Var(_) => false,
            Expr::Access(base, _) => match self.expr_shape(*base, let_locals, depth) {
                ModelShape::Narrow(_) | ModelShape::Not => false,
                ModelShape::Opaque => true,
            },
            Expr::Update { base, fields } => go(*base) || fields.iter().any(|(_, v)| go(*v)),
            Expr::List(xs) | Expr::Tuple(xs) => xs.iter().any(|x| go(*x)),
            Expr::Record(fields) => fields.iter().any(|(_, v)| go(*v)),
            Expr::Negate(x) => go(*x),
            Expr::Lambda { body: b, .. } => go(*b),
            Expr::Binop { lhs, rhs, .. } => go(*lhs) || go(*rhs),
            Expr::If { arms, els } => arms.iter().any(|(_, t)| go(*t)) || go(*els),
            Expr::Let { defs, body: b } => {
                let mut ls = let_locals.clone();
                add_let_locals(defs, &mut ls);
                self.carries(*b, &ls, depth)
            }
            Expr::Case { subject, branches } => {
                go(*subject) || branches.iter().any(|br| go(br.body))
            }
            Expr::Call(callee, args) => {
                if model_write_shape(self.db, body, e, self.model_local, let_locals, depth)
                    .is_some()
                {
                    return true;
                }
                match &body.exprs[*callee] {
                    Expr::Var(Res::Def(f)) => args
                        .iter()
                        .enumerate()
                        .any(|(i, a)| go(*a) && helper_carries_param(self.db, *f, i, depth + 1)),
                    _ => go(*callee) || args.iter().any(|a| go(*a)),
                }
            }
        }
    }
}

/// May helper `f`'s result hold the value it receives at parameter `i`? A
/// parameter it ignores (`_`) or destructures as a record (it reads the named
/// fields, which [`helper_readset`] records) cannot reach the result. Otherwise
/// the helper's body is asked [`ReadCtx::carries`] with that parameter as the
/// model. An unresolvable helper (a kernel alias, a parameter past its arity)
/// may: `true`.
fn helper_carries_param(db: &dyn TyDb, f: DefId, i: usize, depth: usize) -> bool {
    if depth > IO_DELEGATE_DEPTH {
        return true;
    }
    let Some(loc) = db.def_loc(f) else {
        return true;
    };
    let Some(body) = db.elaborated_body_of(loc.module, f) else {
        return true;
    };
    let body: &Body = &body;
    let Some(root) = body.root else {
        return true;
    };
    match body.params.get(i).map(|p| &body.pats[*p]) {
        Some(Pattern::Anything) | Some(Pattern::Record(_)) => return false,
        _ => {}
    }
    let Some(mlocal) = param_local_at(body, i) else {
        return true;
    };
    let empty = HashSet::new();
    let rc = ReadCtx {
        db,
        body,
        model_local: Some(mlocal),
        allowed_bare: &empty,
        destr: destructure_locals(body),
    };
    rc.carries(root, &HashMap::new(), depth + 1)
}

/// Walk the arm body for the READ-SET.
///
/// `model.f` records `f`. So does `m2.f` when `m2` is a model-DERIVED value
/// (`let m2 = { model | … }`, `let m2 = stamp model`, `(stamp model).f`): the
/// field passes through the derivation from the client model, and the branch
/// can decide on it (`if m2.flag …`). Before this, such a read was dropped, the
/// request did not carry the field, and the backend rebuilt it from `init ()`
/// and could take another branch than Sky.Live.
///
/// `flow` says whether the value of `e` flows to a place that accounts for it
/// on its own: the arm's tail (the `( model', cmd )` result), a `let` binder
/// (each use of the binder is checked), the base of an update or a field
/// access. Everywhere else (a call argument, a condition, an operand, a lambda
/// body) a value that holds model data the walk cannot map back to fields is an
/// OPAQUE use and forces `reads_whole` (sound over-approximation). That covers
/// a bare `model`, a model-derived local, an update of the model, a destructured
/// binder of a tuple that holds the model, and a `case` subject that holds it.
#[allow(clippy::too_many_arguments)]
fn collect_reads(
    rc: &ReadCtx<'_>,
    e: ExprId,
    let_locals: &HashMap<LocalId, ExprId>,
    flow: bool,
    read_fields: &mut BTreeSet<String>,
    reads_whole: &mut bool,
    depth: usize,
) {
    macro_rules! go {
        ($x:expr, $flow:expr) => {
            collect_reads(rc, $x, let_locals, $flow, read_fields, reads_whole, depth)
        };
    }
    let body = rc.body;
    let model_local = rc.model_local;
    match &body.exprs[e] {
        Expr::Int(_)
        | Expr::Float(_)
        | Expr::Str(_)
        | Expr::Chr(_)
        | Expr::Bool(_)
        | Expr::Unit
        | Expr::Accessor(_)
        | Expr::Error => {}
        Expr::Access(base, field) => match rc.expr_shape(*base, let_locals, depth) {
            // `model.f`, `m2.f`, `(stamp model).f` — a precise field read. The
            // base is still walked for the reads its own derivation makes.
            ModelShape::Narrow(_) => {
                read_fields.insert(field.as_str().to_string());
                go!(*base, true);
            }
            ModelShape::Opaque => {
                *reads_whole = true;
                go!(*base, true);
            }
            // e.g. `model.ui.newTitle` — the inner `model.ui` records "ui".
            ModelShape::Not => go!(*base, false),
        },
        Expr::Update { base, fields } => {
            // `{ model | … }` / `{ m2 | … }` — the base is a WRITE base, not a
            // read. The updated value holds the model, so outside a flow
            // position it is an opaque use.
            if !flow && !rc.allowed_bare.contains(&e) && rc.carries(*base, let_locals, depth) {
                *reads_whole = true;
            }
            if !is_model_var(body, *base, model_local) {
                go!(*base, true);
            }
            for (_, v) in fields {
                go!(*v, false);
            }
        }
        Expr::Var(res) => {
            if let Res::Local(l) = res {
                if !flow && !rc.allowed_bare.contains(&e) {
                    if Some(*l) == model_local {
                        // An opaque use of `model` (helper arg, list element, …).
                        *reads_whole = true;
                    } else if rc.local_shape(*l, let_locals, depth) != ModelShape::Not {
                        // An opaque use of a model-derived local.
                        *reads_whole = true;
                    }
                }
            }
        }
        Expr::List(xs) | Expr::Tuple(xs) => {
            for x in xs {
                go!(*x, flow);
            }
        }
        Expr::Record(fields) => {
            for (_, x) in fields {
                go!(*x, flow);
            }
        }
        Expr::Negate(x) => go!(*x, false),
        Expr::Lambda { body: b, .. } => go!(*b, false),
        Expr::Call(callee, args) => {
            // A call whose RESULT can hold the model (`stamp model` as a list
            // element) is an opaque use outside a flow position.
            if !flow && !rc.allowed_bare.contains(&e) && rc.carries(e, let_locals, depth) {
                *reads_whole = true;
            }
            // Read-delegation: an arm that passes the BARE model to a resolvable
            // `Model -> X` def (a pure accessor `pluck model`, a whole-arm handler
            // `handle model`) reads only what that def reads of its param — inherit
            // its read-set instead of over-approximating to the whole model. Sound:
            // a smaller request. A def we cannot resolve, or one that uses its param
            // opaquely, yields the whole model (`None` → reads_whole).
            let callee_def = match &body.exprs[*callee] {
                Expr::Var(Res::Def(f)) => Some(*f),
                _ => None,
            };
            for (i, a) in args.iter().enumerate() {
                if is_model_var(body, *a, model_local) {
                    // The BARE model threaded into this callee.
                    match callee_def {
                        Some(f) => match helper_readset(rc.db, f, i, depth + 1) {
                            Some(fields) => read_fields.extend(fields),
                            None => *reads_whole = true,
                        },
                        // A non-def callee applied to the bare model uses it
                        // opaquely — the whole model (sound).
                        None => *reads_whole = true,
                    }
                } else if model_write_shape(rc.db, body, *a, model_local, let_locals, depth)
                    .is_some()
                {
                    // A provably model-DERIVED value (one that RETURNS the model
                    // record) flows into the callee: a `{ model | … }` update, a
                    // field-preserving `Model -> Model` helper chain (any arity — see
                    // `model_write_shape`), or a `let`/alias of such. The callee may
                    // read any field that passes THROUGH the derivation — e.g.
                    // `recompute (clear { model | region = r })` and
                    // `recompute (stamp k model)` both read `model.basket` inside
                    // `recompute` — and from here `collect_reads` cannot map those
                    // reads back to model fields. Fail CLOSED: send the whole model
                    // (the sound over-approximation, symmetric with the write side's
                    // `writes_whole`). Before this, such a threaded read was silently
                    // DROPPED, so the RPC ran the branch against a fresh `init ()`
                    // and returned a wrong, input-independent result (shop-app
                    // `SetRegion` recomputed shipping on an empty basket → 0).
                    //
                    // `model_write_shape` is return-type-aware: it is `None` for a
                    // call that returns a NON-model (`pluck model : … -> Tag`), so a
                    // pure accessor threaded into a helper stays PRECISE (its read is
                    // recorded by the nested walk), and `None` for a plain
                    // `model.field` access (recorded by the `Access` arm). Only a
                    // value that is itself the model record forces the whole model.
                    *reads_whole = true;
                    go!(*a, true);
                } else {
                    go!(*a, false);
                }
            }
            // The callee reference itself is a function, not a model read; walk it
            // only when it is not a bare def (e.g. a computed callee).
            if callee_def.is_none() {
                go!(*callee, false);
            }
        }
        Expr::Binop { lhs, rhs, .. } => {
            go!(*lhs, false);
            go!(*rhs, false);
        }
        Expr::If { arms, els } => {
            for (cond, t) in arms {
                go!(*cond, false);
                go!(*t, flow);
            }
            go!(*els, flow);
        }
        Expr::Let { defs, body: b } => {
            // Thread the let-bound locals so `model_write_shape` and the shape
            // queries can chase an alias to a model-derived value
            // (`let m2 = { model | … } in helper m2`). Without this the read walk
            // saw `m2` as an opaque local and dropped the consuming helper's
            // pass-through reads — a silent wrong answer. Mirrors the write side
            // (`collect_writes_tail` / `model_write_shape`). A plain or
            // destructuring binder is a flow position (each use is checked); a
            // local FUNCTION's body is not (its result reaches its callers
            // through calls the walk cannot follow).
            let mut ls = let_locals.clone();
            add_let_locals(defs, &mut ls);
            for d in defs {
                collect_reads(
                    rc,
                    d.body,
                    &ls,
                    d.params.is_empty(),
                    read_fields,
                    reads_whole,
                    depth,
                );
            }
            collect_reads(rc, *b, &ls, flow, read_fields, reads_whole, depth);
        }
        Expr::Case { subject, branches } => {
            // A subject that holds the model (`case m2 of …`, `case model of …`)
            // lets the patterns bind and test any of its fields: the whole model.
            if rc.expr_shape(*subject, let_locals, depth) != ModelShape::Not {
                *reads_whole = true;
                go!(*subject, true);
            } else {
                go!(*subject, false);
            }
            for br in branches {
                go!(br.body, flow);
            }
        }
    }
}

/// Walk the arm body's TAIL positions for the WRITE-SET. The tail of an
/// `update` arm is the `(model', cmd)` tuple (possibly under `let`/`if`/`case`).
/// The first tuple element is analysed by [`model_write_shape`]: a bare `model`
/// is a no-write return (recorded in `allowed_bare` so the read walk does not
/// count it as opaque); a `{ model | … }` (directly, or through a chain of
/// provably field-preserving `Model -> Model` helpers) records the UNION of the
/// rewritten fields; anything not provably narrow (a fresh `Record`, an opaque
/// producer) ⇒ `writes_whole`. Two whole-arm shapes are also resolved: a delegate
/// `handle model` inherits the helper's own tail write-set, and a let-bound
/// `(model', cmd)` returned by name is chased to its binding.
///
/// `cont_local` is the guard-continuation parameter, set ONLY while analysing a
/// guard helper's own body (see [`collect_guard_wrapper_writes`]). A tail that IS
/// a call to that continuation (`cont ()`) is the authorised passthrough — its
/// writes are covered separately by the inline-lambda analysis — so it
/// contributes nothing here. It is `None` in every arm-level walk.
#[allow(clippy::too_many_arguments)]
fn collect_writes_tail(
    db: &dyn TyDb,
    body: &Body,
    e: ExprId,
    model_local: Option<LocalId>,
    let_locals: &HashMap<LocalId, ExprId>,
    write_fields: &mut BTreeSet<String>,
    writes_whole: &mut bool,
    allowed_bare: &mut HashSet<ExprId>,
    depth: usize,
    cont_local: Option<LocalId>,
) {
    if depth > IO_DELEGATE_DEPTH {
        *writes_whole = true;
        return;
    }
    // Structural recursion within THIS body (`if`/`case`/`let` scaffolding of the
    // arm tail) walks a finite HIR tree, so it preserves `depth` — the budget is
    // for CROSS-DEF delegation and for chasing let-bound names (which can cycle),
    // not for control-flow nesting. This mirrors [`collect_reads`], whose `go!`
    // likewise preserves depth. Incrementing on every structural step made a
    // deeply nested but perfectly narrow arm (e.g. `doSignIn`: let>if>case>if>
    // case>if>let) trip the ceiling and fall back to the whole model.
    macro_rules! recur {
        ($x:expr, $ls:expr) => {
            collect_writes_tail(
                db,
                body,
                $x,
                model_local,
                $ls,
                write_fields,
                writes_whole,
                allowed_bare,
                depth,
                cont_local,
            )
        };
    }
    match &body.exprs[e] {
        Expr::Tuple(xs) if xs.len() == 2 => {
            let m = xs[0];
            // Bare `( model, cmd )` — returns model unchanged, writes nothing. Mark
            // so the read walk does not over-approximate.
            if is_model_var(body, m, model_local) {
                allowed_bare.insert(m);
                return;
            }
            match model_write_shape(db, body, m, model_local, let_locals, depth) {
                Some(fields) => {
                    for f in fields {
                        write_fields.insert(f);
                    }
                    // The tail model (`( m2, cmd )`, `( { model | … }, cmd )`,
                    // `( stamp model, cmd )`) is the write, not an opaque read,
                    // wherever the tail sits (a guard wrapper's lambda too).
                    allowed_bare.insert(m);
                }
                // Not provably a field-preserving transform of `model` (a fresh
                // record, an opaque producer) — the whole model rides out (sound).
                None => *writes_whole = true,
            }
        }
        Expr::Let { defs, body: b } => {
            let mut ls = let_locals.clone();
            add_let_locals(defs, &mut ls);
            recur!(*b, &ls);
        }
        Expr::If { arms, els } => {
            for (_, t) in arms {
                recur!(*t, let_locals);
            }
            recur!(*els, let_locals);
        }
        Expr::Case { branches, .. } => {
            for br in branches {
                recur!(br.body, let_locals);
            }
        }
        // A let-bound `(model', cmd)` tuple returned BY NAME (`badCreds` / the
        // `stamped` shape) — resolve the binding and analyse it as the tail.
        // Chasing a name CAN cycle (`let x = … x …`), so this step DOES spend
        // depth — the ceiling then bounds a runaway alias chain (falling back to
        // the whole model, sound).
        Expr::Var(Res::Local(l)) => match let_locals.get(l) {
            Some(bound) => collect_writes_tail(
                db,
                body,
                *bound,
                model_local,
                let_locals,
                write_fields,
                writes_whole,
                allowed_bare,
                depth + 1,
                cont_local,
            ),
            None => *writes_whole = true,
        },
        // A whole-arm delegate `f a0 … an` where EXACTLY ONE argument is the bare
        // model (`handle model`, or `viaHelper label model` with the model a later
        // arg) — inherit the helper's own tail write-set, computed with respect to
        // the helper parameter that the model flows into. If the bare model appears
        // in zero or in more than one argument, the target return is ambiguous, so
        // over-approximate to the whole model (sound). The other arguments carry Msg
        // payloads or pure values; they never widen the MODEL write-set.
        Expr::Call(callee, args) => {
            // A call to the guard's continuation parameter (`cont ()`) — the
            // authorised passthrough. Its writes are the inline lambda's, analysed
            // separately by `collect_guard_wrapper_writes`. Contribute nothing here.
            if let Expr::Var(Res::Local(l)) = &body.exprs[*callee] {
                if cont_local == Some(*l) {
                    return;
                }
            }
            // Guard-wrapper tail: `GUARD model (\_ -> CONT)` — a higher-order auth
            // guard applied to the bare model plus an INLINE lambda continuation.
            // The arm's write-set is the UNION of (i) the lambda body's own writes
            // (the authorised path) and (ii) the guard helper's OWN writes on its
            // model parameter (its deny/unauth path). Both are analysed narrowly;
            // on any doubt either widens to the whole model (sound). See the fn.
            if let Some(gw) = detect_guard_wrapper(db, body, *callee, args, model_local) {
                // (i) the inline lambda body — the authorised continuation. The
                // lambda captures the arm's `model_local`; walk it in place.
                recur!(gw.lambda_body, let_locals);
                // (ii) the guard helper's own writes on its model parameter, with
                // its continuation call skipped.
                collect_guard_wrapper_writes(
                    db,
                    gw.guard,
                    gw.model_arg_idx,
                    gw.cont_arg_idx,
                    write_fields,
                    writes_whole,
                    depth + 1,
                );
                return;
            }
            let model_positions: Vec<usize> = args
                .iter()
                .enumerate()
                .filter(|(_, a)| is_model_var(body, **a, model_local))
                .map(|(i, _)| i)
                .collect();
            if model_positions.len() == 1 {
                if let Expr::Var(Res::Def(f)) = &body.exprs[*callee] {
                    inherit_delegate_writes(
                        db,
                        *f,
                        model_positions[0],
                        write_fields,
                        writes_whole,
                        depth + 1,
                    );
                } else {
                    *writes_whole = true;
                }
            } else {
                *writes_whole = true;
            }
        }
        // The arm did not evaluate to a recognizable `(model', cmd)` tuple — be
        // conservative (send the whole model).
        _ => *writes_whole = true,
    }
}

/// Collect the per-leaf ASSIGNED field-sets of an arm tail — one `BTreeSet` per
/// terminal model-producing leaf (each `if`/`case` branch is a separate leaf).
/// Their INTERSECTION is the arm's `always_written` (fields assigned fresh on
/// EVERY leaf, never preserved from the client model).
///
/// Deliberately narrower than [`collect_writes_tail`]: it models only the clean
/// structural shapes (a bare-model preserve, a field-preserving `Update`, and
/// the `let`/`if`/`case`/by-name scaffolding around them). Any leaf it cannot
/// prove is a field-preserving transform (a fresh record, an opaque producer, a
/// helper delegate, a guard-wrapper) returns `None`, and the caller then treats
/// `always_written` as EMPTY — every written field rides the request, the sound
/// over-approximation. This never contradicts `collect_writes_tail`: a shape
/// that sets `writes_whole_model` there makes `always_written` unused here.
fn collect_write_leaves(
    db: &dyn TyDb,
    body: &Body,
    e: ExprId,
    model_local: Option<LocalId>,
    let_locals: &HashMap<LocalId, ExprId>,
    depth: usize,
    cont_local: Option<LocalId>,
) -> Option<Vec<BTreeSet<String>>> {
    if depth > IO_DELEGATE_DEPTH {
        return None;
    }
    match &body.exprs[e] {
        Expr::Tuple(xs) if xs.len() == 2 => {
            let m = xs[0];
            // Bare `( model, cmd )` — preserves every field, assigns none.
            if is_model_var(body, m, model_local) {
                return Some(vec![BTreeSet::new()]);
            }
            // A field-preserving `{ model | … }` (directly or through a chain of
            // preserving helpers) — the leaf assigns the keys EVERY path of it
            // assigns (NEW-1: a helper that writes `page` on one path only must
            // not count `page` as always written).
            model_always_writes(db, body, m, model_local, let_locals, depth)
                .map(|fields| vec![fields])
        }
        Expr::Let { defs, body: b } => {
            let mut ls = let_locals.clone();
            add_let_locals(defs, &mut ls);
            collect_write_leaves(db, body, *b, model_local, &ls, depth, cont_local)
        }
        Expr::If { arms, els } => {
            let mut out = Vec::new();
            for (_, t) in arms {
                out.extend(collect_write_leaves(
                    db,
                    body,
                    *t,
                    model_local,
                    let_locals,
                    depth,
                    cont_local,
                )?);
            }
            out.extend(collect_write_leaves(
                db,
                body,
                *els,
                model_local,
                let_locals,
                depth,
                cont_local,
            )?);
            Some(out)
        }
        Expr::Case { branches, .. } => {
            let mut out = Vec::new();
            for br in branches {
                out.extend(collect_write_leaves(
                    db,
                    body,
                    br.body,
                    model_local,
                    let_locals,
                    depth,
                    cont_local,
                )?);
            }
            Some(out)
        }
        // A let-bound `(model', cmd)` returned by name — resolve and analyse it.
        // Chasing a name can cycle, so this step spends depth.
        Expr::Var(Res::Local(l)) => match let_locals.get(l) {
            Some(bound) => collect_write_leaves(
                db,
                body,
                *bound,
                model_local,
                let_locals,
                depth + 1,
                cont_local,
            ),
            None => None,
        },
        // A call to the guard's continuation parameter (`cont ()`), met while
        // walking the guard helper's own body: the authorised path, whose leaves
        // are the inline lambda's (walked by the arm). It adds no leaf here.
        Expr::Call(callee, _) if matches!(&body.exprs[*callee], Expr::Var(Res::Local(l)) if cont_local == Some(*l)) => {
            Some(Vec::new())
        }
        // Guard-wrapper tail `GUARD model (\_ -> CONT)`. The response leaves are
        // the AUTHORISED continuation's (the lambda body) AND the guard helper's
        // own reject leaves: a user guard's reject path is an ordinary
        // `( model', cmd )` answer (`( m, Cmd.none )`), not a 403. A field the
        // lambda writes but the reject path keeps is therefore NOT written on
        // every leaf, and must ride the request; before this the reject leaves
        // were left out, the field was dropped from the request, and the
        // rejected branch answered `init ()`'s value for it. A guard body that
        // cannot be modelled gives up (`None`: every written field rides).
        Expr::Call(callee, args) => {
            let gw = detect_guard_wrapper(db, body, *callee, args, model_local)?;
            let mut out = collect_write_leaves(
                db,
                body,
                gw.lambda_body,
                model_local,
                let_locals,
                depth,
                cont_local,
            )?;
            out.extend(guard_reject_leaves(
                db,
                gw.guard,
                gw.model_arg_idx,
                gw.cont_arg_idx,
                depth + 1,
            )?);
            Some(out)
        }
        // Anything else (a delegate call, an opaque producer) is not modelled —
        // give up so `always_written` is empty (send every field, sound).
        _ => None,
    }
}

/// The fields a field-preserving model-valued expression assigns on EVERY
/// path: the counterpart of [`model_write_shape`], which answers the fields
/// assigned on SOME path (the write-set, a union). `if`/`case` intersect their
/// branches, a helper call contributes what the helper writes on every path of
/// its own body. `None` when the shape is not modelled (the caller then treats
/// nothing as always written, the sound over-approximation).
fn model_always_writes(
    db: &dyn TyDb,
    body: &Body,
    e: ExprId,
    model_local: Option<LocalId>,
    let_locals: &HashMap<LocalId, ExprId>,
    depth: usize,
) -> Option<BTreeSet<String>> {
    if depth > IO_DELEGATE_DEPTH {
        return None;
    }
    let intersect = |sets: Vec<BTreeSet<String>>| -> Option<BTreeSet<String>> {
        let mut it = sets.into_iter();
        let mut acc = it.next()?;
        for s in it {
            acc = acc.intersection(&s).cloned().collect();
        }
        Some(acc)
    };
    match &body.exprs[e] {
        Expr::Var(Res::Local(l)) if Some(*l) == model_local => Some(BTreeSet::new()),
        Expr::Var(Res::Local(l)) => {
            let bound = *let_locals.get(l)?;
            model_always_writes(db, body, bound, model_local, let_locals, depth + 1)
        }
        Expr::Update { base, fields } => {
            let mut s = model_always_writes(db, body, *base, model_local, let_locals, depth)?;
            for (n, _) in fields {
                s.insert(n.as_str().to_string());
            }
            Some(s)
        }
        Expr::Call(callee, args) => {
            let Expr::Var(Res::Def(f)) = &body.exprs[*callee] else {
                return None;
            };
            let derived: Vec<usize> = args
                .iter()
                .enumerate()
                .filter(|(_, a)| {
                    model_write_shape(db, body, **a, model_local, let_locals, depth).is_some()
                })
                .map(|(i, _)| i)
                .collect();
            if derived.len() != 1 {
                return None;
            }
            let i = derived[0];
            let mut s = helper_always_writes_at(db, *f, i, depth + 1)?;
            s.extend(model_always_writes(
                db,
                body,
                args[i],
                model_local,
                let_locals,
                depth,
            )?);
            Some(s)
        }
        Expr::Let { defs, body: b } => {
            let mut ls = let_locals.clone();
            add_let_locals(defs, &mut ls);
            model_always_writes(db, body, *b, model_local, &ls, depth)
        }
        Expr::If { arms, els } => {
            let mut sets = Vec::new();
            for (_, t) in arms {
                sets.push(model_always_writes(
                    db,
                    body,
                    *t,
                    model_local,
                    let_locals,
                    depth,
                )?);
            }
            sets.push(model_always_writes(
                db,
                body,
                *els,
                model_local,
                let_locals,
                depth,
            )?);
            intersect(sets)
        }
        Expr::Case { branches, .. } => {
            let mut sets = Vec::new();
            for br in branches {
                sets.push(model_always_writes(
                    db,
                    body,
                    br.body,
                    model_local,
                    let_locals,
                    depth,
                )?);
            }
            intersect(sets)
        }
        _ => None,
    }
}

/// What helper `f` assigns on every path to its parameter at index `i`.
fn helper_always_writes_at(
    db: &dyn TyDb,
    f: DefId,
    i: usize,
    depth: usize,
) -> Option<BTreeSet<String>> {
    if depth > IO_DELEGATE_DEPTH {
        return None;
    }
    let loc = db.def_loc(f)?;
    let body = db.elaborated_body_of(loc.module, f)?;
    let body: &Body = &body;
    let root = body.root?;
    let mlocal = param_local_at(body, i)?;
    let let_locals: HashMap<LocalId, ExprId> = HashMap::new();
    model_always_writes(db, body, root, Some(mlocal), &let_locals, depth + 1)
}

/// The response leaves of a guard helper's own body (`requireFlag m k = if m.flag
/// then k () else ( m, Cmd.none )`) over its model parameter, with each call to
/// its continuation parameter adding no leaf (that path's leaves are the arm's
/// inline lambda). `None` when the body cannot be modelled.
fn guard_reject_leaves(
    db: &dyn TyDb,
    guard: DefId,
    model_arg_idx: usize,
    cont_arg_idx: usize,
    depth: usize,
) -> Option<Vec<BTreeSet<String>>> {
    if depth > IO_DELEGATE_DEPTH {
        return None;
    }
    let loc = db.def_loc(guard)?;
    let body = db.elaborated_body_of(loc.module, guard)?;
    let body: &Body = &body;
    let root = body.root?;
    let mlocal = param_local_at(body, model_arg_idx)?;
    let clocal = param_local_at(body, cont_arg_idx)?;
    let let_locals: HashMap<LocalId, ExprId> = HashMap::new();
    collect_write_leaves(
        db,
        body,
        root,
        Some(mlocal),
        &let_locals,
        depth,
        Some(clocal),
    )
}

/// The `always_written` intersection for an arm: the fields assigned fresh on
/// EVERY response leaf. Empty when the leaves could not all be modelled (sound
/// over-approximation — every written field then rides the request).
fn always_written_of(
    db: &dyn TyDb,
    body: &Body,
    arm_body: ExprId,
    model_local: Option<LocalId>,
    let_locals: &HashMap<LocalId, ExprId>,
) -> Vec<String> {
    match collect_write_leaves(db, body, arm_body, model_local, let_locals, 0, None) {
        Some(leaves) if !leaves.is_empty() => {
            let mut it = leaves.into_iter();
            let mut acc = it.next().unwrap();
            for s in it {
                acc = acc.intersection(&s).cloned().collect();
            }
            acc.into_iter().collect()
        }
        _ => Vec::new(),
    }
}

/// Record the plain single-binder value `let`s (`x = expr`, no params, no
/// destructure) of `defs` into `ls` (LocalId → its bound expression), so a later
/// by-name return of a `(model', cmd)` tuple or a model alias can be resolved.
/// Effect-forcing binders (`let _ = …`) and destructures carry no name and are
/// skipped.
fn add_let_locals(defs: &[LocalDef], ls: &mut HashMap<LocalId, ExprId>) {
    for d in defs {
        if d.params.is_empty() && d.pat.is_none() && d.binders.len() == 1 {
            ls.insert(d.binders[0].1, d.body);
        }
    }
}

/// The value-parameter local at position `i` of a def, when it is a plain
/// `Var`/`Alias` binder. Used to map a bare-model argument to the helper
/// parameter it flows into. `None` when the position is absent or destructured.
fn param_local_at(body: &Body, i: usize) -> Option<LocalId> {
    let pat = *body.params.get(i)?;
    match &body.pats[pat] {
        Pattern::Var(l) => Some(*l),
        Pattern::Alias(_, l) => Some(*l),
        _ => None,
    }
}

/// The write-set of a helper `f : … -> Model -> … -> Model` (returning a BARE
/// `Model`) that takes its model parameter at position `i`. `Some(fields)` when `f` is provably
/// field-preserving over that parameter (a `{ param | … }` return, directly or
/// through a field-preserving chain, via [`model_write_shape`]); `None` when it is
/// not — e.g. it returns a NON-model value (`pluck model : … -> Tag` → the body is
/// not a `{ param | … }` shape), uses the parameter opaquely, or could not be
/// resolved. Uses `model_write_shape` (a bare-`Model` return), NOT the
/// tuple-based `inherit_delegate_writes` (which analyses a `(Model, Cmd)` arm
/// tail).
fn helper_writeset_at(db: &dyn TyDb, f: DefId, i: usize, depth: usize) -> Option<BTreeSet<String>> {
    if depth > IO_DELEGATE_DEPTH {
        return None;
    }
    let loc = db.def_loc(f)?;
    let body = db.elaborated_body_of(loc.module, f)?;
    let body: &Body = &body;
    let root = body.root?;
    let mlocal = param_local_at(body, i)?;
    let let_locals: HashMap<LocalId, ExprId> = HashMap::new();
    model_write_shape(db, body, root, Some(mlocal), &let_locals, depth + 1)
}

/// Inherit a whole-arm delegate's tail write-set: `f : … -> Model -> … ->
/// (Model, Cmd)` applied with the bare model at argument index `i` contributes
/// exactly the fields `f`'s own tail rewrites of its parameter at index `i`. An
/// unresolvable `f`, a parameter at `i` that is absent or destructured, or a tail
/// that is not a recognisable narrow return, sets `writes_whole` (sound). The
/// tail is analysed by the SAME `collect_writes_tail` machinery, which already
/// fails closed to the whole model for a fresh record or an opaque producer.
fn inherit_delegate_writes(
    db: &dyn TyDb,
    f: DefId,
    i: usize,
    write_fields: &mut BTreeSet<String>,
    writes_whole: &mut bool,
    depth: usize,
) {
    if depth > IO_DELEGATE_DEPTH {
        *writes_whole = true;
        return;
    }
    let Some(loc) = db.def_loc(f) else {
        *writes_whole = true;
        return;
    };
    let Some(body) = db.elaborated_body_of(loc.module, f) else {
        *writes_whole = true;
        return;
    };
    let body: &Body = &body;
    let (Some(root), Some(mlocal)) = (body.root, param_local_at(body, i)) else {
        *writes_whole = true;
        return;
    };
    let mut allowed: HashSet<ExprId> = HashSet::new();
    let let_locals: HashMap<LocalId, ExprId> = HashMap::new();
    collect_writes_tail(
        db,
        body,
        root,
        Some(mlocal),
        &let_locals,
        write_fields,
        writes_whole,
        &mut allowed,
        depth + 1,
        None,
    );
}

/// A recognised guard-wrapper tail `GUARD model (\_ -> CONT)` (see
/// [`detect_guard_wrapper`]).
struct GuardWrapper {
    /// The guard helper def (`requireAdmin`).
    guard: DefId,
    /// The call-argument index the bare model occupies (the guard's model param).
    model_arg_idx: usize,
    /// The call-argument index the inline lambda occupies (the guard's
    /// continuation param).
    cont_arg_idx: usize,
    /// The inline lambda's body — the authorised continuation.
    lambda_body: ExprId,
}

/// Recognise a higher-order guard-wrapper tail `GUARD model (\_ -> CONT)`: a
/// resolvable `Def` callee applied to EXACTLY two value arguments, one the bare
/// model and the other an INLINE lambda continuation. Returns the guard def, the
/// argument index the bare model occupies, the argument index the lambda occupies
/// (its complement), and the lambda body. `None` — the caller then keeps today's
/// whole-model delegate behaviour (sound) — when the callee is not a resolvable
/// def, the arity is not two, the model is not passed bare, the other argument is
/// not an inline lambda, or the guard's own body does not bind plain parameters at
/// both positions (so its own I/O is not analysable). This is the fail-closed
/// gate: a shape that does not MATCH the guard-wrapper is never narrowed.
fn detect_guard_wrapper(
    db: &dyn TyDb,
    body: &Body,
    callee: ExprId,
    args: &[ExprId],
    model_local: Option<LocalId>,
) -> Option<GuardWrapper> {
    let Expr::Var(Res::Def(guard)) = &body.exprs[callee] else {
        return None;
    };
    if args.len() != 2 {
        return None;
    }
    // Exactly one argument is the bare model.
    let model_positions: Vec<usize> = args
        .iter()
        .enumerate()
        .filter(|(_, a)| is_model_var(body, **a, model_local))
        .map(|(i, _)| i)
        .collect();
    if model_positions.len() != 1 {
        return None;
    }
    let model_arg_idx = model_positions[0];
    // With two arguments the continuation is the complement index.
    let cont_arg_idx = 1 - model_arg_idx;
    // The OTHER argument must be an INLINE lambda continuation — a passed-by-name
    // helper (`GUARD model handler`) is opaque and stays whole-model (fail closed).
    let Expr::Lambda {
        body: lambda_body, ..
    } = &body.exprs[args[cont_arg_idx]]
    else {
        return None;
    };
    // The guard's own body must resolve and bind plain parameters at BOTH the
    // model and continuation positions, so its model I/O + its continuation are
    // both identifiable. Otherwise fail closed to the whole model.
    let loc = db.def_loc(*guard)?;
    let gbody = db.elaborated_body_of(loc.module, *guard)?;
    let gbody: &Body = &gbody;
    gbody.root?;
    param_local_at(gbody, model_arg_idx)?;
    param_local_at(gbody, cont_arg_idx)?;
    Some(GuardWrapper {
        guard: *guard,
        model_arg_idx,
        cont_arg_idx,
        lambda_body: *lambda_body,
    })
}

/// The guard helper's OWN write-set on its model parameter — its deny / unauth
/// path (e.g. `( { model | error = … }, cmd )`, or a bare `( model, cmd )` that
/// writes nothing). The guard's continuation call (`cont ()`, whose parameter is
/// at `cont_arg_idx`) is SKIPPED: that path's writes are the inline lambda's,
/// unioned by the caller. Fail-closed: an unresolvable guard, a missing plain
/// parameter, or a tail the walk cannot bound sets `writes_whole` (sound).
fn collect_guard_wrapper_writes(
    db: &dyn TyDb,
    guard: DefId,
    model_arg_idx: usize,
    cont_arg_idx: usize,
    write_fields: &mut BTreeSet<String>,
    writes_whole: &mut bool,
    depth: usize,
) {
    if depth > IO_DELEGATE_DEPTH {
        *writes_whole = true;
        return;
    }
    let Some(loc) = db.def_loc(guard) else {
        *writes_whole = true;
        return;
    };
    let Some(body) = db.elaborated_body_of(loc.module, guard) else {
        *writes_whole = true;
        return;
    };
    let body: &Body = &body;
    let (Some(root), Some(mlocal), Some(clocal)) = (
        body.root,
        param_local_at(body, model_arg_idx),
        param_local_at(body, cont_arg_idx),
    ) else {
        *writes_whole = true;
        return;
    };
    let mut allowed: HashSet<ExprId> = HashSet::new();
    let let_locals: HashMap<LocalId, ExprId> = HashMap::new();
    collect_writes_tail(
        db,
        body,
        root,
        Some(mlocal),
        &let_locals,
        write_fields,
        writes_whole,
        &mut allowed,
        depth + 1,
        Some(clocal),
    );
}

/// The read-set a `Model -> X` helper `f` reads of its parameter at position `i`
/// — inherited when an arm passes it the bare model. `Some(fields)` when `f`
/// reads its parameter only via precise `param.field` accesses (or via further
/// pure accessors); `None` when `f` uses the parameter opaquely or could not be
/// resolved (the caller then reads the whole model). Reuses the arm-level walks
/// (writes first to populate the bare-return set, then reads) so a helper is
/// analysed exactly as an arm body would be.
fn helper_readset(db: &dyn TyDb, f: DefId, i: usize, depth: usize) -> Option<BTreeSet<String>> {
    if depth > IO_DELEGATE_DEPTH {
        return None;
    }
    let loc = db.def_loc(f)?;
    let body = db.elaborated_body_of(loc.module, f)?;
    let body: &Body = &body;
    let root = body.root?;
    // A parameter the helper never binds reads nothing (`guard msg _`), and a
    // record pattern reads exactly the fields it names (`guard msg { role }`).
    // Neither binds a model local, so without this both fell through to
    // "opaque" and the caller shipped the whole model — which also dragged
    // wire-undecodable fields into every request.
    match body.params.get(i).map(|p| &body.pats[*p]) {
        Some(Pattern::Anything) => return Some(BTreeSet::new()),
        Some(Pattern::Record(fields)) => {
            return Some(fields.iter().map(|(n, _)| n.as_str().to_string()).collect());
        }
        _ => {}
    }
    let mlocal = param_local_at(body, i)?;
    let let_locals: HashMap<LocalId, ExprId> = HashMap::new();
    let mut wf: BTreeSet<String> = BTreeSet::new();
    let mut ww = false;
    let mut allowed: HashSet<ExprId> = HashSet::new();
    collect_writes_tail(
        db,
        body,
        root,
        Some(mlocal),
        &let_locals,
        &mut wf,
        &mut ww,
        &mut allowed,
        depth + 1,
        None,
    );
    let mut rf: BTreeSet<String> = BTreeSet::new();
    let mut whole = false;
    let rc = ReadCtx {
        db,
        body,
        model_local: Some(mlocal),
        allowed_bare: &allowed,
        destr: destructure_locals(body),
    };
    // The helper's result is judged where the caller uses it
    // (`ReadCtx::carries` / `helper_carries_param`): a flow position here.
    collect_reads(&rc, root, &let_locals, true, &mut rf, &mut whole, depth + 1);
    if whole {
        None
    } else {
        Some(rf)
    }
}

/// Analyse an expression `e` that must evaluate to a `Model` value, in a context
/// whose model parameter is `model_local`. Returns `Some(fields)` when `e` is a
/// PROVABLY field-preserving transform of that model — a bare model, a
/// `{ model | … }` update, a `let`/model alias of such, or a chain of
/// field-preserving `Model -> Model` helpers applied to such — writing exactly
/// `fields`. Returns `None` when the value is not provably narrow (a fresh
/// `Record`, an opaque producer, a helper that is not field-preserving), so the
/// caller over-approximates to the whole model (sound — never drops a write).
fn model_write_shape(
    db: &dyn TyDb,
    body: &Body,
    e: ExprId,
    model_local: Option<LocalId>,
    let_locals: &HashMap<LocalId, ExprId>,
    depth: usize,
) -> Option<BTreeSet<String>> {
    if depth > IO_DELEGATE_DEPTH {
        return None;
    }
    match &body.exprs[e] {
        // The bare model parameter: a field-preserving identity, writes nothing.
        Expr::Var(Res::Local(l)) if Some(*l) == model_local => Some(BTreeSet::new()),
        // A `let`-bound local aliasing a model-valued expression: resolve it.
        // Chasing a name CAN cycle, so this DOES spend depth (the ceiling bounds
        // a runaway alias chain — `None`, i.e. the whole model, sound).
        Expr::Var(Res::Local(l)) => {
            let bound = *let_locals.get(l)?;
            model_write_shape(db, body, bound, model_local, let_locals, depth + 1)
        }
        // `{ base | f = … }` — `base` must itself be field-preserving. Structural
        // (a sub-expression of a finite tree): preserve depth.
        Expr::Update { base, fields } => {
            let mut s = model_write_shape(db, body, *base, model_local, let_locals, depth)?;
            for (n, _) in fields {
                s.insert(n.as_str().to_string());
            }
            Some(s)
        }
        // `f arg` — a field-preserving `Model -> Model` helper applied to a
        // field-preserving argument. The written set is the union. The helper
        // call crosses a def boundary, so it spends depth; the argument is a
        // structural sub-expression and does not.
        // `f a0 … an` — a field-preserving `… -> Model -> … -> Model` helper applied
        // to a field-preserving model-derived value in EXACTLY ONE argument
        // position. The written set is the helper's own writes on THAT parameter
        // (`helper_writeset_at`, which honours the model's position) unioned with the
        // derived argument's writes. The other arguments carry Msg payloads or pure
        // values; they never widen the MODEL shape. Zero or ≥2 model-derived args ⇒
        // ambiguous target ⇒ `None` (whole model). A callee that returns a NON-model
        // (`pluck model : … -> Tag`) yields `None` via `helper_writeset_at`, so it is
        // NOT treated as a model-returning value — the read-side guard then leaves a
        // pure accessor precise. Generalises the former single-argument form.
        Expr::Call(callee, args) => {
            let Expr::Var(Res::Def(f)) = &body.exprs[*callee] else {
                return None;
            };
            let derived: Vec<(usize, BTreeSet<String>)> = args
                .iter()
                .enumerate()
                .filter_map(|(i, a)| {
                    model_write_shape(db, body, *a, model_local, let_locals, depth).map(|s| (i, s))
                })
                .collect();
            if derived.len() != 1 {
                return None;
            }
            let (i, arg_shape) = &derived[0];
            let mut s = helper_writeset_at(db, *f, *i, depth + 1)?;
            s.extend(arg_shape.iter().cloned());
            Some(s)
        }
        // `let`/`if`/`case` scaffolding is structural — a finite HIR sub-tree, so
        // it preserves depth (matches the tail walk in `collect_writes_tail`).
        Expr::Let { defs, body: b } => {
            let mut ls = let_locals.clone();
            add_let_locals(defs, &mut ls);
            model_write_shape(db, body, *b, model_local, &ls, depth)
        }
        Expr::If { arms, els } => {
            let mut s = BTreeSet::new();
            for (_, t) in arms {
                s.extend(model_write_shape(
                    db,
                    body,
                    *t,
                    model_local,
                    let_locals,
                    depth,
                )?);
            }
            s.extend(model_write_shape(
                db,
                body,
                *els,
                model_local,
                let_locals,
                depth,
            )?);
            Some(s)
        }
        Expr::Case { branches, .. } => {
            let mut s = BTreeSet::new();
            for br in branches {
                s.extend(model_write_shape(
                    db,
                    body,
                    br.body,
                    model_local,
                    let_locals,
                    depth,
                )?);
            }
            Some(s)
        }
        // A fresh `Record`, an opaque producer, … — not provably narrow.
        _ => None,
    }
}

/// The Msg args an arm pattern binds, in source order (`ToggleTodo id` →
/// `["id"]`; `StartEdit id current` → `["id", "current"]`). Names are sliced
/// from each binder's source span (`Pattern::Var` carries a `LocalId`, not a
/// name); a `Record`-destructure binder already carries its field name.
/// Whether each argument of an arm's Msg pattern is a plain name
/// (`Report line`), the only shape a SERVER arm's Msg can be rebuilt from on
/// the backend. A nested pattern (`Report (Ok line)`, `Pick { id }`,
/// `Pair ( a, b )`) or a wildcard (`Report _`) binds the pieces or nothing, not
/// the argument, so the backend would apply the constructor to the wrong value.
pub(crate) fn msg_args_are_plain_names(body: &Body, pat: PatId) -> bool {
    match &body.pats[pat] {
        Pattern::Ctor { args, .. } => args
            .iter()
            .all(|a| matches!(body.pats[*a], Pattern::Var(_))),
        _ => true,
    }
}

fn msg_arg_names(body: &Body, pat: PatId, src: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if let Pattern::Ctor { args, .. } = &body.pats[pat] {
        for a in args {
            collect_binder_names(body, *a, src, &mut out);
        }
    }
    out
}

/// The Msg args an arm pattern binds, WITH their types — parallel to
/// [`msg_arg_names`] by name+order, but each entry carries the binder's resolved
/// `ty::Ty` (from the typed HIR `locals` table) + its primitive codec. The
/// `spa-split` generator uses these to give each Msg-arg RPC-request field a real
/// codec (`Toggle Int` → `id : Int` with `Codec.int`). A binder whose type could
/// not be read yields `ty: None` / `codec: None`, which the generator reports as
/// an unresolved-codec error rather than guessing.
fn msg_arg_field_tys(
    body: &Body,
    pat: PatId,
    src: &str,
    locals: &ty::BodyTypes,
) -> Vec<ModelFieldTy> {
    let mut out: Vec<ModelFieldTy> = Vec::new();
    if let Pattern::Ctor { args, .. } = &body.pats[pat] {
        for a in args {
            collect_binder_fields(body, *a, src, locals, &mut out);
        }
    }
    out
}

fn field_for_local(name: String, local: Option<LocalId>, locals: &ty::BodyTypes) -> ModelFieldTy {
    let ty = local.and_then(|l| locals.local(l));
    let mut f = match &ty {
        Some(t) => field_ty_codec(t),
        None => ModelFieldTy {
            name: String::new(),
            ty_name: "any".to_string(),
            codec: None,
            ty: None,
        },
    };
    f.name = name;
    f
}

fn collect_binder_fields(
    body: &Body,
    pat: PatId,
    src: &str,
    locals: &ty::BodyTypes,
    out: &mut Vec<ModelFieldTy>,
) {
    match &body.pats[pat] {
        Pattern::Var(l) => {
            if let Some(name) = slice_binder_name(body, pat, src) {
                out.push(field_for_local(name, Some(*l), locals));
            }
        }
        Pattern::Alias(inner, l) => {
            if let Some(name) = slice_binder_name(body, pat, src) {
                out.push(field_for_local(name, Some(*l), locals));
            }
            collect_binder_fields(body, *inner, src, locals, out);
        }
        Pattern::Record(binders) => {
            for (n, l) in binders {
                out.push(field_for_local(n.as_str().to_string(), Some(*l), locals));
            }
        }
        Pattern::Tuple(ps) | Pattern::List(ps) => {
            for p in ps {
                collect_binder_fields(body, *p, src, locals, out);
            }
        }
        Pattern::Cons(h, t) => {
            collect_binder_fields(body, *h, src, locals, out);
            collect_binder_fields(body, *t, src, locals, out);
        }
        Pattern::Ctor { args, .. } => {
            for a in args {
                collect_binder_fields(body, *a, src, locals, out);
            }
        }
        _ => {}
    }
}

fn collect_binder_names(body: &Body, pat: PatId, src: &str, out: &mut Vec<String>) {
    match &body.pats[pat] {
        Pattern::Var(_) => {
            if let Some(name) = slice_binder_name(body, pat, src) {
                out.push(name);
            }
        }
        Pattern::Alias(inner, _) => {
            // `p as name` — take the alias name plus any binders inside `p`.
            if let Some(name) = slice_binder_name(body, pat, src) {
                out.push(name);
            }
            collect_binder_names(body, *inner, src, out);
        }
        Pattern::Record(binders) => {
            for (n, _) in binders {
                out.push(n.as_str().to_string());
            }
        }
        Pattern::Tuple(ps) | Pattern::List(ps) => {
            for p in ps {
                collect_binder_names(body, *p, src, out);
            }
        }
        Pattern::Cons(h, t) => {
            collect_binder_names(body, *h, src, out);
            collect_binder_names(body, *t, src, out);
        }
        Pattern::Ctor { args, .. } => {
            for a in args {
                collect_binder_names(body, *a, src, out);
            }
        }
        _ => {}
    }
}

/// Slice a binder's identifier text out of the module source via its pattern
/// span. Returns `None` if the span is absent or the sliced text is not a plain
/// identifier (e.g. a recovery node) — never fabricates a name.
fn slice_binder_name(body: &Body, pat: PatId, src: &str) -> Option<String> {
    let (start, end) = pat_range(body, pat, src)?;
    let text = src.get(start..end)?;
    if !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '\'')
        && text.chars().next().is_some_and(|c| !c.is_numeric())
    {
        Some(text.to_string())
    } else {
        None
    }
}

/// The Model's field list from the `update` result type `( Model, Cmd msg )`.
/// `None` when the shape is not the expected TEA tuple (then callers print
/// "whole model" without enumerating).
fn model_fields_from_result(result: &Option<ty::Ty>) -> Option<Vec<String>> {
    if let Some(ty::Ty::Tuple(xs)) = result {
        if xs.len() == 2 {
            if let ty::Ty::Record(fields, _) = &xs[0] {
                let mut names: Vec<String> =
                    fields.iter().map(|(n, _)| n.as_str().to_string()).collect();
                names.sort();
                return Some(names);
            }
        }
    }
    None
}

/// The `LocalId` of `update`'s second parameter (`model`), if it is a plain
/// `Pattern::Var`. `None` for a destructured / aliased model param — callers
/// then over-approximate the I/O sets to the whole model.
fn model_param_local(body: &Body) -> Option<LocalId> {
    let pat = *body.params.get(1)?;
    match &body.pats[pat] {
        Pattern::Var(l) => Some(*l),
        Pattern::Alias(_, l) => Some(*l),
        _ => None,
    }
}

/// The DIRECT (non-compose) server reason for an arm: its own server kernel /
/// FFI, a non-`update` server callee, or a generic `update` use. `None` → the
/// arm is server only if it composes a server arm (handled by the fixpoint).
fn arm_direct_reason(db: &dyn TyDb, acc: &Refs, graph: &Graph) -> Option<String> {
    if let Some(reason) = acc.direct_server_reason() {
        return Some(reason);
    }
    // `update` is never in `acc.callees` under precision ctx, so this cannot pick
    // it up — only genuine non-`update` server callees.
    let mut server_callees: Vec<DefId> = acc
        .callees
        .iter()
        .copied()
        .filter(|c| graph.server.contains(c))
        .collect();
    server_callees.sort();
    if let Some(c) = server_callees.first() {
        let origin = graph
            .root_reason
            .get(c)
            .cloned()
            .unwrap_or_else(|| "server".into());
        let cn = db
            .def_loc(*c)
            .map(|l| format!("{}.{}", db.module_name(l.module), l.name.as_str()))
            .unwrap_or_else(|| "a server-tainted binding".into());
        return Some(format!("references {cn} ({origin})"));
    }
    if acc.generic_update {
        return Some("uses `update` generically (dynamic/value use → conservative server)".into());
    }
    None
}

/// How deep a planned arm may go through helpers before it holds.
const CLIENT_PLAN_DEPTH: usize = IO_DELEGATE_DEPTH;

/// How the client runs a server arm's own MODEL write (see
/// [`BranchVerdict::client_model`]), or why it cannot.
///
/// The SHAPE: the arm's tail positions, through `let` / `if` / `case` and
/// saturated calls to top-level helpers (directly, or through `|>` / `<|`),
/// end in `( model', cmd )` tuples. A leaf whose command half is `Cmd.none`
/// alone stays in the client (Sky.Live performs nothing there, so the client
/// sends no request); every other command half becomes the RPC. A helper whose
/// own tail holds such a leaf is called through its client copy. Anything else
/// in a tail position (a tuple bound to a name, a lambda, a guard wrapper, a
/// recursive or partly applied helper, `update X model`) holds.
///
/// The TAINT check is one walk: everything the client copy evaluates, which
/// is the whole arm body and every copied helper body minus the RPC command
/// halves and the copied helpers' callee names, must reach no server effect
/// and no server-tainted value, compose no other arm, and force no effect. So
/// every local in scope on the client is client data, and every condition the
/// client evaluates is the one the server evaluates on the same request model
/// (the read-set walk includes the fields it reads).
///
/// `src` is the source of the module that declares `update`.
fn client_model_plan(
    db: &dyn TyDb,
    graph: &Graph,
    body: &Body,
    arm_body: ExprId,
    shared: &Refs,
    ctx: &CollectCtx,
    src: &str,
) -> Result<ClientModelPlan, ClientModelHold> {
    struct Walk<'a> {
        db: &'a dyn TyDb,
        update_def: Option<DefId>,
        // Helpers with a client copy, and their splice expression ids.
        copied: BTreeMap<DefId, Vec<(ExprId, PlanSpliceKind)>>,
        // Helpers on the path that need no copy (no RPC leaf below them).
        plain: HashSet<DefId>,
        stack: Vec<DefId>,
    }
    fn shape_hold(what: &str) -> ClientModelHold {
        ClientModelHold::new(
            format!(
                "its result is {what}, not a `( model, cmd )` tuple reached through `let`, `if`, \
                 `case` or a helper called with all its arguments"
            ),
            "return the `( model, cmd )` tuples from the arm itself, or from a top-level helper \
             called with all its arguments",
        )
    }
    impl Walk<'_> {
        fn def_name(&self, d: DefId) -> String {
            self.db
                .def_loc(d)
                .map(|l| l.name.as_str().to_string())
                .unwrap_or_else(|| "a helper".to_string())
        }

        fn tail(
            &mut self,
            body: &Body,
            e: ExprId,
            out: &mut Vec<(ExprId, PlanSpliceKind)>,
        ) -> Result<(), ClientModelHold> {
            // One level per level of the tree it walks: grow the stack on demand.
            base::ensure_stack(|| match &body.exprs[e] {
                Expr::Tuple(xs) if xs.len() == 2 => {
                    let mut leaves = Vec::new();
                    resolve_cmd_leaves(self.db, body, xs[1], &mut leaves);
                    if !matches!(leaves.as_slice(), [CmdLeaf::NoneCmd]) {
                        out.push((xs[1], PlanSpliceKind::Rpc));
                    }
                    Ok(())
                }
                Expr::Let { body: b, .. } => self.tail(body, *b, out),
                Expr::If { arms, els } => {
                    for (_, t) in arms {
                        self.tail(body, *t, out)?;
                    }
                    self.tail(body, *els, out)
                }
                Expr::Case { branches, .. } => {
                    for br in branches {
                        self.tail(body, br.body, out)?;
                    }
                    Ok(())
                }
                // A bind line in tail position: the synthesised call has no
                // source of its own to splice (a splice is a source edit), so
                // it is never walked as a helper call of `andThen`. A `( model,
                // cmd )` tuple is never a bind line's monad, so a well-typed arm
                // does not reach here (docs/design/let-bind-lines.md §6).
                Expr::Call(..) if is_bind_call(body, e) => Err(shape_hold("a bind line block")),
                Expr::Call(callee, args) => self.helper(body, *callee, args.len(), out),
                Expr::Binop { op, rhs, .. } if op.as_str() == "|>" => self.piped(body, *rhs, out),
                Expr::Binop { op, lhs, .. } if op.as_str() == "<|" => self.piped(body, *lhs, out),
                Expr::Var(Res::Local(_)) => Err(ClientModelHold::new(
                    "its result tuple is bound to a name",
                    "return the `( model, cmd )` tuple itself instead of a name bound to it",
                )),
                Expr::Lambda { .. } => Err(shape_hold("a function")),
                Expr::Var(_) => Err(shape_hold("a top-level value")),
                _ => Err(shape_hold("another expression")),
            })
        }

        /// `x |> f a` / `f a <| x`: the function side is a call or a name
        /// that the pipe saturates.
        fn piped(
            &mut self,
            body: &Body,
            fun: ExprId,
            out: &mut Vec<(ExprId, PlanSpliceKind)>,
        ) -> Result<(), ClientModelHold> {
            match &body.exprs[fun] {
                Expr::Call(callee, args) => self.helper(body, *callee, args.len() + 1, out),
                Expr::Var(_) => self.helper(body, fun, 1, out),
                _ => Err(shape_hold("a pipe into an expression")),
            }
        }

        /// A call in tail position: a saturated top-level helper is walked
        /// in its own body.
        fn helper(
            &mut self,
            body: &Body,
            callee: ExprId,
            nargs: usize,
            out: &mut Vec<(ExprId, PlanSpliceKind)>,
        ) -> Result<(), ClientModelHold> {
            let d = match &body.exprs[callee] {
                Expr::Var(Res::Def(d)) => *d,
                Expr::Var(Res::Ctor(_)) => return Err(shape_hold("a constructor call")),
                _ => return Err(shape_hold("a call to a function value or a kernel")),
            };
            if Some(d) == self.update_def {
                return Err(ClientModelHold::new(
                    "it runs another arm (`update X model`)",
                    "write that arm's `( model, cmd )` tuple here, or call a shared helper from both arms",
                ));
            }
            let name = self.def_name(d);
            if self.stack.contains(&d) {
                return Err(ClientModelHold::new(
                    format!("the helper `{name}` on its path calls itself"),
                    "keep the recursion out of the arm's result: compute the value first, then \
                     return the tuple",
                ));
            }
            if self.stack.len() >= CLIENT_PLAN_DEPTH {
                return Err(ClientModelHold::new(
                    format!("its helpers nest deeper than {CLIENT_PLAN_DEPTH} calls"),
                    "call fewer nested helpers in the arm's result",
                ));
            }
            if self.copied.contains_key(&d) {
                out.push((callee, PlanSpliceKind::Callee(d)));
                return Ok(());
            }
            if self.plain.contains(&d) {
                return Ok(());
            }
            let loc = self
                .db
                .def_loc(d)
                .ok_or_else(|| shape_hold("a call to an unknown helper"))?;
            let hbody = self
                .db
                .elaborated_body_of(loc.module, d)
                .ok_or_else(|| shape_hold(&format!("a call to `{name}`, which has no body")))?;
            let hbody: &Body = &hbody;
            let root = hbody
                .root
                .ok_or_else(|| shape_hold(&format!("a call to `{name}`, which has no body")))?;
            let params = hbody.params.len();
            if params == 0 || nargs != params {
                return Err(ClientModelHold::new(
                    format!(
                        "the helper `{name}` takes {params} argument(s) and is called with {nargs}"
                    ),
                    format!(
                        "call `{name}` with exactly its {params} parameter(s), and let it return \
                         the `( model, cmd )` tuple itself (not a function)"
                    ),
                ));
            }
            self.stack.push(d);
            let mut inner = Vec::new();
            let walked = self.tail(hbody, root, &mut inner);
            self.stack.pop();
            walked?;
            if inner.is_empty() {
                self.plain.insert(d);
            } else {
                self.copied.insert(d, inner);
                out.push((callee, PlanSpliceKind::Callee(d)));
            }
            Ok(())
        }
    }

    let mut w = Walk {
        db,
        update_def: ctx.update_def,
        copied: BTreeMap::new(),
        plain: HashSet::new(),
        stack: Vec::new(),
    };
    let mut arm_splices = Vec::new();
    w.tail(body, arm_body, &mut arm_splices)?;
    let direct = matches!(&body.exprs[arm_body], Expr::Tuple(xs) if xs.len() == 2);
    if arm_splices.is_empty() {
        return Err(ClientModelHold::new(
            "no command on its path needs the server, yet it reads server data",
            "keep server values inside the command (`Cmd.perform <task> <Msg>`)",
        ));
    }

    // The one taint check: the whole client copy, minus the RPC command
    // halves and the copied helpers' callee names.
    let mut acc = shared.clone();
    let arm_skip: HashSet<ExprId> = arm_splices.iter().map(|(e, _)| *e).collect();
    collect(
        body,
        arm_body,
        &mut acc,
        &CollectCtx {
            skip: Some(&arm_skip),
            ..*ctx
        },
    );
    for (d, sp) in &w.copied {
        let Some(loc) = db.def_loc(*d) else {
            return Err(shape_hold("a call to an unknown helper"));
        };
        let Some((hbody, root)) = db
            .elaborated_body_of(loc.module, *d)
            .and_then(|b| b.root.map(|r| (b, r)))
        else {
            return Err(shape_hold("a call to a helper with no body"));
        };
        let hbody: &Body = &hbody;
        let skip: HashSet<ExprId> = sp.iter().map(|(e, _)| *e).collect();
        collect(
            hbody,
            root,
            &mut acc,
            &CollectCtx {
                skip: Some(&skip),
                ..*ctx
            },
        );
    }
    if acc.inline_force || acc.callees.iter().any(|c| graph.forces(*c)) {
        return Err(ClientModelHold::new(
            "it forces an effect while `update` runs (`Task.run`, or `let _ = <task>`)",
            "move the effect into the command (`Cmd.perform <task> <Msg>`)",
        ));
    }
    if let Some(reason) = arm_direct_reason(db, &acc, graph) {
        return Err(ClientModelHold::new(
            format!("the part the client would run {reason}"),
            "keep every server value inside the command: put the task in `Cmd.perform <task> \
             <Msg>` (not in a `let`, a condition, a `case` subject or the model) and write its \
             result in the result Msg's arm",
        ));
    }
    if !acc.scoped_updates.is_empty() || acc.generic_update {
        return Err(ClientModelHold::new(
            "it runs another arm (`update X model`)",
            "write that arm's `( model, cmd )` tuple here, or call a shared helper from both arms",
        ));
    }

    // Spans and their source text, for the split's fail-closed check.
    let mut texts: HashMap<ModuleId, String> = HashMap::new();
    let splice_of = |b: &Body,
                     msrc: &str,
                     e: ExprId,
                     kind: &PlanSpliceKind|
     -> Result<PlanSplice, ClientModelHold> {
        let span = b
            .expr_spans
            .get(e)
            .and_then(|sp| trim_span(msrc, sp.range))
            .ok_or_else(|| shape_hold("code with no source position"))?;
        let text = msrc
            .get(span.0 as usize..span.1 as usize)
            .ok_or_else(|| shape_hold("code with no source position"))?
            .to_string();
        Ok(PlanSplice {
            span,
            text,
            kind: kind.clone(),
        })
    };
    let arm_span = body
        .expr_spans
        .get(arm_body)
        .and_then(|sp| trim_span(src, sp.range))
        .ok_or_else(|| shape_hold("code with no source position"))?;
    let mut splices = Vec::new();
    for (e, k) in &arm_splices {
        splices.push(splice_of(body, src, *e, k)?);
    }
    splices.sort_by_key(|s| s.span);
    let mut helpers = BTreeMap::new();
    for (d, sp) in &w.copied {
        let loc = db
            .def_loc(*d)
            .ok_or_else(|| shape_hold("a call to an unknown helper"))?;
        let msrc = texts
            .entry(loc.module)
            .or_insert_with(|| db.module_parse(loc.module).syntax().text().to_string())
            .clone();
        let hbody = db
            .elaborated_body_of(loc.module, *d)
            .ok_or_else(|| shape_hold("a call to a helper with no body"))?;
        let hbody: &Body = &hbody;
        let mut hs = Vec::new();
        for (e, k) in sp {
            hs.push(splice_of(hbody, &msrc, *e, k)?);
        }
        hs.sort_by_key(|s| s.span);
        helpers.insert(
            *d,
            HelperPlan {
                module: loc.module,
                module_name: db.module_name(loc.module).to_string(),
                name: loc.name.as_str().to_string(),
                splices: hs,
            },
        );
    }
    Ok(ClientModelPlan {
        direct,
        arm_span,
        splices,
        helpers,
    })
}

/// Is `e` the synthesised call of a bind line `p <- e` (docs/design/
/// let-bind-lines.md §2): `andThen (\p -> rest) e` with no span of its own,
/// in an elaborated body (`TyDb::elaborated_body_of`). A hand-written call
/// always has a span.
pub(crate) fn is_bind_call(body: &Body, e: ExprId) -> bool {
    match &body.exprs[e] {
        Expr::Call(_, args) => {
            args.len() == 2
                && body.expr_span(e).is_none()
                && matches!(&body.exprs[args[0]], Expr::Lambda { params, .. } if params.len() == 1)
        }
        _ => false,
    }
}

/// A node's span can carry its leading trivia (the newline and indent before
/// it): the span of its text alone. `None` when the span does not fit `src`.
fn trim_span(src: &str, r: (u32, u32)) -> Option<(u32, u32)> {
    let t = src.get(r.0 as usize..r.1 as usize)?;
    let lead = (t.len() - t.trim_start().len()) as u32;
    let trail = (t.len() - t.trim_end().len()) as u32;
    (r.0 + lead < r.1 - trail).then_some((r.0 + lead, r.1 - trail))
}

/// The command half of every `( model', cmd )` leaf in `update`'s own body
/// (module `module`, source `src`), through `let` / `if` / `case` and a guard
/// wrapper's inline lambda, as trimmed byte spans in source order. The
/// differential split fuzzer tags each one with its leaf number, so the two
/// runs it compares show which leaf each took. A leaf inside a helper is not
/// listed (its command still shows in the command shape).
/// Constructors whose returned command may contain a DOM scroll or a URL
/// navigation. Unknown
/// commands fail closed only in a scroll-enabled app. This reads resolved
/// command leaves, never source names or model read/write sets.
pub(crate) fn returned_scroll_heads(db: &dyn TyDb, module: ModuleId) -> Option<HashSet<String>> {
    let resolved = db.resolve(module);
    let td = resolved
        .top_defs
        .iter()
        .find(|t| t.name.as_str() == "update")?;
    let body = db.elaborated_body_of(module, td.def)?;
    let body: &Body = &body;
    let mut refs = Refs::default();
    let case = find_top_case(body, body.root?, &mut refs, &CollectCtx::default())?;
    let Expr::Case { branches, .. } = &body.exprs[case] else {
        return None;
    };
    let mut heads = HashSet::new();
    let mut edges = Vec::new();
    for arm in branches {
        let Some(head) = arm_ctor_key(body, arm.pat) else {
            return None;
        };
        let mut leaves = Vec::new();
        collect_tail_cmd_leaves_tagged(
            db,
            body,
            arm.body,
            false,
            &mut leaves,
            0,
            &mut HashSet::new(),
        );
        if leaves.is_empty() {
            heads.insert(head.clone());
        }
        for (leaf, _) in leaves {
            match leaf {
                // A URL navigation is returned command data too: the server
                // evaluates the outcome's command, the client runs it after
                // the answer renders.
                CmdLeaf::Scroll | CmdLeaf::Nav | CmdLeaf::Unresolvable => {
                    heads.insert(head.clone());
                }
                CmdLeaf::Perform {
                    to_msg: Some(next), ..
                } => edges.push((head.clone(), next)),
                CmdLeaf::Perform { to_msg: None, .. } => {
                    heads.insert(head.clone());
                }
                _ => {}
            }
        }
    }
    loop {
        let before = heads.len();
        for (head, next) in &edges {
            if heads.contains(next) {
                heads.insert(head.clone());
            }
        }
        if heads.len() == before {
            break;
        }
    }
    Some(heads)
}

pub fn update_leaf_cmd_spans(db: &dyn TyDb, module: ModuleId, src: &str) -> Vec<(u32, u32)> {
    fn walk(body: &Body, e: ExprId, src: &str, out: &mut Vec<(u32, u32)>) {
        // One level per level of the tree it walks: grow the stack on demand.
        base::ensure_stack(|| match &body.exprs[e] {
            Expr::Tuple(xs) if xs.len() == 2 => {
                if let Some(r) = body
                    .expr_spans
                    .get(xs[1])
                    .and_then(|sp| trim_span(src, sp.range))
                {
                    out.push(r);
                }
            }
            Expr::Let { body: b, .. } => walk(body, *b, src, out),
            Expr::If { arms, els } => {
                for (_, t) in arms {
                    walk(body, *t, src, out);
                }
                walk(body, *els, src, out);
            }
            Expr::Case { branches, .. } => {
                for br in branches {
                    walk(body, br.body, src, out);
                }
            }
            Expr::Lambda { body: b, .. } => walk(body, *b, src, out),
            // A bind line `p <- e`: the synthesised `andThen (\p -> rest) e`
            // has no span of its own; its leaves are in `rest`
            // (docs/design/let-bind-lines.md §6).
            Expr::Call(_, args) if is_bind_call(body, e) => {
                if let Expr::Lambda { body: lb, .. } = &body.exprs[args[0]] {
                    walk(body, *lb, src, out);
                }
            }
            Expr::Call(_, args) => {
                if let Some(last) = args.last() {
                    if let Expr::Lambda { body: lb, .. } = &body.exprs[*last] {
                        walk(body, *lb, src, out);
                    }
                }
            }
            _ => {}
        })
    }
    let resolved = db.resolve(module);
    let Some(td) = resolved
        .top_defs
        .iter()
        .find(|t| t.name.as_str() == "update")
    else {
        return Vec::new();
    };
    let Some(body) = db.elaborated_body_of(module, td.def) else {
        return Vec::new();
    };
    let body: &Body = &body;
    let Some(root) = body.root else {
        return Vec::new();
    };
    let mut out = Vec::new();
    walk(body, root, src, &mut out);
    out.sort();
    out.dedup();
    // Nested spans cannot be rewritten one by one: keep none of them.
    let nested = out.windows(2).any(|w| w[1].0 < w[0].1);
    if nested {
        return Vec::new();
    }
    out
}

/// The reason a composing arm is server: name the first scoped call it makes to
/// a server arm, carrying that arm's origin ("composes DoServer (…)").
fn compose_reason(
    scoped: &[String],
    by_name: &HashMap<String, usize>,
    server: &[bool],
    direct: &[Option<String>],
) -> String {
    for s in scoped {
        match by_name.get(s) {
            Some(&j) if server[j] => {
                let origin = direct[j]
                    .clone()
                    .unwrap_or_else(|| "reaches a server branch".to_string());
                return format!("composes {s} ({origin})");
            }
            None => return format!("composes {s} (unresolved Msg → conservative server)"),
            _ => {}
        }
    }
    "composes a server branch".to_string()
}

/// The head Msg-ctor NAME of an arm pattern, for composition keying.
fn arm_ctor_key(body: &Body, pat: hir::PatId) -> Option<String> {
    match &body.pats[pat] {
        Pattern::Ctor { name, .. } => Some(name.as_str().to_string()),
        _ => None,
    }
}

fn classify_lambda_update(
    db: &dyn TyDb,
    graph: &Graph,
    _module: ModuleId,
    body: &Body,
    root: ExprId,
    branches: &mut Vec<BranchVerdict>,
    whole_update: &mut Option<BranchVerdict>,
) {
    // A lambda `update` has no stable DefId for itself to compose against, so the
    // conservative ctx is correct here (any `update` reference stays server).
    let ctx = CollectCtx {
        client_crypto: graph.client_crypto,
        ..CollectCtx::default()
    };
    let mut shared = Refs::default();
    let case_expr = find_top_case(body, root, &mut shared, &ctx);
    if let Some(ce) = case_expr {
        if let Expr::Case { branches: arms, .. } = &body.exprs[ce] {
            for arm in arms {
                let mut acc = shared.clone();
                collect(body, arm.body, &mut acc, &ctx);
                let label = pattern_label(body, arm.pat);
                branches.push(verdict(db, &label, &acc, graph));
            }
            return;
        }
    }
    let mut acc = Refs::default();
    collect(body, root, &mut acc, &ctx);
    *whole_update = Some(verdict(db, "(whole update)", &acc, graph));
}

/// Follow the `let`/`if`-spine from `e` to the outermost `case`, folding shared
/// `let` refs into `shared`. Returns the case ExprId, or None.
fn find_top_case(body: &Body, e: ExprId, shared: &mut Refs, ctx: &CollectCtx) -> Option<ExprId> {
    // One level per level of the tree it walks: grow the stack on demand.
    base::ensure_stack(|| match &body.exprs[e] {
        Expr::Case { .. } => Some(e),
        Expr::Let { defs, body: b } => {
            for d in defs {
                collect_localdef(body, d, shared, ctx);
            }
            find_top_case(body, *b, shared, ctx)
        }
        _ => None,
    })
}

/// Turn a branch's verdict from its collected refs.
fn verdict(db: &dyn TyDb, label: &str, acc: &Refs, graph: &Graph) -> BranchVerdict {
    // Server iff: direct server kernel/FFI, OR a reachable callee is server.
    if let Some(reason) = acc.direct_server_reason() {
        return BranchVerdict {
            msg: label.to_string(),
            server: true,
            reason,
            io: None,
            client_io: None,
            msg_arg_tys: Vec::new(),
            // Whole-update path: io is None → never phase-2 checkable regardless.
            forces_effect: acc.inline_force,
            effect_families: graph.families_for(acc),
            session_state: graph.session_use(db, acc),
            arm: None,
            own_model_client: false,
            client_model: Err(ClientModelHold::new("not a `case msg of` arm", "")),
        };
    }
    // Deterministic: pick the lowest-id server callee.
    let mut server_callees: Vec<DefId> = acc
        .callees
        .iter()
        .copied()
        .filter(|c| graph.server.contains(c))
        .collect();
    server_callees.sort();
    if let Some(c) = server_callees.first() {
        let origin = graph
            .root_reason
            .get(c)
            .cloned()
            .unwrap_or_else(|| "server".into());
        let cn = db
            .def_loc(*c)
            .map(|l| format!("{}.{}", db.module_name(l.module), l.name.as_str()))
            .unwrap_or_else(|| "a server-tainted binding".into());
        return BranchVerdict {
            msg: label.to_string(),
            server: true,
            reason: format!("references {cn} ({origin})"),
            io: None,
            client_io: None,
            msg_arg_tys: Vec::new(),
            forces_effect: acc.inline_force || acc.callees.iter().any(|c| graph.forces(*c)),
            effect_families: graph.families_for(acc),
            session_state: graph.session_use(db, acc),
            arm: None,
            own_model_client: false,
            client_model: Err(ClientModelHold::new("not a `case msg of` arm", "")),
        };
    }
    // Client — note a client effect if present.
    let reason = match acc.client_effect_note() {
        Some(n) => format!("client — {n}, no server reach"),
        None => "pure — no server effect or tainted value".to_string(),
    };
    BranchVerdict {
        msg: label.to_string(),
        server: false,
        reason,
        io: None,
        client_io: None,
        msg_arg_tys: Vec::new(),
        forces_effect: acc.inline_force || acc.callees.iter().any(|c| graph.forces(*c)),
        effect_families: graph.families_for(acc),
        session_state: graph.session_use(db, acc),
        arm: None,
        own_model_client: false,
        client_model: Err(ClientModelHold::new("not a `case msg of` arm", "")),
    }
}

/// Render a case-branch pattern as a Msg label (`GotTodos (Ok _)`).
fn pattern_label(body: &Body, pat: hir::PatId) -> String {
    match &body.pats[pat] {
        Pattern::Ctor { name, args, .. } => {
            if args.is_empty() {
                name.as_str().to_string()
            } else {
                let inner: Vec<String> = args.iter().map(|a| pattern_head(body, *a)).collect();
                format!("{} {}", name.as_str(), inner.join(" "))
            }
        }
        Pattern::Var(_) => "_".to_string(),
        Pattern::Anything => "_".to_string(),
        other => pattern_head_of(other),
    }
}

fn pattern_head(body: &Body, pat: hir::PatId) -> String {
    match &body.pats[pat] {
        Pattern::Ctor { name, args, .. } if args.is_empty() => name.as_str().to_string(),
        Pattern::Ctor { name, .. } => format!("({} …)", name.as_str()),
        Pattern::Var(_) | Pattern::Anything => "_".to_string(),
        other => pattern_head_of(other),
    }
}

fn pattern_head_of(p: &Pattern) -> String {
    match p {
        Pattern::Int(n) => n.to_string(),
        Pattern::Str(s) => format!("{s:?}"),
        Pattern::Bool(b) => b.to_string(),
        Pattern::Tuple(_) => "(…)".into(),
        Pattern::List(_) => "[…]".into(),
        _ => "_".into(),
    }
}

// ---------------------------------------------------------------------------
// Fail-closed classification-completeness guard (design §13/§15 residual).
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// The classification-completeness check, parametrised over a kernel-module
    /// table so the "guard bites" test can feed it a synthetic extra module.
    /// Returns the distinct pseudo-modules classified in NEITHER set (sorted).
    /// The shipped [`unclassified_kernel_families`] is this same logic pinned to
    /// the real `hir::KERNEL_MODULES` — asserted equal below, so the "bites" test
    /// exercises the exact guard the compiler ships.
    fn gaps_in(modules: &[(&str, &str)]) -> Vec<String> {
        let mut gaps: BTreeSet<String> = BTreeSet::new();
        for (_import, pseudo) in modules {
            if !EFFECT_KERNELS.contains(pseudo)
                && !KNOWN_PURE_KERNELS.contains(pseudo)
                && mixed_client_safe(pseudo).is_none()
            {
                gaps.insert((*pseudo).to_string());
            }
        }
        gaps.into_iter().collect()
    }

    /// COMPLETENESS — the build fails if ANY kernel pseudo-module the compiler
    /// knows (`hir::KERNEL_MODULES`, the authoritative table — NOT a hardcoded
    /// copy) is classified for the Sky.Spa auto-split in neither [`EFFECT_KERNELS`]
    /// (server) nor [`KNOWN_PURE_KERNELS`] (client). Adding a kernel without
    /// deciding its split side is a BUILD FAILURE — an unclassified effect kernel
    /// defaulting to client would leak it into the wasm frontend.
    #[test]
    fn classification_is_exhaustive() {
        let gaps = unclassified_kernel_families();
        assert!(
            gaps.is_empty(),
            "kernel module(s) `{}` are not classified for the Sky.Spa auto-split — add each to EFFECT (server) or KNOWN_PURE (client) in spa_partition::classify_kernel; defaulting an unknown kernel to client would leak it into the wasm frontend.",
            gaps.join("`, `")
        );
        // The public guard and the parametrised check agree over the real table.
        assert_eq!(gaps, gaps_in(hir::KERNEL_MODULES));
    }

    /// The guard BITES — a synthetic new effect kernel added to the table but not
    /// classified is reported as a gap, with the failure message the completeness
    /// gate would raise. (Demonstrates the failure, then leaves the real tree
    /// green: `classification_is_exhaustive` proves the shipped table has none.)
    #[test]
    fn unclassified_kernel_is_rejected() {
        let mut table: Vec<(&str, &str)> = hir::KERNEL_MODULES.to_vec();
        // A brand-new EFFECT kernel family added to the compiler but NOT to the
        // classification lists — exactly the leak this guard exists to catch.
        table.push(("Sky.Core.Telemetry", "Telemetry"));
        let gaps = gaps_in(&table);
        assert!(
            gaps.contains(&"Telemetry".to_string()),
            "a kernel in neither EFFECT nor KNOWN_PURE must be reported as a gap"
        );
        let msg = format!(
            "kernel module(s) `{}` are not classified for the Sky.Spa auto-split — add each to EFFECT (server) or KNOWN_PURE (client) in spa_partition::classify_kernel; defaulting an unknown kernel to client would leak it into the wasm frontend.",
            gaps.join("`, `")
        );
        assert!(
            msg.contains("Telemetry"),
            "failure message names the culprit: {msg}"
        );
    }

    /// The three classification outcomes — including the fail-closed default that
    /// treats an unrecognised family as SERVER (never Neutral/client).
    #[test]
    fn classify_kernel_is_fail_closed() {
        // Known effect -> server.
        assert_eq!(classify_kernel("Db", "query"), KernelClass::ServerOnly);
        assert_eq!(classify_kernel("Log", "println"), KernelClass::ServerOnly);
        assert_eq!(classify_kernel("Http", "get"), KernelClass::ServerOnly);
        // Known pure -> client (Neutral).
        assert_eq!(classify_kernel("String", "toUpper"), KernelClass::Neutral);
        assert_eq!(classify_kernel("List", "map"), KernelClass::Neutral);
        // Client-effect family -> ClientEffect (stays in the wasm client, not RPC).
        assert_eq!(
            classify_kernel("Native", "geolocation"),
            KernelClass::ClientEffect
        );
        assert_eq!(
            classify_kernel("Native", "clipboardWrite"),
            KernelClass::ClientEffect
        );
        // A caret insert reaches the browser DOM: it must never be an RPC.
        assert_eq!(
            classify_kernel("Native", "insertAtCursor"),
            KernelClass::ClientEffect
        );
        // Reading and setting a text control's selection is the same DOM.
        for f in ["selection", "setSelection"] {
            assert_eq!(classify_kernel("Native", f), KernelClass::ClientEffect);
        }
        // Unknown family -> conservative SERVER (fail-closed), never Neutral.
        assert_eq!(
            classify_kernel("BrandNewEffect", "boom"),
            KernelClass::ServerOnly
        );
    }

    /// Crypto is classified per FUNCTION, not per family. Until v0.27.0 the
    /// whole `Crypto` family sat in KNOWN_PURE, so key generation, random
    /// nonces, keyed MACs and anything holding a secret key were treated as
    /// client-safe and could be split into the wasm frontend. Only functions
    /// that are pure AND need no secret stay on the client.
    #[test]
    fn crypto_kernels_are_classified_per_function() {
        for (m, f) in [
            ("Crypto", "randomBytes"),
            ("Crypto", "randomToken"),
            ("Crypto", "aesGcmEncrypt"),
            ("Crypto", "aesGcmDecrypt"),
            ("Crypto", "chacha20Encrypt"),
            ("Crypto", "chacha20Decrypt"),
            ("Crypto", "xchachaSeal"),
            ("Crypto", "xchachaSealWith"),
            ("Crypto", "xchachaOpen"),
            ("Crypto", "xchachaOpenWith"),
            ("Crypto", "chacha20Poly1305Seal"),
            ("Crypto", "chacha20Poly1305Open"),
            ("Crypto", "xchacha20Poly1305Seal"),
            ("Crypto", "xchacha20Poly1305Open"),
            ("Crypto", "aesKeyFromPassword"),
            ("Crypto", "chachaKeyFromPassword"),
            ("Crypto", "hmacSha256"),
            ("Crypto", "hmacSha512"),
            ("Crypto", "rsaSha256Sign"),
            ("Crypto", "ecdsaP256Sign"),
            ("Crypto", "ecdsaP256Verify"),
            ("Crypto", "aNewCryptoFunction"),
            ("Sign", "generate"),
            ("Sign", "sign"),
            ("Sign", "publicKey"),
            ("Sign", "secretKeyFromBytes"),
            ("Sign", "secretKeyToBase64"),
            ("Kx", "generate"),
            ("Kx", "sharedSecret"),
            ("Kx", "secretKeyFromBase64"),
            ("Kdf", "extract"),
            ("Kdf", "expand"),
            ("Noise", "initiator"),
            ("Noise", "encrypt"),
            ("Noise", "decrypt"),
            ("Cpace", "start"),
            ("Cpace", "finish"),
            ("Cpace", "messageData"),
        ] {
            assert_eq!(
                classify_kernel(m, f),
                KernelClass::ServerOnly,
                "{m}.{f} needs randomness or a secret: it must run on the server"
            );
        }
        for (m, f) in [
            ("Crypto", "sha256"),
            ("Crypto", "sha512"),
            ("Crypto", "sha1"),
            ("Crypto", "md5"),
            ("Crypto", "constantTimeEqual"),
            ("Crypto", "rsaSha256Verify"),
            ("Sign", "verify"),
            ("Sign", "publicKeyFromBytes"),
            ("Sign", "publicKeyToBytes"),
            ("Kx", "publicKeyFromBytes"),
            ("Kx", "publicKeyToBytes"),
            ("Qr", "encodeWith"),
            ("Qr", "rows"),
        ] {
            assert_eq!(
                classify_kernel(m, f),
                KernelClass::Neutral,
                "{m}.{f} is pure and holds no secret: it may run on the client"
            );
        }
        // The FFI-symbol path (`Ffi.kernel "Crypto_randomBytes"`) agrees.
        let mut acc = Refs::default();
        record_ffi_symbol("Crypto_randomBytes", &mut acc, false);
        record_ffi_symbol("Crypto_sha256", &mut acc, false);
        assert_eq!(acc.server_kernels.len(), 1, "{:?}", acc.server_kernels);
        assert_eq!(acc.server_kernels[0].1, "randomBytes");
    }

    /// The client-crypto opt-in moves exactly the listed key-holding members
    /// to the client. Without it nothing changes; with it, a member not in the
    /// table (one added later), `Secret.fromEnv`, the `Crypto_*` family and
    /// every other server effect stay on the server.
    #[test]
    fn client_crypto_policy_moves_only_the_listed_members() {
        for (m, fs) in CLIENT_CRYPTO_MEMBERS {
            for f in *fs {
                assert_eq!(
                    classify_kernel_in(true, m, f),
                    KernelClass::ClientEffect,
                    "{m}.{f} with the opt-in"
                );
                assert_eq!(
                    classify_kernel_in(false, m, f),
                    classify_kernel(m, f),
                    "{m}.{f} without the opt-in must be classified as before"
                );
                assert_eq!(
                    classify_kernel(m, f),
                    KernelClass::ServerOnly,
                    "{m}.{f} is a server effect by default"
                );
            }
        }
        for (m, f) in [
            ("Noise", "aNewFunction"),
            ("Kx", "aNewFunction"),
            ("Secret", "fromEnv"),
            ("Crypto", "randomBytes"),
            ("Crypto", "randomToken"),
            ("Db", "query"),
            ("Http", "get"),
        ] {
            assert_eq!(
                classify_kernel_in(true, m, f),
                KernelClass::ServerOnly,
                "{m}.{f} must stay on the server even with the opt-in"
            );
        }
        // The public-key members stay client-safe (Neutral) either way.
        for (m, f) in [("Kx", "publicKeyFromBytes"), ("Sign", "verify")] {
            assert_eq!(classify_kernel_in(true, m, f), KernelClass::Neutral);
            assert_eq!(classify_kernel_in(false, m, f), KernelClass::Neutral);
        }
        let mut on = Refs::default();
        record_ffi_symbol("Noise_initiatorSuite", &mut on, true);
        assert!(on.server_kernels.is_empty() && on.client_kernels.len() == 1);
        let mut off = Refs::default();
        record_ffi_symbol("Noise_initiatorSuite", &mut off, false);
        assert!(off.client_kernels.is_empty() && off.server_kernels.len() == 1);
    }

    /// A constructor pattern's head is read token by token, so a comment the
    /// pattern's CST node owns (the line above the arm) never matters. Before
    /// v0.27.0 a parenthesis in such a comment made the split refuse the arm.
    #[test]
    fn a_comment_above_an_arm_is_not_part_of_its_constructor() {
        for (src, want) in [
            (
                "-- the relay step (a server arm)\n        Fetch (Ok url)",
                Some("Fetch"),
            ),
            ("{- (a) -} Fetch (Ok url)", Some("Fetch")),
            ("(Msg.Report (Ok line))", Some("Msg.Report")),
            ("Report line", Some("Report")),
            ("-- (x)\n        f (Ok url)", None),
        ] {
            let first = src.rfind("(Ok").or_else(|| src.rfind("line")).unwrap();
            assert_eq!(ctor_head_text(src, 0, first).as_deref(), want, "{src}");
        }
    }

    /// With the opt-in the AEAD ciphers (explicit and random nonce), the keyed
    /// MACs, the password KDFs and RSA signing are pure over a key the caller
    /// holds, so they may run on either side (Neutral). Without it they stay
    /// server effects. Before v0.27.0 a client arm that sealed under a `Kdf`
    /// key was refused as "client-held crypto and a server effect".
    #[test]
    fn client_crypto_opt_in_makes_the_keyed_crypto_primitives_placement_neutral() {
        for (m, fs) in CLIENT_CRYPTO_PURE_MEMBERS {
            for f in *fs {
                assert_eq!(
                    classify_kernel_in(true, m, f),
                    KernelClass::Neutral,
                    "{m}.{f} with the opt-in"
                );
                assert_eq!(
                    classify_kernel_in(false, m, f),
                    KernelClass::ServerOnly,
                    "{m}.{f} without the opt-in"
                );
            }
        }
        let mut on = Refs::default();
        for sym in [
            "Crypto_chacha20Poly1305Seal",
            "Crypto_xchacha20Poly1305Open",
            "Crypto_xchachaSeal",
            "Crypto_hmacSha256",
        ] {
            record_ffi_symbol(sym, &mut on, true);
        }
        assert!(
            on.server_kernels.is_empty() && on.client_kernels.is_empty(),
            "{:?} {:?}",
            on.server_kernels,
            on.client_kernels
        );
        // Every listed member is a real `Sky.Core.Crypto` symbol.
        let src = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../../sky-stdlib/Sky/Core/Crypto.sky"),
        )
        .unwrap();
        for (m, fs) in CLIENT_CRYPTO_PURE_MEMBERS {
            for f in *fs {
                assert!(
                    src.contains(&format!("Ffi.kernel \"{m}_{f}\"")),
                    "`{m}.{f}` is not a Sky.Core.Crypto kernel"
                );
            }
        }
    }

    /// Every `Ffi.kernel` symbol family in the stdlib is decided: a pure
    /// family, an effect family, a mixed family or a client effect. Before
    /// v0.27.0 families with no `hir::KERNEL_MODULES` pseudo-module (`Bytes`,
    /// `Decimal`, `Csv`, `Money`, …) were never checked, fell to the
    /// fail-closed default, and sent a pure branch (`Bytes.slice`) to the
    /// server.
    #[test]
    fn the_spa_session_and_wire_kernels_are_server_only() {
        for sym in [
            "Spa_sessionToken",
            "Spa_sessionCookies",
            "Spa_sessionBoot",
            "Spa_setWireHash",
            "Spa_isLegacyRpc",
            "Spa_sessionCookieAttrs",
        ] {
            let mut acc = Refs::default();
            record_ffi_symbol(sym, &mut acc, false);
            assert_eq!(acc.server_kernels.len(), 1, "`{sym}` is server-only");
        }
        let mut acc = Refs::default();
        record_ffi_symbol("Spa_rpc", &mut acc, false);
        assert!(
            acc.server_kernels.is_empty(),
            "the rest of Spa stays client-safe"
        );
    }

    #[test]
    fn session_state_kernels_run_on_the_server() {
        // #374: an arm that calls `Session.get` / `Session.update` moves to the
        // server, and the per-arm use names the kernel it reaches.
        for (sym, reads, writes) in [
            ("Session_get", true, false),
            ("Session_update", false, true),
        ] {
            let mut acc = Refs::default();
            record_ffi_symbol(sym, &mut acc, false);
            assert_eq!(acc.server_kernels.len(), 1, "`{sym}` is server-only");
            assert!(acc.client_kernels.is_empty());
            assert!(
                acc.direct_server_reason().is_some(),
                "`{sym}` moves the arm"
            );
            let mut use_ = SessionUse::default();
            for (m, f, _) in &acc.server_kernels {
                assert_eq!(m, "Session");
                use_.reads |= f == "get";
                use_.writes |= f == "update";
            }
            assert_eq!((use_.reads, use_.writes), (reads, writes));
        }
        assert_eq!(SessionUse::default().words(), "none");
        assert_eq!(
            SessionUse {
                reads: true,
                writes: true
            }
            .words(),
            "reads and writes"
        );
    }

    #[test]
    fn ffi_symbol_families_are_all_decided() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../sky-stdlib");
        let mut syms: BTreeSet<String> = BTreeSet::new();
        let mut stack = vec![root];
        while let Some(dir) = stack.pop() {
            for e in std::fs::read_dir(&dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.extension().is_some_and(|x| x == "sky") {
                    let src = std::fs::read_to_string(&p).unwrap();
                    // `Ffi.kernel "S"`, `Ffi.callPure "S" [ … ]` and
                    // `Ffi.call "S"`, the symbol possibly on the next line.
                    for form in ["Ffi.kernel", "Ffi.callPure", "Ffi.call", "Ffi.callTask"] {
                        for part in src.split(form).skip(1) {
                            if !part.starts_with(char::is_whitespace) {
                                continue;
                            }
                            let rest = part.trim_start();
                            if let Some(r) = rest.strip_prefix('"') {
                                syms.insert(r.split('"').next().unwrap().to_string());
                            }
                        }
                    }
                }
            }
        }
        assert!(syms.len() > 300, "read only {} kernel symbols", syms.len());
        let mut undecided: BTreeSet<String> = BTreeSet::new();
        for sym in &syms {
            let prefix = sym.split('_').next().unwrap();
            if !(EFFECT_KERNELS.contains(&prefix)
                || KNOWN_PURE_KERNELS.contains(&prefix)
                || CLIENT_EFFECT_KERNELS.contains(&prefix)
                || mixed_client_safe(prefix).is_some())
            {
                undecided.insert(prefix.to_string());
            }
        }
        assert!(
            undecided.is_empty(),
            "`Ffi.kernel` symbol families not classified for the Sky.Spa split: {undecided:?}. \
             Add each to EFFECT_KERNELS, KNOWN_PURE_KERNELS or MIXED_KERNELS."
        );
        // `Sky.Core.WebSocket` is a client effect (the wasm client holds its
        // own socket), never a server kernel.
        let mut acc = Refs::default();
        record_ffi_symbol("WebSocket_connect", &mut acc, false);
        assert!(acc.server_kernels.is_empty() && acc.client_kernels.len() == 1);
        // Every client-safe member of a mixed family is a real symbol (a
        // renamed kernel must not leave a stale entry behind).
        for (m, fs) in MIXED_KERNELS {
            for f in *fs {
                assert!(
                    syms.contains(&format!("{m}_{f}")),
                    "MIXED_KERNELS lists `{m}_{f}`, which no stdlib module binds"
                );
            }
        }
        // The pure ones the report named, and the mixed members.
        for sym in [
            "Bytes_slice",
            "Bytes_length",
            "Bytes_toHex",
            "Bytes_fromBase64",
            "Decimal_add",
            "Compression_gzip",
            "Csv_parse",
            "Money_format",
            "Config_decodeJson",
            "DbDec_int",
            "Table_primaryKey",
            "Time_formatISO8601",
            "Time_addDays",
            "Time_inZone",
            "htmlRender",
        ] {
            assert!(syms.contains(sym), "`{sym}` is not a stdlib kernel");
            let mut acc = Refs::default();
            record_ffi_symbol(sym, &mut acc, false);
            assert!(
                acc.server_kernels.is_empty() && acc.client_kernels.is_empty(),
                "`{sym}` is pure: it must stay on the client"
            );
        }
        for sym in [
            "Csv_parseStreamFromFile",
            "Config_loadFromFile",
            "Config_apply",
            "Table_insert",
            "Schema_createTable",
            "Cache_get",
            "Std_App_livePort",
            "Time_now",
            "Time_sleep",
            // v0.29.0: Std.Xml (parse, the accessors, Encode) and Std.Zip
            // stay on the server, so a Codec.toXml / fromXml branch does too.
            "Xml_parse",
            "Xml_text",
            "Xml_element",
            "Xml_encode",
            "Zip_read",
            "Zip_write",
            // v0.29.0: Std.Office stays on the server.
            "Office_xlsxRead",
            "Office_xlsxSheetNames",
            "Office_xlsxWrite",
            "Office_docxRead",
            "Office_docxWrite",
            // v0.29.0: Std.Image.Canvas, frames and reduceFrames stay on the
            // server (the "Image" entry).
            "Image_frames",
            "Image_reduceFrames",
            "Image_canvasEncode",
            "Image_canvasRect",
            "Image_canvasLoadFont",
            "Image_canvasPixelDiff",
        ] {
            assert!(syms.contains(sym), "`{sym}` is not a stdlib kernel");
            let mut acc = Refs::default();
            record_ffi_symbol(sym, &mut acc, false);
            assert_eq!(
                acc.server_kernels.len(),
                1,
                "`{sym}` is an effect or server state: it must stay on the server"
            );
        }
    }

    /// Every key-holding `Ffi.kernel` symbol of the Std.Crypto modules the
    /// opt-in covers is either client-safe already ([`MIXED_KERNELS`]) or in
    /// [`CLIENT_CRYPTO_MEMBERS`], so the table cannot drift behind the stdlib:
    /// a new member must be placed deliberately.
    #[test]
    fn client_crypto_members_cover_the_stdlib() {
        let root =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../sky-stdlib/Std/Crypto");
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for module in ["Noise", "Cpace", "Kx", "Sign", "Kdf", "Kx/Hybrid"] {
            let src = std::fs::read_to_string(root.join(format!("{module}.sky")))
                .unwrap_or_else(|e| panic!("read {module}.sky: {e}"));
            for part in src.split("Ffi.kernel \"").skip(1) {
                let sym = part.split('"').next().unwrap();
                let (m, f) = sym.split_once('_').unwrap();
                seen.insert(sym.to_string());
                let client_safe = mixed_client_safe(m).is_some_and(|fs| fs.contains(&f));
                assert!(
                    client_safe || is_client_crypto_member(m, f),
                    "`{sym}` (Std/Crypto/{module}.sky) is in neither MIXED_KERNELS nor \
                     CLIENT_CRYPTO_MEMBERS: decide whether it holds a key"
                );
            }
        }
        assert!(seen.len() > 20, "read only {} kernel symbols", seen.len());
        // And the other way: every listed member is a real stdlib symbol.
        for (m, fs) in CLIENT_CRYPTO_MEMBERS {
            for f in *fs {
                assert!(
                    seen.contains(&format!("{m}_{f}")),
                    "CLIENT_CRYPTO_MEMBERS lists `{m}.{f}`, which no Std.Crypto module binds"
                );
            }
        }
    }

    /// Child processes, file watching, file metadata and Std.Sync run on the
    /// SERVER: a browser can neither spawn a process nor watch or stat a file
    /// system, and Sync state belongs beside the server state. The families are
    /// reached through `Ffi.kernel "<Family>_<fn>"` symbols, so the symbol
    /// path must agree with the kernel classification.
    #[test]
    fn process_and_watch_kernels_are_server_only() {
        for (m, f) in [
            ("Subprocess", "spawn"),
            ("Subprocess", "readFrom"),
            ("Subprocess", "events"),
            ("Subprocess", "write"),
            ("Subprocess", "kill"),
            ("Subprocess", "resize"),
            ("Subprocess", "screen"),
            ("Subprocess", "close"),
            ("Watch", "watch"),
            ("Watch", "next"),
            ("Watch", "changes"),
            ("Watch", "close"),
            ("Audit", "record"),
            ("Audit", "newLog"),
            ("Audit", "verifyStore"),
            ("Process", "run"),
            ("File", "stat"),
            ("File", "lstat"),
            ("File", "realPath"),
            ("File", "readLink"),
            ("File", "chmod"),
            ("File", "resolveWithin"),
            ("Sync", "newRef"),
            ("Sync", "update"),
            ("Sync", "withLock"),
            ("Sync", "push"),
            ("Sync", "popWithin"),
            ("Ai", "endpointPost"),
            ("Ai", "localStart"),
        ] {
            assert_eq!(
                classify_kernel(m, f),
                KernelClass::ServerOnly,
                "{m}.{f} is a host effect: it must run on the server"
            );
        }
        let mut acc = Refs::default();
        record_ffi_symbol("Subprocess_spawn", &mut acc, false);
        record_ffi_symbol("Watch_changes", &mut acc, false);
        record_ffi_symbol("File_resolveWithin", &mut acc, false);
        record_ffi_symbol("Sync_compareAndSwap", &mut acc, false);
        record_ffi_symbol("Ai_endpointPost", &mut acc, false);
        assert_eq!(acc.server_kernels.len(), 5, "{:?}", acc.server_kernels);
    }

    /// The device secure store and biometric prompt run in the wasm client,
    /// through the native shell: a server has no user's Keychain. A Secret the
    /// client read from it can be revealed there (`Secret_reveal`, pure), while
    /// `Secret.fromEnv` reads the server's environment and stays server.
    #[test]
    fn secure_store_and_biometrics_are_client_effects_and_secret_is_per_function() {
        let mut acc = Refs::default();
        for sym in [
            "Native_secureSet",
            "Native_secureGet",
            "Native_secureRemove",
            "Native_authenticate",
            // The camera code scanner (Native.scanCode) runs on the device too.
            "Native_scanCode",
        ] {
            record_ffi_symbol(sym, &mut acc, false);
        }
        assert!(acc.server_kernels.is_empty(), "{:?}", acc.server_kernels);
        assert_eq!(acc.client_kernels.len(), 5, "{:?}", acc.client_kernels);

        let mut acc = Refs::default();
        record_ffi_symbol("Secret_fromString", &mut acc, false);
        record_ffi_symbol("Secret_reveal", &mut acc, false);
        assert!(
            acc.server_kernels.is_empty() && acc.client_kernels.is_empty(),
            "fromString / reveal are pure and client-safe: {:?}",
            acc.server_kernels
        );
        let mut acc = Refs::default();
        record_ffi_symbol("Secret_fromEnv", &mut acc, false);
        assert_eq!(
            acc.server_kernels.len(),
            1,
            "Secret.fromEnv reads the server's environment"
        );
    }

    /// A `Std.Native.*` FFI symbol (`Native_<cap>`) records as a CLIENT effect,
    /// never a server kernel — so a branch using it has no `direct_server_reason`
    /// and stays in the frontend wasm.
    #[test]
    fn native_ffi_symbol_is_a_client_effect() {
        let mut acc = Refs::default();
        record_ffi_symbol("Native_clipboardWrite", &mut acc, false);
        record_ffi_symbol("Native_geolocation", &mut acc, false);
        record_ffi_symbol("Native_insertAtCursor", &mut acc, false);
        record_ffi_symbol("Native_selection", &mut acc, false);
        record_ffi_symbol("Native_setSelection", &mut acc, false);
        assert!(
            acc.server_kernels.is_empty(),
            "Std.Native must not record as a server kernel: {:?}",
            acc.server_kernels
        );
        assert!(
            acc.direct_server_reason().is_none(),
            "no server reason for a client effect"
        );
        assert_eq!(
            acc.client_kernels.len(),
            5,
            "every Native symbol lands in client_kernels"
        );
        assert!(
            acc.client_effect_note().is_some(),
            "client-effect note is populated"
        );
    }

    /// EFFECT, KNOWN_PURE, and CLIENT_EFFECT are pairwise disjoint — no kernel can
    /// be classified two ways.
    #[test]
    fn effect_pure_and_client_effect_are_disjoint() {
        for m in EFFECT_KERNELS {
            assert!(
                !KNOWN_PURE_KERNELS.contains(m),
                "kernel `{m}` is in both EFFECT and KNOWN_PURE"
            );
            assert!(
                !CLIENT_EFFECT_KERNELS.contains(m),
                "kernel `{m}` is in both EFFECT and CLIENT_EFFECT"
            );
        }
        for m in CLIENT_EFFECT_KERNELS {
            assert!(
                !KNOWN_PURE_KERNELS.contains(m),
                "kernel `{m}` is in both CLIENT_EFFECT and KNOWN_PURE"
            );
        }
        for (m, _) in MIXED_KERNELS {
            assert!(
                !KNOWN_PURE_KERNELS.contains(m)
                    && !EFFECT_KERNELS.contains(m)
                    && !CLIENT_EFFECT_KERNELS.contains(m),
                "mixed kernel `{m}` is also classified as a whole family"
            );
        }
    }
}

#[cfg(test)]
mod typed_publish_classification_tests {
    use super::*;
    #[test]
    fn typed_topic_publishes_are_publish_leaves() {
        for name in ["publishTo", "publishToNoEcho"] {
            assert!(matches!(
                cmd_named_def_kind("Std.Cmd", name),
                Some(CmdDefKind::Publish)
            ));
        }
        assert!(matches!(
            cmd_named_def_kind("Std.Nav", "pushUrl"),
            Some(CmdDefKind::Nav)
        ));
        assert!(cmd_named_def_kind("Std.Cmd", "toIsland").is_none());
        assert!(cmd_named_def_kind("Main", "publishTo").is_none());
    }
}

#[cfg(test)]
mod returned_scroll_classification_tests {
    use super::*;
    #[test]
    fn only_exact_scroll_constructors_are_neutral_data() {
        for member in ["scrollToTop", "scrollIntoView", "scrollIntoViewIfNeeded"] {
            assert_eq!(classify_kernel("Nav", member), KernelClass::Neutral);
            assert!(matches!(
                cmd_kernel_kind("Nav", member),
                Some(CmdDefKind::Scroll)
            ));
            let mut refs = Refs::default();
            record_ffi_symbol(&format!("Nav_{member}"), &mut refs, false);
            assert!(refs.client_kernels.is_empty() && refs.server_kernels.is_empty());
        }
        for member in [
            "pushUrl",
            "replaceUrl",
            "scrollIntoViewUnsafe",
            "scrollToTopSuffix",
        ] {
            assert_eq!(classify_kernel("Nav", member), KernelClass::ClientEffect);
        }
    }
}

#[cfg(test)]
mod configured_entry_point_tests {
    use std::path::PathBuf;

    fn repo_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..")
    }

    fn tainted_names(fixture: &str) -> Vec<String> {
        let root = repo_root();
        let dir = root.join("rust/crates/sky/tests/fixtures").join(fixture);
        let report = super::analyze(&root, &dir, None)
            .unwrap_or_else(|e| panic!("analyze {fixture} failed: {e}"));
        report
            .tainted
            .iter()
            .map(|t| format!("{}.{}", t.module, t.name))
            .collect()
    }

    /// Only the app's CONFIGURED `update` / `init` / `view` / `subscriptions`
    /// (and the entry's `main`) are skipped as structural entry points. A def
    /// that is merely NAMED `update` in another module is an ordinary binding:
    /// when it reaches a server effect it is tainted, so the client copy of its
    /// module drops it together with its server helpers.
    #[test]
    fn a_sibling_def_named_update_is_tainted_when_not_configured() {
        for fixture in [
            "spa-sibling-area-update",
            "spa-sibling-area-update-delegate",
        ] {
            let names = tainted_names(fixture);
            assert!(
                names.contains(&"Area.update".to_string()),
                "{fixture}: Area.update reaches File through fetchText and is not the \
                 configured update, so it must be tainted; got {names:?}"
            );
            assert!(
                names.contains(&"Area.fetchText".to_string()),
                "{fixture}: Area.fetchText must be tainted; got {names:?}"
            );
            assert!(
                !names.iter().any(|n| n == "Main.update" || n == "Main.main"),
                "{fixture}: the configured update and the entry main stay skipped; got {names:?}"
            );
        }
    }

    /// The configured view is never skipped: a view that reaches a server
    /// effect (`View.view`, configured as `view = View.view`, reads
    /// `Config.siteUrl`, an environment read) is tainted. In the split the
    /// configured view is the `spaView_` wrapper the `Std.App` synthesis
    /// writes, tainted by the same rule, so the split refuses it with the
    /// server-tainted-view diagnostic (`spa_split_flow`
    /// `web_app_rejects_server_tainted_view_with_a_clear_diagnostic`).
    #[test]
    fn a_server_tainted_configured_view_stays_tainted() {
        let names = tainted_names("spa-web-view-server");
        for want in ["View.view", "Config.siteUrl"] {
            assert!(
                names.iter().any(|n| n == want),
                "{want} must be tainted; got {names:?}"
            );
        }
    }

    /// A configured `update` that lives in a sibling module stays skipped.
    #[test]
    fn a_configured_sibling_update_is_still_skipped() {
        let names = tainted_names("spa-sibling-update");
        assert!(
            !names.iter().any(|n| n.ends_with(".update")),
            "the configured sibling update must not be listed as tainted; got {names:?}"
        );
    }
}

#[cfg(test)]
mod bind_line_tests {
    use std::path::PathBuf;

    fn repo_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..")
    }

    /// `update_leaf_cmd_spans` (the differential fuzzer's leaf tags) walks
    /// through a bind block (docs/design/let-bind-lines.md §6): the
    /// synthesised `andThen (\p -> rest) e` has no span of its own, so a leaf
    /// command that holds a bind block is taken whole, by the span of the
    /// command as written, never by the `<-` placeholder.
    #[test]
    fn leaf_command_spans_are_found_with_a_bind_block() {
        let dir = std::env::temp_dir().join(format!("sky-bind-leaves-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("sky.toml"),
            "name = \"bind-leaves\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n\n[source]\nroot = \"src\"\n",
        )
        .unwrap();
        let src = r#"module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.String as String
import Sky.Core.Task as Task
import Std.Cmd as Cmd

type Msg
    = Go String
    | Got (Result Error Int)

update : Msg -> Int -> ( Int, Cmd Msg )
update msg model =
    case msg of
        Go s ->
            let
                m = String.length s + model
            in
            ( m, Cmd.perform (let k <- Task.succeed m in Task.succeed (k + 1)) Got )

        Got _ ->
            ( model, Cmd.none )

main =
    update (Go "1") 0
"#;
        std::fs::write(dir.join("src/Main.sky"), src).unwrap();
        let (db, entry, _) = crate::build::load_source_db(&repo_root(), &dir, None).unwrap();
        let spans = super::update_leaf_cmd_spans(&db, entry, src);
        let _ = std::fs::remove_dir_all(&dir);
        let texts: Vec<&str> = spans
            .iter()
            .map(|(a, b)| &src[*a as usize..*b as usize])
            .collect();
        assert_eq!(
            texts,
            vec![
                "Cmd.perform (let k <- Task.succeed m in Task.succeed (k + 1)) Got",
                "Cmd.none"
            ],
            "the leaf under the bind block and the plain leaf"
        );
    }
}
