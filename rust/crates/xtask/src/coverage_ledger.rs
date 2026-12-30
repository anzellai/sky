//! `xtask coverage-ledger` — THE coverage ledger
//! (docs/ci-test-architecture-v2.md §9.2, denominator discipline per §5).
//!
//! # The problem this exists to solve
//!
//! §9.2 requires that coverage conservation be **proven, not asserted**, and
//! that the sole-ownership table be "generated mechanically by a committed
//! script, never hand-maintained". A hand-maintained table has exactly one
//! failure mode, and it is fatal: the moment a directory is retired, an import
//! is deleted, or a gate is renamed, the table keeps quoting the world as it
//! was. The retirement then looks free, because the artefact that would have
//! shown the loss was written before the loss happened.
//!
//! So every number below is measured at run time from the tree. Nothing in
//! `docs/coverage/ledger.json` is typed by a person. The two hand-written
//! tables in this file ([`CROSS_CUTTING`] and [`GATE_SURFACES`]) are
//! *taxonomies*, not measurements — they name surfaces and say which gate
//! claims each one — and both are pinned by `cargo test`s that fail the build
//! when a new gate arrives without declaring its surfaces, or when a declared
//! surface id does not exist.
//!
//! # The comparison currency: strength classes
//!
//! "Covered" is not a boolean. A directory that merely compiles and a suite
//! whose assertions are proven falsifiable are both "covered" under a boolean,
//! and conflating them is how a retirement that drops the *run* reads as
//! neutral (§9.3: `sky check` ≡ `sky build`, so dropping `examples/` to
//! `sky check` drops the run, not the build). [`Strength`] is the ordered
//! scale every comparison in this file uses:
//!
//! | n | class       | meaning                                                    |
//! |---|-------------|------------------------------------------------------------|
//! | 0 | `None`      | nothing covers it                                           |
//! | 1 | `Builds`    | something compiles it, nothing runs it                      |
//! | 2 | `Runs`      | something builds AND runs it; verdict = exit status only    |
//! | 3 | `Asserted`  | explicit counted assertions                                 |
//! | 4 | `Falsified` | assertions in a REGISTERED gate whose falsifying mutation is |
//! |   |             | recorded `PROVEN` in `docs/coverage/falsifier-proofs.json`  |
//!
//! Each surface carries TWO strengths: `cover_today` (what the pre-overhaul
//! corpus — examples, conformance, the `tests/<Sub>` suites — actually
//! provided) and `cover_new` (what the Layer 1 + Layer 2 + registered-gate
//! world provides). `verdict` is their comparison. `weaker` is the interesting
//! one: it is a coverage removal, and §9.2 says a removal gets a ledger row
//! before it is allowed, which is what the `[[weakening]]` stanza in
//! `docs/coverage/removals.toml` is.
//!
//! # Reference counting is TEXTUAL, and honest about which way it errs
//!
//! There is no type-checked call graph here; imports and symbol references are
//! read out of `.sky` source text (comments and string literals stripped
//! first). That makes the numbers approximate, so the file computes TWO sets
//! and — mirroring the filtered/unfiltered discipline of §5.2 — **never
//! averages or conflates them**:
//!
//! * `qualified` (STRICT) — a `(module, symbol)` counts as referenced only if
//!   the token `<Alias>.<symbol>` or `<Module>.<symbol>` literally appears.
//! * `generous` — `qualified` PLUS bare `<symbol>` occurring in a file that
//!   imports `<module>` and either exposes `<symbol>` explicitly or uses
//!   `exposing (..)`. `Sky.Core.Prelude` is auto-imported, so every file is
//!   treated as if it carried `import Sky.Core.Prelude exposing (..)`.
//!
//! **Every "uncovered" claim uses the STRICT set.** Over-counting references
//! makes uncovered surface look smaller than it is, and understating uncovered
//! surface is the forbidden direction — it is the same move as shrinking a
//! denominator (§5.2), one layer up. The generous set is reported alongside so
//! the gap between the two readings is visible instead of being split.
//!
//! # Where the numbers come from
//!
//! * **stdlib surface** — `api/symbols.json`, produced by calling
//!   `project::render_doc_site_export` (the `sky doc --export` code path) into
//!   a temp dir, exactly as `denominators_gate` does. The entry and module
//!   counts are then cross-checked against `docs/coverage/denominators.json`;
//!   a disagreement is a HARD FAILURE, because two independently-derived
//!   denominators that differ is precisely the drift the denominator contract
//!   exists to catch, and picking either one would be a coin toss recorded as
//!   a fact.
//! * **units** — `examples/*`, the `[[member]]` rows of `apps/manifest.toml`,
//!   `tests/conformance`, each `tests/<Sub>` suite group, and the generated
//!   Layer 1 corpus (scanned through its generator's string literals, since
//!   materialising it is the `corpus` gate's job, not this file's).
//! * **gates** — `crate::harness::registry::GATES` plus the `PROVEN` markers
//!   in `docs/coverage/falsifier-proofs.json`.
//!
//! # The ratchet (`--check`)
//!
//! `--check` writes nothing and exits non-zero when the checked-in ledger is
//! stale, when `summary.surfaces_covered` fell, when any individual surface's
//! `cover_new` fell, or when a surface is `weaker` without a `[[weakening]]`
//! stanza naming it. An INCREASE is always fine and rewrites the file.

use crate::harness::registry::{MutationKind, Tier, CORPUS_SHARD_GATES, GATES};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------- taxonomies

/// A cross-cutting surface: something the product must keep working that is
/// not a stdlib module and not a CLI verb.
///
/// This taxonomy CANNOT be derived — nothing in the tree enumerates "the
/// things this repo must not break". It is therefore declared, and pinned by
/// [`tests::every_declared_surface_id_exists`]. What is *not* declared is the
/// new-world coverage: that is computed from [`GATE_SURFACES`] plus the
/// registry plus the falsifier proofs, so a gate that stops existing takes its
/// coverage claim with it.
struct CrossSurface {
    id: &'static str,
    category: &'static str,
    description: &'static str,
    /// What covered this surface BEFORE the overhaul: `(evidence, strength)`.
    /// Every entry names the script, workflow step or test file that produced
    /// it, so the claim is checkable. `("nothing", 0)` where nothing did.
    today: &'static [(&'static str, u8)],
}

/// Pre-overhaul coverage, grounded in `scripts/`, `.github/workflows/rust-ci.yml`
/// and `.github/workflows/nightly-sweep.yml`. "CI-wired" means a workflow step
/// invokes it on every push; "local-only" means the script exists and asserts,
/// but no workflow runs it — a distinction that matters because an unrun
/// assertion is an intention, not a gate.
static CROSS_CUTTING: &[CrossSurface] = &[
    CrossSurface {
        id: "compiler.parse",
        category: "compiler",
        description: "every corpus construct parses; reprint is byte-exact; zero ERROR nodes",
        today: &[("xtask roundtrip (CI-wired, rust-ci.yml)", 3)],
    },
    CrossSurface {
        id: "compiler.resolve",
        category: "compiler",
        description: "name resolution agrees with the oracle over the corpus",
        today: &[("xtask resolve (CI-wired, rust-ci.yml)", 3)],
    },
    CrossSurface {
        id: "compiler.infer",
        category: "compiler",
        description: "type inference accepts what the oracle accepts",
        today: &[("xtask infer (CI-wired, rust-ci.yml)", 3)],
    },
    CrossSurface {
        id: "compiler.reject",
        category: "compiler",
        description: "the reject corpus is rejected, with the right diagnostic",
        today: &[("xtask reject (CI-wired, rust-ci.yml)", 3)],
    },
    CrossSurface {
        id: "compiler.lower-emit-shape",
        category: "compiler",
        description: "lowering emits Go that compiles, and whose stdout matches the golden",
        today: &[
            ("xtask build-run --all (CI-wired: emit + go build every example)", 2),
            ("xtask build-run --shape cli --run --golden (CI-wired stdout goldens)", 3),
        ],
    },
    CrossSurface {
        id: "compiler.codegen-determinism",
        category: "compiler",
        description: "identical input emits byte-identical Go across fresh processes and hosts",
        today: &[("xtask repro (CI-wired, linux + macos)", 3)],
    },
    CrossSurface {
        id: "compiler.coerce-floor",
        category: "compiler",
        description: "the rt.Coerce token floor never rises",
        today: &[("xtask coerce-floor (CI-wired, FAIL-ON-INCREASE, linux + macos)", 3)],
    },
    CrossSurface {
        id: "compiler.fmt",
        category: "compiler",
        description: "sky fmt is idempotent and never drops a comment",
        today: &[("xtask fmt (CI-wired, rust-ci.yml)", 3)],
    },
    CrossSurface {
        id: "compiler.fuzz",
        category: "compiler",
        description: "random well-typed programs neither crash the compiler nor emit unstable Go",
        today: &[("xtask fuzz (CI-wired, rust-ci.yml)", 3)],
    },
    CrossSurface {
        id: "compiler.oracle-differential",
        category: "compiler",
        description: "Rust output is checked against the retired Haskell oracle",
        today: &[
            ("xtask divergences (CI-wired: the known-divergence ledger)", 3),
            ("xtask diff — STUB, exits 2, asserts nothing", 0),
        ],
    },
    CrossSurface {
        id: "compiler.shared-world",
        category: "compiler",
        description: "whole-program and shared-world compilation give identical verdicts",
        today: &[("xtask shared-world (local-only: no workflow step invokes it)", 3)],
    },
    CrossSurface {
        id: "runtime.go-rt",
        category: "runtime",
        description: "the embedded Go runtime's own unit tests",
        today: &[("go test ./rt/... (CI-wired, linux + macos)", 3)],
    },
    CrossSurface {
        id: "runtime.panic-classes",
        category: "runtime",
        description: "every known panic class has a live regression",
        today: &[("runtime-go/rt/*_test.go via go test ./rt/... (CI-wired)", 3)],
    },
    CrossSurface {
        id: "skylive.session-sse-csrf",
        category: "skylive",
        description: "sessions, the persistent SSE channel, and CSRF refusal",
        today: &[
            ("xtask build-run --shape live --run (CI-wired: starts + serves, exit-status verdict)", 2),
            ("scripts/playwright-live-verify.mjs (local-only)", 3),
        ],
    },
    CrossSurface {
        id: "skylive.multi-replica",
        category: "skylive",
        description: "shared session store, cross-instance pub/sub, sticky sessions",
        today: &[
            ("go test -tags integration ./rt/ -run 'Postgres|^TestPg' (CI-wired: Postgres session store)", 3),
            ("scripts/verify-pubsub-multitab.sh (local-only)", 3),
        ],
    },
    CrossSurface {
        id: "ui.cross-backend",
        category: "ui",
        description: "one Std.Ui view renders equivalently on Live / Tui / Webview",
        today: &[("scripts/verify-stdui-matrix.mjs (local-only)", 3)],
    },
    CrossSurface {
        id: "ui.tui",
        category: "ui",
        description: "Sky.Tui apps start, render, and do not panic",
        today: &[
            ("xtask build-run --shape tui --run (CI-wired: starts, no panic)", 2),
            ("scripts/verify-cli.sh — TUI entries are pty-skip, i.e. build-only (local-only)", 1),
        ],
    },
    CrossSurface {
        id: "ui.webview",
        category: "ui",
        description: "Sky.Webview desktop apps build and launch",
        today: &[("examples/29,31 clean-built by scripts/example-sweep.sh (nightly) — build only", 1)],
    },
    CrossSurface {
        id: "db.sqlite",
        category: "db",
        description: "Std.Db against the SQLite driver, real statements",
        today: &[("scripts/conformance.sh Store/StoreCrud suites (CI-wired)", 3)],
    },
    CrossSurface {
        id: "db.postgres",
        category: "db",
        description: "Std.Db against the Postgres driver from Sky application code",
        today: &[("nothing", 0)],
    },
    CrossSurface {
        id: "db.migrations",
        category: "db",
        description: "committed migration files applied by `sky db migrate` against a live DB",
        today: &[("nothing", 0)],
    },
    CrossSurface {
        id: "db.codec-store",
        category: "db",
        description: "one Std.Codec drives both JSON and dialect-safe DB round-trips",
        today: &[("scripts/conformance.sh CodecConformanceTest + StoreConformanceTest (CI-wired)", 3)],
    },
    CrossSurface {
        id: "auth.password-session",
        category: "auth",
        description: "Std.Auth password hashing, token signing, session TTL",
        today: &[
            ("scripts/conformance.sh JwtAuthConformanceTest (CI-wired)", 3),
            ("tests/Auth/AuthTest.sky — NO RUNNER executes it", 0),
        ],
    },
    CrossSurface {
        id: "observability.console",
        category: "observability",
        description: "the embedded console mounts, authenticates, and streams",
        today: &[
            ("scripts/verify-console-e2e.mjs (local-only)", 3),
            ("examples/25-sky-console clean-built by scripts/example-sweep.sh (nightly)", 1),
        ],
    },
    CrossSurface {
        id: "observability.analytics-store",
        category: "observability",
        description: "analytics retention keeps pruning, and the console's reads stay \
                      bounded + indexed (incl. the right-to-erasure DELETE)",
        // Nothing, and that is the finding. Both defects behind this surface are
        // SILENT: a retention goroutine that died on its first panic, and an
        // unbounded scan on a pool shared with the session store. Neither has a
        // symptom any existing suite could observe, which is why an adversarial
        // review found them and no test did.
        today: &[("nothing", 0)],
    },
    CrossSurface {
        id: "runtime.periodic-goroutines",
        category: "runtime",
        description: "every detached periodic loop in runtime-go survives a panicking \
                      cycle, releases whatever the cycle held, and reports what it \
                      caught instead of discarding it",
        // Nothing, and that is the finding rather than an omission. The class is
        // silent by construction: the loop stops, no log line is written, and the
        // only symptom is a table or a spool growing for a day. Eight sites
        // carried it and every one was found by reading code — including two
        // whose defects were exact complements, which is what a class looks like
        // when it is closed one instance at a time.
        today: &[("nothing", 0)],
    },
    CrossSurface {
        id: "lsp",
        category: "tooling",
        description: "editor parity: hover, completion, diagnostics, go-to-definition",
        today: &[("xtask lsp (CI-wired: Neovim editor-parity 17/17)", 3)],
    },
    CrossSurface {
        id: "ffi.scale",
        category: "ffi",
        description: "Go FFI at SDK scale (76k symbols) still resolves and builds",
        today: &[(
            "scripts/example-sweep.sh nightly clean-slate build of examples/13-skyshop",
            2,
        )],
    },
    CrossSurface {
        id: "ffi.cgo-host-target",
        category: "ffi",
        description: "cgo-linked FFI builds for the host target",
        today: &[("nothing", 0)],
    },
    CrossSurface {
        id: "docs.examples-gate",
        category: "docs",
        description: "every full-module Sky example in docs/ still compiles",
        today: &[("scripts/doc-examples.sh (CI-wired, rust-ci.yml)", 3)],
    },
    CrossSurface {
        id: "lang.constructs",
        category: "language",
        description: "the classified syntax constructs appear in something that is compiled",
        today: &[("xtask roundtrip over examples/ (CI-wired) — parse-level assertion only", 3)],
    },
    CrossSurface {
        id: "config.sky-toml",
        category: "config",
        description: "sky.toml sections are parsed and honoured by a built app",
        today: &[("examples/*/sky.toml consumed by xtask build-run --all (CI-wired) — build verdict only", 2)],
    },
    // Surfaces beyond the mandated minimum: `apps/relay` (member B) owns real
    // product surface that none of the mandated ids names, and a gate must be
    // able to declare what it actually covers.
    CrossSurface {
        id: "http.middleware-ratelimit",
        category: "http",
        description: "Sky.Http.Middleware + Sky.Http.RateLimit refuse and throttle as documented",
        today: &[("xtask build-run --shape http --run (CI-wired: starts + serves, exit-status verdict)", 2)],
    },
    CrossSurface {
        id: "http.sse-websocket",
        category: "http",
        description: "Sky.Http.Server.Stream (SSE) and .WebSocket carry a real session",
        today: &[
            ("xtask build-run --shape http --run (CI-wired: starts + serves)", 2),
            ("scripts/verify-streaming-chat.sh (local-only)", 3),
        ],
    },
    // The accounting is itself a surface. Every coverage claim in this repo
    // rests on `denominators.json` and `ledger.json` being current, and until
    // this cycle nothing checked either: `xtask denominators` was invoked by no
    // workflow at all, so the denominator every percentage divides by could
    // drift silently while CI stayed green. A ledger nobody verifies is a
    // number, not a measurement.
    CrossSurface {
        id: "meta.coverage-accounting",
        category: "meta",
        description: "the checked-in denominators and coverage ledger are current, \
                      and neither shrank without an accounted entry",
        today: &[("nothing — `xtask denominators` was invoked by no workflow", 0)],
    },
    // The configuration surface is its own accounting, separate from the
    // coverage one: not "how much of the product is tested" but "how much of
    // the product's configuration is read by anything, and where from". It was
    // measured by hand three times before `xtask config-surface` existed and
    // produced three different answers, one of which asserted the DB pool knobs
    // were undocumented when they are documented and read.
    CrossSurface {
        id: "meta.config-surface",
        category: "meta",
        description: "the configuration surface is measured from source — which \
                      sky.toml keys are read pre-binary, which seeded env \
                      suffixes nothing reads, how far docs and readers drifted",
        today: &[(
            "nothing — the surface was counted by hand, in prose, with no gate",
            0,
        )],
    },
    CrossSurface {
        id: "meta.kernel-members",
        category: "meta",
        description: "the kernel-member tables (KERNEL_FUNCTIONS / PRELUDE_QUALIFIERS) \
                      and the stdlib .sky exposing lists are a faithful superset of the \
                      runtime rt.* exports — the invariant the qualified-member reject \
                      relies on for zero false positives",
        today: &[(
            "nothing — four drifted sources with no gate; List.sortWith worked \
             qualified but not via exposing, parallelMap was a phantom",
            0,
        )],
    },
    // Distinct from `meta.config-surface`, and the distinction is the whole
    // point of the stage. That one counts WHO READS WHAT, from source. This one
    // records WHAT VALUE ARRIVES, from a running binary — which is the only
    // form of the question a moved default can be checked against, and the form
    // §7 says the design's highest risk turns on.
    CrossSurface {
        id: "meta.config-effective-values",
        category: "meta",
        description: "each covered setting's effective value, observed from a running \
                      binary in every combination of environment / sky.toml / withX, \
                      as the baseline a moved default is compared against",
        today: &[(
            "nothing — no gate compared a setting's resolved value against anything",
            0,
        )],
    },
    // The legacy→withX migration LIST is derived in two languages (the Rust
    // table for the build-time hint, the Go maps for the runtime startup list);
    // this surface is the cross-language coverage that keeps them one source.
    CrossSurface {
        id: "meta.config-migration",
        category: "meta",
        description: "the legacy sky.toml → withX migration table covers every Sky.Config \
                      env target the runtime names, every builder label is present, and \
                      every legacy key the table names is one the compiler accepts",
        today: &[(
            "nothing — the migration mapping lived in prose, in two languages, ungated",
            0,
        )],
    },
    // `sky config migrate` rewrites a legacy sky.toml into a typed `config`
    // binding, deriving from the same MIGRATIONS table. Distinct from
    // meta.config-migration (which gates the TABLE's completeness): this gates
    // the REWRITER — that it applies the mapping end-to-end, self-proves the
    // migrated project's effective config is identical, and refuses an
    // undeclared move rather than dropping the key.
    CrossSurface {
        id: "meta.config-migrate",
        category: "meta",
        description: "the `sky config migrate` rewriter applies the migration table \
                      end-to-end (sky.toml stripped, a typed config binding written), \
                      proves the migrated effective config identical to the legacy one, \
                      and hard-errors on an undeclared move",
        today: &[(
            "nothing — no automatic legacy→withX converter existed",
            0,
        )],
    },
];

/// Which surfaces each REGISTERED gate covers.
///
/// This is the only place a gate's coverage claim is written down, and
/// [`tests::every_registered_gate_declares_its_surfaces`] makes the omission a
/// build failure: a gate added to the registry without a row here does not
/// compile-and-pass, so "we added a gate" can never quietly mean "and nobody
/// wrote down what it covers". Ids are resolved against [`CROSS_CUTTING`] and
/// the generated `stdlib.*` / `cli.*` / `config.*` namespaces.
///
/// `SelfTest`-tier gates are excluded: they verify the harness, not the
/// product, and giving them product surfaces would let harness self-tests
/// count as product coverage.
static GATE_SURFACES: &[(&str, &[&str])] = &[
    // Build speed, counted. The growth guard splits and emits the `xtask
    // bench-gen` app (a Std.App web app) at N and 2N; the new-directory guard
    // builds a project twice in two directories and counts Go compiles.
    (
        "build-growth-linear",
        &[
            "compiler.lower-emit-shape",
            "cli.spa-split",
            "stdlib.Std.Spa",
            "stdlib.Std.App",
        ],
    ),
    ("build-new-dir-compiles-nothing", &["cli.build"]),
    // The editor surface. `lsp` moved from CI_SURFACES (scored `Asserted`, the
    // "runs on every push but has not migrated into the harness" tier) into the
    // registry on 2026-08-12, so it now carries a declared falsifying mutation
    // and scores on the registered-gate scale. The `xtask:lsp` CI row is
    // retired in the same commit; leaving both would double-claim the surface.
    ("lsp", &["lsp"]),
    // The Sky.Spa differential split fuzzer. It exercises the auto-split's
    // read/write-set partition + wire plumbing (the `Std.Spa` surface) by running
    // each checkable server branch two ways and asserting they agree — the first
    // FALSIFIED-strength cover for the auto-split soundness property.
    ("spa-diff-fuzz", &["stdlib.Std.Spa"]),
    // v0.33.0 P15b: forged RPCs against the built Sky.Spa backend (the trust
    // gates and the signed session, end to end).
    ("spa-forge", &["stdlib.Std.Spa"]),
    // Layer-2 member H (`apps/dispatch`). These three gates are the ONLY cover
    // for five modules that, until 2026-08-10, were imported by nothing at all
    // — and with them the file-based migration verbs, which no project
    // exercised. Declared explicitly so the ledger charges them as coverage
    // rather than letting the modules keep reading as uncovered.
    (
        "apps-dispatch",
        &[
            "stdlib.Std.Jobs",
            "stdlib.Std.Db.Schema",
            "stdlib.Std.Db.Migrate",
            "stdlib.Std.Markdown",
            "stdlib.Std.Email",
            "db.migrations",
            "db.sqlite",
            "cli.db",
        ],
    ),
    // The destructive-diff arm is what pins the incident class: `sky db migrate`
    // once dropped UNIQUE + AUTOINCREMENT + DEFAULT, breaking apps on Postgres.
    // It was fixed once and nothing gated it until now.
    ("apps-dispatch-destructive", &["db.migrations", "cli.db"]),
    (
        "apps-dispatch-postgres",
        &[
            "stdlib.Std.Jobs",
            "stdlib.Std.Db.Schema",
            "stdlib.Std.Db.Migrate",
            "db.migrations",
            "db.postgres",
        ],
    ),
    // The analytics observability gates. The first two own the retention
    // pruner; the last two own the console's read path, which also touches
    // `observability.console` because the Analytics tab IS part of the console
    // surface — an unbounded query there is a console defect that lands on the
    // session store.
    (
        "analytics-retention-survives-a-panic",
        &["observability.analytics-store"],
    ),
    (
        "analytics-prune-errors-are-reported",
        &["observability.analytics-store"],
    ),
    (
        "console-analytics-queries-are-bounded",
        &["observability.analytics-store", "observability.console"],
    ),
    (
        "erasure-path-uses-an-index",
        &["observability.analytics-store"],
    ),
    // The periodic-goroutine gates. The AST audit owns the CLASS — it is the
    // one that fails on the next instance; the other two own the highest-cost
    // individual instances. The Time.every gate also touches
    // `skylive.session-sse-csrf` because the mutex it proves acquirable is the
    // session's own: a tick that panicked used to freeze the tab permanently,
    // which is a session-lifecycle failure that happens to be reached through a
    // subscription.
    (
        "periodic-loops-recover-per-cycle",
        &["runtime.periodic-goroutines"],
    ),
    // v0.33.0 C4: the runtime's stack guards (tools/stackguard-lint).
    (
        "runtime-stack-guards",
        &["runtime.go-rt", "runtime.panic-classes"],
    ),
    // v0.33.0 P15a1: the untrusted-input decoder fuzz seeds.
    (
        "fuzz-decoder-seeds",
        &["runtime.go-rt", "runtime.panic-classes"],
    ),
    // v0.33.0 P13: the runtime narrowers are strict (doc 14 §9.9).
    (
        "strict-runtime-narrowing",
        &["runtime.go-rt", "runtime.panic-classes"],
    ),
    // v0.28.0 phase 3: a relaunched Std.Ai.Train trainer resumes from the
    // newest verified checkpoint (runtime-go/rt/ai_train.go).
    ("ai-train-resume", &["stdlib.Std.Ai.Train"]),
    // v0.28.0 phase 4: a Vertex launch is exactly once across a lost journal
    // row (sky-stdlib/Std/Ai/Train.sky), and the GPU tier hot-loads a
    // promotion with no failed request (runtime-go/rt/ai_serve.go).
    ("ai-train-exactly-once", &["stdlib.Std.Ai.Train"]),
    ("ai-serve-hot-load", &["stdlib.Std.Ai.Serve"]),
    // v0.28.0 phase 5: Std.Ai.Device (docs/ai/device.md).
    ("ai-device-decide", &["stdlib.Std.Ai.Device"]),
    ("ai-device-no-silent-fallback", &["stdlib.Std.Ai.Device"]),
    ("ai-device-digest", &["stdlib.Std.Ai.Device"]),
    (
        "ai-stream-pieces",
        &[
            "stdlib.Std.Ai.Provider",
            "stdlib.Std.Ai.Endpoint",
            "stdlib.Std.Ai.Device",
        ],
    ),
    ("ai-device-blob-allowlist", &["stdlib.Std.Ai.Device"]),
    ("ai-device-partition", &["stdlib.Std.Ai.Device"]),
    ("ai-device-privacy", &["stdlib.Std.Ai.Device"]),
    ("ai-device-csp", &["stdlib.Std.Ai.Device"]),
    ("ai-device-ios-sim", &["stdlib.Std.Ai.Device"]),
    // v0.29.0: a Sky.Spa wasm client links no server-only package; the import
    // of encoding/xml and archive/zip lives in `//go:build !js` files
    // (runtime-go/rt/wasm_client_deps_test.go).
    ("spa-wasm-server-only", &["stdlib.Std.Spa"]),
    // v0.33.0 P3c: the X-Wing hybrid KEM against the draft's vectors
    // (runtime-go/rt/crypto_xwing_test.go).
    ("xwing-vectors", &["stdlib.Std.Crypto.Kx.Hybrid"]),
    (
        "live-time-every-mutex-survives-a-panic",
        &["runtime.periodic-goroutines", "skylive.session-sse-csrf"],
    ),
    (
        "jobs-complete-failure-is-reported",
        &["runtime.periodic-goroutines"],
    ),
    ("roundtrip", &["compiler.parse", "lang.constructs"]),
    ("sky-fmt-check", &["compiler.fmt"]),
    ("stdlib-bodies", &["compiler.infer", "compiler.reject"]),
    ("reject", &["compiler.reject", "compiler.infer"]),
    // v0.33.0 P15b: generated ill-typed programs, one mutation each.
    ("illtyped", &["compiler.reject", "compiler.infer"]),
    ("illtyped-deep", &["compiler.reject", "compiler.infer"]),
    // v0.33.0 P16: the reference oracle's value / classified-failure
    // differential against the compiled Go.
    ("oracle", &["lang.constructs", "runtime.panic-classes"]),
    ("oracle-deep", &["lang.constructs", "runtime.panic-classes"]),
    (
        "conformance",
        &["db.sqlite", "db.codec-store", "auth.password-session"],
    ),
    ("verify-cli", &["ui.tui", "config.sky-toml"]),
    ("sky-verify", &["compiler.fmt", "lang.constructs"]),
    (
        "shared-world",
        &["compiler.shared-world", "compiler.resolve"],
    ),
    ("coverage-ledger", &["meta.coverage-accounting"]),
    ("config-surface", &["meta.config-surface"]),
    ("kernel-members", &["meta.kernel-members"]),
    // Every tracked .sky file in the product roots is `sky fmt`-clean: the
    // formatter's output on real code is what users get.
    ("fmt-clean", &["compiler.fmt"]),
    ("config-matrix", &["meta.config-effective-values"]),
    ("config-migration", &["meta.config-migration"]),
    ("config-migrate", &["meta.config-migrate"]),
    ("corpus-manifest", &["lang.constructs"]),
    // Family R is the combinatorial face of `compiler.reject`. The standalone
    // `reject` gate covers 63 hand-written defects, one file each; this one
    // crosses 14 defect CLASSES against the positions and import shapes the
    // repository's own bugs moved along, and asserts the diagnostic CODE rather
    // than a boolean. It also carries `compiler.resolve`, because every case
    // routes a value it needs through an imported helper module — a broken
    // resolver takes the twin down with it.
    (
        "corpus-reject",
        &["compiler.reject", "compiler.resolve", "lang.constructs"],
    ),
    // Family E asserts properties of the emitted Go without a `go build`, which
    // is the cheap face of the same surface `coerce-floor` ratchets and the only
    // one that can state a per-function invariant rather than a per-example
    // count.
    (
        "corpus-emit-shape",
        &["compiler.lower-emit-shape", "compiler.codegen-determinism"],
    ),
    // Layer 1's `corpus` gate. The `lang.*` / `compiler.*` claims are the
    // language strata; the `stdlib.*` claims are **Family S**, which asserts
    // 323 of the 336 public symbols these 20 modules export, at their empty /
    // boundary / unicode / failure edges (`xtask corpus --stdlib-coverage`
    // prints the numerator and names every gap).
    //
    // Declared here rather than inferred, because the ledger derives a Layer-1
    // module import from the string LITERALS in `corpus/*.rs`
    // (`enumerate_units`, the `parse_imports(&emitted)` call) and Family S
    // builds its import lines with `format!("import {module}")` — the literal
    // is the module path alone, so the inference misses it. Leaving it to the
    // inference would have recorded `Sky.Core.Basics`, `Sky.Core.Char` and
    // `Sky.Core.Path` as having ZERO new cover while 18 assertions ran against
    // each of them every corpus run. Undeclared coverage looks like no
    // coverage; that is the right default, and this is the declaration.
    (
        "corpus",
        &[
            "lang.constructs",
            "compiler.infer",
            "compiler.lower-emit-shape",
            "stdlib.Sky.Core.String",
            "stdlib.Sky.Core.List",
            "stdlib.Sky.Core.Dict",
            "stdlib.Sky.Core.Set",
            "stdlib.Sky.Core.Maybe",
            "stdlib.Sky.Core.Result",
            "stdlib.Sky.Core.Char",
            "stdlib.Sky.Core.Encoding",
            "stdlib.Sky.Core.Crypto",
            "stdlib.Sky.Core.Math",
            "stdlib.Sky.Core.Basics",
            "stdlib.Sky.Core.ToString",
            "stdlib.Sky.Core.Path",
            "stdlib.Sky.Core.Error",
            "stdlib.Sky.Core.Regex",
            "stdlib.Sky.Core.Json.Encode",
            "stdlib.Sky.Core.Json.Decode",
            "stdlib.Std.Decimal",
            "stdlib.Std.Money",
            "stdlib.Std.Csv",
            // The five the ledger's own gap list named as dark-but-assertable
            // ("`Sky.Core.Bytes`, `Sky.Core.Jwt`, `Std.Codec`, `Std.Markdown`,
            // `Std.Compression` are pure and assertable — real, closeable
            // gaps"). Now covered by Family S at all five edge classes.
            //
            // Two of them needed a route that did not exist for the modules
            // above: `Std.Compression` is entirely `Task`-valued and is reached
            // through `Task.run`, and `Std.Markdown` returns an `Element` and is
            // reached by folding the tree over `Std.Ui`'s exposed constructors —
            // which is also what makes its SECURITY promise assertable, by
            // counting `Raw` nodes and reading back the link hrefs. That
            // assertion found a live XSS: a `javascript:` markdown link reached
            // the page verbatim.
            "stdlib.Sky.Core.Bytes",
            "stdlib.Sky.Core.Jwt",
            "stdlib.Std.Codec",
            "stdlib.Std.Markdown",
            "stdlib.Std.Compression",
            // `Std.Image` is entirely `Task`-valued (a backend capability) and
            // reached through `Task.run`, like `Std.Compression`; the Family S
            // `image` battery asserts resize/thumbnail by the exact output
            // dimensions on a real embedded PNG.
            "stdlib.Std.Image",
        ],
    ),
    (
        "corpus-isolation",
        &["compiler.shared-world", "lang.constructs"],
    ),
    (
        "corpus-witness",
        &["compiler.codegen-determinism", "compiler.lower-emit-shape"],
    ),
    (
        "apps-bundled",
        &["observability.console", "skylive.session-sse-csrf"],
    ),
    (
        "cli-verbs",
        &[
            "cli.init",
            "cli.clean",
            "cli.watch",
            "cli.db",
            "cli.install",
            "cli.update",
            "cli.upgrade",
        ],
    ),
    (
        "apps-ledger",
        &[
            "db.sqlite",
            "db.migrations",
            "db.codec-store",
            "auth.password-session",
            "skylive.session-sse-csrf",
            "config.sky-toml",
        ],
    ),
    ("apps-ledger-postgres", &["db.postgres", "db.migrations"]),
    // v0.29.0: the Std.Db.Store query path on PostgreSQL (aggregates, select,
    // latestPer, text match, jsonText, B1 to B6).
    (
        "store-query-postgres",
        &["db.postgres", "db.codec-store", "stdlib.Std.Db.Store"],
    ),
    (
        "apps-fleet",
        &["skylive.multi-replica", "skylive.session-sse-csrf"],
    ),
    (
        "apps-relay",
        &[
            "http.middleware-ratelimit",
            "http.sse-websocket",
            "runtime.panic-classes",
        ],
    ),
    (
        "apps-fieldbook",
        &["ui.cross-backend", "ui.tui", "ui.webview"],
    ),
    // The memory and CPU leak gate (docs/tooling/leak-gate.md). Like the perf
    // gate it measures resources (goroutines, fds, heap, idle CPU), not
    // behaviour, so it claims no product surface: the session, SSE, WebSocket,
    // Spa and pub/sub surfaces its apps drive are owned by the gates that
    // assert their behaviour.
    ("leak-idle", &[]),
    // The emitted-Go identity gate (docs/tooling/gate-harness.md). It compares
    // two compilers' output, not behaviour, so it claims no product surface.
    ("emit-diff", &[]),
    // The kernel shape gate (v0.33.0 P14): stdlib kernel annotations against
    // the runtime. It checks the type layer's trust in a kernel annotation,
    // not a product surface.
    ("kernel-shape", &[]),
    ("apps-ffi-scale", &["ffi.scale", "ffi.cgo-host-target"]),
    // Deliberately ONE surface. The root `tests/` suites assert language
    // constructs at RUN time (pattern matching, ADTs, records, pipelines,
    // recursion, Dict/List/String/Maybe kernels), which is strictly stronger
    // evidence for `lang.constructs` than `roundtrip`'s parse-level pass.
    //
    // They are NOT declared against `ui.cross-backend` even though 81 of their
    // cases are `Std.Ui`: those assert element + attribute construction shapes
    // in-process, not "renders equivalently on Live / Tui / Webview", which is
    // what that surface means. Nor against `db.*`: `Db/DbTest` asserts against a
    // SIMULATED exec/query seam, not a real engine. Claiming either would be
    // free coverage, which is the exact defect this table exists to prevent.
    ("sky-suites", &["lang.constructs"]),
];

/// What the CI workflows run that is NOT a harness-registered gate, and which
/// surfaces each such invocation covers.
///
/// A gate that runs on every push but has not migrated into the harness still
/// asserts. On the declared scale that is `Asserted` (3), not `None` (0) —
/// only `Falsified` (4) requires "registered gate AND a PROVEN falsifier".
/// Scoring these 0 would manufacture false `weaker` verdicts, and a false
/// weakening is as dishonest as a hidden one: it spends the reviewer's
/// attention on damage that did not happen.
///
/// Keys are namespaced by invocation shape, and every one of them is MATCHED
/// AGAINST THE WORKFLOWS at run time — a row here contributes nothing unless
/// `.github/workflows/**` actually invokes it, so deleting the CI step deletes
/// the coverage claim with it:
///   * `xtask:<subcommand>` — resolved by [`crate::ci_scan::scan_xtask_refs`],
///     the same extractor `gate_manifest_test` uses.
///   * `script:scripts/<path>` — resolved by
///     [`crate::ci_scan::scan_script_refs`].
///   * `cmd:<literal>` — the handful of steps that are neither (`go test
///     ./rt/...`). Pretending they do not exist because they do not fit the two
///     tidy shapes would understate coverage.
static CI_SURFACES: &[(&str, &[&str])] = &[
    ("xtask:roundtrip", &["compiler.parse", "lang.constructs"]),
    ("xtask:resolve", &["compiler.resolve"]),
    ("xtask:infer", &["compiler.infer"]),
    ("xtask:reject", &["compiler.reject"]),
    ("xtask:fmt", &["compiler.fmt"]),
    ("xtask:sky-fmt-check", &["compiler.fmt"]),
    // Accounting: the exact case count of the conformance manifest (#533).
    ("xtask:conformance-count", &[]),
    ("xtask:repro", &["compiler.codegen-determinism"]),
    ("xtask:coerce-floor", &["compiler.coerce-floor"]),
    // The collection performance gate (tests/perf): growth ratio and
    // allocations per element of List / Dict / String programs. It measures
    // cost, not behaviour, so it claims no product surface.
    ("xtask:perf-gate", &[]),
    // The leak gate's release and soak profiles; see `leak-idle` above.
    ("xtask:leak-gate", &[]),
    // `emit-diff --install` (the FFI surfaces the gate needs); see `emit-diff`.
    ("xtask:emit-diff", &[]),
    ("xtask:fuzz", &["compiler.fuzz"]),
    ("xtask:welltyped", &["compiler.fuzz"]),
    // The erasure-boundary soundness fuzzer (type-check ⟹ go build ⟹ no panic
    // ⟹ CORRECT VALUE). A fuzzer like `fuzz`/`welltyped`, sharing the same
    // `compiler.fuzz` surface — its distinct value is the value-check, but the
    // surface it exercises is the same fuzzing surface, so it shares the claim
    // rather than inventing a new id.
    ("xtask:erasure-fuzz", &["compiler.fuzz"]),
    ("xtask:divergences", &["compiler.oracle-differential"]),
    ("xtask:shared-world", &["compiler.shared-world"]),
    // `lsp` is a REGISTERED gate as of 2026-08-12 and claims the `lsp` surface
    // through `GATE_SURFACES`. The CI step still runs it (the `lsp-fuzz` job),
    // and this row must stay so the anti-drift test — every xtask subcommand CI
    // invokes has a row — keeps passing; it claims nothing, exactly like
    // `xtask:harness`, because counting the surface twice would double-claim it.
    ("xtask:lsp", &[]),
    (
        "xtask:build-run",
        &[
            "compiler.lower-emit-shape",
            "config.sky-toml",
            "ui.tui",
            "skylive.session-sse-csrf",
            "http.middleware-ratelimit",
            "http.sse-websocket",
        ],
    ),
    // `s8` forbids public-surface patterns (Result String, raw .(T) assertions);
    // that is a source-shape assertion about emission, not a runtime one.
    ("xtask:s8", &["compiler.lower-emit-shape"]),
    // These two are the accounting itself, not product surface. Declared so the
    // anti-drift test stays total; they claim nothing.
    ("xtask:denominators", &[]),
    ("xtask:coverage-ledger", &[]),
    // CI accounting: the release falsifier jobs match the measured cost plan.
    ("xtask:ci-shards", &[]),
    // A release rule (#418), not product surface: a patch tag's CHANGELOG
    // section has no Breaking heading. It claims nothing.
    ("xtask:patch-semver", &[]),
    // Likewise accounting: `config-surface --check` measures how much
    // configuration surface EXISTS and ratchets its defect counts. The
    // effective-value coverage that reads from it is scored through
    // `config-matrix` (a registered gate, so GATE_SURFACES already carries it);
    // claiming it here too would double-count.
    ("xtask:config-surface", &[]),
    // `kernel-members` proves the kernel-member tables are a faithful superset of
    // the runtime (the invariant the qualified-member reject relies on). It is a
    // registered T1 harness gate, so its coverage is already scored through
    // GATE_SURFACES; the config-gates job runs it directly too, so this row keeps
    // the anti-drift test total — it claims nothing, to avoid double-counting.
    ("xtask:kernel-members", &[]),
    // `config-migration --check` (added to release.yml's full-tier gate) is the
    // same kind of accounting: it verifies the migration surface census is
    // current. It is ALSO a registered harness gate (T1), so its coverage is
    // scored through GATE_SURFACES; claiming it here too would double-count.
    ("xtask:config-migration", &[]),
    // The harness runs the registered gates; their coverage is already scored
    // through GATE_SURFACES, and counting it twice here would double-claim.
    ("xtask:harness", &[]),
    (
        "script:scripts/conformance.sh",
        &["db.sqlite", "db.codec-store", "auth.password-session"],
    ),
    ("script:scripts/doc-examples.sh", &["docs.examples-gate"]),
    (
        "script:scripts/example-sweep.sh",
        &["ffi.scale", "ui.webview", "observability.console"],
    ),
    // Infrastructure, not product surface.
    ("script:scripts/ci/bound-go-cache.sh", &[]),
    ("script:scripts/ci/assert-tier-budget.sh", &[]),
    ("script:scripts/build-docs-site.sh", &[]),
    ("script:scripts/release-notes.sh", &[]),
    ("script:scripts/preflight-tag.sh", &[]),
    (
        "cmd:go test ./rt/...",
        &["runtime.go-rt", "runtime.panic-classes"],
    ),
    (
        "cmd:go test -tags integration ./rt/ -run 'Postgres|^TestPg'",
        &["skylive.multi-replica"],
    ),
];

// ------------------------------------------------------------------ strength

/// The comparison currency. Ordered, so `max` over evidence is meaningful and
/// `cover_new < cover_today` is exactly "this got weaker".
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Strength {
    None = 0,
    Builds = 1,
    Runs = 2,
    Asserted = 3,
    Falsified = 4,
}

impl Strength {
    fn from_u8(n: u8) -> Strength {
        match n {
            0 => Strength::None,
            1 => Strength::Builds,
            2 => Strength::Runs,
            3 => Strength::Asserted,
            _ => Strength::Falsified,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Strength::None => "None",
            Strength::Builds => "Builds",
            Strength::Runs => "Runs",
            Strength::Asserted => "Asserted",
            Strength::Falsified => "Falsified",
        }
    }
}

/// One piece of evidence: what provides the coverage, and how strongly.
#[derive(Clone, Debug)]
struct Ev {
    by: String,
    strength: Strength,
}

impl Ev {
    fn new(by: impl Into<String>, strength: Strength) -> Ev {
        Ev {
            by: by.into(),
            strength,
        }
    }
}

fn max_strength(evs: &[Ev]) -> Strength {
    evs.iter()
        .map(|e| e.strength)
        .max()
        .unwrap_or(Strength::None)
}

/// A surface row. `today` and `new` are never merged — the whole point of the
/// row is the comparison between them.
#[derive(Clone, Debug)]
struct Surface {
    id: String,
    category: String,
    description: String,
    today: Vec<Ev>,
    new: Vec<Ev>,
}

impl Surface {
    fn today_max(&self) -> Strength {
        max_strength(&self.today)
    }

    fn new_max(&self) -> Strength {
        max_strength(&self.new)
    }

    fn verdict(&self) -> &'static str {
        match self.new_max().cmp(&self.today_max()) {
            std::cmp::Ordering::Greater => "stronger",
            std::cmp::Ordering::Equal => "equal",
            std::cmp::Ordering::Less => "weaker",
        }
    }

    fn to_json(&self) -> Value {
        let ev = |evs: &[Ev]| -> Value {
            Value::Array(
                evs.iter()
                    .map(|e| json!({ "by": e.by, "strength": e.strength as u8, "class": e.strength.label() }))
                    .collect(),
            )
        };
        json!({
            "id": self.id,
            "category": self.category,
            "description": self.description,
            "cover_today": {
                "strength": self.today_max() as u8,
                "class": self.today_max().label(),
                "evidence": ev(&self.today),
            },
            "cover_new": {
                "strength": self.new_max() as u8,
                "class": self.new_max().label(),
                "evidence": ev(&self.new),
            },
            "verdict": self.verdict(),
        })
    }
}

// ---------------------------------------------------------------------- units

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Role {
    Example,
    Layer2,
    Conformance,
    SkySuite,
    Layer1,
    /// A `rust/crates/sky/tests/*_flow.rs` test file no Layer 2 member names:
    /// its counted assertions run in the release `gate-core-sky-*` jobs
    /// (`cargo nextest run -p sky`), which are not registered harness gates,
    /// so its credit is `Asserted`, never `Falsified`. Its files are the
    /// fixtures it loads (G-2).
    FlowTest,
}

impl Role {
    fn label(self) -> &'static str {
        match self {
            Role::Example => "Example",
            Role::Layer2 => "Layer2",
            Role::Conformance => "Conformance",
            Role::SkySuite => "SkySuite",
            Role::Layer1 => "Layer1",
            Role::FlowTest => "FlowTest",
        }
    }
}

/// One consumer of the stdlib surface.
///
/// `path_key` exists because `apps/manifest.toml` deliberately backs two
/// members with `apps/ledger` and backs member D with `examples/13-skyshop`.
/// Ownership questions ("is this module solely owned?") must be asked of
/// distinct PATHS — otherwise a directory with two member rows looks like two
/// independent owners and never appears as sole-owned, which is the exact
/// direction that hides a loss.
struct Unit {
    id: String,
    role: Role,
    path_key: String,
    /// `apps/manifest.toml` `gate` field; Layer 2 only.
    gate: Option<String>,
    files: usize,
    imports: BTreeSet<String>,
    qualified: BTreeSet<(String, String)>,
    generous: BTreeSet<(String, String)>,
    toml_sections: BTreeSet<String>,
    db_drivers: BTreeSet<String>,
    /// An `examples/*/tests/` directory containing real `Test.<assertion>`
    /// calls. Raises the example's `cover_today` from `Runs` to `Asserted`.
    has_assertions: bool,
}

// -------------------------------------------------------------------- lexing

const ASSERTION_FNS: &[&str] = &[
    "equal",
    "notEqual",
    "ok",
    "err",
    "expectErrorKind",
    "isTrue",
    "isFalse",
    "fail",
];

/// Strip `--` line comments, `{- -}` block comments, and string literals
/// (including `"""` multiline strings) from Sky source.
///
/// This runs before reference extraction because a `Std.Foo.bar` inside a doc
/// comment or an error message is not a reference; counting it would inflate
/// the reference set, and an inflated reference set makes uncovered surface
/// look smaller than it is. Stripping errs the other way, which is the safe
/// direction (§5.2's reasoning, one layer up).
fn strip_noise(src: &str) -> String {
    let b: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let mut i = 0usize;
    while i < b.len() {
        // block comment
        if b[i] == '{' && i + 1 < b.len() && b[i + 1] == '-' {
            let mut depth = 1;
            i += 2;
            while i < b.len() && depth > 0 {
                if b[i] == '{' && i + 1 < b.len() && b[i + 1] == '-' {
                    depth += 1;
                    i += 2;
                } else if b[i] == '-' && i + 1 < b.len() && b[i + 1] == '}' {
                    depth -= 1;
                    i += 2;
                } else {
                    if b[i] == '\n' {
                        out.push('\n');
                    }
                    i += 1;
                }
            }
            continue;
        }
        // line comment
        if b[i] == '-' && i + 1 < b.len() && b[i + 1] == '-' {
            while i < b.len() && b[i] != '\n' {
                i += 1;
            }
            continue;
        }
        // triple-quoted string
        if b[i] == '"' && i + 2 < b.len() && b[i + 1] == '"' && b[i + 2] == '"' {
            i += 3;
            while i + 2 < b.len() && !(b[i] == '"' && b[i + 1] == '"' && b[i + 2] == '"') {
                if b[i] == '\n' {
                    out.push('\n');
                }
                i += 1;
            }
            i = (i + 3).min(b.len());
            continue;
        }
        // ordinary string
        if b[i] == '"' {
            i += 1;
            while i < b.len() && b[i] != '"' {
                if b[i] == '\\' {
                    i += 1;
                }
                i += 1;
            }
            i = (i + 1).min(b.len());
            out.push(' ');
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

/// What one file's `import` lines declare.
#[derive(Default)]
struct FileImports {
    /// alias (and the module's own name) -> module
    alias: BTreeMap<String, String>,
    /// module -> explicitly exposed names
    exposed: BTreeMap<String, BTreeSet<String>>,
    /// modules imported with `exposing (..)`
    exposing_all: BTreeSet<String>,
    modules: BTreeSet<String>,
}

fn is_module_name(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .next()
            .map(|c| c.is_ascii_uppercase())
            .unwrap_or(false)
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
}

/// Parse `import M`, `import M as A`, `import M exposing (a, b)`,
/// `import M as A exposing (..)`. An `exposing` list may wrap over lines, so
/// the parser keeps consuming until the closing paren.
fn parse_imports(src: &str) -> FileImports {
    let mut fi = FileImports::default();
    // Sky.Core.Prelude is auto-imported into every module. A file that
    // references `Result` without importing anything is still referencing the
    // stdlib, and pretending otherwise would inflate "unreferenced".
    fi.alias
        .insert("Sky.Core.Prelude".into(), "Sky.Core.Prelude".into());
    fi.exposing_all.insert("Sky.Core.Prelude".into());
    fi.modules.insert("Sky.Core.Prelude".into());

    let lines: Vec<&str> = src.lines().collect();
    let mut i = 0usize;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim_start();
        if !trimmed.starts_with("import ") {
            i += 1;
            continue;
        }
        // An `exposing` list may wrap. `sky fmt` emits the leading-comma style,
        // where the opening paren is on the SECOND line — so "unbalanced
        // parens" alone is not the continuation test; a statement that says
        // `exposing` and has not yet closed a list is still open.
        let mut stmt = trimmed.to_string();
        i += 1;
        let open = |s: &str| -> bool {
            s.contains("exposing")
                && (!s.contains(')') || s.matches('(').count() > s.matches(')').count())
        };
        while open(&stmt) && i < lines.len() {
            let next = lines[i].trim();
            // A new declaration ends the list no matter what the parens say —
            // otherwise one malformed import would swallow the whole file and
            // credit it with every name in it.
            if next.starts_with("import ") || next.starts_with("module ") {
                break;
            }
            stmt.push(' ');
            stmt.push_str(next);
            i += 1;
        }

        let rest = stmt["import ".len()..].trim();
        let mut it = rest.split_whitespace();
        let Some(module) = it.next() else { continue };
        let module = module.trim_end_matches(',');
        if !is_module_name(module) {
            continue;
        }
        fi.modules.insert(module.to_string());
        fi.alias.insert(module.to_string(), module.to_string());

        if let Some(pos) = rest.find(" as ") {
            let after = rest[pos + 4..].trim();
            if let Some(alias) = after.split_whitespace().next() {
                if is_module_name(alias) {
                    fi.alias.insert(alias.to_string(), module.to_string());
                }
            }
        }
        if let Some(pos) = rest.find("exposing") {
            let after = &rest[pos + "exposing".len()..];
            if let (Some(o), Some(c)) = (after.find('('), after.rfind(')')) {
                if o < c {
                    let body = &after[o + 1..c];
                    if body.trim() == ".." {
                        fi.exposing_all.insert(module.to_string());
                    } else {
                        let set = fi.exposed.entry(module.to_string()).or_default();
                        for part in body.split(',') {
                            let name = part.trim().trim_end_matches("(..)").trim();
                            if !name.is_empty() {
                                set.insert(name.to_string());
                            }
                        }
                    }
                }
            }
        }
    }
    fi
}

/// Everything one file mentions: `(prefix, symbol)` pairs from dotted tokens,
/// and bare identifiers.
struct FileTokens {
    pairs: BTreeSet<(String, String)>,
    bare: BTreeSet<String>,
}

fn tokenize(src: &str) -> FileTokens {
    let mut pairs = BTreeSet::new();
    let mut bare = BTreeSet::new();
    let chars: Vec<char> = src.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c.is_ascii_alphanumeric() || c == '_' {
            let start = i;
            while i < chars.len()
                && (chars[i].is_ascii_alphanumeric() || chars[i] == '_' || chars[i] == '.')
            {
                i += 1;
            }
            let run: String = chars[start..i].iter().collect();
            let run = run.trim_end_matches('.');
            if run.is_empty() {
                continue;
            }
            if !run.contains('.') {
                bare.insert(run.to_string());
                continue;
            }
            let segs: Vec<&str> = run.split('.').collect();
            for k in 1..segs.len() {
                let prefix = segs[..k].join(".");
                let sym = segs[k];
                if !prefix.is_empty() && !sym.is_empty() {
                    pairs.insert((prefix, sym.to_string()));
                }
            }
        } else {
            i += 1;
        }
    }
    FileTokens { pairs, bare }
}

/// The stdlib surface, indexed for the two reference rules.
struct Surfaces {
    modules: BTreeSet<String>,
    symbols: BTreeSet<(String, String)>,
    by_name: BTreeMap<String, BTreeSet<String>>,
}

/// Fold one file's references into `q` (strict) and `g` (generous).
fn refs_of_file(
    src: &str,
    s: &Surfaces,
    q: &mut BTreeSet<(String, String)>,
    g: &mut BTreeSet<(String, String)>,
) {
    let clean = strip_noise(src);
    let fi = parse_imports(&clean);
    let tk = tokenize(&clean);

    for (prefix, sym) in &tk.pairs {
        let mut cands: Vec<&String> = Vec::new();
        if s.modules.contains(prefix) {
            cands.push(prefix);
        }
        if let Some(m) = fi.alias.get(prefix) {
            cands.push(m);
        }
        for m in cands {
            let pair = (m.clone(), sym.clone());
            if s.symbols.contains(&pair) {
                q.insert(pair.clone());
                g.insert(pair);
            }
        }
    }

    for name in &tk.bare {
        let Some(owners) = s.by_name.get(name) else {
            continue;
        };
        for m in owners {
            let exposed_explicitly = fi
                .exposed
                .get(m)
                .map(|set| set.contains(name))
                .unwrap_or(false);
            if fi.exposing_all.contains(m) || exposed_explicitly {
                g.insert((m.clone(), name.clone()));
            }
        }
    }
}

// ------------------------------------------------------------ file discovery

fn is_generated(path: &Path) -> bool {
    // Single source of truth: `crate::GENERATED_DIRS`. This scanner and
    // `roundtrip_scan`'s `is_generated` (in main.rs) MUST skip exactly the same
    // set — a directory scanned by one and skipped by the other makes an
    // exact-count gate non-deterministic between a working tree that has run the
    // examples (so `sky-out-rust/`, `.skyapp/`, `.split/`, `sky-ffi/` exist) and
    // CI's fresh checkout. `sky-out-rust/` carries ~90 emitted `.sky` state
    // entries from the differential-oracle runs; `.skyapp/<target>/` carries a
    // full copy of a Std.App project's `.sky`. Sharing one const makes that drift
    // impossible by construction (it is what turned `coverage-ledger --check` red
    // on CI while it passed locally, and roundtrip red at a v0.23.0 tag).
    path.components().any(|c| {
        c.as_os_str()
            .to_str()
            .is_some_and(|s| crate::GENERATED_DIRS.contains(&s))
    })
}

/// The repo's tracked files: the ONLY file set the ledger enumerates from.
///
/// The ledger is checked in and `--check`ed on a fresh CI checkout, so it must
/// be a pure function of tracked sources. A filesystem walk is not: it counts a
/// fixture's build output, an untracked scratch example, or a staged `.skyapp/`
/// copy in one checkout and not in another, and the check then goes red (or
/// green) on the machine instead of on the tree. File CONTENTS are still read
/// from the working tree; only membership comes from git.
pub(crate) struct TrackedSources {
    files: BTreeSet<String>,
}

impl TrackedSources {
    pub(crate) fn load(repo_root: &Path) -> Result<TrackedSources, String> {
        let t = crate::harness::proof_inputs::Tracked::load(repo_root)
            .map_err(|e| format!("cannot list tracked files in {}: {e}", repo_root.display()))?;
        Ok(TrackedSources {
            files: t.paths().clone(),
        })
    }

    #[cfg(test)]
    fn from_paths<I: IntoIterator<Item = S>, S: Into<String>>(paths: I) -> TrackedSources {
        TrackedSources {
            files: paths.into_iter().map(Into::into).collect(),
        }
    }

    /// Tracked files strictly beneath `dir` (repo-relative), sorted.
    fn under<'a>(&'a self, dir: &str) -> impl Iterator<Item = &'a String> + 'a {
        let prefix = format!("{}/", dir.trim_end_matches('/'));
        self.files
            .range(prefix.clone()..)
            .take_while(move |f| f.starts_with(&prefix))
    }

    /// Tracked files that are DIRECT children of `dir`, sorted.
    fn children<'a>(&'a self, dir: &str) -> impl Iterator<Item = &'a String> + 'a {
        let depth = dir.trim_end_matches('/').len() + 1;
        self.under(dir).filter(move |f| !f[depth..].contains('/'))
    }

    /// Names of the immediate subdirectories of `dir` that hold a tracked file.
    fn subdirs(&self, dir: &str) -> BTreeSet<String> {
        let depth = dir.trim_end_matches('/').len() + 1;
        self.under(dir)
            .filter_map(|f| f[depth..].split_once('/').map(|(d, _)| d.to_string()))
            .collect()
    }

    fn has(&self, rel: &str) -> bool {
        self.files.contains(rel)
    }

    fn has_under(&self, dir: &str) -> bool {
        self.under(dir).next().is_some()
    }

    /// Tracked `.sky` files beneath `dir`, outside every generated directory,
    /// as absolute paths under `repo_root`. Sorted.
    fn sky_files(&self, repo_root: &Path, dir: &str) -> Vec<PathBuf> {
        self.under(dir)
            .filter(|f| f.ends_with(".sky") && !is_generated(Path::new(f.as_str())))
            .map(|f| repo_root.join(f))
            .collect()
    }
}

/// `[section]` headers, and any `[database]` `driver = "..."` value.
fn read_sky_toml(path: &Path) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut sections = BTreeSet::new();
    let mut drivers = BTreeSet::new();
    let Ok(src) = std::fs::read_to_string(path) else {
        return (sections, drivers);
    };
    let mut in_db = false;
    for line in src.lines() {
        let t = line.trim();
        if t.starts_with('#') || t.is_empty() {
            continue;
        }
        if t.starts_with('[') && t.ends_with(']') {
            sections.insert(t.to_string());
            in_db = t == "[database]";
            continue;
        }
        if in_db {
            if let Some((k, v)) = t.split_once('=') {
                if k.trim() == "driver" {
                    drivers.insert(v.trim().trim_matches('"').to_string());
                }
            }
        }
    }
    (sections, drivers)
}

/// `[[member]]` blocks from `apps/manifest.toml`.
///
/// Hand-parsed rather than pulling in a TOML dependency: the shape is four
/// scalar keys inside repeated array-of-table blocks, and adding a dependency
/// to read four keys is a worse trade than 25 lines that fail loudly when the
/// file stops looking like that (zero members parsed => hard error at the
/// call site).
fn parse_members(path: &Path) -> Result<Vec<BTreeMap<String, String>>, String> {
    let src = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let mut members: Vec<BTreeMap<String, String>> = Vec::new();
    let mut cur: Option<BTreeMap<String, String>> = None;
    for line in src.lines() {
        let t = line.trim();
        if t.starts_with('#') || t.is_empty() {
            continue;
        }
        if t == "[[member]]" {
            if let Some(m) = cur.take() {
                members.push(m);
            }
            cur = Some(BTreeMap::new());
            continue;
        }
        if t.starts_with('[') {
            if let Some(m) = cur.take() {
                members.push(m);
            }
            continue;
        }
        if let (Some(m), Some((k, v))) = (cur.as_mut(), t.split_once('=')) {
            let key = k.trim().to_string();
            let val = v.trim().trim_matches('"').to_string();
            if !val.starts_with('[') {
                m.insert(key, val);
            }
        }
    }
    if let Some(m) = cur {
        members.push(m);
    }
    if members.is_empty() {
        return Err(format!(
            "{} declared ZERO [[member]] blocks — the Layer 2 membership authority is \
             empty or its shape changed. Refusing to report a corpus with no members.",
            path.display()
        ));
    }
    Ok(members)
}

/// Concatenate the contents of Rust string literals in `src`, unescaping the
/// escapes that matter for reading Sky source back out (`\n`, `\"`, `\\`) and
/// honouring `\` line continuations.
///
/// The Layer 1 corpus is generated, not committed, so the only committed
/// artefact that says which modules it touches is the generator's own emitted
/// source templates. Scanning the raw `.rs` would match Rust identifiers
/// (`map`, `len`) against stdlib names; restricting to string literals keeps
/// the scan inside the Sky text the generator actually emits.
fn rust_string_literals(src: &str) -> String {
    let chars: Vec<char> = src.chars().collect();
    let mut out = String::new();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] != '"' {
            i += 1;
            continue;
        }
        i += 1;
        while i < chars.len() && chars[i] != '"' {
            if chars[i] == '\\' && i + 1 < chars.len() {
                match chars[i + 1] {
                    'n' => out.push('\n'),
                    't' => out.push(' '),
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    '\n' => {
                        // line continuation: skip the newline and the leading
                        // whitespace of the next line
                        i += 2;
                        while i < chars.len() && (chars[i] == ' ' || chars[i] == '\t') {
                            i += 1;
                        }
                        continue;
                    }
                    other => out.push(other),
                }
                i += 2;
                continue;
            }
            out.push(chars[i]);
            i += 1;
        }
        out.push('\n');
        i += 1;
    }
    out
}

// ------------------------------------------------------------------- gates

/// One row of `docs/coverage/falsifier-proofs.json`.
///
/// The `mutation` is NOT decoration. A proof says "gate G went red when
/// mutation M was applied"; it is evidence about the PAIR, and it survives a
/// change to G's declared mutations only if M is still one of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedProof {
    pub proven: bool,
    pub mutation: String,
}

/// Gate name -> the proof recorded in `docs/coverage/falsifier-proofs.json`.
///
/// This used to return `BTreeMap<String, bool>`, dropping `mutation` on the
/// floor. That is how `config-matrix` kept a `PROVEN` record — and the
/// strongest coverage tier the ledger can award — against
/// `config-matrix.claim-a-dead-builder-is-alive`, a mutation commit `4a118e39`
/// had deleted because stage 3 made it inapplicable. The registry declared
/// `claim-a-live-builder-is-dead`; nothing compared the two, so the ledger
/// credited a proof of a property no longer under test. Substituting
/// `THIS-MUTATION-NEVER-EXISTED` for the id left `--check` green.
fn read_proofs(repo_root: &Path) -> BTreeMap<String, RecordedProof> {
    let mut out = BTreeMap::new();
    let path = repo_root.join("docs/coverage/falsifier-proofs.json");
    let Ok(src) = std::fs::read_to_string(&path) else {
        return out;
    };
    let Ok(v) = serde_json::from_str::<Value>(&src) else {
        return out;
    };
    if let Some(map) = v["gates"].as_object() {
        for (name, g) in map {
            out.insert(
                name.clone(),
                RecordedProof {
                    proven: g["observed"].as_str() == Some("PROVEN"),
                    mutation: g["mutation"].as_str().unwrap_or_default().to_string(),
                },
            );
        }
    }
    out
}

/// Does the registry still declare `mutation` for `gate`?
///
/// An unregistered gate declares nothing, so a proof naming any mutation for it
/// is stale by construction.
fn registry_declares_mutation(gate: &str, mutation: &str) -> bool {
    GATES
        .iter()
        .find(|g| g.name == gate)
        .is_some_and(|g| g.mutations.as_slice().iter().any(|m| m.id == mutation))
}

/// The mutation the ledger credits for a gate's recorded proof: the first one
/// the registry declares when the proof holds (it holds under every declared
/// mutation), else the one the proof failed on.
fn ledger_mutation(gate: &str, p: &RecordedProof) -> String {
    if p.proven && registry_declares_mutation(gate, &p.mutation) {
        GATES
            .iter()
            .find(|g| g.name == gate)
            .and_then(|g| g.mutations.as_slice().first())
            .map(|m| m.id.to_string())
            .unwrap_or_else(|| p.mutation.clone())
    } else {
        p.mutation.clone()
    }
}

/// Gates whose recorded proof credits a mutation the registry no longer
/// declares, as violation strings.
///
/// Reported in BOTH `--check` and regeneration mode, deliberately: the fix is
/// to re-establish the proof (`xtask harness --verify-falsifiers --only <gate>`)
/// and only then regenerate, which is the ordering `docs/tooling/gate-harness.md`
/// already documents. Writing a ledger over a dead proof would launder the
/// defect into a fresh baseline.
fn stale_proof_violations(proofs: &BTreeMap<String, RecordedProof>) -> Vec<String> {
    let mut out = Vec::new();
    for (gate, p) in proofs {
        if !p.proven {
            continue;
        }
        if registry_declares_mutation(gate, &p.mutation) {
            continue;
        }
        let declared: Vec<&str> = GATES
            .iter()
            .find(|g| g.name == gate.as_str())
            .map(|g| g.mutations.as_slice().iter().map(|m| m.id).collect())
            .unwrap_or_default();
        out.push(format!(
            "STALE PROOF — `{gate}` is recorded PROVEN against mutation `{}`, which the \
             registry no longer declares. Currently declared: {}. A proof is evidence about \
             a (gate, mutation) PAIR; renaming or replacing the mutation retires the \
             evidence with it. Re-establish it with \
             `cargo run --release -p xtask -- harness --verify-falsifiers --only {gate}`, \
             then regenerate the ledger.",
            if p.mutation.is_empty() {
                "(none recorded)"
            } else {
                p.mutation.as_str()
            },
            if declared.is_empty() {
                "(the gate is not in the registry at all)".to_string()
            } else {
                declared.join(", ")
            }
        ));
    }
    out
}

/// Gates whose recorded proof credits a mutation that can no longer be
/// **applied** — its `ReplaceOnce.from` no longer occurs exactly once in the
/// target file, as violation strings.
///
/// This is the SOURCE-drift companion to [`stale_proof_violations`]. That
/// function catches a proof whose mutation-id the registry has RETIRED; this one
/// catches a proof whose mutation-id still matches the registry but whose `from`
/// pattern has drifted out of its target file (a literal reworded, a line
/// reordered, a `!= nil` flipped to `nil !=`). The proof then credits a
/// falsification that can no longer be reproduced: `Patch::apply` would refuse
/// the mutation and `harness --verify-falsifiers` would report `INCONCLUSIVE …
/// occurs 0x … must be exactly 1`. But `--verify-falsifiers` rebuilds and
/// mutates, so it runs deep (nightly); this is the CHEAP static form — a
/// grep-equivalent over the cited files, no build — so it can run on every PR
/// inside `coverage-ledger --check`, which is where the ledger reads the proofs
/// in the first place.
///
/// The predicate is exactly the one `Patch::apply` computes (`occurs 1x`), and
/// exactly the one the registry's own
/// `every_replace_once_mutation_targets_a_real_unique_site` unit test asserts —
/// but applied HERE it closes the specific hole that `coverage-ledger --check`
/// credited the drifted gate as `Falsified` while the mutation was dead.
///
/// A `NoOp` mutation (the canary / `selftest-hang`) has no `from` to drift and
/// is skipped. A proof whose mutation-id the registry no longer declares is
/// [`stale_proof_violations`]' job, not this one — checked there and skipped
/// here so a single drift is reported once, under the right diagnosis.
fn inapplicable_proof_violations(
    proofs: &BTreeMap<String, RecordedProof>,
    repo_root: &Path,
) -> Vec<String> {
    let mut out = Vec::new();
    for (gate, p) in proofs {
        if !p.proven {
            continue;
        }
        // Retired mutation-id → stale_proof_violations reports it. Only proofs
        // the registry STILL declares are candidates for a from-drift.
        if !registry_declares_mutation(gate, &p.mutation) {
            continue;
        }
        let Some(m) = GATES
            .iter()
            .find(|g| g.name == gate.as_str())
            .and_then(|g| g.mutations.as_slice().iter().find(|m| m.id == p.mutation))
        else {
            continue;
        };
        let MutationKind::ReplaceOnce { path, from, .. } = m.kind else {
            continue; // NoOp — nothing to drift.
        };
        match std::fs::read_to_string(repo_root.join(path)) {
            Ok(src) => {
                let hits = src.matches(from).count();
                if hits != 1 {
                    out.push(format!(
                        "INAPPLICABLE PROOF — `{gate}` is recorded PROVEN against mutation \
                         `{}`, whose `from` pattern {from:?} occurs {hits}x in {path} (must be \
                         exactly 1). The recorded PROVEN credits a falsification that can no \
                         longer be reproduced: 0x means the pattern drifted out of the file, \
                         >1 means it is now ambiguous — either way `harness \
                         --verify-falsifiers` would report INCONCLUSIVE, not PROVEN. Restore \
                         the pattern or update the registry mutation, re-establish the proof \
                         with `cargo run --release -p xtask -- harness --verify-falsifiers \
                         --only {gate}`, then regenerate the ledger.",
                        p.mutation,
                    ));
                }
            }
            Err(e) => out.push(format!(
                "INAPPLICABLE PROOF — `{gate}` is recorded PROVEN against mutation `{}`, but \
                 its target file {path} cannot be read: {e}. The falsification cannot be \
                 reproduced, so the proof is worthless until the file is restored.",
                p.mutation,
            )),
        }
    }
    out
}

/// A registered gate's coverage strength: `Falsified` only when its falsifying
/// mutation is recorded PROVEN **and the recorded mutation is one the registry
/// still declares**, `Asserted` otherwise. A registered-but-unproven gate still
/// counts assertions; it just has not shown they can go red.
///
/// A **BLOCKED** gate contributes `None`. `GateState::counts_as_cover()` is
/// false for `Blocked`, and that property is the entire reason the state was
/// affordable: a block that still counted as coverage would be a skip with
/// better paperwork.
///
/// A **logical** gate the registry runs in shards (`corpus`, see
/// [`gate_members`]) has the strength of its WEAKEST shard: the surface is
/// covered only as strongly as the shard that covers it least.
fn gate_strength(gate: &str, proofs: &BTreeMap<String, RecordedProof>) -> Strength {
    gate_members(gate)
        .iter()
        .map(|m| member_strength(m, proofs))
        .min()
        .unwrap_or(Strength::None)
}

fn member_strength(gate: &str, proofs: &BTreeMap<String, RecordedProof>) -> Strength {
    if crate::harness::registry::block_for(gate).is_some() {
        return Strength::None;
    }
    match proofs.get(gate) {
        Some(p) if p.proven && registry_declares_mutation(gate, &p.mutation) => Strength::Falsified,
        _ => Strength::Asserted,
    }
}

/// The registered gates a ledger gate name stands for. `corpus` is the
/// behavioural corpus, which the registry runs as the shard gates
/// [`CORPUS_SHARD_GATES`]; every other name stands for itself.
fn gate_members(gate: &str) -> Vec<&str> {
    if gate == "corpus" {
        CORPUS_SHARD_GATES.to_vec()
    } else {
        vec![gate]
    }
}

/// The ledger gate name a registered gate's surfaces are declared under: a
/// corpus shard gate declares through `corpus`.
fn surface_owner(gate: &str) -> &str {
    if CORPUS_SHARD_GATES.contains(&gate) {
        "corpus"
    } else {
        gate
    }
}

/// A ledger gate is registered when every gate it stands for is. A sharded gate
/// with a shard missing from the registry has cases nothing runs.
fn registered(gate: &str) -> bool {
    gate_members(gate)
        .iter()
        .all(|m| GATES.iter().any(|g| g.name == *m))
}

/// The `.github/workflows/**` tree — the only place a step "runs in CI".
fn workflow_roots(repo_root: &Path) -> Vec<PathBuf> {
    vec![repo_root.join(".github/workflows")]
}

/// Which [`CI_SURFACES`] rows are actually invoked by the workflows, with the
/// evidence string naming where.
///
/// Returns `(key, evidence, surface ids)`. A row whose invocation is not found
/// is NOT returned: the table declares what an invocation would cover, and the
/// workflows decide whether it happens. That ordering is deliberate — it makes
/// deleting a CI step delete the coverage claim, instead of leaving a table
/// entry asserting coverage for a step that no longer runs.
type CiInvocation = (String, String, Vec<String>);

fn ci_invocations(repo_root: &Path) -> Result<Vec<CiInvocation>, String> {
    let roots = workflow_roots(repo_root);
    let (xrefs, unresolved) = crate::ci_scan::scan_xtask_refs(repo_root, &roots);
    if !unresolved.is_empty() {
        return Err(format!(
            "cannot read every xtask invocation in .github/workflows:\n  {}\n\
             An unread invocation would be scored as absent, which understates coverage.",
            unresolved.join("\n  ")
        ));
    }
    let srefs = crate::ci_scan::scan_script_refs(repo_root, &roots);

    // key -> the first place it is invoked, for the evidence string.
    let mut found: BTreeMap<String, String> = BTreeMap::new();
    // Deliberately NO line number in the evidence string: it would make the
    // checked-in ledger go stale whenever an unrelated CI step is inserted
    // above the invocation, and a gate that cries stale on noise stops being
    // read. The file name is the checkable part.
    for r in &xrefs {
        found
            .entry(format!("xtask:{}", r.gate))
            .or_insert_with(|| format!("{}: xtask {}", r.file, r.gate));
    }
    for r in &srefs {
        found
            .entry(format!("script:{}", r.gate))
            .or_insert_with(|| format!("{}: {}", r.file, r.gate));
    }

    let mut out: Vec<CiInvocation> = Vec::new();
    for (key, ids) in CI_SURFACES {
        if let Some(lit) = key.strip_prefix("cmd:") {
            if crate::ci_scan::mentions_command(&roots, lit) {
                out.push((
                    (*key).to_string(),
                    format!(".github/workflows: {lit}"),
                    ids.iter().map(|s| (*s).to_string()).collect(),
                ));
            }
            continue;
        }
        if let Some(evidence) = found.get(*key) {
            out.push((
                (*key).to_string(),
                evidence.clone(),
                ids.iter().map(|s| (*s).to_string()).collect(),
            ));
        }
    }
    Ok(out)
}

// ------------------------------------------------------------------ CLI verbs

/// The CLI verb list, DERIVED — never typed.
///
/// Primary source is the dispatch table in `rust/crates/sky/src/main.rs`
/// (`Some("<verb>") => cmd_...`): that is what actually runs, so a verb that
/// exists but is undocumented still gets a row, and a documented verb that was
/// deleted stops getting one. `docs/tooling/cli.md`'s `### \`sky <verb>\``
/// headings are read as a CROSS-CHECK, and the two directions of disagreement
/// are reported rather than silently unioned away.
/// `(dispatched verbs, dispatched-but-undocumented, documented-but-not-dispatched)`.
type CliVerbs = (Vec<String>, Vec<String>, Vec<String>);

fn derive_cli_verbs(repo_root: &Path) -> Result<CliVerbs, String> {
    let main_rs = repo_root.join("rust/crates/sky/src/main.rs");
    let src = std::fs::read_to_string(&main_rs)
        .map_err(|e| format!("cannot read {}: {e}", main_rs.display()))?;
    let mut dispatched: BTreeSet<String> = BTreeSet::new();
    let lines: Vec<&str> = src.lines().collect();
    for (i, line) in lines.iter().enumerate() {
        let t = line.trim();
        let Some(rest) = t.strip_prefix("Some(\"") else {
            continue;
        };
        let Some(end) = rest.find('"') else { continue };
        let verb = &rest[..end];
        if !dispatch_arm_calls_a_cmd(&lines, i) {
            continue;
        }
        if verb.is_empty()
            || verb.starts_with("--")
            || verb.starts_with("__")
            || !verb.chars().all(|c| c.is_ascii_lowercase() || c == '-')
        {
            continue;
        }
        dispatched.insert(verb.to_string());
    }
    if dispatched.is_empty() {
        return Err(format!(
            "derived ZERO CLI verbs from {} — the dispatch shape changed. \
             A ledger with no CLI rows would silently report full CLI coverage.",
            main_rs.display()
        ));
    }

    let doc = repo_root.join("docs/tooling/cli.md");
    let mut documented: BTreeSet<String> = BTreeSet::new();
    if let Ok(md) = std::fs::read_to_string(&doc) {
        for line in md.lines() {
            let Some(rest) = line.trim().strip_prefix("### `sky ") else {
                continue;
            };
            let verb: String = rest
                .chars()
                .take_while(|c| c.is_ascii_lowercase() || *c == '-')
                .collect();
            if !verb.is_empty() {
                documented.insert(verb);
            }
        }
    }

    let undocumented: Vec<String> = dispatched.difference(&documented).cloned().collect();
    let undispatched: Vec<String> = documented.difference(&dispatched).cloned().collect();
    Ok((dispatched.into_iter().collect(), undocumented, undispatched))
}

// --------------------------------------------------------------- computation

struct Ledger {
    surfaces: Vec<Surface>,
    doc: Value,
}

fn compute(repo_root: &Path) -> Result<Ledger, String> {
    // ---- 1. the stdlib surface, from the `sky doc --export` code path ------
    let tmp = std::env::temp_dir().join(format!("sky-coverage-ledger-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let proj = tmp.join("project");
    let out = tmp.join("site");
    std::fs::create_dir_all(&proj).map_err(|e| format!("temp dir: {e}"))?;
    std::fs::create_dir_all(&out).map_err(|e| format!("temp dir: {e}"))?;
    let export = project::render_doc_site_export(repo_root, &proj, &out)
        .map_err(|e| format!("sky doc --export code path FAILED: {e}"));
    let manifest = export.and_then(|()| {
        std::fs::read_to_string(out.join("api").join("symbols.json"))
            .map_err(|e| format!("no api/symbols.json: {e}"))
    });
    let _ = std::fs::remove_dir_all(&tmp);
    let manifest: Value =
        serde_json::from_str(&manifest?).map_err(|e| format!("symbols.json is not JSON: {e}"))?;
    let entries = manifest["entries"]
        .as_array()
        .ok_or("symbols.json has no `entries` array")?;

    let mut surf = Surfaces {
        modules: BTreeSet::new(),
        symbols: BTreeSet::new(),
        by_name: BTreeMap::new(),
    };
    let mut bucket_of: BTreeMap<(String, String), String> = BTreeMap::new();
    for e in entries {
        let m = e["module"].as_str().unwrap_or_default().to_string();
        let n = e["name"].as_str().unwrap_or_default().to_string();
        if m.is_empty() || n.is_empty() {
            continue;
        }
        surf.modules.insert(m.clone());
        surf.symbols.insert((m.clone(), n.clone()));
        surf.by_name.entry(n.clone()).or_default().insert(m.clone());
        bucket_of.insert((m, n), e["bucket"].as_str().unwrap_or_default().to_string());
    }

    // ---- 2. the denominator contract: ONE denominator, not two ------------
    let den_path = repo_root.join("docs/coverage/denominators.json");
    let den: Value = serde_json::from_str(
        &std::fs::read_to_string(&den_path)
            .map_err(|e| format!("cannot read {}: {e}", den_path.display()))?,
    )
    .map_err(|e| format!("{} is not JSON: {e}", den_path.display()))?;
    let den_entries = den["stdlib"]["entries"].as_u64().unwrap_or(0) as usize;
    let den_modules = den["stdlib"]["modules"].as_u64().unwrap_or(0) as usize;
    if den_entries != surf.symbols.len() || den_modules != surf.modules.len() {
        return Err(format!(
            "DENOMINATOR DRIFT — this ledger and {} disagree about the stdlib surface:\n  \
             ledger (api/symbols.json): {} entries / {} modules\n  \
             denominators.json:         {den_entries} entries / {den_modules} modules\n\n\
             The denominator contract (docs/ci-test-architecture-v2.md §5.3) exists so that \
             exactly ONE script produces every denominator. Two independently-derived numbers \
             that differ means one of them is stale; picking either would record a coin toss \
             as a fact. Run `xtask denominators` and commit the result, then re-run this gate.",
            den_path.display(),
            surf.symbols.len(),
            surf.modules.len()
        ));
    }

    // ---- 3. units ----------------------------------------------------------
    // Units are enumerated from the TRACKED file set, never a filesystem walk:
    // the ledger is checked in and `--check`ed on a fresh CI checkout, so it
    // must be a pure function of what git tracks. A walk counts a fixture's
    // build output, an untracked scratch example or a staged `.skyapp/` copy
    // in one checkout and not in the next.
    let tracked = TrackedSources::load(repo_root)?;
    let mut units = enumerate_units(repo_root, &tracked, &surf)?;
    units.sort_by(|a, b| a.id.cmp(&b.id));

    let proofs = read_proofs(repo_root);
    let layer2_paths: BTreeSet<String> = units
        .iter()
        .filter(|u| u.role == Role::Layer2)
        .map(|u| u.path_key.clone())
        .collect();

    // ---- 4. surface rows ---------------------------------------------------
    let mut surfaces: Vec<Surface> = Vec::new();

    // (a) stdlib modules
    for m in &surf.modules {
        let mut today: Vec<Ev> = Vec::new();
        let mut new: Vec<Ev> = Vec::new();
        for u in &units {
            if !u.imports.contains(m) {
                continue;
            }
            match u.role {
                Role::Example => {
                    let s = if u.has_assertions {
                        Strength::Asserted
                    } else {
                        Strength::Runs
                    };
                    let why = if u.has_assertions {
                        "built + run by the example sweep; owns a tests/ suite with real assertions"
                    } else {
                        "built + run by scripts/example-sweep.sh + xtask build-run --run"
                    };
                    today.push(Ev::new(format!("{} ({why})", u.id), s));
                }
                Role::Conformance => {
                    today.push(Ev::new(
                        format!(
                            "{} (scripts/conformance.sh: counted Sky.Test assertions)",
                            u.id
                        ),
                        Strength::Asserted,
                    ));
                }
                Role::SkySuite => {
                    // Verified against scripts/conformance.sh (and pinned by
                    // `conformance_runner_still_only_globs_the_conformance_project`):
                    // it sets PROJ="$ROOT/tests/conformance", cds there, and
                    // globs `tests/*Test.sky` RELATIVE to that directory — i.e.
                    // tests/conformance/tests/*Test.sky. Nothing in the
                    // pre-overhaul world globs tests/<Sub>/**, so these suites
                    // were compiled by nothing and run by nothing. Their
                    // assertions existed; nothing ever read them.
                    today.push(Ev::new(
                        format!(
                            "{} — NO PRE-OVERHAUL RUNNER: scripts/conformance.sh globs \
                             tests/*Test.sky relative to tests/conformance, so \
                             tests/<Sub>/*Test.sky was never executed",
                            u.id
                        ),
                        Strength::None,
                    ));
                }
                Role::Layer2 | Role::Layer1 | Role::FlowTest => {}
            }
            match u.role {
                // Any unit that DECLARES a gate is scored by whether that gate
                // is actually registered — one rule, so the ledger tracks the
                // registry instead of a hard-coded idea of it. `tests/<Sub>`
                // reaches this arm through the `sky-suites` gate: those suites
                // are unrun in the old world (strength 0 above) and gated in the
                // new one, which is a `stronger` verdict, not a weakening.
                Role::Layer2 | Role::Conformance | Role::SkySuite => {
                    let gate = u.gate.clone().unwrap_or_default();
                    if registered(&gate) {
                        new.push(Ev::new(
                            format!("{} (gate `{gate}`)", u.id),
                            gate_strength(&gate, &proofs),
                        ));
                    } else {
                        new.push(Ev::new(
                            format!("{} (gate `{gate}` is NOT in the registry)", u.id),
                            Strength::None,
                        ));
                    }
                }
                // `examples/` is RETAINED (v2 §9.6): no example is deleted, the
                // directory keeps its path, and the compiler-facing ratchets
                // (roundtrip / infer / shared-world / coerce-floor / the stdout
                // goldens) still key on it. So an example still contributes to
                // the new world — CAPPED, because its PRODUCT-facing regression
                // duty genuinely moved to Layer 2. It is built and run, which is
                // `Runs`; it reaches `Asserted` only by owning a tests/ suite
                // that the registered `sky-verify` gate executes; it can never
                // reach `Falsified` from being an example.
                Role::FlowTest => {
                    new.push(Ev::new(
                        format!(
                            "{} (counted assertions, run by a release job: gate-core-sky \
                             for a flow test, gate-web-1..4 / gate-example-e2e for an e2e \
                             script; not a registered harness gate, so no falsifier)",
                            u.id
                        ),
                        Strength::Asserted,
                    ));
                }
                Role::Example => {
                    if layer2_paths.contains(&u.path_key) {
                        new.push(Ev::new(
                            format!("{} (also a Layer 2 member path)", u.id),
                            Strength::Runs,
                        ));
                    } else if u.has_assertions && registered("sky-verify") {
                        new.push(Ev::new(
                            format!("{} (retained; tests/ suite run by gate `sky-verify`)", u.id),
                            Strength::Asserted.min(gate_strength("sky-verify", &proofs)),
                        ));
                    } else {
                        new.push(Ev::new(
                            format!(
                                "{} (retained; built + run by gate `build-run` + the sweep)",
                                u.id
                            ),
                            Strength::Runs,
                        ));
                    }
                }
                _ => {}
            }
        }
        // Layer 1 is reference-based, not import-based: its cases are
        // generated, so "imports" is what the generator's templates emit.
        if let Some(u) = units.iter().find(|u| u.role == Role::Layer1) {
            if u.imports.contains(m) {
                new.push(Ev::new(
                    format!("{} (gate `corpus`)", u.id),
                    gate_strength("corpus", &proofs),
                ));
            }
        }
        surfaces.push(Surface {
            id: format!("stdlib.{m}"),
            category: "stdlib".into(),
            description: format!("the {m} public API"),
            today,
            new,
        });
    }

    // (b) CLI verbs
    let (verbs, undocumented, undispatched) = derive_cli_verbs(repo_root)?;
    let verify_cli_src =
        std::fs::read_to_string(repo_root.join("scripts/verify-cli.sh")).unwrap_or_default();
    // The verbs a flow test actually runs the `sky` binary with. Parsed from
    // the command builder's argument position (see `flow_invoked_verbs`), not
    // from any quoted token: a string such as `"verify"` handed to another
    // tool is not a test of `sky verify`.
    let mut flow_verbs: BTreeSet<Vec<String>> = BTreeSet::new();
    let verb_parents = cli_verb_parents(
        &std::fs::read_to_string(repo_root.join("rust/crates/sky/src/main.rs")).unwrap_or_default(),
    );
    {
        for rel in tracked.children("rust/crates/sky/tests") {
            if rel.ends_with("_flow.rs") {
                flow_verbs.extend(flow_invoked_verbs(
                    &std::fs::read_to_string(repo_root.join(rel)).unwrap_or_default(),
                ));
            }
        }
    }
    for verb in &verbs {
        let mut today: Vec<Ev> = Vec::new();
        let mut new: Vec<Ev> = Vec::new();
        if verify_cli_src.contains(&format!("sky {verb}")) {
            today.push(Ev::new(
                "scripts/verify-cli.sh (local-only: no workflow step invokes it)",
                Strength::Runs,
            ));
            new.push(Ev::new(
                "gate `verify-cli`",
                gate_strength("verify-cli", &proofs),
            ));
        }
        // A verb dispatched by another verb's handler (`sky config migrate`)
        // counts only when invoked under that parent.
        let invoked = match verb_parents.get(verb.as_str()) {
            Some(parent) => flow_verbs
                .iter()
                .any(|p| p.len() == 2 && p[0] == *parent && p[1] == *verb),
            None => flow_verbs.iter().any(|p| p[0] == *verb),
        };
        if invoked {
            new.push(Ev::new(
                "gate `cli-verbs` (rust/crates/sky/tests/*_flow.rs)",
                gate_strength("cli-verbs", &proofs),
            ));
        }
        surfaces.push(Surface {
            id: format!("cli.{verb}"),
            category: "cli".into(),
            description: format!("`sky {verb}`"),
            today,
            new,
        });
    }

    // (c) cross-cutting
    for cs in CROSS_CUTTING {
        let today: Vec<Ev> = cs
            .today
            .iter()
            .map(|(by, s)| Ev::new(*by, Strength::from_u8(*s)))
            .collect();
        surfaces.push(Surface {
            id: cs.id.into(),
            category: cs.category.into(),
            description: cs.description.into(),
            today,
            new: Vec::new(),
        });
    }

    // GATE_SURFACES contributes new-world evidence to ANY surface row it names
    // — stdlib, cli, or cross-cutting. One mechanism, so a gate cannot claim a
    // surface in one namespace and be invisible in another.
    let mut by_id: BTreeMap<String, usize> = BTreeMap::new();
    for (i, s) in surfaces.iter().enumerate() {
        by_id.insert(s.id.clone(), i);
    }
    for (gate, ids) in GATE_SURFACES {
        if !registered(gate) {
            continue;
        }
        let s = gate_strength(gate, &proofs);
        let note = if crate::harness::registry::block_for(gate).is_some() {
            " — BLOCKED, counts as UNCOVERED"
        } else {
            ""
        };
        for id in *ids {
            if let Some(i) = by_id.get(*id) {
                surfaces[*i]
                    .new
                    .push(Ev::new(format!("gate `{gate}`{note}"), s));
            }
        }
    }

    // Third source: what CI runs that the harness has not adopted. Matched
    // against the workflows, so a deleted CI step deletes its coverage claim.
    for (key, evidence, ids) in ci_invocations(repo_root)? {
        for id in ids {
            if let Some(i) = by_id.get(&id) {
                surfaces[*i].new.push(Ev::new(
                    format!("{evidence} (`{key}` is not harness-registered — no proven falsifier)"),
                    Strength::Asserted,
                ));
            }
        }
    }
    surfaces.sort_by(|a, b| a.id.cmp(&b.id));

    // ---- 5. sole ownership -------------------------------------------------
    // Ownership is asked of distinct PATHS, then reported with the unit ids
    // that share the path (member D and member E deliberately reuse a path).
    let ids_for_path = |key: &str| -> Vec<String> {
        units
            .iter()
            .filter(|u| u.path_key == key)
            .map(|u| u.id.clone())
            .collect()
    };

    let mut mods_examples_only: BTreeMap<String, Value> = BTreeMap::new();
    let mut mods_repo_wide: BTreeMap<String, Value> = BTreeMap::new();
    let mut lost_modules: BTreeMap<String, Value> = BTreeMap::new();
    for m in &surf.modules {
        let ex_owners: BTreeSet<String> = units
            .iter()
            .filter(|u| u.role == Role::Example && u.imports.contains(m))
            .map(|u| u.path_key.clone())
            .collect();
        if ex_owners.len() == 1 {
            let key = ex_owners.iter().next().unwrap().clone();
            mods_examples_only.insert(m.clone(), json!(key));
        }
        let all_owners: BTreeSet<String> = units
            .iter()
            .filter(|u| u.imports.contains(m))
            .map(|u| u.path_key.clone())
            .collect();
        if all_owners.len() == 1 {
            let key = all_owners.iter().next().unwrap().clone();
            mods_repo_wide.insert(
                m.clone(),
                json!({ "path": key, "units": ids_for_path(&key) }),
            );
            let is_example_only = units
                .iter()
                .filter(|u| u.path_key == key)
                .all(|u| u.role == Role::Example);
            if is_example_only && !layer2_paths.contains(&key) {
                lost_modules.insert(m.clone(), json!(key));
            }
        }
    }

    let mut section_owners: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for u in &units {
        for s in &u.toml_sections {
            section_owners
                .entry(s.clone())
                .or_default()
                .insert(u.path_key.clone());
        }
        for d in &u.db_drivers {
            section_owners
                .entry(format!("[database] driver = \"{d}\""))
                .or_default()
                .insert(u.path_key.clone());
        }
    }
    let mut sole_sections: BTreeMap<String, Value> = BTreeMap::new();
    let mut lost_sections: BTreeMap<String, Value> = BTreeMap::new();
    for (sec, owners) in &section_owners {
        if owners.len() != 1 {
            continue;
        }
        let key = owners.iter().next().unwrap().clone();
        sole_sections.insert(
            sec.clone(),
            json!({ "path": key, "units": ids_for_path(&key) }),
        );
        let is_example_only = units
            .iter()
            .filter(|u| u.path_key == key)
            .all(|u| u.role == Role::Example);
        if is_example_only && !layer2_paths.contains(&key) {
            lost_sections.insert(sec.clone(), json!(key));
        }
    }

    // ---- 6. uncovered ------------------------------------------------------
    let mut all_q: BTreeSet<(String, String)> = BTreeSet::new();
    let mut all_g: BTreeSet<(String, String)> = BTreeSet::new();
    for u in &units {
        all_q.extend(u.qualified.iter().cloned());
        all_g.extend(u.generous.iter().cloned());
    }
    let imported_anywhere: BTreeSet<String> = units
        .iter()
        .flat_map(|u| u.imports.iter().cloned())
        .collect();
    let imported_by_running: BTreeSet<String> = units
        .iter()
        .filter(|u| u.role != Role::SkySuite)
        .flat_map(|u| u.imports.iter().cloned())
        .collect();
    let unimported: Vec<String> = surf
        .modules
        .difference(&imported_anywhere)
        .cloned()
        .collect();
    let only_unrun: Vec<String> = imported_anywhere
        .difference(&imported_by_running)
        .cloned()
        .collect();

    let breakdown = |missing: &BTreeSet<(String, String)>| -> (Value, usize) {
        let mut per: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (m, n) in missing {
            per.entry(m.clone()).or_default().push(n.clone());
        }
        let obj: serde_json::Map<String, Value> = per
            .into_iter()
            .map(|(m, mut names)| {
                names.sort();
                (m, json!({ "count": names.len(), "symbols": names }))
            })
            .collect();
        (Value::Object(obj), missing.len())
    };
    let missing_q: BTreeSet<(String, String)> = surf.symbols.difference(&all_q).cloned().collect();
    let missing_g: BTreeSet<(String, String)> = surf.symbols.difference(&all_g).cloned().collect();
    let (bq, nq) = breakdown(&missing_q);
    let (bg, ng) = breakdown(&missing_g);

    let zero_new: Vec<String> = surfaces
        .iter()
        .filter(|s| s.new_max() == Strength::None)
        .map(|s| s.id.clone())
        .collect();

    // ---- 7. assemble -------------------------------------------------------
    let total = surfaces.len();
    let covered = surfaces
        .iter()
        .filter(|s| s.new_max() >= Strength::Asserted)
        .count();
    let weaker: Vec<String> = surfaces
        .iter()
        .filter(|s| s.verdict() == "weaker")
        .map(|s| s.id.clone())
        .collect();
    let stronger = surfaces
        .iter()
        .filter(|s| s.verdict() == "stronger")
        .count();
    let equal = surfaces.iter().filter(|s| s.verdict() == "equal").count();

    let mut by_role: BTreeMap<String, usize> = BTreeMap::new();
    for u in &units {
        *by_role.entry(u.role.label().to_string()).or_default() += 1;
    }

    let pct = |n: usize, d: usize| -> f64 {
        if d == 0 {
            0.0
        } else {
            (n as f64) * 100.0 / (d as f64)
        }
    };

    let gates_json: Value = Value::Object(
        GATES
            .iter()
            .filter(|g| g.tier != Tier::SelfTest)
            .map(|g| {
                let ids: Vec<&str> = GATE_SURFACES
                    .iter()
                    .find(|(n, _)| *n == surface_owner(g.name))
                    .map(|(_, ids)| ids.to_vec())
                    .unwrap_or_default();
                (
                    g.name.to_string(),
                    json!({
                        "tier": g.tier.label(),
                        "expected_assertions": g.expected,
                        "summary": g.summary,
                        // Both halves, because the pair is the evidence. A bare
                        // boolean is what let a proof outlive the mutation it
                        // was taken against; naming the credited mutation puts
                        // the claim and its subject in the same record.
                        "falsifier_proven": proofs
                            .get(g.name)
                            .is_some_and(|p| p.proven && registry_declares_mutation(g.name, &p.mutation)),
                        // A gate proven under several mutations is proven under
                        // ALL of them (the harness records the conjunction), so
                        // the ledger names the first one the REGISTRY declares.
                        // The proof record's own `mutation` field depended on
                        // run order, and a falsifier run earlier in the same CI
                        // job flipped it, making `--check` report a stale ledger
                        // for a tree that had not changed. A failed proof keeps
                        // the mutation it failed on: that is the evidence.
                        "falsifier_mutation": proofs
                            .get(g.name)
                            .map(|p| ledger_mutation(g.name, p))
                            .unwrap_or_default(),
                        "surfaces": ids,
                    }),
                )
            })
            .collect(),
    );

    let units_json: Value = Value::Array(
        units
            .iter()
            .map(|u| {
                json!({
                    "id": u.id,
                    "role": u.role.label(),
                    "path": u.path_key,
                    "gate": u.gate,
                    "sky_files": u.files,
                    "modules_imported": u.imports.len(),
                    "refs_qualified": u.qualified.len(),
                    "refs_generous": u.generous.len(),
                    "sky_toml_sections": u.toml_sections.iter().cloned().collect::<Vec<_>>(),
                    "db_drivers": u.db_drivers.iter().cloned().collect::<Vec<_>>(),
                })
            })
            .collect(),
    );

    // Counted over distinct PATHS, not units: `apps/ledger` backs two member
    // rows, and counting rows would report its `[database]` twice — inflating
    // the config totals with one directory pretending to be two projects.
    let mut config_sections: BTreeMap<String, usize> = BTreeMap::new();
    let mut config_drivers: BTreeMap<String, usize> = BTreeMap::new();
    let mut counted: BTreeSet<&String> = BTreeSet::new();
    let mut paths_with_toml = 0usize;
    for u in &units {
        if !counted.insert(&u.path_key) {
            continue;
        }
        if !u.toml_sections.is_empty() {
            paths_with_toml += 1;
        }
        for s in &u.toml_sections {
            *config_sections.entry(s.clone()).or_default() += 1;
        }
        for d in &u.db_drivers {
            *config_drivers.entry(d.clone()).or_default() += 1;
        }
    }

    let doc = json!({
        "_README": "GENERATED by `xtask coverage-ledger` — do not hand-edit. Every number here \
                    was measured from the tree at generation time; nothing is typed by a person. \
                    A DECREASE in summary.surfaces_covered, a DECREASE in any surface's cover_new, \
                    or a `weaker` verdict without a [[weakening]] stanza in \
                    docs/coverage/removals.toml fails `xtask coverage-ledger --check`. \
                    See docs/ci-test-architecture-v2.md §9.2.",
        "_source": {
            "stdlib": "api/symbols.json via project::render_doc_site_export (the `sky doc --export` \
                       code path); cross-checked against docs/coverage/denominators.json",
            "cli_verbs": "the dispatch table in rust/crates/sky/src/main.rs (Some(\"<verb>\") => cmd_...), \
                          cross-checked against the `### `sky <verb>`` headings in docs/tooling/cli.md",
            "layer2": "the [[member]] blocks of apps/manifest.toml (the membership authority)",
            "layer1": "modules named by `import <Module>` inside the string literals of \
                       rust/crates/xtask/src/corpus/*.rs",
            "gates": "crate::harness::registry::GATES + docs/coverage/falsifier-proofs.json",
            "references": "TEXTUAL. `qualified` (STRICT) requires a literal <Alias|Module>.<symbol> \
                           token; `generous` additionally credits bare <symbol> in a file that \
                           imports <module> and exposes it. Every uncovered claim uses STRICT, \
                           because over-counting references understates uncovered surface and \
                           understating uncovered surface is the forbidden direction."
        },
        "strength_classes": {
            "0": "None — nothing covers it",
            "1": "Builds — something compiles it, nothing runs it",
            "2": "Runs — something builds AND runs it; verdict = exit status only",
            "3": "Asserted — explicit counted assertions",
            "4": "Falsified — assertions in a REGISTERED gate whose falsifying mutation is \
                  recorded PROVEN in docs/coverage/falsifier-proofs.json"
        },
        "summary": {
            "surfaces_total": total,
            "surfaces_covered": covered,
            "surfaces_covered_pct": (pct(covered, total) * 10.0).round() / 10.0,
            "surfaces_stronger": stronger,
            "surfaces_equal": equal,
            "surfaces_weaker": weaker.len(),
            "units_total": units.len(),
            "units_by_role": by_role,
            "stdlib_modules": surf.modules.len(),
            "stdlib_entries": surf.symbols.len()
        },
        "surfaces": Value::Array(surfaces.iter().map(|s| s.to_json()).collect()),
        "surfaces_weaker": weaker,
        "units": units_json,
        "gates": gates_json,
        "cli": {
            "_source": "rust/crates/sky/src/main.rs dispatch table (primary); \
                        docs/tooling/cli.md headings (cross-check)",
            "verbs": verbs,
            "dispatched_but_undocumented": undocumented,
            "documented_but_not_dispatched": undispatched
        },
        "config": {
            "_note": "counted over distinct paths: apps/ledger backs two member rows and must \
                      not have its sections counted twice.",
            "paths_with_sky_toml": paths_with_toml,
            "sections": config_sections,
            "database_drivers": config_drivers
        },
        "sole_ownership": {
            "_note": "ownership is computed over distinct PATHS, because apps/manifest.toml \
                      deliberately backs two members with apps/ledger and backs member D with \
                      examples/13-skyshop. Counting member rows would make a shared path look \
                      like two independent owners and hide the sole ownership.",
            "stdlib_modules_examples_only": mods_examples_only,
            "stdlib_modules_repo_wide": mods_repo_wide,
            "config_sections": sole_sections,
            "lost_if_examples_retired": {
                "_note": "sole owner is an examples/* path that is NOT a Layer 2 member path — \
                          exactly what retiring examples/ would remove.",
                "stdlib_modules": lost_modules,
                "config_sections": lost_sections
            }
        },
        "uncovered": {
            "modules_imported_by_nothing": {
                "count": unimported.len(),
                "pct_of_denominator": (pct(unimported.len(), den_modules) * 10.0).round() / 10.0,
                "modules": unimported
            },
            "modules_imported_only_by_root_test_suites": {
                "_note": "imported ONLY by the root tests/<Sub> suites — the ones no runner \
                          executed before this overhaul. They are gated now (`sky-suites`), \
                          but their sole owner is still a suite, not an application: nothing \
                          builds or runs these modules in a real program.",
                "count": only_unrun.len(),
                "modules": only_unrun
            },
            "symbols_unreferenced_strict": {
                "count": nq,
                "pct_of_denominator": (pct(nq, den_entries) * 10.0).round() / 10.0,
                "by_module": bq
            },
            "symbols_unreferenced_generous": {
                "count": ng,
                "pct_of_denominator": (pct(ng, den_entries) * 10.0).round() / 10.0,
                "by_module": bg
            },
            "surfaces_with_zero_new_cover": {
                "count": zero_new.len(),
                "surfaces": zero_new
            }
        }
    });

    Ok(Ledger { surfaces, doc })
}

fn enumerate_units(
    repo_root: &Path,
    tracked: &TrackedSources,
    surf: &Surfaces,
) -> Result<Vec<Unit>, String> {
    let mut units: Vec<Unit> = Vec::new();
    // A unit's `sky.toml`, only when git tracks it.
    let tracked_toml = |dir: &str| -> Option<PathBuf> {
        let rel = format!("{}/sky.toml", dir.trim_end_matches('/'));
        tracked.has(&rel).then(|| repo_root.join(rel))
    };

    let build = |id: String,
                 role: Role,
                 path_key: String,
                 gate: Option<String>,
                 files: Vec<PathBuf>,
                 toml: Option<PathBuf>,
                 has_assertions: bool|
     -> Unit {
        let mut imports = BTreeSet::new();
        let mut qualified = BTreeSet::new();
        let mut generous = BTreeSet::new();
        for f in &files {
            let Ok(src) = std::fs::read_to_string(f) else {
                continue;
            };
            let clean = strip_noise(&src);
            for m in parse_imports(&clean).modules {
                if surf.modules.contains(&m) {
                    imports.insert(m);
                }
            }
            refs_of_file(&src, surf, &mut qualified, &mut generous);
        }
        let (toml_sections, db_drivers) = match &toml {
            Some(p) if p.is_file() => read_sky_toml(p),
            _ => (BTreeSet::new(), BTreeSet::new()),
        };
        Unit {
            id,
            role,
            path_key,
            gate,
            files: files.len(),
            imports,
            qualified,
            generous,
            toml_sections,
            db_drivers,
            has_assertions,
        }
    };

    // --- Example ------------------------------------------------------------
    // An example is a tracked `examples/<name>/` that carries a tracked
    // `sky.toml` or tracked sources under `src/`.
    for name in tracked.subdirs("examples") {
        // USER RULE (anzellai/sky#299): examples/76-ai-shell-command is excluded
        // from CI in general; skip every `crate::ci_excluded` example by name.
        if crate::ci_excluded::is_ci_excluded(&name) {
            continue;
        }
        let rel = format!("examples/{name}");
        if !(tracked.has(&format!("{rel}/sky.toml")) || tracked.has_under(&format!("{rel}/src"))) {
            continue;
        }
        let files = tracked.sky_files(repo_root, &rel);
        let has_assertions = tracked
            .sky_files(repo_root, &format!("{rel}/tests"))
            .iter()
            .any(|p| {
                let src = std::fs::read_to_string(p).unwrap_or_default();
                ASSERTION_FNS
                    .iter()
                    .any(|f| src.contains(&format!("Test.{f}")))
            });
        units.push(build(
            rel.clone(),
            Role::Example,
            rel.clone(),
            None,
            files,
            tracked_toml(&rel),
            has_assertions,
        ));
    }

    // --- Layer 2 ------------------------------------------------------------
    let members = parse_members(&repo_root.join("apps/manifest.toml"))?;
    let mut named_flows: BTreeSet<String> = BTreeSet::new();
    for m in &members {
        let (Some(name), Some(path)) = (m.get("name"), m.get("path")) else {
            return Err(format!(
                "apps/manifest.toml has a [[member]] without name/path: {m:?}"
            ));
        };
        let rel = path.trim_end_matches('/');
        // A `flow-tests` member is credited only with the fixtures its gate's
        // flow test files actually load (`flows = "a_flow,b_flow"`), never
        // with every `.sky` under the directory: `cli-verbs` runs only
        // `cli_verb_flow`, and crediting it with `fixtures/nav-cmds` (loaded
        // by `spa_split_flow`) made Std.Nav read as Falsified (G-2).
        let files = if m.get("kind").map(String::as_str) == Some("flow-tests") {
            let flows: Vec<String> = m
                .get("flows")
                .map(|f| {
                    f.split(',')
                        .map(|x| x.trim().to_string())
                        .filter(|x| !x.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            if flows.is_empty() {
                return Err(format!(
                    "apps/manifest.toml member `{name}` is `kind = \"flow-tests\"` but names \
                     no `flows`: say which flow test files its gate runs"
                ));
            }
            named_flows.extend(flows.iter().cloned());
            flow_fixture_files(repo_root, &tracked, rel, &flows)?
        } else {
            tracked.sky_files(repo_root, rel)
        };
        units.push(build(
            format!("apps:{name}"),
            Role::Layer2,
            path.clone(),
            m.get("gate").cloned(),
            files,
            tracked_toml(rel),
            true,
        ));
    }

    // --- Flow tests ----------------------------------------------------------
    // Every other `rust/crates/sky/tests/*_flow.rs`, with the fixtures it
    // loads, credited as what it is: counted assertions run by the release
    // jobs (G-2).
    let flow_dir = "rust/crates/sky/tests";
    let mut flow_names: Vec<String> = tracked
        .children(flow_dir)
        .filter(|f| f.ends_with("_flow.rs"))
        .filter_map(|f| {
            Path::new(f)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
        })
        .filter(|n| !named_flows.contains(n))
        .collect();
    flow_names.sort();
    // The browser e2e scripts build fixtures too (`build_target
    // console-analytics web`); every one runs in a release gating job
    // (`e2e_scripts_are_gated.rs`). Credited the same way.
    let mut e2e: Vec<String> = tracked
        .children("scripts")
        .filter(|f| f.ends_with("-e2e.sh"))
        .cloned()
        .collect();
    e2e.sort();
    for script in e2e {
        let text = std::fs::read_to_string(repo_root.join(&script))
            .map_err(|e| format!("cannot read {script}: {e}"))?;
        let files = fixtures_named_in(repo_root, &tracked, flow_dir, &text);
        if files.is_empty() {
            continue;
        }
        units.push(build(
            format!("e2e:{script}"),
            Role::FlowTest,
            script.clone(),
            None,
            files,
            None,
            true,
        ));
    }
    for flow in flow_names {
        let files = flow_fixture_files(repo_root, &tracked, flow_dir, std::slice::from_ref(&flow))?;
        if files.is_empty() {
            continue;
        }
        units.push(build(
            format!("flow:{flow}"),
            Role::FlowTest,
            format!("{flow_dir}/{flow}.rs"),
            None,
            files,
            None,
            true,
        ));
    }

    // --- Conformance --------------------------------------------------------
    units.push(build(
        "tests/conformance".into(),
        Role::Conformance,
        "tests/conformance".into(),
        Some("conformance".into()),
        tracked.sky_files(repo_root, "tests/conformance"),
        tracked_toml("tests/conformance"),
        true,
    ));

    // --- SkySuite -----------------------------------------------------------
    for name in tracked.subdirs("tests") {
        if name == "conformance" {
            continue;
        }
        let mut files = tracked.sky_files(repo_root, &format!("tests/{name}"));
        files.retain(|p| {
            p.file_name()
                .and_then(|f| f.to_str())
                .map(|f| f.ends_with("Test.sky"))
                .unwrap_or(false)
        });
        if files.is_empty() {
            continue;
        }
        units.push(build(
            format!("tests/{name}"),
            Role::SkySuite,
            format!("tests/{name}"),
            // The gate that runs these in the new world. Naming it here rather
            // than asserting it exists means the ledger reports the truth in
            // both directions: registered => the suites are gated; absent =>
            // the row reads "gate `sky-suites` is NOT in the registry" at
            // strength 0, which is what unrun assertions are worth.
            Some("sky-suites".into()),
            files,
            None,
            true,
        ));
    }

    // --- Layer 1 ------------------------------------------------------------
    let rs: Vec<PathBuf> = tracked
        .children("rust/crates/xtask/src/corpus")
        .filter(|f| f.ends_with(".rs"))
        .map(|f| repo_root.join(f))
        .collect();
    let mut emitted = String::new();
    for p in &rs {
        emitted.push_str(&rust_string_literals(
            &std::fs::read_to_string(p).unwrap_or_default(),
        ));
        emitted.push('\n');
    }
    let mut imports = BTreeSet::new();
    for m in parse_imports(&emitted).modules {
        if surf.modules.contains(&m) {
            imports.insert(m);
        }
    }
    let mut qualified = BTreeSet::new();
    let mut generous = BTreeSet::new();
    refs_of_file(&emitted, surf, &mut qualified, &mut generous);
    units.push(Unit {
        id: "corpus:layer1".into(),
        role: Role::Layer1,
        path_key: "corpus:layer1".into(),
        gate: Some("corpus".into()),
        files: rs.len(),
        imports,
        qualified,
        generous,
        toml_sections: BTreeSet::new(),
        db_drivers: BTreeSet::new(),
        has_assertions: true,
    });

    Ok(units)
}

/// The tracked `.sky` files of every `<dir>/fixtures/<name>/` that one of
/// `flows` (`<dir>/<flow>.rs`) names, as `"<name>"` or `fixtures/<name>`.
fn flow_fixture_files(
    repo_root: &Path,
    tracked: &TrackedSources,
    dir: &str,
    flows: &[String],
) -> Result<Vec<PathBuf>, String> {
    let mut text = String::new();
    for flow in flows {
        let p = repo_root.join(dir).join(format!("{flow}.rs"));
        text.push_str(
            &std::fs::read_to_string(&p)
                .map_err(|e| format!("cannot read the flow test {}: {e}", p.display()))?,
        );
    }
    Ok(fixtures_named_in(repo_root, tracked, dir, &text))
}

/// The tracked `.sky` files of every `<dir>/fixtures/<name>/` that `text`
/// names as a whole word (`"<name>"`, `fixtures/<name>`, `build_target <name>`).
fn fixtures_named_in(
    repo_root: &Path,
    tracked: &TrackedSources,
    dir: &str,
    text: &str,
) -> Vec<PathBuf> {
    let fixtures = format!("{dir}/fixtures");
    let is_edge = |c: Option<char>| {
        c.is_none_or(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '/' | '(' | ')' | ','))
    };
    let mut out = Vec::new();
    for name in tracked.subdirs(&fixtures) {
        let named = text.match_indices(name.as_str()).any(|(i, _)| {
            is_edge(text[..i].chars().next_back()) && is_edge(text[i + name.len()..].chars().next())
        });
        if named {
            out.extend(tracked.sky_files(repo_root, &format!("{fixtures}/{name}")));
        }
    }
    out
}

// -------------------------------------------------------------------- ratchet

/// The `[[weakening]]` stanzas of `docs/coverage/removals.toml`, keyed by
/// surface id. All four fields are REQUIRED; a stanza missing any of them is a
/// hard error, for the same reason the `[[removal]]` parser rejects one — an
/// empty stanza would buy an unaccounted weakening.
fn parse_weakenings(path: &Path) -> Result<BTreeSet<String>, String> {
    let Ok(src) = std::fs::read_to_string(path) else {
        return Ok(BTreeSet::new());
    };
    let required = ["surface", "reason", "owner", "commit"];
    let mut out = BTreeSet::new();
    let mut problems: Vec<String> = Vec::new();
    let mut idx = 0usize;
    let mut open = false;
    let mut fields: BTreeMap<String, String> = BTreeMap::new();

    let close = |idx: usize,
                 fields: &BTreeMap<String, String>,
                 out: &mut BTreeSet<String>,
                 problems: &mut Vec<String>| {
        for r in required {
            if fields.get(r).map(|v| v.trim().is_empty()).unwrap_or(true) {
                problems.push(format!("[[weakening]] #{idx} is missing `{r}`"));
            }
        }
        if let Some(s) = fields.get("surface") {
            if !s.trim().is_empty() {
                out.insert(s.trim().to_string());
            }
        }
    };

    for line in src.lines() {
        let t = line.trim();
        if t.starts_with('#') || t.is_empty() {
            continue;
        }
        if t.starts_with("[[weakening]]") {
            if open {
                close(idx, &fields, &mut out, &mut problems);
            }
            idx += 1;
            open = true;
            fields.clear();
            continue;
        }
        if t.starts_with('[') {
            if open {
                close(idx, &fields, &mut out, &mut problems);
            }
            open = false;
            fields.clear();
            continue;
        }
        if open {
            if let Some((k, v)) = t.split_once('=') {
                fields.insert(k.trim().to_string(), v.trim().trim_matches('"').to_string());
            }
        }
    }
    if open {
        close(idx, &fields, &mut out, &mut problems);
    }
    if problems.is_empty() {
        Ok(out)
    } else {
        Err(problems.join("\n"))
    }
}

fn baseline_surface_strengths(base: &Value) -> BTreeMap<String, u8> {
    let mut out = BTreeMap::new();
    if let Some(rows) = base["surfaces"].as_array() {
        for r in rows {
            if let Some(id) = r["id"].as_str() {
                out.insert(
                    id.to_string(),
                    r["cover_new"]["strength"].as_u64().unwrap_or(0) as u8,
                );
            }
        }
    }
    out
}

/// The weaker surfaces already recorded in the checked-in ledger.
///
/// `None` means there is no checked-in ledger at all — the bootstrap run. See
/// [`ratchet`] for why that one case is treated differently from every later
/// one.
/// Front-door surfaces we deliberately stop covering directly, so their
/// `cover_new` is ALLOWED to fall (or the surface to leave the tally entirely):
/// holding a front door we steer users away from to a NON-decreasing coverage
/// ratchet is self-contradictory — the deprecation IS the decision to cover it
/// less directly.
///
/// Two kinds live here:
/// * The per-shape app front doors that `Std.App` deprecates and composes
///   (`stdlib.Std.Live` / `Tui` / `Cli` / `Webview` / `Spa`), as in-repo
///   consumers migrate onto `Std.App`. Mirrors
///   `project::doc::is_deprecated_front_door`. (`Std.Live.Console` /
///   `Std.Live.Head` are sub-modules, not the front door, and stay ratcheted.)
/// * `cli.spa-diff-fuzz` — the standalone differential-split-fuzzer verb,
///   RETIRED into `sky fuzz --target web:app` (one fuzz command, target-driven).
///   The verb front door is gone; the CAPABILITY it fronted is unchanged and
///   still proven by the registered T2 `spa-diff-fuzz` gate (which calls
///   `project::spa_split::generate_diff_fuzz` directly, not the CLI), so this is
///   a front-door retirement, not a coverage loss.
fn is_deprecated_front_door_surface(id: &str) -> bool {
    matches!(
        id,
        "stdlib.Std.Live"
            | "stdlib.Std.Tui"
            | "stdlib.Std.Cli"
            | "stdlib.Std.Webview"
            | "stdlib.Std.Spa"
            | "cli.spa-diff-fuzz"
    )
}

fn baseline_weaker(base: Option<&Value>) -> Option<BTreeSet<String>> {
    let base = base?;
    Some(
        base["surfaces_weaker"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
    )
}

/// THE RATCHET. Returns every violation, not the first — a report that stops
/// at the first failure makes the next run look like new damage.
///
/// # The one deliberate asymmetry, and why it is not a loophole
///
/// A `weaker` surface needs a `[[weakening]]` stanza — EXCEPT when it is
/// already recorded as weaker in the checked-in ledger. Two facts force that
/// carve-out, and neither is a softening:
///
/// 1. **The bootstrap is not signable.** A stanza's `commit` field names "the
///    commit that weakened it". On the run that first creates the ledger there
///    is no such commit: the migration's opening coverage debt was not caused
///    by anyone, it was *discovered*. Demanding thirteen signatures for a state
///    nobody created would be answered by thirteen fabricated signatures, which
///    is strictly worse than an honest, visible debt list.
/// 2. **The debt cannot hide.** The grandfathered set lives in
///    `surfaces_weaker` inside the generated file, is reprinted by every run,
///    and is rendered into `ledger.md`. And it cannot be edited into existence:
///    hand-adding an id to `surfaces_weaker` makes the checked-in file differ
///    from the recomputation, which `--check` reports as STALE.
///
/// What is NOT carved out is laundering. A weakening that is new relative to
/// the checked-in ledger fails in BOTH modes — the write path refuses to record
/// it — so "just re-run the generator" is not a way to accept a weakening
/// without writing a stanza.
/// A `[[weakening]]` stanza only authorises a surface that is ACTUALLY weaker.
///
/// HOLE 2. `parse_weakenings` validated field PRESENCE and nothing else, so a
/// stanza for `surface.that.never.existed` — or one whose surface used to be
/// weaker and has since had its coverage RESTORED — passed `--check` and, left
/// in place, silently licensed re-weakening that surface for ever. The docs
/// already require the surface "match a row in the generated ledger"; this
/// enforces it, plus the stronger condition the intent demands: the row's
/// verdict must be `weaker`. A stanza that is absent from the ledger, or whose
/// surface is now `equal`/`stronger`, is stale and must be removed.
fn stale_weakening_violations(surfaces: &[Surface], weakenings: &BTreeSet<String>) -> Vec<String> {
    let by_id: BTreeMap<&str, &Surface> = surfaces.iter().map(|s| (s.id.as_str(), s)).collect();
    let mut stale: Vec<String> = Vec::new();
    for w in weakenings {
        match by_id.get(w.as_str()) {
            None => stale.push(format!("  {w} : names no surface in the generated ledger")),
            Some(s) if s.verdict() != "weaker" => stale.push(format!(
                "  {w} : verdict is `{}`, not `weaker` (cover_today={} -> cover_new={}) — \
                 the surface is at or above full strength, so the stanza protects nothing",
                s.verdict(),
                s.today_max().label(),
                s.new_max().label()
            )),
            Some(_) => {}
        }
    }
    if stale.is_empty() {
        return Vec::new();
    }
    vec![format!(
        "STALE WEAKENING — {} [[weakening]] stanza(s) in docs/coverage/removals.toml no \
         longer describe a weaker surface:\n{}\n\
         A weakening authorises a surface to be covered LESS; a stanza whose surface is \
         absent or at full strength authorises nothing, and leaving it in place licenses \
         re-weakening that surface silently after its coverage was restored. Delete the \
         stanza, or (if the surface really did get weaker) let the recomputed verdict say so.",
        stale.len(),
        stale.join("\n")
    )]
}

#[cfg(test)]
fn ratchet(led: &Ledger, base: Option<&Value>, weakenings: &BTreeSet<String>) -> Vec<String> {
    ratchet_with_corrections(led, base, weakenings, &BTreeMap::new())
}

/// The `[[correction]]` stanzas of `docs/coverage/removals.toml`: surface id
/// -> the strength it is corrected to. A correction records that the ledger
/// credited a surface with evidence it never had (a gate that does not run its
/// code) and names the true strength. Unlike `[[weakening]]` (coverage that
/// was REMOVED), nothing was removed: the number was false. Each stanza needs
/// `surface`, `strength` (a class label), `reason`, `owner`, `commit`.
fn parse_corrections(path: &Path) -> Result<BTreeMap<String, u8>, String> {
    let Ok(src) = std::fs::read_to_string(path) else {
        return Ok(BTreeMap::new());
    };
    let mut out = BTreeMap::new();
    let mut problems = Vec::new();
    let mut stanzas: Vec<BTreeMap<String, String>> = Vec::new();
    let mut open: Option<BTreeMap<String, String>> = None;
    for line in src.lines() {
        let t = line.trim();
        if t.starts_with('#') || t.is_empty() {
            continue;
        }
        if t.starts_with('[') {
            if let Some(f) = open.take() {
                stanzas.push(f);
            }
            if t.starts_with("[[correction]]") {
                open = Some(BTreeMap::new());
            }
            continue;
        }
        if let (Some(f), Some((k, v))) = (open.as_mut(), t.split_once('=')) {
            f.insert(k.trim().to_string(), v.trim().trim_matches('"').to_string());
        }
    }
    if let Some(f) = open.take() {
        stanzas.push(f);
    }
    for (i, f) in stanzas.iter().enumerate() {
        for r in ["surface", "strength", "reason", "owner", "commit"] {
            if f.get(r).map(|v| v.trim().is_empty()).unwrap_or(true) {
                problems.push(format!("[[correction]] #{} is missing `{r}`", i + 1));
            }
        }
        let strength = f.get("strength").map(|v| v.trim()).unwrap_or("");
        let level = (0u8..=4).find(|n| Strength::from_u8(*n).label() == strength);
        match (f.get("surface"), level) {
            (Some(s), Some(l)) => {
                out.insert(s.trim().to_string(), l);
            }
            (_, None) if !strength.is_empty() => problems.push(format!(
                "[[correction]] #{}: `strength = \"{strength}\"` is not a class label \
                 (None, Builds, Runs, Asserted, Falsified)",
                i + 1
            )),
            _ => {}
        }
    }
    if problems.is_empty() {
        Ok(out)
    } else {
        Err(problems.join("\n"))
    }
}

/// [`ratchet`], where a surface named by a `[[correction]]` may stand below
/// the checked-in ledger at exactly the corrected strength. A correction whose
/// surface is gone, or whose strength is no longer the recomputed one, is
/// stale and fails: it may not license a later, real fall.
fn ratchet_with_corrections(
    led: &Ledger,
    base: Option<&Value>,
    weakenings: &BTreeSet<String>,
    corrections: &BTreeMap<String, u8>,
) -> Vec<String> {
    let mut fails: Vec<String> = Vec::new();
    let mut stale: Vec<String> = Vec::new();
    for (id, to) in corrections {
        match led.surfaces.iter().find(|s| &s.id == id) {
            None => stale.push(format!("  {id} : names no surface in the generated ledger")),
            Some(s) if s.new_max() as u8 != *to => stale.push(format!(
                "  {id} : corrected to {}, but the recomputed cover_new is {}",
                Strength::from_u8(*to).label(),
                s.new_max().label()
            )),
            Some(_) => {}
        }
    }
    if !stale.is_empty() {
        fails.push(format!(
            "STALE CORRECTION — [[correction]] stanza(s) in docs/coverage/removals.toml no \
             longer describe the ledger:\n{}\nUpdate or delete them.",
            stale.join("\n")
        ));
    }
    let grandfathered = baseline_weaker(base);

    // STALE WEAKENING (HOLE 2). A `[[weakening]]` only authorises a surface that
    // is ACTUALLY weaker; a stanza naming a non-existent or full-strength surface
    // is stale. See [`stale_weakening_violations`].
    fails.extend(stale_weakening_violations(&led.surfaces, weakenings));

    let unaccounted: Vec<&Surface> = led
        .surfaces
        .iter()
        .filter(|s| s.verdict() == "weaker" && !weakenings.contains(&s.id))
        .filter(|s| match &grandfathered {
            // Bootstrap: no checked-in ledger exists, so nothing is "new".
            None => false,
            Some(prev) => !prev.contains(&s.id),
        })
        .collect();
    if !unaccounted.is_empty() {
        let listed: Vec<String> = unaccounted
            .iter()
            .map(|s| {
                format!(
                    "  {} : cover_today={} -> cover_new={}",
                    s.id,
                    s.today_max().label(),
                    s.new_max().label()
                )
            })
            .collect();
        fails.push(format!(
            "UNACCOUNTED WEAKENING — {} surface(s) became weaker than the checked-in ledger \
             records, with no [[weakening]] stanza in docs/coverage/removals.toml:\n{}\n\
             Each needs a stanza with surface / reason / owner / commit, or the coverage \
             restored. A weakening that lands silently is a coverage removal nobody signed.",
            unaccounted.len(),
            listed.join("\n")
        ));
    }

    let Some(base) = base else {
        return fails;
    };

    let before = baseline_surface_strengths(base);

    let covered_now = led.doc["summary"]["surfaces_covered"].as_u64().unwrap_or(0);
    let covered_before = base["summary"]["surfaces_covered"].as_u64().unwrap_or(0);
    // A deprecated front door that falls below `Asserted` (its last direct
    // consumer migrated to Std.App) is allowed to leave the covered tally — the
    // deprecation IS the decision to cover it less. Discount that many from the
    // fall so the summary ratchet matches the per-surface exemption below.
    let asserted = Strength::Asserted as u64;
    let deprecated_uncovered = before
        .iter()
        .filter(|(id, was)| {
            **was as u64 >= asserted
                && is_deprecated_front_door_surface(id)
                && led
                    .surfaces
                    .iter()
                    .find(|s| &s.id == *id)
                    .map_or(true, |s| (s.new_max() as u64) < asserted)
        })
        .count() as u64;
    if covered_now + deprecated_uncovered < covered_before {
        fails.push(format!(
            "COVERED SURFACES FELL — summary.surfaces_covered {covered_before} -> {covered_now} \
             (after discounting {deprecated_uncovered} deprecated front door(s)). Surfaces at \
             strength >= Asserted may only grow; a fall means the new corpus stopped asserting \
             something it used to assert."
        ));
    }

    let mut dropped: Vec<String> = Vec::new();
    for s in &led.surfaces {
        let now = s.new_max() as u8;
        if let Some(was) = before.get(&s.id) {
            if now < *was
                && !is_deprecated_front_door_surface(&s.id)
                && corrections.get(&s.id) != Some(&now)
            {
                dropped.push(format!(
                    "  {} : cover_new {} -> {}",
                    s.id,
                    Strength::from_u8(*was).label(),
                    Strength::from_u8(now).label()
                ));
            }
        }
    }
    for (id, was) in &before {
        if !led.surfaces.iter().any(|s| &s.id == id) && !is_deprecated_front_door_surface(id) {
            dropped.push(format!(
                "  {id} : cover_new {} -> (surface disappeared)",
                Strength::from_u8(*was).label()
            ));
        }
    }
    if !dropped.is_empty() {
        fails.push(format!(
            "COVER_NEW REGRESSED — {} surface(s) lost strength versus the checked-in ledger:\n{}",
            dropped.len(),
            dropped.join("\n")
        ));
    }
    fails
}

// --------------------------------------------------------------------- report

fn print_report(led: &Ledger) {
    let d = &led.doc;
    let g = |p: &[&str]| -> i64 {
        let mut cur = d;
        for k in p {
            cur = &cur[*k];
        }
        cur.as_i64().unwrap_or(-1)
    };
    println!("xtask coverage-ledger — docs/ci-test-architecture-v2.md §9.2");
    println!("============================================================");
    println!("\nSURFACES");
    println!(
        "  total ............................... {}",
        g(&["summary", "surfaces_total"])
    );
    println!(
        "  covered by the new corpus (>= Asserted)  {}  ({:.1}%)",
        g(&["summary", "surfaces_covered"]),
        d["summary"]["surfaces_covered_pct"].as_f64().unwrap_or(0.0)
    );
    println!(
        "  stronger / equal / weaker ........... {} / {} / {}",
        g(&["summary", "surfaces_stronger"]),
        g(&["summary", "surfaces_equal"]),
        g(&["summary", "surfaces_weaker"])
    );

    let mut by_cat: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    for s in &led.surfaces {
        let e = by_cat.entry(s.category.as_str()).or_default();
        e.0 += 1;
        if s.new_max() >= Strength::Asserted {
            e.1 += 1;
        }
    }
    println!("\n  by category (covered / total)");
    for (cat, (t, c)) in &by_cat {
        println!("    {cat:<16} {c:>4} / {t}");
    }

    // Reprinted on EVERY run, not only when it changes: the weaker set is the
    // migration's open coverage debt, and a debt that is only mentioned once —
    // on the run that discovered it — is a debt nobody pays.
    let weak: Vec<&Surface> = led
        .surfaces
        .iter()
        .filter(|s| s.verdict() == "weaker")
        .collect();
    if !weak.is_empty() {
        println!(
            "\nOPEN WEAKENING DEBT — {} surface(s) the new corpus covers MORE WEAKLY than the old \
             one.\n  Each needs either a registered gate that restores the strength, or a \
             [[weakening]]\n  stanza in docs/coverage/removals.toml (surface / reason / owner / \
             commit).",
            weak.len()
        );
        for s in &weak {
            println!(
                "    {:<40} {} -> {}",
                s.id,
                s.today_max().label(),
                s.new_max().label()
            );
        }
    }

    println!("\nUNITS  (consumers of the surface)");
    if let Some(map) = d["summary"]["units_by_role"].as_object() {
        for (role, n) in map {
            println!("  {role:<14} {}", n.as_i64().unwrap_or(0));
        }
    }

    println!("\nSOLE OWNERSHIP  (generated; §9.2 requires it be mechanical)");
    let count = |p: &[&str]| -> usize {
        let mut cur = d;
        for k in p {
            cur = &cur[*k];
        }
        cur.as_object().map(|o| o.len()).unwrap_or(0)
    };
    println!(
        "  stdlib modules owned by exactly ONE example .......... {}",
        count(&["sole_ownership", "stdlib_modules_examples_only"])
    );
    println!(
        "  stdlib modules owned by exactly ONE unit (any role) .. {}",
        count(&["sole_ownership", "stdlib_modules_repo_wide"])
    );
    println!(
        "  sky.toml sections owned by exactly ONE unit .......... {}",
        count(&["sole_ownership", "config_sections"])
    );
    println!(
        "  LOST IF examples/ RETIRED — modules {} · config sections {}",
        count(&[
            "sole_ownership",
            "lost_if_examples_retired",
            "stdlib_modules"
        ]),
        count(&[
            "sole_ownership",
            "lost_if_examples_retired",
            "config_sections"
        ])
    );

    println!("\nUNCOVERED  (denominators from docs/coverage/denominators.json)");
    println!(
        "  stdlib modules imported by NOTHING .......... {} of {}  ({:.1}%)",
        g(&["uncovered", "modules_imported_by_nothing", "count"]),
        g(&["summary", "stdlib_modules"]),
        d["uncovered"]["modules_imported_by_nothing"]["pct_of_denominator"]
            .as_f64()
            .unwrap_or(0.0)
    );
    println!(
        "  imported ONLY by a root tests/ suite ........ {}",
        g(&[
            "uncovered",
            "modules_imported_only_by_root_test_suites",
            "count"
        ])
    );
    println!(
        "  symbols with ZERO qualified refs (STRICT) ... {} of {}  ({:.1}%)",
        g(&["uncovered", "symbols_unreferenced_strict", "count"]),
        g(&["summary", "stdlib_entries"]),
        d["uncovered"]["symbols_unreferenced_strict"]["pct_of_denominator"]
            .as_f64()
            .unwrap_or(0.0)
    );
    println!(
        "  symbols unreferenced under the GENEROUS rule  {} of {}  ({:.1}%)",
        g(&["uncovered", "symbols_unreferenced_generous", "count"]),
        g(&["summary", "stdlib_entries"]),
        d["uncovered"]["symbols_unreferenced_generous"]["pct_of_denominator"]
            .as_f64()
            .unwrap_or(0.0)
    );
    println!(
        "  surfaces with ZERO new cover ................ {}",
        g(&["uncovered", "surfaces_with_zero_new_cover", "count"])
    );
    if let Some(list) = d["uncovered"]["surfaces_with_zero_new_cover"]["surfaces"].as_array() {
        for s in list {
            println!("      {}", s.as_str().unwrap_or("?"));
        }
    }
}

fn render_markdown(led: &Ledger) -> String {
    let d = &led.doc;
    let mut s = String::new();
    s.push_str("# Coverage ledger\n\n");
    s.push_str(
        "> **GENERATED by `xtask coverage-ledger` — do not hand-edit.**\n\
         > Regenerate with `cargo run -q -p xtask -- coverage-ledger`; \
         `--check` is the CI form and writes nothing.\n\
         > The machine-readable canonical form is \
         [`ledger.json`](ledger.json); this page is a view of it.\n\n",
    );
    s.push_str(
        "Every number below was measured from the tree. The stdlib denominator is \
         cross-checked against `docs/coverage/denominators.json`; a disagreement fails the \
         gate rather than being averaged away.\n\n",
    );

    s.push_str("## Strength classes\n\n| n | class | meaning |\n|---|---|---|\n");
    for (n, label, meaning) in [
        (0, "None", "nothing covers it"),
        (1, "Builds", "something compiles it, nothing runs it"),
        (
            2,
            "Runs",
            "something builds AND runs it; verdict = exit status only",
        ),
        (3, "Asserted", "explicit counted assertions"),
        (
            4,
            "Falsified",
            "assertions in a REGISTERED gate whose falsifying mutation is recorded PROVEN",
        ),
    ] {
        s.push_str(&format!("| {n} | `{label}` | {meaning} |\n"));
    }

    s.push_str("\n## Summary\n\n| metric | value |\n|---|---|\n");
    for (k, label) in [
        ("surfaces_total", "surfaces"),
        (
            "surfaces_covered",
            "covered by the new corpus (>= Asserted)",
        ),
        ("surfaces_stronger", "verdict `stronger`"),
        ("surfaces_equal", "verdict `equal`"),
        ("surfaces_weaker", "verdict `weaker`"),
        ("units_total", "corpus units"),
        ("stdlib_modules", "stdlib modules (denominator)"),
        ("stdlib_entries", "stdlib entries (denominator)"),
    ] {
        s.push_str(&format!(
            "| {label} | {} |\n",
            d["summary"][k].as_i64().unwrap_or(-1)
        ));
    }

    s.push_str("\n## Uncovered\n\n| metric | count | % of denominator |\n|---|---|---|\n");
    for (path, label) in [
        (
            "modules_imported_by_nothing",
            "stdlib modules imported by nothing",
        ),
        (
            "symbols_unreferenced_strict",
            "symbols with zero qualified references (STRICT — the number any uncovered claim uses)",
        ),
        (
            "symbols_unreferenced_generous",
            "symbols unreferenced under the generous rule",
        ),
    ] {
        s.push_str(&format!(
            "| {label} | {} | {:.1}% |\n",
            d["uncovered"][path]["count"].as_i64().unwrap_or(-1),
            d["uncovered"][path]["pct_of_denominator"]
                .as_f64()
                .unwrap_or(0.0)
        ));
    }
    s.push_str(&format!(
        "| stdlib modules imported ONLY by a root `tests/` suite (no application builds them) | {} | — |\n",
        d["uncovered"]["modules_imported_only_by_root_test_suites"]["count"]
            .as_i64()
            .unwrap_or(-1)
    ));

    s.push_str("\n### Surfaces with zero new cover\n\n");
    match d["uncovered"]["surfaces_with_zero_new_cover"]["surfaces"].as_array() {
        Some(list) if !list.is_empty() => {
            for v in list {
                s.push_str(&format!("- `{}`\n", v.as_str().unwrap_or("?")));
            }
        }
        _ => s.push_str("None.\n"),
    }

    s.push_str("\n## Sole ownership\n\n");
    s.push_str(
        "Computed over distinct paths, not member rows: `apps/manifest.toml` backs two members \
         with `apps/ledger` and backs member D with `examples/13-skyshop`, and counting rows \
         would make one directory look like two independent owners.\n\n",
    );
    let obj_len = |p: &[&str]| -> usize {
        let mut cur = d;
        for k in p {
            cur = &cur[*k];
        }
        cur.as_object().map(|o| o.len()).unwrap_or(0)
    };
    s.push_str("| table | entries |\n|---|---|\n");
    s.push_str(&format!(
        "| stdlib modules owned by exactly one `examples/*` | {} |\n",
        obj_len(&["sole_ownership", "stdlib_modules_examples_only"])
    ));
    s.push_str(&format!(
        "| stdlib modules owned by exactly one unit of any role | {} |\n",
        obj_len(&["sole_ownership", "stdlib_modules_repo_wide"])
    ));
    s.push_str(&format!(
        "| sky.toml sections owned by exactly one unit | {} |\n",
        obj_len(&["sole_ownership", "config_sections"])
    ));
    s.push_str(&format!(
        "| **lost if `examples/` retired** — modules | **{}** |\n",
        obj_len(&[
            "sole_ownership",
            "lost_if_examples_retired",
            "stdlib_modules"
        ])
    ));
    s.push_str(&format!(
        "| **lost if `examples/` retired** — config sections | **{}** |\n",
        obj_len(&[
            "sole_ownership",
            "lost_if_examples_retired",
            "config_sections"
        ])
    ));

    if let Some(map) = d["sole_ownership"]["lost_if_examples_retired"]["stdlib_modules"].as_object()
    {
        if !map.is_empty() {
            s.push_str("\n### Modules lost if `examples/` is retired\n\n| module | sole owner |\n|---|---|\n");
            for (m, owner) in map {
                s.push_str(&format!(
                    "| `{m}` | `{}` |\n",
                    owner.as_str().unwrap_or("?")
                ));
            }
        }
    }
    if let Some(map) =
        d["sole_ownership"]["lost_if_examples_retired"]["config_sections"].as_object()
    {
        if !map.is_empty() {
            s.push_str("\n### Config sections lost if `examples/` is retired\n\n| section | sole owner |\n|---|---|\n");
            for (sec, owner) in map {
                s.push_str(&format!(
                    "| `{sec}` | `{}` |\n",
                    owner.as_str().unwrap_or("?")
                ));
            }
        }
    }

    s.push_str("\n## Weaker surfaces — the open coverage debt\n\n");
    s.push_str(
        "A `weaker` verdict is a coverage removal. §9.2 requires it be written down before it \
         lands: a `[[weakening]]` stanza in `docs/coverage/removals.toml` with `surface`, \
         `reason`, `owner`, `commit`.\n\n\
         The rows below are the state the ledger was bootstrapped on — the migration's opening \
         debt, not something anyone signed. Each is closed either by registering a gate that \
         restores the strength, or by a stanza. Any surface that becomes weaker *after* this \
         list was recorded fails `xtask coverage-ledger` in both modes.\n\n",
    );
    let weak: Vec<&Surface> = led
        .surfaces
        .iter()
        .filter(|x| x.verdict() == "weaker")
        .collect();
    if weak.is_empty() {
        s.push_str("None.\n");
    } else {
        s.push_str("| surface | cover_today | cover_new |\n|---|---|---|\n");
        for x in weak {
            s.push_str(&format!(
                "| `{}` | {} | {} |\n",
                x.id,
                x.today_max().label(),
                x.new_max().label()
            ));
        }
    }

    s.push_str(
        "\n## Surfaces\n\n| surface | category | today | new | verdict |\n|---|---|---|---|---|\n",
    );
    for x in &led.surfaces {
        s.push_str(&format!(
            "| `{}` | {} | {} | {} | {} |\n",
            x.id,
            x.category,
            x.today_max().label(),
            x.new_max().label(),
            x.verdict()
        ));
    }

    s.push_str("\n## Gates and the surfaces they declare\n\n");
    s.push_str("| gate | tier | falsifier | surfaces |\n|---|---|---|---|\n");
    if let Some(map) = d["gates"].as_object() {
        for (name, g) in map {
            let ids: Vec<String> = g["surfaces"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|v| format!("`{}`", v.as_str().unwrap_or("?")))
                        .collect()
                })
                .unwrap_or_default();
            s.push_str(&format!(
                "| `{name}` | {} | {} | {} |\n",
                g["tier"].as_str().unwrap_or("?"),
                if g["falsifier_proven"].as_bool().unwrap_or(false) {
                    "PROVEN"
                } else {
                    "not proven"
                },
                if ids.is_empty() {
                    "— (none declared)".to_string()
                } else {
                    ids.join(" · ")
                }
            ));
        }
    }
    s
}

// ------------------------------------------------------------------ entry pts

pub fn run(args: &[String], repo_root: &Path) -> i32 {
    let check_only = args.iter().any(|a| a == "--check");

    let led = match compute(repo_root) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("xtask coverage-ledger: FAILED to compute the ledger\n{e}");
            return 1;
        }
    };
    print_report(&led);

    let removals_path = repo_root.join("docs/coverage/removals.toml");
    let weakenings = match parse_weakenings(&removals_path) {
        Ok(w) => w,
        Err(e) => {
            eprintln!(
                "\nxtask coverage-ledger: {} is malformed\n{e}",
                removals_path.display()
            );
            return 1;
        }
    };

    let json_path = repo_root.join("docs/coverage/ledger.json");
    let md_path = repo_root.join("docs/coverage/ledger.md");
    let baseline: Option<Value> = std::fs::read_to_string(&json_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());

    let corrections = match parse_corrections(&repo_root.join("docs/coverage/removals.toml")) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("\nxtask coverage-ledger: docs/coverage/removals.toml is malformed\n{e}");
            return 1;
        }
    };
    let mut fails = ratchet_with_corrections(&led, baseline.as_ref(), &weakenings, &corrections);
    // Reported in BOTH modes: a proof that credits a retired mutation must not
    // be laundered into a freshly regenerated baseline either.
    let proofs = read_proofs(repo_root);
    fails.extend(stale_proof_violations(&proofs));
    // …and a proof whose mutation-id still matches but whose `from` pattern has
    // drifted out of the source is equally dead. Cheap enough (a grep over the
    // cited files) to run here, which is what makes it a per-PR check rather
    // than a nightly `--verify-falsifiers` one.
    fails.extend(inapplicable_proof_violations(&proofs, repo_root));

    let text = format!("{}\n", serde_json::to_string_pretty(&led.doc).unwrap());
    if check_only {
        match &baseline {
            None => fails.push(format!(
                "STALE — {} does not exist. Run `xtask coverage-ledger`.",
                json_path.display()
            )),
            Some(base) => {
                if base != &led.doc {
                    fails.push(format!(
                        "STALE — {} does not match the recomputed ledger.\n{}\n\
                         Run `xtask coverage-ledger` and commit the result. A checked-in ledger \
                         that no longer describes the tree is worse than none: it is a coverage \
                         claim about a repository that no longer exists.",
                        json_path.display(),
                        stale_diff(base, &led.doc)
                    ));
                }
            }
        }
    }

    if !fails.is_empty() {
        eprintln!();
        for f in &fails {
            eprintln!("{f}\n");
        }
        eprintln!(
            "xtask coverage-ledger{}: FAIL — {} violation(s).",
            if check_only { " --check" } else { "" },
            fails.len()
        );
        return 1;
    }

    if check_only {
        println!("\nxtask coverage-ledger --check: PASS — the checked-in ledger is current and the ratchet holds.");
        return 0;
    }

    if let Some(parent) = json_path.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            eprintln!(
                "xtask coverage-ledger: cannot create {}: {e}",
                parent.display()
            );
            return 1;
        }
    }
    if let Err(e) = std::fs::write(&json_path, text) {
        eprintln!(
            "xtask coverage-ledger: cannot write {}: {e}",
            json_path.display()
        );
        return 1;
    }
    if let Err(e) = std::fs::write(&md_path, render_markdown(&led)) {
        eprintln!(
            "xtask coverage-ledger: cannot write {}: {e}",
            md_path.display()
        );
        return 1;
    }
    println!(
        "\nxtask coverage-ledger: wrote {} and {}",
        json_path.display(),
        md_path.display()
    );
    0
}

/// A short, actionable description of HOW the checked-in ledger differs.
fn stale_diff(base: &Value, cur: &Value) -> String {
    let mut lines: Vec<String> = Vec::new();
    for k in [
        "surfaces_total",
        "surfaces_covered",
        "surfaces_stronger",
        "surfaces_equal",
        "surfaces_weaker",
        "units_total",
        "stdlib_modules",
        "stdlib_entries",
    ] {
        let (b, c) = (
            base["summary"][k].as_i64().unwrap_or(-1),
            cur["summary"][k].as_i64().unwrap_or(-1),
        );
        if b != c {
            lines.push(format!("  summary.{k}: {b} -> {c}"));
        }
    }
    let (bs, cs) = (
        baseline_surface_strengths(base),
        baseline_surface_strengths(cur),
    );
    for (id, c) in &cs {
        match bs.get(id) {
            Some(b) if b != c => lines.push(format!(
                "  {id}: cover_new {} -> {}",
                Strength::from_u8(*b).label(),
                Strength::from_u8(*c).label()
            )),
            None => lines.push(format!(
                "  {id}: (new surface) -> {}",
                Strength::from_u8(*c).label()
            )),
            _ => {}
        }
    }
    for id in bs.keys() {
        if !cs.contains_key(id) {
            lines.push(format!("  {id}: (surface disappeared)"));
        }
    }
    // The `gates` section is recomputed from `crate::harness::registry::GATES`,
    // and one of its fields is self-referential: `gates.coverage-ledger.
    // expected_assertions` is `bodies::COVERAGE_LEDGER_EXPECTED`, the very count
    // this gate asserts. Bumping that const without regenerating the ledger — the
    // exact thing a surface-count change forces you to do — leaves the checked-in
    // ledger stale on a field that is neither a summary key nor a surface
    // strength, so the surface/summary loops above find nothing and the run falls
    // through to the catch-all. Naming the differing gate field here turns that
    // otherwise-opaque "some detail differs" into "gates.coverage-ledger.
    // expected_assertions: 148 -> 149", which points straight at the fix.
    lines.extend(gate_field_diffs(base, cur));
    // Every other difference, by field path with old and new values. The named
    // lines above cover the common moves; this covers the rest (a unit's
    // `sky_files`, an evidence string, an uncovered-symbol list), which used to
    // collapse into one catch-all line that named no field and so forced a
    // regenerate-and-diff to find out what had changed.
    let mut detail = Vec::new();
    let mut omitted = 0usize;
    for (k, cv) in cur.as_object().into_iter().flatten() {
        if k == "summary" || k == "gates" {
            continue; // named above
        }
        json_diff(
            k,
            base.get(k).unwrap_or(&Value::Null),
            cv,
            &mut detail,
            &mut omitted,
        );
    }
    for k in base.as_object().into_iter().flatten().map(|(k, _)| k) {
        if cur.get(k).is_none() && k != "summary" && k != "gates" {
            push_bounded(
                &mut detail,
                &mut omitted,
                format!("  {k}: (section removed)"),
            );
        }
    }
    if !detail.is_empty() {
        lines.push("  field differences (checked-in -> recomputed):".to_string());
        lines.extend(detail);
        if omitted > 0 {
            lines.push(format!("  … and {omitted} more difference(s) not shown"));
        }
    }
    if lines.is_empty() {
        "  (the documents differ, but no field-level difference was found)".to_string()
    } else {
        lines.join("\n")
    }
}

/// How many field-level differences `stale_diff` prints before it summarises.
const MAX_DETAIL_LINES: usize = 40;
/// How many characters of a rendered value a difference line shows.
const MAX_VALUE_CHARS: usize = 160;

fn push_bounded(out: &mut Vec<String>, omitted: &mut usize, line: String) {
    if out.len() < MAX_DETAIL_LINES {
        out.push(line);
    } else {
        *omitted += 1;
    }
}

fn render_value(v: &Value) -> String {
    let s = v.to_string();
    if s.chars().count() <= MAX_VALUE_CHARS {
        s
    } else {
        let head: String = s.chars().take(MAX_VALUE_CHARS).collect();
        format!("{head}…")
    }
}

/// Record every difference between `b` (checked-in) and `c` (recomputed) under
/// `path`. Objects recurse by key. Arrays whose elements are all objects with a
/// string `id` are matched by id (so an inserted unit does not shift every
/// later one); other arrays are compared as multisets and report the elements
/// added and removed, or a pure reordering. Scalars print `old -> new`.
fn json_diff(path: &str, b: &Value, c: &Value, out: &mut Vec<String>, omitted: &mut usize) {
    if b == c {
        return;
    }
    match (b, c) {
        (Value::Object(bo), Value::Object(co)) => {
            for (k, cv) in co {
                match bo.get(k) {
                    Some(bv) => json_diff(&format!("{path}.{k}"), bv, cv, out, omitted),
                    None => push_bounded(
                        out,
                        omitted,
                        format!("  {path}.{k}: (absent) -> {}", render_value(cv)),
                    ),
                }
            }
            for (k, bv) in bo {
                if !co.contains_key(k) {
                    push_bounded(
                        out,
                        omitted,
                        format!("  {path}.{k}: {} -> (absent)", render_value(bv)),
                    );
                }
            }
        }
        (Value::Array(ba), Value::Array(ca)) => {
            let id_of = |v: &Value| v.get("id").and_then(Value::as_str).map(str::to_string);
            let keyed = |a: &Vec<Value>| -> Option<BTreeMap<String, Value>> {
                let m: BTreeMap<String, Value> = a
                    .iter()
                    .map(|v| id_of(v).map(|id| (id, v.clone())))
                    .collect::<Option<_>>()?;
                (m.len() == a.len()).then_some(m)
            };
            if let (Some(bm), Some(cm)) = (keyed(ba), keyed(ca)) {
                for (id, cv) in &cm {
                    match bm.get(id) {
                        Some(bv) => json_diff(&format!("{path}[id={id}]"), bv, cv, out, omitted),
                        None => push_bounded(out, omitted, format!("  {path}[id={id}]: (added)")),
                    }
                }
                for id in bm.keys() {
                    if !cm.contains_key(id) {
                        push_bounded(out, omitted, format!("  {path}[id={id}]: (removed)"));
                    }
                }
                return;
            }
            let count = |a: &Vec<Value>| {
                let mut m: BTreeMap<String, usize> = BTreeMap::new();
                for v in a {
                    *m.entry(v.to_string()).or_default() += 1;
                }
                m
            };
            let (bc, cc) = (count(ba), count(ca));
            let mut any = false;
            for (v, n) in &cc {
                for _ in bc.get(v).copied().unwrap_or(0)..*n {
                    any = true;
                    let shown: Value = serde_json::from_str(v).unwrap_or(Value::Null);
                    push_bounded(
                        out,
                        omitted,
                        format!("  {path}: + {}", render_value(&shown)),
                    );
                }
            }
            for (v, n) in &bc {
                for _ in cc.get(v).copied().unwrap_or(0)..*n {
                    any = true;
                    let shown: Value = serde_json::from_str(v).unwrap_or(Value::Null);
                    push_bounded(
                        out,
                        omitted,
                        format!("  {path}: - {}", render_value(&shown)),
                    );
                }
            }
            if !any {
                push_bounded(
                    out,
                    omitted,
                    format!("  {path}: (same elements, order changed)"),
                );
            }
        }
        _ => push_bounded(
            out,
            omitted,
            format!("  {path}: {} -> {}", render_value(b), render_value(c)),
        ),
    }
}

/// Per-gate field differences between two ledgers' `gates` sections.
///
/// Named rather than summarised, because the `gates` map is where the ledger's
/// one self-referential field lives (`expected_assertions`), and an unnamed
/// "a detail field differs" there sends the reader to hunt evidence/uncovered
/// lists that did not move. Reports added/removed gates and, for gates present
/// in both, every scalar field whose value changed.
fn gate_field_diffs(base: &Value, cur: &Value) -> Vec<String> {
    let mut lines = Vec::new();
    let (bg, cg) = match (base["gates"].as_object(), cur["gates"].as_object()) {
        (Some(b), Some(c)) => (b, c),
        _ => return lines,
    };
    for (name, cval) in cg {
        match bg.get(name) {
            None => lines.push(format!("  gates.{name}: (new gate)")),
            Some(bval) if bval != cval => {
                let (bo, co) = (bval.as_object(), cval.as_object());
                if let (Some(bo), Some(co)) = (bo, co) {
                    for (field, cf) in co {
                        // Skip list-valued fields (e.g. `surfaces`); a scalar
                        // move is the actionable, common case and reads cleanly.
                        if cf.is_array() || cf.is_object() {
                            if bo.get(field) != Some(cf) {
                                lines
                                    .push(format!("  gates.{name}.{field}: (list/object changed)"));
                            }
                            continue;
                        }
                        match bo.get(field) {
                            Some(bf) if bf != cf => {
                                lines.push(format!("  gates.{name}.{field}: {bf} -> {cf}"));
                            }
                            None => lines.push(format!("  gates.{name}.{field}: (new) -> {cf}")),
                            _ => {}
                        }
                    }
                    for field in bo.keys() {
                        if !co.contains_key(field) {
                            lines.push(format!("  gates.{name}.{field}: (field removed)"));
                        }
                    }
                } else {
                    lines.push(format!("  gates.{name}: (changed)"));
                }
            }
            _ => {}
        }
    }
    for name in bg.keys() {
        if !cg.contains_key(name) {
            lines.push(format!("  gates.{name}: (gate removed)"));
        }
    }
    lines
}

/// Harness-gate face. Runs the same computation and the same ratchet as
/// `--check`, writes nothing, and reports the number of REAL checks performed:
/// one per surface row verified, plus the four ratchet checks (staleness,
/// `surfaces_covered` non-decrease, per-surface `cover_new` non-decrease,
/// unaccounted weakenings). Never 0 — a zero here would be read as vacuous,
/// which is exactly what it must not be able to claim.
// Callable but not yet called: the harness gate that consumes it is registered
// separately (registry.rs is owned elsewhere). The allow goes away the moment
// that row lands; it is here so an unregistered-yet face does not warn.
#[allow(dead_code)]
pub fn check_body(repo_root: &Path) -> (bool, u64, String) {
    let led = match compute(repo_root) {
        Ok(l) => l,
        Err(e) => return (false, 1, format!("compute FAILED: {e}")),
    };
    let weakenings = match parse_weakenings(&repo_root.join("docs/coverage/removals.toml")) {
        Ok(w) => w,
        Err(e) => return (false, 1, format!("removals.toml malformed: {e}")),
    };
    let json_path = repo_root.join("docs/coverage/ledger.json");
    let baseline: Option<Value> = std::fs::read_to_string(&json_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());

    let corrections = match parse_corrections(&repo_root.join("docs/coverage/removals.toml")) {
        Ok(c) => c,
        Err(e) => return (false, 1, format!("removals.toml malformed: {e}")),
    };
    let mut fails = ratchet_with_corrections(&led, baseline.as_ref(), &weakenings, &corrections);
    let proofs = read_proofs(repo_root);
    fails.extend(stale_proof_violations(&proofs));
    fails.extend(inapplicable_proof_violations(&proofs, repo_root));
    match &baseline {
        None => fails.push(format!("{} does not exist", json_path.display())),
        Some(base) => {
            if base != &led.doc {
                fails.push(format!(
                    "{} is STALE:\n{}",
                    json_path.display(),
                    stale_diff(base, &led.doc)
                ));
            }
        }
    }

    let assertions = led.surfaces.len() as u64 + 4;
    if fails.is_empty() {
        (
            true,
            assertions,
            format!(
                "{} surfaces verified; {} covered (>= Asserted); ratchet holds",
                led.surfaces.len(),
                led.doc["summary"]["surfaces_covered"].as_u64().unwrap_or(0)
            ),
        )
    } else {
        (false, assertions, fails.join("\n"))
    }
}

// ----------------------------------------------------------------------- tests

// ─────────────────────────────────────────────────────────────────────────────
// Which `sky` verbs a flow test runs
// ─────────────────────────────────────────────────────────────────────────────

/// `src` with every `//` line comment blanked (string literals kept), so a
/// commented-out invocation is not read as a test.
fn blank_line_comments(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'"' => {
                // A plain string literal (raw strings start with r#" or r", and
                // their `"` is handled here too: close enough for `//`).
                out.push(b'"');
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    if b[i] == b'\\' && i + 1 < b.len() {
                        out.push(b[i]);
                        i += 1;
                    }
                    out.push(b[i]);
                    i += 1;
                }
                if i < b.len() {
                    out.push(b'"');
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'/') => {
                while i < b.len() && b[i] != b'\n' {
                    out.push(b' ');
                    i += 1;
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8(out).unwrap_or_default()
}

/// The text inside the bracket that opens at `open` (`(` or `[`), or `None`
/// when it is not closed. String literals are skipped.
fn bracket_body(src: &str, open: usize) -> Option<&str> {
    let b = src.as_bytes();
    let (o, c) = match b.get(open)? {
        b'(' => (b'(', b')'),
        b'[' => (b'[', b']'),
        _ => return None,
    };
    let mut depth = 0usize;
    let mut i = open;
    while i < b.len() {
        match b[i] {
            b'"' => {
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            x if x == o => depth += 1,
            x if x == c => {
                depth -= 1;
                if depth == 0 {
                    return Some(&src[open + 1..i]);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Split `s` on commas at bracket depth 0 (strings skipped).
fn top_level_args(s: &str) -> Vec<&str> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let (mut depth, mut start, mut i) = (0i32, 0usize, 0usize);
    while i < b.len() {
        match b[i] {
            b'"' => {
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            b'(' | b'[' | b'{' | b'<' => depth += 1,
            b')' | b']' | b'}' | b'>' => depth -= 1,
            b',' if depth == 0 => {
                out.push(s[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    let last = s[start..].trim();
    if !last.is_empty() {
        out.push(last);
    }
    out
}

/// The string literal `s` starts with (after `&` / whitespace), unescaped
/// simply, or `None`.
fn leading_literal(s: &str) -> Option<String> {
    let s = s.trim_start_matches(|c: char| c == '&' || c.is_whitespace());
    let rest = s.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// The leading string literals (at most two: the verb and its subcommand) of
/// an array expression (`["x", …]`, `&["x", …]`, `vec!["x", …]`), or `None`
/// when the first element is not a literal.
fn array_literals(expr: &str) -> Option<Vec<String>> {
    let e = expr.trim_start_matches(|c: char| c == '&' || c.is_whitespace());
    let e = e.strip_prefix("vec!").unwrap_or(e);
    let open = e.find('[')?;
    if !e[..open].trim().is_empty() {
        return None;
    }
    let body = bracket_body(e, open)?;
    let lits: Vec<String> = top_level_args(body)
        .into_iter()
        .take(2)
        .map_while(leading_literal)
        .collect();
    (!lits.is_empty()).then_some(lits)
}

/// What a builder's `.arg(…)` / `.args(…)` argument names as the verb: a
/// literal verb, or the name of a variable that holds the argument list.
enum FirstArg {
    Verb(Vec<String>),
    Var(String),
    Unknown,
}

fn first_arg(method_is_args: bool, arg: &str, next: Option<(bool, &str)>) -> FirstArg {
    let a = arg.trim();
    if method_is_args {
        if let Some(v) = array_literals(a) {
            return FirstArg::Verb(v);
        }
    } else if let Some(v) = leading_literal(a) {
        // `.arg("config").arg("migrate")` — the chained next argument is the
        // subcommand.
        let sub = next.and_then(|(is_args, body)| {
            if is_args {
                array_literals(body).and_then(|l| l.into_iter().next())
            } else {
                leading_literal(body)
            }
        });
        return FirstArg::Verb(std::iter::once(v).chain(sub).collect());
    }
    let ident = a.trim_start_matches('&').trim();
    if !ident.is_empty() && ident.chars().all(|c| c.is_alphanumeric() || c == '_') {
        FirstArg::Var(ident.to_string())
    } else {
        FirstArg::Unknown
    }
}

/// The first `.arg(` / `.args(` at or after `from` whose receiver chain
/// starts at `from` (a builder expression) — the chain ends at `;` at depth 0.
fn first_builder_arg(src: &str, from: usize) -> Option<(bool, &str, usize)> {
    let b = src.as_bytes();
    let mut depth = 0i32;
    let mut i = from;
    while i < b.len() {
        match b[i] {
            b'"' => {
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                depth -= 1;
                if depth < 0 {
                    return None;
                }
            }
            b';' if depth == 0 => return None,
            b'.' if depth == 0 => {
                let rest = &src[i + 1..];
                for (name, is_args) in [("args(", true), ("arg(", false)] {
                    if rest.starts_with(name) {
                        let open = i + 1 + name.len() - 1;
                        return bracket_body(src, open).map(|body| (is_args, body, open));
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// The enclosing `fn`'s name and its parameter names (without `self`), for
/// the byte offset `at`.
fn enclosing_fn(src: &str, at: usize) -> Option<(String, Vec<String>)> {
    let head = &src[..at];
    let fpos = head.rfind("fn ")?;
    let after = &src[fpos + 3..];
    let name_len = after.find(|c: char| !(c.is_alphanumeric() || c == '_'))?;
    let name = after[..name_len].to_string();
    let open = fpos + 3 + after.find('(')?;
    let params = bracket_body(src, open)?;
    let names = top_level_args(params)
        .into_iter()
        .filter(|p| !p.contains("self"))
        .filter_map(|p| p.split(':').next())
        .map(|p| p.trim().trim_start_matches("mut ").to_string())
        .collect();
    Some((name, names))
}

/// Whether the match arm that opens on `lines[i]` (`Some("verb") => …`) calls a
/// `cmd_` function. `cargo fmt` may put the arm's body on the following lines
/// (`=> {` and a block), so the arm runs until the next arm or its closing
/// brace, not to the end of its first line: a layout change must not drop a
/// verb from the ledger.
fn dispatch_arm_calls_a_cmd(lines: &[&str], i: usize) -> bool {
    let first = lines[i].trim();
    let Some((_, body)) = first.split_once("=>") else {
        return false;
    };
    if calls_a_local_cmd(body) {
        return true;
    }
    let body = body.trim();
    if !(body.is_empty() || body.ends_with('{')) {
        return false;
    }
    for next in &lines[i + 1..] {
        let t = next.trim();
        if t.starts_with("Some(\"") || t.starts_with("None") || t.starts_with("_ =>") {
            return false;
        }
        if calls_a_local_cmd(t) {
            return true;
        }
        if t == "}" || t == "}," {
            return false;
        }
    }
    false
}

/// Whether `text` calls a `cmd_` function of `main.rs` itself: a `cmd_` that
/// starts a word, not a path into another module (`db_cluster::cmd_stop` is a
/// subcommand's handler, not a top-level verb).
fn calls_a_local_cmd(text: &str) -> bool {
    text.match_indices("cmd_").any(|(at, _)| {
        text[..at]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_alphanumeric() || c == '_' || c == ':'))
    })
}

/// Verbs that [`derive_cli_verbs`] reads from a dispatch arm OUTSIDE the
/// top-level `fn dispatch` — a subcommand of another verb, such as `migrate`
/// in `fn cmd_config` (`sky config migrate`) — mapped to that parent verb.
fn cli_verb_parents(main_src: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut current_fn = String::new();
    let lines: Vec<&str> = main_src.lines().collect();
    for (i, line) in lines.iter().enumerate() {
        if let Some(rest) = line.strip_prefix("fn ") {
            current_fn = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            continue;
        }
        let t = line.trim();
        let Some(rest) = t.strip_prefix("Some(\"") else {
            continue;
        };
        let Some(end) = rest.find('"') else { continue };
        if !dispatch_arm_calls_a_cmd(&lines, i) || current_fn == "dispatch" {
            continue;
        }
        if let Some(parent) = current_fn.strip_prefix("cmd_") {
            out.insert(rest[..end].to_string(), parent.replace('_', "-"));
        }
    }
    out
}

/// The call chained directly after the builder argument that opened at
/// `open` (`.arg("config").arg("migrate")`), if it is another `.arg`/`.args`.
fn chained_next_arg(src: &str, open: usize) -> Option<(bool, &str)> {
    let body = bracket_body(src, open)?;
    let after = open + body.len() + 2;
    let rest = src.get(after..)?;
    let trimmed = rest.trim_start();
    let skip = rest.len() - trimmed.len();
    if !trimmed.starts_with('.') {
        return None;
    }
    first_builder_arg(src, after + skip).map(|(a, b, _)| (a, b))
}

/// Every `sky` invocation a flow-test source makes, as its leading literal
/// arguments: the verb, and the subcommand when there is a literal one.
///
/// A verb counts only where the test builds a `Command::new(SKY)` (or the
/// `CARGO_BIN_EXE_sky` path) and its FIRST argument is that verb:
///
/// * `Command::new(SKY).arg("verb")…` / `.args(["verb", …])`;
/// * `let mut c = Command::new(SKY); c.arg("verb")…`;
/// * a helper that forwards its parameter (`fn run_sky(dir, args: &[&str]) {
///   Command::new(SKY).args(args) }`), counted at each call whose argument in
///   that position is `&["verb", …]` (methods as `.helper(&["verb", …])`);
/// * a local list (`let args = ["verb", …]; … .args(&args)`).
///
/// A quoted verb token anywhere else (an argument to another program, an
/// assertion message) is not an invocation.
pub(crate) fn flow_invoked_verbs(raw: &str) -> BTreeSet<Vec<String>> {
    let src = blank_line_comments(raw);
    let mut verbs = BTreeSet::new();
    // (helper name, parameter index, is a method)
    let mut helpers: Vec<(String, usize, bool)> = Vec::new();
    for needle in [
        "Command::new(SKY)",
        "Command::new(env!(\"CARGO_BIN_EXE_sky\"))",
    ] {
        let mut from = 0;
        while let Some(rel) = src[from..].find(needle) {
            let at = from + rel;
            from = at + needle.len();
            let after = from;
            let rest = src[after..].trim_start();
            let found = if rest.starts_with(';') {
                // `let mut c = Command::new(SKY);` then `c.arg(…)`.
                let line_start = src[..at].rfind('\n').map(|n| n + 1).unwrap_or(0);
                let decl = src[line_start..at].trim();
                let var = decl
                    .strip_prefix("let ")
                    .map(|d| d.trim_start_matches("mut ").trim_end_matches('=').trim());
                var.and_then(|v| {
                    let mut search = after;
                    loop {
                        let rel = src[search..].find(v)?;
                        let pos = search + rel;
                        search = pos + v.len();
                        let before_ok = pos == 0
                            || !src.as_bytes()[pos - 1].is_ascii_alphanumeric()
                                && src.as_bytes()[pos - 1] != b'_';
                        if before_ok {
                            if let Some(hit) = first_builder_arg(&src, pos + v.len()) {
                                return Some(hit);
                            }
                        }
                    }
                })
            } else {
                first_builder_arg(&src, after)
            };
            let Some((is_args, arg, open)) = found else {
                continue;
            };
            match first_arg(is_args, arg, chained_next_arg(&src, open)) {
                FirstArg::Verb(v) => {
                    verbs.insert(v);
                }
                FirstArg::Var(var) => {
                    let Some((fname, params)) = enclosing_fn(&src, at) else {
                        continue;
                    };
                    if let Some(idx) = params.iter().position(|p| *p == var) {
                        let fn_decl = src[..at].rfind(&format!("fn {fname}")).unwrap_or(0);
                        let is_method = src[fn_decl..]
                            .split(')')
                            .next()
                            .map(|sig| sig.contains("self"))
                            .unwrap_or(false);
                        helpers.push((fname, idx, is_method));
                    } else {
                        // A local list built earlier in the same fn.
                        let fn_start = src[..at].rfind("fn ").unwrap_or(0);
                        let body = &src[fn_start..at];
                        for pat in [format!("let {var} = "), format!("let mut {var} = ")] {
                            if let Some(p) = body.rfind(&pat) {
                                if let Some(v) = array_literals(&body[p + pat.len()..]) {
                                    verbs.insert(v);
                                }
                            }
                        }
                    }
                }
                FirstArg::Unknown => {}
            }
        }
    }
    for (name, idx, is_method) in helpers {
        let call = if is_method {
            format!(".{name}(")
        } else {
            format!("{name}(")
        };
        let mut from = 0;
        while let Some(rel) = src[from..].find(&call) {
            let at = from + rel;
            from = at + call.len();
            if !is_method {
                let prev = src[..at].chars().next_back();
                if prev.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.') {
                    continue;
                }
                if src[..at].trim_end().ends_with("fn") {
                    continue;
                }
            }
            let open = at + call.len() - 1;
            if let Some(body) = bracket_body(&src, open) {
                if let Some(arg) = top_level_args(body).get(idx) {
                    if let Some(v) = array_literals(arg) {
                        verbs.insert(v);
                    }
                }
            }
        }
    }
    verbs
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_dispatch_arm_split_over_lines_still_names_its_verb() {
        let src = "fn dispatch() {\n    match v {\n        Some(\"one\") => cmd_one(a),\n        Some(\"two\") => {\n            refuse(a).unwrap_or_else(|| cmd_two(a))\n        }\n        Some(\"three\") =>\n            cmd_three(a),\n        Some(\"other\") => other(a),\n        Some(\"stop\") => return db::cmd_stop(a),\n    }\n}\nfn cmd_config() {\n    match s {\n        Some(\"migrate\") => {\n            cmd_config_migrate(a)\n        }\n    }\n}\n";
        let lines: Vec<&str> = src.lines().collect();
        let found: Vec<&str> = lines
            .iter()
            .enumerate()
            .filter(|(i, l)| {
                l.trim().starts_with("Some(\"") && dispatch_arm_calls_a_cmd(&lines, *i)
            })
            .map(|(_, l)| l.trim())
            .collect();
        assert_eq!(found.len(), 4, "{found:?}");
        assert!(!found
            .iter()
            .any(|l| l.contains("other") || l.contains("stop")));
        let parents = cli_verb_parents(src);
        assert_eq!(parents.get("migrate").map(String::as_str), Some("config"));
    }

    /// The CLI-verb detector counts an invocation of the `sky` binary, not a
    /// quoted token. A verb handed to another program (`apksigner verify`), in
    /// a message, or in a commented-out line is not a test of `sky verify`.
    #[test]
    fn flow_verbs_come_from_sky_invocations_only() {
        let false_positives = r#"
fn check_apk() {
    let out = Command::new("apksigner").args(["verify", "--print-certs"]).output();
    assert!(msg.contains("doctor"), "the word \"lsp\" in a message");
    // Command::new(SKY).arg("upgrade-claude")
}
"#;
        assert!(
            flow_invoked_verbs(false_positives).is_empty(),
            "{:?}",
            flow_invoked_verbs(false_positives)
        );

        let true_positives = r#"
const SKY: &str = env!("CARGO_BIN_EXE_sky");
fn run_sky(dir: &Path, args: &[&str]) -> Output {
    Command::new(SKY).args(args).current_dir(dir).output().unwrap()
}
struct H;
impl H {
    fn sky(&self, args: &[&str]) -> Output {
        let mut c = Command::new(SKY);
        c.args(args).output().unwrap()
    }
}
#[test]
fn t() {
    run_sky(&dir, &["init", "app"]);
    h.sky(&["db", "start"]);
    let out = Command::new(SKY)
        .env("X", "1")
        .args(["build", "--target", "web", "src/Main.sky"])
        .output();
    let mut cmd = Command::new(SKY);
    cmd.arg("package").args(extra);
    let list = ["fmt", "--check"];
    Command::new(SKY).args(&list).output();
    Command::new(SKY).arg("config").arg("migrate").output();
}
"#;
        let got: Vec<String> = flow_invoked_verbs(true_positives)
            .into_iter()
            .map(|p| p.join(" "))
            .collect();
        assert_eq!(
            got,
            vec![
                "build --target",
                "config migrate",
                "db start",
                "fmt --check",
                "init app",
                "package"
            ]
        );
        let main_rs = "fn dispatch(a: &[String]) {\n    match x {\n        Some(\"config\") => cmd_config(a),\n    }\n}\nfn cmd_config(a: &[String]) {\n    match y {\n        Some(\"migrate\") => cmd_config_migrate(a),\n    }\n}\n";
        let parents = cli_verb_parents(main_rs);
        assert_eq!(parents.get("migrate").map(String::as_str), Some("config"));
        assert!(!parents.contains_key("config"));
    }

    use super::*;

    /// A gate with several mutations: the ledger must name the same mutation
    /// whichever one the proof record happens to hold, or a falsifier run
    /// earlier in a CI job makes `coverage-ledger --check` fail on an unchanged
    /// tree (seen on apps-relay: disable-rate-limiting -> break-health-identity).
    #[test]
    fn the_ledger_mutation_does_not_depend_on_proof_order() {
        let g = GATES
            .iter()
            .find(|g| g.mutations.as_slice().len() >= 2)
            .expect("some gate declares two mutations");
        let ms = g.mutations.as_slice();
        let first = ms[0].id.to_string();
        for m in ms {
            let p = RecordedProof {
                proven: true,
                mutation: m.id.to_string(),
            };
            assert_eq!(ledger_mutation(g.name, &p), first, "gate {}", g.name);
        }
        // A failed proof keeps the mutation it failed on.
        let failed = RecordedProof {
            proven: false,
            mutation: ms[1].id.to_string(),
        };
        assert_eq!(ledger_mutation(g.name, &failed), ms[1].id);
    }

    fn repo_root() -> PathBuf {
        // crates/xtask -> crates -> rust -> repo root
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf()
    }

    /// ANTI-DRIFT #1. A gate that enters the registry without declaring what it
    /// covers would grow the harness while the ledger silently kept reporting
    /// the old surface set — the gate would exist, and its coverage claim would
    /// not. Making that a compile-and-test failure is the only way the ledger
    /// stays a description of the registry rather than a snapshot of it.
    #[test]
    fn every_registered_gate_declares_its_surfaces() {
        let declared: BTreeSet<&str> = GATE_SURFACES.iter().map(|(n, _)| *n).collect();
        let missing: Vec<&str> = GATES
            .iter()
            .filter(|g| g.tier != Tier::SelfTest)
            .map(|g| g.name)
            .filter(|n| !declared.contains(surface_owner(n)))
            .collect();
        assert!(
            missing.is_empty(),
            "these registered gates declare no surfaces in GATE_SURFACES: {missing:?}\n\
             Add a row to coverage_ledger.rs naming the surfaces each one covers. A gate whose \
             coverage is undeclared cannot appear in the ledger, so adding it would look like \
             free coverage."
        );
    }

    /// ANTI-DRIFT #1b. The same obligation for CI steps that are not harness
    /// gates: a subcommand that CI starts invoking, with no `CI_SURFACES` row,
    /// would run on every push and contribute nothing to the ledger — the
    /// coverage would exist and be invisible, which is how a surface comes to
    /// read `weaker` while a gate for it is running.
    #[test]
    fn every_ci_invoked_xtask_subcommand_declares_its_surfaces() {
        let root = repo_root();
        let (refs, unresolved) = crate::ci_scan::scan_xtask_refs(&root, &workflow_roots(&root));
        assert!(unresolved.is_empty(), "{unresolved:?}");
        assert!(
            !refs.is_empty(),
            "found no xtask invocations in .github/workflows — the extractor is broken"
        );
        let declared: BTreeSet<&str> = CI_SURFACES.iter().map(|(k, _)| *k).collect();
        let mut missing: Vec<String> = refs
            .iter()
            .map(|r| format!("xtask:{}", r.gate))
            .filter(|k| !declared.contains(k.as_str()))
            .collect();
        missing.sort();
        missing.dedup();
        assert!(
            missing.is_empty(),
            "these xtask subcommands are invoked by .github/workflows but declare no \
             surfaces in CI_SURFACES: {missing:?}\n\
             Add a row (use an empty surface list if it genuinely covers no product surface, \
             e.g. accounting or cache hygiene)."
        );
    }

    /// ANTI-DRIFT #2. A typo'd or retired surface id in `GATE_SURFACES` would
    /// attach a gate's coverage to nothing, and the surface it meant to cover
    /// would silently read as uncovered — or, worse, a renamed surface would
    /// keep a stale claim alive.
    #[test]
    fn every_declared_surface_id_exists() {
        let cross: BTreeSet<&str> = CROSS_CUTTING.iter().map(|c| c.id).collect();
        let mut bad: Vec<String> = Vec::new();
        for (owner, ids) in GATE_SURFACES.iter().chain(CI_SURFACES.iter()) {
            for id in *ids {
                let generated = id.starts_with("stdlib.")
                    || id.starts_with("cli.")
                    || id.starts_with("config.");
                if !cross.contains(id) && !generated {
                    bad.push(format!("`{owner}` claims unknown surface `{id}`"));
                }
            }
        }
        assert!(
            bad.is_empty(),
            "{}\nA surface id must exist in CROSS_CUTTING or live in a generated namespace \
             (stdlib.* / cli.* / config.*).",
            bad.join("\n")
        );
    }

    /// The CLI verb list is DERIVED. This asserts the derivation still works
    /// against the real tree — an empty or truncated list would make the ledger
    /// report full CLI coverage by having no CLI rows to be uncovered.
    #[test]
    fn cli_verbs_are_derived_and_complete() {
        let (verbs, _undocumented, _undispatched) = derive_cli_verbs(&repo_root()).unwrap();
        assert!(!verbs.is_empty(), "derived no CLI verbs");
        for expected in ["build", "check", "run", "test", "fmt", "doc", "db", "init"] {
            assert!(
                verbs.iter().any(|v| v == expected),
                "derived CLI verb list is missing `{expected}`: {verbs:?}"
            );
        }
    }

    /// Every cross-cutting surface must carry grounded `today` evidence — an
    /// empty list is indistinguishable from "we did not look", and would read
    /// as strength 0 (nothing covered it), which is a claim, not an absence.
    #[test]
    fn every_cross_surface_declares_its_prior_evidence() {
        for c in CROSS_CUTTING {
            assert!(
                !c.today.is_empty(),
                "cross-cutting surface `{}` declares no `today` evidence; use \
                 (\"nothing\", 0) if nothing covered it",
                c.id
            );
            for (by, s) in c.today {
                assert!(!by.is_empty(), "`{}` has an empty evidence string", c.id);
                assert!(*s <= 4, "`{}` has strength {s} > 4", c.id);
            }
        }
    }

    /// A BLOCKED gate counts as UNCOVERED. `GateState::counts_as_cover()` is
    /// false for `Blocked`, and the ledger must agree — a block that still
    /// scored as coverage would be a skip with better paperwork, which is the
    /// exact thing the state was introduced to make inexpressible.
    /// A proof entry crediting `gate` with its FIRST declared mutation.
    fn live_proof(gate: &str) -> RecordedProof {
        let mutation = GATES
            .iter()
            .find(|g| g.name == gate)
            .and_then(|g| g.mutations.as_slice().first())
            .map(|m| m.id.to_string())
            .unwrap_or_default();
        RecordedProof {
            proven: true,
            mutation,
        }
    }

    #[test]
    fn a_blocked_gate_contributes_no_cover() {
        use crate::harness::registry::BLOCKED;
        let proofs: BTreeMap<String, RecordedProof> = BLOCKED
            .iter()
            .map(|b| (b.gate.to_string(), live_proof(b.gate)))
            .collect();
        assert!(
            !BLOCKED.is_empty(),
            "the BLOCKED table is empty — this test would assert nothing"
        );
        for b in BLOCKED {
            // Even with a PROVEN falsifier recorded, a blocked gate is 0.
            assert_eq!(
                gate_strength(b.gate, &proofs),
                Strength::None,
                "BLOCKED gate `{}` contributed cover",
                b.gate
            );
        }
        // Control: an unblocked gate with a proven falsifier is still 4, so the
        // assertion above is about BLOCKED and not about the whole function.
        let unblocked = GATES
            .iter()
            .map(|g| g.name)
            .find(|n| crate::harness::registry::block_for(n).is_none())
            .expect("some gate is unblocked");
        let proven: BTreeMap<String, RecordedProof> =
            [(unblocked.to_string(), live_proof(unblocked))]
                .into_iter()
                .collect();
        assert_eq!(gate_strength(unblocked, &proven), Strength::Falsified);
    }

    /// The behavioural corpus runs as shard gates, and the ledger scores it as
    /// the one logical gate `corpus`. It is `Falsified` only when EVERY shard's
    /// falsifier is proven: one unproven shard means part of the corpus has not
    /// shown it can go red, so the whole claim drops to `Asserted`.
    #[test]
    fn the_sharded_corpus_scores_as_its_weakest_shard() {
        assert!(
            registered("corpus"),
            "every corpus shard gate is registered"
        );
        let all: BTreeMap<String, RecordedProof> = CORPUS_SHARD_GATES
            .iter()
            .map(|g| (g.to_string(), live_proof(g)))
            .collect();
        assert_eq!(gate_strength("corpus", &all), Strength::Falsified);
        for missing in CORPUS_SHARD_GATES {
            let mut some = all.clone();
            some.remove(*missing);
            assert_eq!(
                gate_strength("corpus", &some),
                Strength::Asserted,
                "`corpus` scored Falsified with shard `{missing}` unproven"
            );
        }
        for shard in CORPUS_SHARD_GATES {
            assert_eq!(surface_owner(shard), "corpus");
        }
    }

    /// THE REGRESSION for GAP 1. A recorded proof is evidence about a
    /// (gate, mutation) PAIR. Keying it on the gate alone let
    /// `config-matrix`'s `PROVEN` record — taken against
    /// `config-matrix.claim-a-dead-builder-is-alive`, a mutation commit
    /// `4a118e39` deleted — keep awarding `Falsified`, the strongest tier, for
    /// a property nothing tests any more. `THIS-MUTATION-NEVER-EXISTED`
    /// substituted for the id left `coverage-ledger --check` green.
    #[test]
    fn a_proof_naming_a_retired_mutation_is_not_cover() {
        let gate = GATES
            .iter()
            .map(|g| g.name)
            .find(|n| crate::harness::registry::block_for(n).is_none())
            .expect("some gate is unblocked");

        // The proof the registry still declares: strongest tier, no violation.
        let live: BTreeMap<String, RecordedProof> =
            [(gate.to_string(), live_proof(gate))].into_iter().collect();
        assert_eq!(gate_strength(gate, &live), Strength::Falsified);
        assert!(
            stale_proof_violations(&live).is_empty(),
            "a proof naming a declared mutation must not be reported stale"
        );

        // The same gate, same `PROVEN`, a mutation the registry never declared.
        let dead: BTreeMap<String, RecordedProof> = [(
            gate.to_string(),
            RecordedProof {
                proven: true,
                mutation: "THIS-MUTATION-NEVER-EXISTED".to_string(),
            },
        )]
        .into_iter()
        .collect();
        assert_eq!(
            gate_strength(gate, &dead),
            Strength::Asserted,
            "a proof naming a retired mutation still scored as Falsified"
        );
        let v = stale_proof_violations(&dead);
        assert_eq!(
            v.len(),
            1,
            "expected exactly one STALE PROOF violation, got {v:?}"
        );
        assert!(v[0].contains("THIS-MUTATION-NEVER-EXISTED"), "{}", v[0]);
        assert!(v[0].contains(gate), "{}", v[0]);
    }

    /// Every gate recorded PROVEN in the CHECKED-IN ledger names a mutation the
    /// registry still declares. This is the file-level form of the test above:
    /// it is what catches the drift on the real tree rather than on a fixture.
    #[test]
    fn the_checked_in_proof_ledger_names_only_live_mutations() {
        let v = stale_proof_violations(&read_proofs(&repo_root()));
        assert!(v.is_empty(), "{}", v.join("\n"));
    }

    /// THE REGRESSION for HOLE 1. A proof whose mutation-id still matches the
    /// registry but whose `from` pattern has drifted out of the source is dead —
    /// `harness --verify-falsifiers` would report INCONCLUSIVE — yet
    /// `coverage-ledger --check` credited it as `Falsified`, PASS, because
    /// nothing checked applicability. The audit reproduced it by flipping
    /// `err != nil` to `nil != err` in `analytics_store.go` while keeping the id.
    #[test]
    fn a_proof_whose_from_pattern_drifted_is_inapplicable() {
        // The first gate carrying a ReplaceOnce mutation; its `from` is what we
        // present, then drift, in a synthetic tree.
        let (gate, mutation, path, from) = GATES
            .iter()
            .find_map(|g| {
                g.mutations.as_slice().iter().find_map(|m| match m.kind {
                    MutationKind::ReplaceOnce { path, from, .. } => {
                        Some((g.name, m.id, path, from))
                    }
                    MutationKind::NoOp => None,
                })
            })
            .expect("some gate declares a ReplaceOnce mutation");

        let proofs: BTreeMap<String, RecordedProof> = [(
            gate.to_string(),
            RecordedProof {
                proven: true,
                mutation: mutation.to_string(),
            },
        )]
        .into_iter()
        .collect();

        let root = std::env::temp_dir().join(format!(
            "sky-inapplicable-proof-{}-{}",
            (u64::from(std::process::id()) << 32) | {
                static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            },
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let full = root.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();

        // Pattern present exactly once → applicable → no violation.
        std::fs::write(&full, format!("{from}\n")).unwrap();
        assert!(
            inapplicable_proof_violations(&proofs, &root).is_empty(),
            "a from-pattern present exactly once must not be flagged inapplicable"
        );

        // Drift the pattern out of the file → the proof is dead → one violation.
        std::fs::write(&full, "the pattern is gone\n").unwrap();
        let v = inapplicable_proof_violations(&proofs, &root);
        assert_eq!(
            v.len(),
            1,
            "expected exactly one INAPPLICABLE PROOF, got {v:?}"
        );
        assert!(v[0].contains("INAPPLICABLE PROOF"), "{}", v[0]);
        assert!(v[0].contains("occurs 0x"), "{}", v[0]);
        assert!(v[0].contains(gate), "{}", v[0]);

        let _ = std::fs::remove_dir_all(&root);
    }

    /// THE REGRESSION for the misleading-staleness class. The `gates` section
    /// carries a self-referential field — `gates.coverage-ledger.
    /// expected_assertions` is `bodies::COVERAGE_LEDGER_EXPECTED`, the count this
    /// gate asserts. Bumping that const (which a surface-count change forces) and
    /// not regenerating leaves the checked-in ledger stale on a field that is
    /// neither a summary key nor a surface strength. Before the fix, `stale_diff`
    /// found nothing in its summary/surface loops and fell through to
    /// "a detail field differs — evidence, sole-ownership or uncovered lists",
    /// which sent the reader to hunt lists that had not moved (this task's
    /// symptom). It must instead NAME the gate field.
    #[test]
    fn stale_diff_names_a_changed_gate_field_not_the_evidence_catch_all() {
        let base = json!({
            "summary": {},
            "surfaces": [],
            "gates": { "coverage-ledger": { "expected_assertions": 148, "tier": "T1" } },
        });
        let cur = json!({
            "summary": {},
            "surfaces": [],
            "gates": { "coverage-ledger": { "expected_assertions": 149, "tier": "T1" } },
        });
        let diff = stale_diff(&base, &cur);
        assert!(
            diff.contains("gates.coverage-ledger.expected_assertions: 148 -> 149"),
            "stale_diff must name the changed gate field; got:\n{diff}"
        );
        assert!(
            !diff.contains("a detail field differs"),
            "a named gate diff must not fall through to the catch-all; got:\n{diff}"
        );
    }

    /// A new gate and a removed gate are named too, so a `gates`-section change
    /// is never absorbed into the opaque catch-all regardless of its shape.
    #[test]
    fn stale_diff_names_added_and_removed_gates() {
        let base = json!({
            "summary": {}, "surfaces": [],
            "gates": { "old-gate": { "expected_assertions": 3 } },
        });
        let cur = json!({
            "summary": {}, "surfaces": [],
            "gates": { "new-gate": { "expected_assertions": 5 } },
        });
        let diff = stale_diff(&base, &cur);
        assert!(diff.contains("gates.new-gate: (new gate)"), "got:\n{diff}");
        assert!(
            diff.contains("gates.old-gate: (gate removed)"),
            "got:\n{diff}"
        );
    }

    /// The file-level form on the real tree: every checked-in PROVEN proof names
    /// a mutation whose `from` still occurs exactly once in its target file, so
    /// `coverage-ledger --check` credits no dead falsifier.
    #[test]
    fn the_checked_in_proof_ledger_names_only_applicable_mutations() {
        let root = repo_root();
        let v = inapplicable_proof_violations(&read_proofs(&root), &root);
        assert!(v.is_empty(), "{}", v.join("\n"));
    }

    /// The script scanner must see every invocation form CI actually uses.
    /// `../scripts/doc-examples.sh` (run from `rust/`) was missed by a
    /// prefix-anchored match, which scored a CI-wired gate as absent and
    /// produced a false `weaker` verdict for `docs.examples-gate`.
    #[test]
    fn ci_script_scan_sees_every_invocation_form() {
        let root = repo_root();
        let refs = crate::ci_scan::scan_script_refs(&root, &workflow_roots(&root));
        let found: BTreeSet<&str> = refs.iter().map(|r| r.gate.as_str()).collect();
        for expect in [
            "scripts/conformance.sh",
            "scripts/doc-examples.sh",
            "scripts/example-sweep.sh",
        ] {
            assert!(
                found.contains(expect),
                "the script scanner missed `{expect}`, which .github/workflows invokes. \
                 Found: {found:?}"
            );
        }
    }

    #[test]
    fn cross_surface_ids_are_unique() {
        let mut seen = BTreeSet::new();
        for c in CROSS_CUTTING {
            assert!(seen.insert(c.id), "duplicate surface id `{}`", c.id);
        }
    }

    #[test]
    fn strength_ordering_is_the_comparison_currency() {
        assert!(Strength::None < Strength::Builds);
        assert!(Strength::Builds < Strength::Runs);
        assert!(Strength::Runs < Strength::Asserted);
        assert!(Strength::Asserted < Strength::Falsified);
        assert_eq!(max_strength(&[]), Strength::None);
        assert_eq!(
            max_strength(&[
                Ev::new("a", Strength::Builds),
                Ev::new("b", Strength::Asserted)
            ]),
            Strength::Asserted
        );
    }

    #[test]
    fn imports_parse_every_documented_form() {
        let fi = parse_imports(
            "module M exposing (..)\n\
             import Std.Log\n\
             import Sky.Core.List as L\n\
             import Std.Db exposing (Store, query)\n\
             import Std.Ui exposing (..)\n",
        );
        assert_eq!(fi.alias.get("L").map(String::as_str), Some("Sky.Core.List"));
        assert_eq!(fi.alias.get("Std.Log").map(String::as_str), Some("Std.Log"));
        assert!(fi.exposed["Std.Db"].contains("query"));
        assert!(fi.exposing_all.contains("Std.Ui"));
        // Prelude is auto-imported; a file that never names it still uses it.
        assert!(fi.exposing_all.contains("Sky.Core.Prelude"));
    }

    #[test]
    fn multiline_exposing_lists_are_not_truncated() {
        let fi = parse_imports("import Std.Db exposing\n    ( Store\n    , query\n    )\n");
        assert!(fi.exposed["Std.Db"].contains("Store"));
        assert!(fi.exposed["Std.Db"].contains("query"));
    }

    #[test]
    fn comments_and_strings_do_not_create_references() {
        let src = "-- Std.Log.println is documented here\n\
                   x = \"Std.Log.println\"\n\
                   {- Std.Log.println -}\n";
        let clean = strip_noise(src);
        assert!(!clean.contains("println"), "{clean}");
    }

    #[test]
    fn strict_requires_a_qualified_token_and_generous_does_not() {
        let surf = Surfaces {
            modules: ["Std.Log".to_string()].into_iter().collect(),
            symbols: [("Std.Log".to_string(), "println".to_string())]
                .into_iter()
                .collect(),
            by_name: [(
                "println".to_string(),
                ["Std.Log".to_string()].into_iter().collect(),
            )]
            .into_iter()
            .collect(),
        };

        let mut q = BTreeSet::new();
        let mut g = BTreeSet::new();
        refs_of_file(
            "import Std.Log\nmain = Std.Log.println \"hi\"\n",
            &surf,
            &mut q,
            &mut g,
        );
        assert_eq!(q.len(), 1, "qualified token must count as STRICT");
        assert_eq!(g.len(), 1);

        let mut q2 = BTreeSet::new();
        let mut g2 = BTreeSet::new();
        refs_of_file(
            "import Std.Log exposing (println)\nmain = println \"hi\"\n",
            &surf,
            &mut q2,
            &mut g2,
        );
        assert!(q2.is_empty(), "a bare token is NOT a strict reference");
        assert_eq!(g2.len(), 1, "a bare exposed token IS a generous reference");

        // An alias resolves for the strict rule too.
        let mut q3 = BTreeSet::new();
        let mut g3 = BTreeSet::new();
        refs_of_file(
            "import Std.Log as L\nmain = L.println \"hi\"\n",
            &surf,
            &mut q3,
            &mut g3,
        );
        assert_eq!(q3.len(), 1);
    }

    #[test]
    fn weakening_stanza_must_carry_all_four_fields() {
        let dir = std::env::temp_dir().join(format!("sky-ledger-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("removals.toml");

        std::fs::write(&p, "# nothing here\n").unwrap();
        assert!(parse_weakenings(&p).unwrap().is_empty());

        std::fs::write(
            &p,
            "[[weakening]]\nsurface = \"stdlib.Std.Csv\"\nreason = \"r\"\nowner = \"o\"\ncommit = \"c\"\n",
        )
        .unwrap();
        assert!(parse_weakenings(&p).unwrap().contains("stdlib.Std.Csv"));

        std::fs::write(&p, "[[weakening]]\nsurface = \"stdlib.Std.Csv\"\n").unwrap();
        assert!(parse_weakenings(&p)
            .unwrap_err()
            .contains("missing `reason`"));

        std::fs::write(
            &p,
            "[[weakening]]\nsurface = \"x\"\nreason = \"\"\nowner = \"o\"\ncommit = \"c\"\n",
        )
        .unwrap();
        assert!(parse_weakenings(&p)
            .unwrap_err()
            .contains("missing `reason`"));

        // A [[removal]] stanza is NOT a weakening and must not be counted as one.
        std::fs::write(
            &p,
            "[[removal]]\nsymbol = \"Std.A.b\"\nreason = \"r\"\nowner = \"o\"\ncommit = \"c\"\n",
        )
        .unwrap();
        assert!(parse_weakenings(&p).unwrap().is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn weaker_ledger() -> Ledger {
        Ledger {
            surfaces: vec![Surface {
                id: "db.postgres".into(),
                category: "db".into(),
                description: "d".into(),
                today: vec![Ev::new("old", Strength::Asserted)],
                new: vec![Ev::new("new", Strength::Runs)],
            }],
            doc: json!({ "summary": { "surfaces_covered": 0 } }),
        }
    }

    /// THE RATCHET'S RED, at the unit level: a NEW weakening with no stanza
    /// must fail, and the same surface with a stanza must pass.
    #[test]
    fn unaccounted_weakening_fails_and_a_stanza_clears_it() {
        let led = weaker_ledger();
        let clean_base = json!({
            "summary": { "surfaces_covered": 0 },
            "surfaces": [],
            "surfaces_weaker": []
        });
        let none = BTreeSet::new();
        let fails = ratchet(&led, Some(&clean_base), &none);
        assert_eq!(fails.len(), 1);
        assert!(fails[0].contains("db.postgres"), "{}", fails[0]);

        let accounted: BTreeSet<String> = ["db.postgres".to_string()].into_iter().collect();
        assert!(ratchet(&led, Some(&clean_base), &accounted).is_empty());
    }

    /// The bootstrap carve-out: with NO checked-in ledger there is no commit to
    /// name in a stanza, so the opening debt is recorded rather than signed.
    #[test]
    fn the_bootstrap_run_records_opening_debt_instead_of_demanding_signatures() {
        assert!(ratchet(&weaker_ledger(), None, &BTreeSet::new()).is_empty());
    }

    /// ...and that carve-out is not a laundering route: once a ledger exists,
    /// a weakening it does not already record fails in BOTH modes, so re-running
    /// the generator cannot accept one. Only a surface the baseline ALREADY
    /// records as weaker is carried forward.
    #[test]
    fn a_recorded_weakening_carries_forward_but_a_new_one_does_not() {
        let led = weaker_ledger();
        let base_records_it = json!({
            "summary": { "surfaces_covered": 0 },
            "surfaces": [],
            "surfaces_weaker": ["db.postgres"]
        });
        assert!(ratchet(&led, Some(&base_records_it), &BTreeSet::new()).is_empty());

        let base_records_another = json!({
            "summary": { "surfaces_covered": 0 },
            "surfaces": [],
            "surfaces_weaker": ["ui.webview"]
        });
        let fails = ratchet(&led, Some(&base_records_another), &BTreeSet::new());
        assert_eq!(fails.len(), 1);
        assert!(fails[0].contains("db.postgres"), "{}", fails[0]);
    }

    #[test]
    fn a_fall_in_covered_surfaces_fails_and_a_rise_does_not() {
        let led = Ledger {
            surfaces: Vec::new(),
            doc: json!({ "summary": { "surfaces_covered": 40 } }),
        };
        let none = BTreeSet::new();
        let base_higher = json!({ "summary": { "surfaces_covered": 41 }, "surfaces": [] });
        let fails = ratchet(&led, Some(&base_higher), &none);
        assert_eq!(fails.len(), 1);
        assert!(fails[0].contains("COVERED SURFACES FELL"), "{}", fails[0]);

        let base_lower = json!({ "summary": { "surfaces_covered": 39 }, "surfaces": [] });
        assert!(ratchet(&led, Some(&base_lower), &none).is_empty());
    }

    #[test]
    fn a_per_surface_cover_new_drop_fails() {
        let led = Ledger {
            surfaces: vec![Surface {
                id: "lsp".into(),
                category: "tooling".into(),
                description: "d".into(),
                today: vec![Ev::new("old", Strength::None)],
                new: vec![Ev::new("new", Strength::Asserted)],
            }],
            doc: json!({ "summary": { "surfaces_covered": 1 } }),
        };
        let none = BTreeSet::new();
        let base = json!({
            "summary": { "surfaces_covered": 1 },
            "surfaces": [ { "id": "lsp", "cover_new": { "strength": 4 } } ]
        });
        let fails = ratchet(&led, Some(&base), &none);
        assert_eq!(fails.len(), 1);
        assert!(fails[0].contains("COVER_NEW REGRESSED"), "{}", fails[0]);
        assert!(fails[0].contains("Falsified -> Asserted"), "{}", fails[0]);
    }

    /// G-2: the `cli-verbs` member is credited only with the fixtures its
    /// gate's flow file loads. Std.Nav's fixture (`nav-cmds`) is loaded by
    /// `spa_split_flow`, so Std.Nav is credited to that flow at `Asserted`,
    /// never to `cli-verbs` at `Falsified`.
    #[test]
    fn a_fixture_is_credited_to_the_flow_that_loads_it() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../..")
            .canonicalize()
            .unwrap();
        let led = compute(&root).expect("compute the ledger");
        let nav = led
            .surfaces
            .iter()
            .find(|s| s.id == "stdlib.Std.Nav")
            .expect("a Std.Nav row");
        let by: Vec<&str> = nav.new.iter().map(|e| e.by.as_str()).collect();
        assert!(
            !by.iter().any(|b| b.contains("apps:cli-verbs")),
            "cli-verbs does not run spa_split_flow: {by:?}"
        );
        assert!(
            by.iter().any(|b| b.contains("flow:spa_split_flow")),
            "the flow that loads nav-cmds is credited: {by:?}"
        );
    }

    /// G-2: a `[[correction]]` lets a surface stand below the checked-in
    /// ledger at exactly the corrected strength (a false credit removed); any
    /// other fall still fails, and a correction that no longer matches the
    /// recomputed strength is stale.
    #[test]
    fn a_correction_licenses_exactly_the_corrected_strength() {
        let led = Ledger {
            surfaces: vec![Surface {
                id: "stdlib.Std.Nav".into(),
                category: "stdlib".into(),
                description: "d".into(),
                today: vec![Ev::new("old", Strength::None)],
                new: vec![Ev::new("new", Strength::Asserted)],
            }],
            doc: json!({ "summary": { "surfaces_covered": 1 } }),
        };
        let base = json!({
            "summary": { "surfaces_covered": 1 },
            "surfaces": [ { "id": "stdlib.Std.Nav", "cover_new": { "strength": 4 } } ]
        });
        let none = BTreeSet::new();
        let at = |n: u8| -> BTreeMap<String, u8> {
            [("stdlib.Std.Nav".to_string(), n)].into_iter().collect()
        };
        assert!(ratchet_with_corrections(&led, Some(&base), &none, &at(3)).is_empty());
        let fails = ratchet_with_corrections(&led, Some(&base), &none, &at(2));
        assert!(
            fails.iter().any(|f| f.contains("STALE CORRECTION"))
                && fails.iter().any(|f| f.contains("COVER_NEW REGRESSED")),
            "{fails:?}"
        );
        let dir = std::env::temp_dir().join(format!("sky-corr-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let toml = dir.join("removals.toml");
        std::fs::write(
            &toml,
            "[[correction]]\nsurface = \"stdlib.Std.Nav\"\nstrength = \"Asserted\"\nreason = \"r\"\nowner = \"o\"\ncommit = \"c\"\n",
        )
        .unwrap();
        assert_eq!(parse_corrections(&toml).unwrap(), at(3));
        std::fs::write(
            &toml,
            "[[correction]]\nsurface = \"x\"\nstrength = \"Asserted\"\n",
        )
        .unwrap();
        assert!(parse_corrections(&toml)
            .unwrap_err()
            .contains("missing `reason`"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_deprecated_front_door_cover_new_drop_is_exempt() {
        let none = BTreeSet::new();
        // A deprecated front door whose cover_new fell Falsified -> Runs — as its
        // last direct consumer migrated to Std.App — does NOT fire the ratchet.
        let dep = Ledger {
            surfaces: vec![Surface {
                id: "stdlib.Std.Webview".into(),
                category: "stdlib".into(),
                description: "d".into(),
                today: vec![Ev::new("old", Strength::Runs)],
                new: vec![Ev::new("new", Strength::Runs)],
            }],
            doc: json!({ "summary": { "surfaces_covered": 1 } }),
        };
        let dep_base = json!({
            "summary": { "surfaces_covered": 1 },
            "surfaces": [ { "id": "stdlib.Std.Webview", "cover_new": { "strength": 4 } } ]
        });
        assert!(
            ratchet(&dep, Some(&dep_base), &none).is_empty(),
            "a deprecated front door's cover_new fall must be exempt"
        );
        // The exemption is narrow: a NON-deprecated stdlib surface with the same
        // drop still ratchets.
        let other = Ledger {
            surfaces: vec![Surface {
                id: "stdlib.Std.Ui".into(),
                category: "stdlib".into(),
                description: "d".into(),
                today: vec![Ev::new("old", Strength::Runs)],
                new: vec![Ev::new("new", Strength::Runs)],
            }],
            doc: json!({ "summary": { "surfaces_covered": 1 } }),
        };
        let other_base = json!({
            "summary": { "surfaces_covered": 1 },
            "surfaces": [ { "id": "stdlib.Std.Ui", "cover_new": { "strength": 4 } } ]
        });
        assert!(
            !ratchet(&other, Some(&other_base), &none).is_empty(),
            "a non-deprecated surface's cover_new fall must still fail"
        );
    }

    #[test]
    fn a_deprecated_front_door_leaving_the_covered_tally_is_exempt() {
        let none = BTreeSet::new();
        // Covered 1 -> 0 because a deprecated front door fell below Asserted; the
        // summary ratchet discounts it and does NOT fire.
        let led = Ledger {
            surfaces: vec![Surface {
                id: "stdlib.Std.Webview".into(),
                category: "stdlib".into(),
                description: "d".into(),
                today: vec![Ev::new("t", Strength::Runs)],
                new: vec![Ev::new("n", Strength::Runs)],
            }],
            doc: json!({ "summary": { "surfaces_covered": 0 } }),
        };
        let base = json!({
            "summary": { "surfaces_covered": 1 },
            "surfaces": [ { "id": "stdlib.Std.Webview", "cover_new": { "strength": 4 } } ]
        });
        assert!(
            ratchet(&led, Some(&base), &none).is_empty(),
            "a deprecated front door leaving the covered tally must be exempt"
        );
        // A NON-deprecated surface leaving the tally still fails.
        let other = Ledger {
            surfaces: vec![Surface {
                id: "stdlib.Std.Ui".into(),
                category: "stdlib".into(),
                description: "d".into(),
                today: vec![Ev::new("t", Strength::Runs)],
                new: vec![Ev::new("n", Strength::Runs)],
            }],
            doc: json!({ "summary": { "surfaces_covered": 0 } }),
        };
        let other_base = json!({
            "summary": { "surfaces_covered": 1 },
            "surfaces": [ { "id": "stdlib.Std.Ui", "cover_new": { "strength": 4 } } ]
        });
        assert!(
            ratchet(&other, Some(&other_base), &none)
                .iter()
                .any(|f| f.contains("COVERED SURFACES FELL")),
            "a non-deprecated surface leaving the tally must fail"
        );
    }

    /// A surface that vanishes is a drop to nothing, not a free pass.
    #[test]
    fn a_disappearing_surface_is_a_regression() {
        let led = Ledger {
            surfaces: Vec::new(),
            doc: json!({ "summary": { "surfaces_covered": 0 } }),
        };
        let base = json!({
            "summary": { "surfaces_covered": 0 },
            "surfaces": [ { "id": "db.postgres", "cover_new": { "strength": 3 } } ]
        });
        let fails = ratchet(&led, Some(&base), &BTreeSet::new());
        assert_eq!(fails.len(), 1);
        assert!(fails[0].contains("surface disappeared"), "{}", fails[0]);
    }

    /// HOLE 2 (weakening half). A `[[weakening]]` only authorises a surface that
    /// is ACTUALLY weaker. The audit added `surface.that.never.existed` (all
    /// fields present) and `coverage-ledger --check` stayed PASS because only
    /// field presence was validated. A stanza naming a non-existent OR
    /// full-strength surface must now be reported stale.
    #[test]
    fn a_weakening_for_a_nonexistent_or_full_strength_surface_is_stale() {
        let mk = |id: &str, today: Strength, new: Strength| Surface {
            id: id.to_string(),
            category: "test".into(),
            description: String::new(),
            today: vec![Ev::new("t", today)],
            new: vec![Ev::new("n", new)],
        };
        let surfaces = vec![
            mk("s.weak", Strength::Asserted, Strength::Runs), // weaker
            mk("s.full", Strength::Runs, Strength::Asserted), // stronger
        ];

        // A stanza for the genuinely-weaker surface: no violation.
        let ok: BTreeSet<String> = ["s.weak".to_string()].into_iter().collect();
        assert!(stale_weakening_violations(&surfaces, &ok).is_empty());

        // A stanza for a surface that does not exist: stale (the audit's case).
        let ghost: BTreeSet<String> = ["surface.that.never.existed".to_string()]
            .into_iter()
            .collect();
        let v = stale_weakening_violations(&surfaces, &ghost);
        assert_eq!(v.len(), 1, "{v:?}");
        assert!(v[0].contains("STALE WEAKENING"), "{}", v[0]);
        assert!(v[0].contains("names no surface"), "{}", v[0]);

        // A stanza for a full-strength (stronger) surface: stale.
        let full: BTreeSet<String> = ["s.full".to_string()].into_iter().collect();
        let v = stale_weakening_violations(&surfaces, &full);
        assert_eq!(v.len(), 1, "{v:?}");
        assert!(v[0].contains("not `weaker`"), "{}", v[0]);

        // No stanzas: the current healthy state, no violation.
        assert!(stale_weakening_violations(&surfaces, &BTreeSet::new()).is_empty());
    }

    /// `scripts/conformance.sh` is the load-bearing premise behind giving the
    /// `tests/<Sub>` suites strength 0: it cds to `tests/conformance` and globs
    /// `tests/*Test.sky` relative to THAT, so nothing outside
    /// `tests/conformance/tests/` is ever executed. If the script gains a
    /// broader glob, the ledger's claim becomes false and this test says so.
    #[test]
    fn conformance_runner_still_only_globs_the_conformance_project() {
        let src = std::fs::read_to_string(repo_root().join("scripts/conformance.sh")).unwrap();
        assert!(
            src.contains("PROJ=\"$ROOT/tests/conformance\""),
            "conformance.sh no longer pins PROJ to tests/conformance"
        );
        assert!(
            src.contains("for suite in tests/*Test.sky"),
            "conformance.sh no longer globs tests/*Test.sky relative to PROJ"
        );
    }

    #[test]
    fn rust_string_literals_recover_the_emitted_sky_source() {
        let rs = "let s = \"module M exposing (main)\\n\\n\\\n                   import Std.Log exposing (println)\\n\";";
        let out = rust_string_literals(rs);
        assert!(out.contains("import Std.Log exposing (println)"), "{out}");
    }

    #[test]
    fn member_parser_reads_the_membership_authority() {
        let members = parse_members(&repo_root().join("apps/manifest.toml")).unwrap();
        assert!(members.len() >= 7, "only {} members parsed", members.len());
        assert!(members
            .iter()
            .any(|m| m.get("name").map(String::as_str) == Some("ledger")
                && m.get("path").map(String::as_str) == Some("apps/ledger")));
        // Member D deliberately reuses an examples/ path; the ledger's
        // path-keyed ownership depends on that staying true.
        assert!(members
            .iter()
            .any(|m| m.get("path").map(String::as_str) == Some("examples/13-skyshop")));
    }

    /// A stale ledger whose only change is a detail field (here a unit's
    /// `sky_files`, the field a textual merge of two branches that each added a
    /// fixture left at 188 when the merged tree held 189) must NAME that field
    /// with both values. It used to print "a detail field differs" and nothing
    /// else, which sent the reader hunting for nondeterminism.
    #[test]
    fn stale_diff_names_a_detail_field_with_old_and_new_values() {
        let unit = |n: u64| json!({ "id": "apps:cli-verbs", "path": "rust/crates/sky/tests", "sky_files": n });
        let base = json!({
            "summary": {}, "surfaces": [], "gates": {},
            "units": [ { "id": "apps:bundled", "sky_files": 14 }, unit(188) ],
            "uncovered": { "by_module": { "Std.Ui": { "symbols": ["a", "b"] } } },
        });
        let cur = json!({
            "summary": {}, "surfaces": [], "gates": {},
            "units": [ { "id": "apps:aaa-new", "sky_files": 1 }, { "id": "apps:bundled", "sky_files": 14 }, unit(189) ],
            "uncovered": { "by_module": { "Std.Ui": { "symbols": ["a", "c"] } } },
        });
        let diff = stale_diff(&base, &cur);
        for want in [
            "units[id=apps:cli-verbs].sky_files: 188 -> 189",
            "units[id=apps:aaa-new]: (added)",
            "uncovered.by_module.Std.Ui.symbols: + \"c\"",
            "uncovered.by_module.Std.Ui.symbols: - \"b\"",
        ] {
            assert!(diff.contains(want), "missing `{want}` in:\n{diff}");
        }
        // Matched by id: the inserted unit must not report `apps:bundled`.
        assert!(!diff.contains("apps:bundled"), "{diff}");
    }

    /// The detail listing is bounded: a wholesale change prints at most
    /// `MAX_DETAIL_LINES` differences and says how many it left out.
    #[test]
    fn stale_diff_detail_output_is_bounded() {
        let many = |off: u64| -> Value {
            Value::Array(
                (0..500)
                    .map(|i| json!({ "id": format!("u{i:03}"), "sky_files": i + off }))
                    .collect(),
            )
        };
        let base = json!({ "summary": {}, "gates": {}, "units": many(0) });
        let cur = json!({ "summary": {}, "gates": {}, "units": many(1) });
        let diff = stale_diff(&base, &cur);
        let shown = diff.lines().filter(|l| l.contains("sky_files")).count();
        assert_eq!(shown, MAX_DETAIL_LINES, "{diff}");
        assert!(
            diff.contains(&format!(
                "and {} more difference(s)",
                500 - MAX_DETAIL_LINES
            )),
            "{diff}"
        );
    }

    fn git(dir: &Path, args: &[&str]) {
        let st = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .status()
            .expect("git runs");
        assert!(st.success(), "git {args:?} failed");
    }

    fn write(root: &Path, rel: &str, body: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    /// The ledger's unit set is a function of TRACKED files only. Planting
    /// build outputs, gitignored files and untracked scratch sources in a
    /// checkout — what a fixture build, an example run or a local experiment
    /// leaves behind — must not move a single unit, or `--check` passes in one
    /// checkout and fails in another (CI's fresh clone). The last step tracks
    /// one planted file and asserts the count DOES move, so the test cannot pass
    /// by never seeing files at all.
    #[test]
    fn units_are_a_function_of_tracked_files_only() {
        let root = std::env::temp_dir().join(format!(
            "sky-ledger-tracked-{}-{}",
            (u64::from(std::process::id()) << 32) | {
                static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            },
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "-q"]);
        let main = "module Main exposing (main)\n\nimport Std.Log exposing (println)\n\nmain =\n    println \"hi\"\n";
        write(
            &root,
            "apps/manifest.toml",
            "[[member]]\nname = \"cli-verbs\"\npath = \"rust/crates/sky/tests\"\ngate = \"cli-verbs\"\n",
        );
        write(
            &root,
            "examples/01-hello/sky.toml",
            "[app]\nname = \"hello\"\n",
        );
        write(&root, "examples/01-hello/src/Main.sky", main);
        write(&root, "rust/crates/sky/tests/fixtures/f/src/Main.sky", main);
        write(&root, "rust/crates/sky/tests/a_flow.rs", "// flow\n");
        write(&root, "tests/core/ListTest.sky", main);
        write(&root, "tests/conformance/sky.toml", "[app]\n");
        write(&root, "tests/conformance/src/Main.sky", main);
        write(
            &root,
            "rust/crates/xtask/src/corpus/gen.rs",
            "const S: &str = \"x\";\n",
        );
        write(&root, ".gitignore", "build/\n");
        git(&root, &["add", "-A"]);

        let surf = Surfaces {
            modules: ["Std.Log".to_string()].into_iter().collect(),
            symbols: [("Std.Log".to_string(), "println".to_string())]
                .into_iter()
                .collect(),
            by_name: BTreeMap::new(),
        };
        let snapshot = || -> Vec<(String, usize, usize, Vec<String>)> {
            let tracked = TrackedSources::load(&root).expect("git ls-files");
            let mut units = enumerate_units(&root, &tracked, &surf).expect("units");
            units.sort_by(|a, b| a.id.cmp(&b.id));
            units
                .iter()
                .map(|u| {
                    (
                        u.id.clone(),
                        u.files,
                        u.imports.len(),
                        u.toml_sections.iter().cloned().collect(),
                    )
                })
                .collect()
        };
        let before = snapshot();
        let fixture_files = |s: &[(String, usize, usize, Vec<String>)]| {
            s.iter().find(|u| u.0 == "apps:cli-verbs").unwrap().1
        };
        assert_eq!(fixture_files(&before), 1, "{before:?}");
        assert!(
            before.iter().any(|u| u.0 == "examples/01-hello"),
            "{before:?}"
        );

        // Build outputs, gitignored output, untracked scratch sources.
        for rel in [
            "rust/crates/sky/tests/fixtures/f/.skyapp/web/src/Main.sky",
            "rust/crates/sky/tests/fixtures/f/.split/client/src/Main.sky",
            "rust/crates/sky/tests/fixtures/f/build/Gen.sky",
            "rust/crates/sky/tests/fixtures/g/src/Main.sky",
            "examples/01-hello/src/Scratch.sky",
            "examples/01-hello/sky-out/Emitted.sky",
            "examples/99-scratch/src/Main.sky",
            "tests/scratch/FooTest.sky",
            "tests/conformance/src/Extra.sky",
        ] {
            write(&root, rel, main);
        }
        write(&root, "examples/99-scratch/sky.toml", "[app]\n");
        write(
            &root,
            "rust/crates/xtask/src/corpus/scratch.rs",
            "const S: &str = \"import Std.Log\";\n",
        );
        write(&root, "rust/crates/sky/tests/scratch_flow.rs", "// flow\n");
        assert_eq!(
            snapshot(),
            before,
            "an untracked or ignored file moved the ledger"
        );

        // Tracking one of them is a real change, and the ledger sees it.
        git(
            &root,
            &["add", "rust/crates/sky/tests/fixtures/g/src/Main.sky"],
        );
        assert_eq!(fixture_files(&snapshot()), 2);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn tracked_sources_listing_helpers() {
        let t = TrackedSources::from_paths([
            "examples/a/sky.toml",
            "examples/a/src/Main.sky",
            "examples/b/README.md",
            "examples/top.md",
            "tests/x/sky-out/Gen.sky",
            "tests/x/y/ZTest.sky",
        ]);
        assert_eq!(
            t.subdirs("examples").into_iter().collect::<Vec<_>>(),
            vec!["a".to_string(), "b".to_string()]
        );
        assert_eq!(
            t.children("examples").collect::<Vec<_>>(),
            vec!["examples/top.md"]
        );
        assert!(t.has_under("examples/a/src") && !t.has_under("examples/b/src"));
        // A tracked file under a generated directory name is still skipped.
        assert_eq!(
            t.sky_files(Path::new("/r"), "tests/x"),
            vec![PathBuf::from("/r/tests/x/y/ZTest.sky")]
        );
    }
}
