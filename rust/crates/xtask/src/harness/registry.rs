//! The gate registry — the single membership authority.
//!
//! **Rows are rendered from this table, not from the run's results** (v2 §7.2).
//! A gate cannot disappear by not executing; if it did not run, it renders
//! `NOT RUN` and the suite renders `UNKNOWN`. That single property kills the
//! "SKIP counted as pass" class at the root.
//!
//! Every gate declares, and cannot omit:
//!   * `name` — stable id, referenced from CI
//!   * `tier` — when it runs (declared, never chosen at runtime; v2 §7.2's
//!     deletion of `DEGRADED` depends on this)
//!   * `platforms` — where it is applicable
//!   * `budget_s` — the wall-clock ceiling the harness enforces by `killpg`
//!   * `expected` — the **exact** assertion count (never a `>=`; v2 §7.4)
//!   * `mutations` — **at least one** falsifying mutation, enforced at
//!     compile time by [`Mutations::new`]

use super::bodies;
use std::path::PathBuf;

/// When a gate runs. Declared in the registry, never chosen at runtime.
#[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord)]
pub enum Tier {
    /// local pre-commit, ≤ 60 s
    T0,
    /// per-push / PR
    T1,
    /// merge queue
    T2,
    /// nightly
    T3,
    /// pre-release
    T4,
    /// Harness self-verification. Never part of a product tier; exercised by
    /// `cargo test -p xtask` and by `--only`.
    SelfTest,
}

impl Tier {
    pub fn label(self) -> &'static str {
        match self {
            Tier::T0 => "T0",
            Tier::T1 => "T1",
            Tier::T2 => "T2",
            Tier::T3 => "T3",
            Tier::T4 => "T4",
            Tier::SelfTest => "self",
        }
    }

    pub fn parse(s: &str) -> Option<Tier> {
        Some(match s.to_ascii_lowercase().as_str() {
            "t0" => Tier::T0,
            "t1" => Tier::T1,
            "t2" => Tier::T2,
            "t3" => Tier::T3,
            "t4" => Tier::T4,
            "self" | "selftest" => Tier::SelfTest,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Platform {
    Linux,
    Macos,
    Windows,
}

impl Platform {
    /// The platform this binary is running on.
    pub fn current() -> Platform {
        if cfg!(target_os = "macos") {
            Platform::Macos
        } else if cfg!(target_os = "windows") {
            Platform::Windows
        } else {
            Platform::Linux
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Platform::Linux => "linux",
            Platform::Macos => "macos",
            Platform::Windows => "windows",
        }
    }
}

/// A non-empty platform applicability set.
///
/// Empty is rejected at compile time for the same reason an empty mutation set
/// is: a gate applicable nowhere is `verified nowhere`, which is exactly the
/// `11-fyne-stopwatch` state the mandate exists to make inexpressible.
pub struct Platforms(&'static [Platform]);

impl Platforms {
    pub const fn new(p: &'static [Platform]) -> Platforms {
        assert!(
            !p.is_empty(),
            "a gate applicable on no platform is verified nowhere"
        );
        Platforms(p)
    }

    pub fn contains(&self, p: Platform) -> bool {
        let mut i = 0;
        while i < self.0.len() {
            if self.0[i] as u8 == p as u8 {
                return true;
            }
            i += 1;
        }
        false
    }

    pub fn labels(&self) -> Vec<&'static str> {
        self.0.iter().map(|p| p.label()).collect()
    }
}

/// Every platform. The common case.
pub const ALL_PLATFORMS: Platforms =
    Platforms::new(&[Platform::Linux, Platform::Macos, Platform::Windows]);
/// Unix only — anything that depends on `killpg`, PTYs, or POSIX shell.
pub const UNIX: Platforms = Platforms::new(&[Platform::Linux, Platform::Macos]);
pub const MACOS: Platforms = Platforms::new(&[Platform::Macos]);

/// How a gate's source is perturbed to prove its assertion is live.
#[derive(Clone, Copy, Debug)]
pub enum MutationKind {
    /// Replace the **first** occurrence of `from` with `to` in `path`
    /// (repo-relative). Applying a mutation whose `from` is absent, or occurs
    /// more than once, is a hard error — a mutation that silently did nothing
    /// would report `VACUOUS` and be read as a gate defect.
    ReplaceOnce {
        path: &'static str,
        from: &'static str,
        to: &'static str,
    },
    /// Change nothing. **Only** legitimate for the canary (v2 §7.5): a correct
    /// falsifier runner must report `VACUOUS` for a no-op patch, and a runner
    /// that reports `PROVEN` has answered "green" without looking.
    NoOp,
}

#[derive(Clone, Copy, Debug)]
pub struct Mutation {
    pub id: &'static str,
    pub description: &'static str,
    pub kind: MutationKind,
}

/// A **non-empty** set of falsifying mutations.
///
/// `Mutations::new(&[])` fails the **build**, not a test — the constructor is
/// `const fn`, every call site is a `const` item, and a `const`-evaluated
/// `assert!` is a compile error. This is the one property adopted wholesale
/// from the BlueDB precedent, and it is genuinely good: a gate that ships
/// without a way to falsify it cannot exist.
pub struct Mutations(&'static [Mutation]);

impl Mutations {
    pub const fn new(m: &'static [Mutation]) -> Mutations {
        assert!(
            !m.is_empty(),
            "every gate must declare at least one falsifying mutation \
             (a gate that cannot fail is worse than no gate)"
        );
        Mutations(m)
    }

    pub fn as_slice(&self) -> &'static [Mutation] {
        self.0
    }
}

/// What the falsifier runner must observe for this gate.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Expect {
    /// The normal contract: under its mutation the gate must go **red**.
    Falsifiable,
    /// The canary's contract: under its no-op patch the gate must stay green,
    /// so the runner must report `VACUOUS`. Reporting `PROVEN` here is a
    /// **harness failure**, not a gate failure.
    Vacuous,
}

/// Context handed to a gate body. Bodies run in a child process, so this is
/// deliberately tiny — anything larger belongs in a file the body reads.
pub struct GateCtx {
    pub repo_root: PathBuf,
}

/// What a gate body reports.
///
/// `assertions` is load-bearing: a body that checked nothing reports `0`, and
/// `0` is a **FAIL** (vacuous), never a pass. Bodies must count real checks,
/// not loop iterations they skipped.
pub struct GateOutcome {
    pub passed: bool,
    pub assertions: u64,
    pub detail: String,
}

impl GateOutcome {
    pub fn new(passed: bool, assertions: u64, detail: impl Into<String>) -> GateOutcome {
        GateOutcome {
            passed,
            assertions,
            detail: detail.into(),
        }
    }
}

pub type GateBody = fn(&GateCtx) -> GateOutcome;

pub struct Gate {
    pub name: &'static str,
    pub tier: Tier,
    pub platforms: Platforms,
    /// Wall-clock ceiling. On expiry the harness `killpg`s the gate's process
    /// group and records **FAIL** — never a fabricated success, and never a
    /// leaked process holding a port for the next gate.
    pub budget_s: u64,
    /// The **exact** number of assertions this gate must report.
    ///
    /// Exact, never `>=`. `ty/tests/reject.rs` USED to assert `>= 13` against an
    /// actual 63 — deleting 50 corpus files kept it green. Both reject faces now
    /// read the exact count from `ty::reject_corpus::EXPECTED_CORPUS_FILES`, so
    /// a shrinking corpus is a build failure with an actionable message.
    pub expected: u64,
    pub mutations: Mutations,
    pub expect: Expect,
    pub body: GateBody,
    pub summary: &'static str,
}

/// The shard gates that together run the behavioural corpus, in shard order:
/// `CORPUS_SHARD_GATES[k]` runs every behavioural case whose index is `k` mod
/// [`bodies::CORPUS_SHARDS`]. The coverage ledger scores them as ONE logical
/// gate, `corpus`, at the strength of the weakest shard; CI must run all of
/// them (`tests/workflows_parse.rs`).
pub const CORPUS_SHARD_GATES: &[&str] = &["corpus-1", "corpus-2", "corpus-3", "corpus-4"];

/// The falsifying mutations of one corpus shard gate. Every shard declares the
/// same two, because each corrupts the EXPECTATION of a whole family and every
/// shard holds cases of both families (`corpus::tests::
/// every_shard_holds_the_families_its_falsifiers_corrupt`). A mutation that
/// touched one case would bite one shard only and leave the other three
/// VACUOUS; that is why the single-case `wrong-stdlib-digest` mutation of the
/// unsharded `corpus` gate became the Family-S-wide `wrong-stdlib-expectation`.
macro_rules! corpus_shard_mutations {
    ($gate:literal) => {
        Mutations::new(&[
            Mutation {
                id: concat!($gate, ".wrong-expected-value"),
                description: "corrupt the EXPECTED value the generator constructs for \
                              the record_update family, leaving the program correct; \
                              that family's value comparison must go red in this shard",
                kind: MutationKind::ReplaceOnce {
                    path: "rust/crates/xtask/src/corpus/gen.rs",
                    from: "(decls, check, format!(\"{UPDATED}/{SURVIVOR}\"))",
                    to: "(decls, check, format!(\"{UPDATED}/999\"))",
                },
            },
            // Family-specific, because the mutation above proves only that
            // `record_update` bites. Family S is the largest family, and a
            // mutation that never touches it would let it be vacuous behind a
            // PROVEN badge. The program stays correct; only the expectation the
            // generator joins for every `stdlib_edge` case gains an item no
            // program prints, so only a live value comparison can catch it.
            Mutation {
                id: concat!($gate, ".wrong-stdlib-expectation"),
                description: "append an item to the expectation Family S constructs for \
                              every stdlib_edge case, leaving each program correct; the \
                              stdlib_edge value comparisons in this shard must go red",
                kind: MutationKind::ReplaceOnce {
                    path: "rust/crates/xtask/src/corpus/stdlib.rs",
                    from: "        expected.join(\"|\"),\n    )",
                    to: "        expected.join(\"|\") + \"|999\",\n    )",
                },
            },
        ])
    };
}

/// THE registry. Membership authority for every harness run.
pub static GATES: &[Gate] = &[
    Gate {
        name: "roundtrip",
        tier: Tier::T1,
        platforms: ALL_PLATFORMS,
        budget_s: 300,
        expected: bodies::ROUNDTRIP_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "byte-exact reprint + zero ERROR nodes over every corpus .sky file",
        mutations: Mutations::new(&[Mutation {
            id: "roundtrip.error-node",
            description: "introduce an unparseable token into a corpus file; \
                          the ERROR-node assertion must go red",
            kind: MutationKind::ReplaceOnce {
                path: "examples/01-hello-world/src/Main.sky",
                from: "main =",
                to: "main ) =",
            },
        }]),
        body: bodies::roundtrip,
    },
    Gate {
        name: "sky-fmt-check",
        tier: Tier::T1,
        platforms: ALL_PLATFORMS,
        budget_s: 60,
        expected: crate::sky_fmt_check::ASSERTIONS,
        expect: Expect::Falsifiable,
        summary: "every tracked .sky/.skyi is sky fmt clean, bar a reasoned exclusion list",
        mutations: Mutations::new(&[Mutation {
            id: "sky-fmt-check.drift",
            description: "un-format one tracked Sky file; the formatted-files \
                          assertion must go red",
            kind: MutationKind::ReplaceOnce {
                path: "examples/01-hello-world/src/Main.sky",
                from: "module Main exposing (main)",
                to: "module Main exposing ( main )",
            },
        }]),
        body: bodies::sky_fmt_check,
    },
    Gate {
        name: "reject",
        tier: Tier::T1,
        platforms: ALL_PLATFORMS,
        budget_s: 900,
        expected: bodies::REJECT_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "every file in the reject corpus is rejected by the type checker",
        mutations: Mutations::new(&[Mutation {
            id: "reject.neutralise-axis",
            description: "neutralise the axis under test in one reject-corpus file \
                          so it type-checks; the rejected-count assertion must go red",
            kind: MutationKind::ReplaceOnce {
                path: "rust/crates/ty/tests/reject/corpus/arity_over_application.sky",
                from: "add 1 2 3",
                to: "add 1 2",
            },
        }, Mutation {
            // v0.33.0: the head-only check counted a tuple head as covering,
            // so `( True, _ ) | ( _, True )` passed. Restore that in the
            // usefulness engine; the `case_*.sky` tuple fixtures go unrejected.
            id: "reject.tuple-covers",
            description: "lower every tuple pattern to a wildcard in the usefulness \
                          engine; the rejected-count assertion must go red",
            kind: MutationKind::ReplaceOnce {
                path: "rust/crates/ty/src/usefulness.rs",
                from: "            Pattern::Tuple(xs) => Pat::Con {",
                to: "            Pattern::Tuple(_) => Pat::Wild,\n            #[allow(unreachable_patterns)]\n            Pattern::Tuple(xs) => Pat::Con {",
            },
        }]),
        body: bodies::reject,
    },
    Gate {
        name: "stdlib-bodies",
        tier: Tier::T1,
        platforms: ALL_PLATFORMS,
        budget_s: 60,
        expected: bodies::STDLIB_BODIES_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "every sky-stdlib module body type-checks (a build trusts stdlib signatures)",
        // The defect that motivated the gate: a stdlib record literal that lacks
        // a field its annotated type requires. `toolRespCodec : Codec
        // Provider.ToolResponse` with `continuation` dropped from its `ToolCall`
        // witness built clean and emitted a codec that loses the field.
        mutations: Mutations::new(&[Mutation {
            id: "stdlib-bodies.record-missing-field",
            description: "drop a required field from a record literal in a stdlib \
                          body; the every-body-type-checks assertion must go red",
            kind: MutationKind::ReplaceOnce {
                path: "sky-stdlib/Std/Ai/Agent.sky",
                from: "arguments = \"\", continuation = Nothing } ]",
                to: "arguments = \"\" } ]",
            },
        }]),
        body: bodies::stdlib_bodies,
    },
    Gate {
        name: "conformance",
        tier: Tier::T1,
        platforms: UNIX,
        budget_s: 2400,
        expected: bodies::CONFORMANCE_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "stdlib behavioural conformance suites (Sky source, real runtime)",
        mutations: Mutations::new(&[Mutation {
            id: "conformance.break-expectation",
            description: "corrupt one conformance expectation; the suite's own \
                          assertion must go red and the wrapper must see it in JSON",
            kind: MutationKind::ReplaceOnce {
                path: "tests/conformance/tests/MathConformanceTest.sky",
                from: "Test.equal 3 (Math.min 3 7)",
                to: "Test.equal 4 (Math.min 3 7)",
            },
        }]),
        body: bodies::conformance,
    },
    Gate {
        name: "verify-cli",
        tier: Tier::T1,
        platforms: UNIX,
        budget_s: 2400,
        expected: bodies::VERIFY_CLI_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "CLI/TUI examples start, produce expected output, and do not panic",
        mutations: Mutations::new(&[Mutation {
            id: "verify-cli.drop-expected-output",
            description: "change the greeting 01-hello-world prints; the \
                          expected-substring assertion must go red",
            kind: MutationKind::ReplaceOnce {
                path: "examples/01-hello-world/src/Main.sky",
                from: "\"Hello",
                to: "\"Goodbye",
            },
        }]),
        body: bodies::verify_cli,
    },
    Gate {
        name: "sky-verify",
        tier: Tier::T1,
        platforms: UNIX,
        budget_s: 2400,
        expected: bodies::SKY_VERIFY_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "`sky verify` over every examples/* project that owns a tests/ suite",
        mutations: Mutations::new(&[Mutation {
            id: "sky-verify.break-a-suite",
            description: "corrupt one assertion in an examples/*/tests suite; \
                          `sky verify`'s test phase must go red",
            kind: MutationKind::ReplaceOnce {
                path: "examples/35-composite-generics/tests/CompositeGenericsTest.sky",
                from: "Test.equal 12055 (Compute.amountToCents \"120.55\")",
                to: "Test.equal 12056 (Compute.amountToCents \"120.55\")",
            },
        }]),
        body: bodies::sky_verify,
    },
    Gate {
        name: "spa-diff-fuzz",
        tier: Tier::T2,
        platforms: UNIX,
        budget_s: 600,
        expected: bodies::SPA_DIFF_FUZZ_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "Sky.Spa differential split fuzzer: split leg == direct update over random (Model, Msg)",
        mutations: Mutations::new(&[
            Mutation {
                id: "spa-diff-fuzz.drop-msgarg-rename",
                description: "make the Msg-reconstruct read a colliding arg under its BARE wire \
                              name (ignore the spaMsgArg_ rename); the harness still COMPILES but \
                              SetScaleArg's split leg reads the OLD model field, so its split-vs-\
                              direct comparison must go red (the Msg-arg-collision class)",
                kind: MutationKind::ReplaceOnce {
                    path: "rust/crates/project/src/spa_split.rs",
                    from: "format!(\" p.{}\", msg_arg_wire_name(a, collides))",
                    to: "format!(\" p.{a}\")",
                },
            },
            Mutation {
                id: "spa-diff-fuzz.drop-read-field",
                description: "make the narrow server-leg reconstruct seed a read field from \
                              `init ()` instead of the request wire (`base.<f>` not `p.<f>`); \
                              spa-diff-narrow's SetCount then computes on init's count, so its \
                              split-vs-direct comparison must go red (the read-set-drop class — \
                              the shop-app basket-read bug)",
                kind: MutationKind::ReplaceOnce {
                    path: "rust/crates/project/src/spa_split.rs",
                    from: "format!(\"{sep}{f} = p.{f}\")",
                    to: "format!(\"{sep}{f} = base.{f}\")",
                },
            },
            Mutation {
                id: "spa-diff-fuzz.condition-read-dropped",
                description: "make the read-set walk skip every `if` condition; \
                              spa-readset-noneleaf's `Gated` request then drops `flag`, the \
                              split server rebuilds it from `init ()` and takes the `Cmd.none` \
                              leaf where the direct update performs, so the leaf/command \
                              comparison must go red (a read that decides the branch, with the \
                              model write unchanged)",
                kind: MutationKind::ReplaceOnce {
                    path: "rust/crates/project/src/spa_partition.rs",
                    from: "go!(*cond, false);",
                    to: "let _ = cond;",
                },
            },
            Mutation {
                id: "spa-diff-fuzz.async-arm-drops-write",
                description: "make the client copy of a planned async arm return `( model, rpc )` \
                              instead of the arm as written; the split applies no server \
                              write-set for such an arm, so its write is lost. The client-leg \
                              model comparison (spa-readset-noneleaf's `AliasCond`, \
                              spa-async-leaves' `IfWrap`, …) must go red",
                kind: MutationKind::ReplaceOnce {
                    path: "rust/crates/project/src/spa_split.rs",
                    from: "let planned_arm: &str = body;",
                    to: "let planned_arm: &str = &format!(\"( {model_param}, spaRpc_ ){}\", &body[..0]);",
                },
            },
            Mutation {
                id: "spa-diff-fuzz.async-arm-sends-on-keep",
                description: "make the client plan treat a `Cmd.none` leaf as one that needs the \
                              server; the client copy of a planned arm (spa-readset-noneleaf's \
                              `Destructured`, spa-async-leaves' `IfWrap`, …) then sends the \
                              request where the direct update's command is `Cmd.none`, so the \
                              client-leg send comparison must go red (Sky.Live sends nothing \
                              there; this replaces the v0.27.9 none-leaf-sends-rpc mutation, \
                              whose emitter the planned arm subsumes)",
                kind: MutationKind::ReplaceOnce {
                    path: "rust/crates/project/src/spa_partition.rs",
                    from: "if !matches!(leaves.as_slice(), [CmdLeaf::NoneCmd]) {",
                    to: "if !matches!(leaves.as_slice(), [CmdLeaf::Unresolvable]) {",
                },
            },
        ]),
        body: bodies::spa_diff_fuzz,
    },
    // v0.33.0 P15b: the ill-typed generator. Each welltyped program and one
    // by-construction ill-typed mutation of it; the program must be accepted
    // and the mutant rejected with the class's code (`crate::illtyped`).
    Gate {
        name: "illtyped",
        tier: Tier::T1,
        platforms: ALL_PLATFORMS,
        budget_s: 900,
        expected: bodies::ILLTYPED_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "ill-typed generator: each generated program accepted, its mutant rejected with the expected code",
        mutations: Mutations::new(&[Mutation {
            id: "illtyped.int-is-string",
            description: "make the checker unify the nominal types Int and String; the \
                          wrong-literal and wrong-ctor-arg mutants are then accepted, so \
                          the rejection assertion must go red",
                kind: MutationKind::ReplaceOnce {
                    path: "rust/crates/ty/src/unify.rs",
                    from: "if crate::nominal::same(n1.as_str(), n2.as_str()) && a1.len() == a2.len() {",
                    to: "if (crate::nominal::same(n1.as_str(), n2.as_str()) || [n1.as_str(), n2.as_str()].iter().all(|n| [\"Int\", \"String\"].iter().any(|t| n == t || n.ends_with(&format!(\".{t}\"))))) && a1.len() == a2.len() {",
                },
        }]),
        body: bodies::illtyped,
    },
    Gate {
        name: "illtyped-deep",
        tier: Tier::T3,
        platforms: ALL_PLATFORMS,
        budget_s: 3600,
        expected: bodies::ILLTYPED_DEEP_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "ill-typed generator, 1400 programs (nightly and release)",
        mutations: Mutations::new(&[Mutation {
            id: "illtyped-deep.int-is-string",
            description: "make the checker unify the nominal types Int and String; the \
                          wrong-literal and wrong-ctor-arg mutants are then accepted, so \
                          the rejection assertion must go red",
                kind: MutationKind::ReplaceOnce {
                    path: "rust/crates/ty/src/unify.rs",
                    from: "if crate::nominal::same(n1.as_str(), n2.as_str()) && a1.len() == a2.len() {",
                    to: "if (crate::nominal::same(n1.as_str(), n2.as_str()) || [n1.as_str(), n2.as_str()].iter().all(|n| [\"Int\", \"String\"].iter().any(|t| n == t || n.ends_with(&format!(\".{t}\"))))) && a1.len() == a2.len() {",
                },
        }]),
        body: bodies::illtyped_deep,
    },
    // v0.33.0 P16: the partial reference oracle for the pure core
    // (`crate::oracle`, docs/tooling/oracle.md). A small-step HIR evaluator
    // states each in-subset program's value or classified failure; the gate
    // builds the same module with the compiler and runs the Go.
    Gate {
        name: "oracle",
        tier: Tier::T1,
        platforms: UNIX,
        budget_s: 900,
        expected: bodies::ORACLE_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "partial reference oracle: the HIR evaluator and the compiled Go agree on every in-subset program",
        mutations: Mutations::new(&[Mutation {
            id: "oracle.flip-add",
            description: "turn the first checked Int + (rt.AddInt) of fixture add's emitted Go \
                          into a - (rt.SubInt) and rebuild it; the compiled program prints 38 \
                          where the oracle says 42, so the comparison must go red",
            kind: MutationKind::ReplaceOnce {
                path: "rust/crates/xtask/src/oracle/mod.rs",
                from: "const FLIP_ADD_IN_EMITTED_GO: bool = false;",
                to: "const FLIP_ADD_IN_EMITTED_GO: bool = true;",
            },
        }]),
        body: bodies::oracle,
    },
    Gate {
        name: "oracle-deep",
        tier: Tier::T3,
        platforms: UNIX,
        budget_s: 2400,
        expected: bodies::ORACLE_DEEP_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "partial reference oracle, 3000 generated programs and 450 corpus cases (nightly and release)",
        mutations: Mutations::new(&[Mutation {
            id: "oracle-deep.flip-add",
            description: "turn the first checked Int + (rt.AddInt) of fixture add's emitted Go \
                          into a - (rt.SubInt) and rebuild it; the compiled program prints 38 \
                          where the oracle says 42, so the comparison must go red",
            kind: MutationKind::ReplaceOnce {
                path: "rust/crates/xtask/src/oracle/mod.rs",
                from: "const FLIP_ADD_IN_EMITTED_GO: bool = false;",
                to: "const FLIP_ADD_IN_EMITTED_GO: bool = true;",
            },
        }]),
        body: bodies::oracle_deep,
    },
    // v0.33.0 P15b: forged RPCs against the built Sky.Spa backend.
    Gate {
        name: "spa-forge",
        tier: Tier::T1,
        platforms: UNIX,
        budget_s: 1200,
        expected: bodies::SPA_FORGE_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "sky fuzz --forge: forged read-sets from signed-out and low-privilege sessions on every /_rpc route",
        mutations: Mutations::new(&[
            Mutation {
                id: "spa-forge.guard-dropped",
                description: "make spa-forge-guard's guard let every non-admin Msg through \
                              (v0.33.0 P3); the app marks AddNote as refused for a signed-out \
                              caller, AddNote then reaches the database for one, so the forge \
                              must go red",
                kind: MutationKind::ReplaceOnce {
                    path: "rust/crates/sky/tests/fixtures/spa-forge-guard/src/Main.sky",
                    from: "        _ ->\n            signedIn model",
                    to: "        _ ->\n            Ok ()",
                },
            },
            Mutation {
                id: "spa-forge.tag-mac-ignored",
                description: "make the Sky.Spa signed-value check accept any tag of the right \
                              source (v0.33.0 P1); a forged value under a valid tag then passes \
                              on spa-signed-forge, so the forge must go red",
                kind: MutationKind::ReplaceOnce {
                    path: "runtime-go/rt/spa_trust.go",
                    from: "\t\t\tif hmac.Equal(want[:], t.mac[:]) {",
                    to: "\t\t\tif true || hmac.Equal(want[:], t.mac[:]) {",
                },
            },
            Mutation {
                id: "spa-forge.witness-ignored",
                description: "make the Sky.Spa signed-value check read a Msg argument sent with \
                              no membership witness as a member of init's list (v0.33.0 P2): \
                              spa-idor's Delete of an id in no element of its list then runs on \
                              a fresh page, so the forge must go red",
                kind: MutationKind::ReplaceOnce {
                    path: "runtime-go/rt/spa_trust.go",
                    from: "\t\te := spaCheckEntry{id: uint16(id), overCap: f[1] == spaWitnessOverCap}\n",
                    to: "\t\te := spaCheckEntry{id: uint16(id), overCap: f[1] == spaWitnessOverCap}\n\t\tif len(f) > 2 && f[1] == \"-\" {\n\t\t\tf[1] = f[2]\n\t\t}\n",
                },
            },
            Mutation {
                id: "spa-forge.unsent-msg-allowed",
                description: "make the backend answer a server Msg nothing in the app builds \
                              with 200 instead of refusing it (v0.33.0 P2); spa-idor's Wipe \
                              then answers, so the forge must go red",
                kind: MutationKind::ReplaceOnce {
                    path: "runtime-go/rt/spa_trust.go",
                    from: "return spaRefusal(400, \"spa_unsent\"",
                    to: "return spaRefusal(200, \"spa_unsent\"",
                },
            },
            Mutation {
                id: "spa-forge.literal-set-ignored",
                description: "make the literal-set check accept any value (v0.33.0 P2); \
                              spa-idor's Pick of a page the view never offers then runs, \
                              so the forge must go red",
                kind: MutationKind::ReplaceOnce {
                    path: "runtime-go/rt/spa_trust.go",
                    from: "\tok, _ := member.(bool)\n",
                    to: "\tok, _ := member.(bool)\n\tok = true\n",
                },
            },
        ]),
        body: bodies::spa_forge,
    },
    // ---- Layer 1: the combinatorial corpus (v2 §3) -------------------------
    Gate {
        name: "shared-world",
        tier: Tier::T1,
        platforms: ALL_PLATFORMS,
        budget_s: 600,
        expected: bodies::SHARED_WORLD_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "whole-program vs shared-world: identical verdicts, per item",
        mutations: Mutations::new(&[Mutation {
            id: "shared-world.inject-divergence",
            description: "route the shared path through the deliberately-wrong \
                          check that skips the case's body-derived passes; the \
                          per-item comparison must go red",
            kind: MutationKind::ReplaceOnce {
                path: "rust/crates/xtask/src/shared_world_gate.rs",
                from: "shared.check_case(&item.modules, &item.to_check)",
                to: "shared.check_case_injected_divergence(&item.modules, &item.to_check)",
            },
        }]),
        body: bodies::shared_world,
    },
    Gate {
        name: "corpus-manifest",
        tier: Tier::T1,
        platforms: ALL_PLATFORMS,
        budget_s: 120,
        expected: bodies::CORPUS_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "the generator and corpus/manifest.toml declare the same membership",
        mutations: Mutations::new(&[Mutation {
            id: "corpus-manifest.drift",
            description: "alter the checked-in manifest so it no longer matches \
                          what the generator produces; the membership comparison \
                          must go red",
            // A DATA mutation on purpose: it needs no rebuild, and it falsifies
            // the comparison itself rather than crashing the generator.
            kind: MutationKind::ReplaceOnce {
                path: "corpus/manifest.toml",
                // Tracks `[corpus] n_min` in corpus/manifest.toml. Growing the
                // generated corpus moves it, and `every_replace_once_mutation_
                // targets_a_real_unique_site` fails loudly when this literal no
                // longer occurs — which is how the family-R `dict_composite_key`
                // defect (+9 cases, 432 → 441) surfaced here, and the Family-S
                // shape close (+40 cases, 441 → 481) after it, and the
                // Sky.Core.Secret Family-S surface (+2 cases, 481 → 483), and
                // the Std.Image Family-S surface (+2 cases, 483 → 485), and
                // the Sky.Core.Tuple Family-S surface (+2 cases, 485 → 487),
                // and the v0.27.0 crypto/QR surfaces sign, kx, kdf, noise,
                // cpace and qr (+18 cases, 487 → 505), and the v0.27.0
                // process and watch surfaces (+5 cases, 505 → 510), and the
                // v0.27.0 canvas and terminal surfaces (+9 cases, 510 → 519),
                // and the v0.27.0 round-3 language strata as_pattern_nesting,
                // task_slot, let_polymorphism and qualified_field (+95 cases,
                // 519 → 614), and the v0.27.0 Std.Sync surface (+2 cases,
                // 614 → 616), and the v0.27.7 adt_equality stratum (+60 cases,
                // 616 → 676), and the v0.27.10 alias_ctor_collision stratum
                // (+4 cases, 676 → 680), and the v0.27.14
                // lambda_record_param stratum (+32 cases, 680 → 712), and the
                // v0.27.16 generic_alias_slot stratum (+32 cases, 712 → 744), and the
                // v0.28.0 Std.Ai surfaces (+24 cases, 744 → 768), and the
                // v0.29.0 let_mutual_recursion stratum (+36 cases, 768 → 804),
                // and the v0.29.0 Sky.Core.Array surface (+5 cases, 804 → 809), and the
                // v0.29.0 Family R defects value_cycle and regex_invalid_literal
                // (+18 cases, 809 → 827), and the v0.29.0 Std.Xml and
                // Std.Zip surfaces (+10 cases, 827 → 837), and the v0.29.0
                // Std.Office surface (+5 cases, 837 → 842), and the v0.29.0
                // Std.Image.Canvas surface (+2 cases, 842 → 844), and the
                // v0.29.6 generic_fn_record_slot stratum (+48 cases, 844 → 892),
                // and the v0.30.0 deadline surface (+2 cases, 892 → 894),
                // and the v0.30.0 breaker surface (+2 cases, 894 → 896),
                // and the v0.31.0 i18n surface (+2 cases, 896 → 898),
                // and the v0.32.0 let_bind stratum and bind-line defects
                // (+150 cases, 898 → 1048), and the v0.33.0 X-Wing hybrid KEM
                // surface (+2 cases, 1048 → 1050), and the v0.34.0 audit, totp
                // and passkey surfaces (+9 cases, 1050 → 1059), and the
                // v0.34.4 let_tail_loop stratum (+16 cases, 1059 → 1075), and
                // the v0.35.6 origin surface (+2 cases, 1075 → 1077).
                from: "n_min = 1077",
                to: "n_min = 1078",
            },
        }]),
        body: bodies::corpus_manifest,
    },
    // ---- Layer 1 families R and E ------------------------------------------
    //
    // BOTH are T1, and both can be, for the same reason: neither pays a
    // `go build`. Family R decides its verdict from `ty::check_modules`
    // in-process; family E stops at `emit_example_source` with the Go text in
    // hand. Measured on the dev host: R ≈ 13 s for 126 pairs, E ≈ 2 s for 10
    // emits. The `corpus` behavioural gate stays at T2 because it does pay
    // `c_u` = 0.70 s per case and cannot fit the T1 ceiling.
    Gate {
        name: "corpus-reject",
        tier: Tier::T1,
        platforms: ALL_PLATFORMS,
        // In-process; the ceiling is sized for a cold CI runner parsing the
        // whole stdlib once and checking 252 programs against it.
        budget_s: 600,
        expected: bodies::CORPUS_REJECT_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "reject matrix: rejection by DIAGNOSTIC CODE, each with an accepted twin",
        mutations: Mutations::new(&[
            Mutation {
                id: "corpus-reject.repair-the-defect",
                description: "repair the ill-typed side of the arity_over class so the \
                              program type-checks; the case is then ACCEPTED where it \
                              declared a rejection and the gate must go red. This is \
                              the falsifier that a boolean 'it failed' assertion would \
                              also catch",
                kind: MutationKind::ReplaceOnce {
                    path: "rust/crates/xtask/src/corpus/reject_matrix.rs",
                    from: "Side::new(ADD, \"String.fromInt (add knownName 2 3)\"),",
                    to: "Side::new(ADD, \"String.fromInt (add knownName 2)\"),",
                },
            },
            Mutation {
                id: "corpus-reject.declare-the-wrong-code",
                description: "declare `[E1001]` for the over-application class, which \
                              Rust rejects with the dedicated `[E2007]`. The program is \
                              STILL rejected, so a gate that only asserted \"it failed\" \
                              stays green — this mutation is red only because the code \
                              itself is asserted, which is the whole claim of family R",
                kind: MutationKind::ReplaceOnce {
                    path: "rust/crates/xtask/src/corpus/reject_matrix.rs",
                    from: "            \"E2007\",\n        ),",
                    to: "            \"E1001\",\n        ),",
                },
            },
            Mutation {
                id: "corpus-reject.break-the-twin",
                description: "leave the twin ill-typed for the arity_over class. The \
                              rejection half still passes; only the twin assertion \
                              fails. Without the twin the pair could not distinguish a \
                              discriminating checker from one that rejects everything",
                kind: MutationKind::ReplaceOnce {
                    path: "rust/crates/xtask/src/corpus/reject_matrix.rs",
                    from: "Side::new(ADD, \"String.fromInt (add knownName 2)\"),\n            \"E2007\",",
                    to: "Side::new(ADD, \"String.fromInt (add knownName 2 3 4)\"),\n            \"E2007\",",
                },
            },
        ]),
        body: bodies::corpus_reject,
    },
    Gate {
        name: "corpus-emit-shape",
        tier: Tier::T1,
        platforms: ALL_PLATFORMS,
        budget_s: 600,
        expected: bodies::CORPUS_EMIT_SHAPE_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "properties of the generated Go (no `go build`): no erasure, no `any` \
                  in a concrete signature, no raw `.(T)`, declared field order, \
                  fieldset selected by TYPE",
        mutations: Mutations::new(&[
            Mutation {
                id: "corpus-emit-shape.erase-the-signature",
                description: "give the record-update probe a ROW-POLYMORPHIC signature \
                              (`{ r | alpha : Int } -> { r | alpha : Int }`). Row \
                              polymorphism erases: the emitted Go becomes \
                              `func Main_bump(v_0 any) any`, so the \
                              `no-any-in-signature` property must go red. Verified by \
                              hand first — dropping the annotation entirely does NOT \
                              work, because inference recovers the concrete struct and \
                              the mutation reports VACUOUS",
                kind: MutationKind::ReplaceOnce {
                    path: "rust/crates/xtask/src/corpus/emit_shape.rs",
                    from: "format!(\"bump : {ty} -> {ty}\\nbump r =\\n    {{ r | alpha = 7 }}\\n\"),",
                    to: "format!(\"bump : {{ r | alpha : Int }} -> {{ r | alpha : Int }}\\nbump r =\\n    {{ r | alpha = 7 }}\\n\"),",
                },
            },
            Mutation {
                id: "corpus-emit-shape.assert-the-wrong-field-order",
                description: "assert the record's fields emit in a permuted order. The \
                              program is unchanged and still compiles; only the \
                              declared-order property is falsified — which is what \
                              proves the property is read from the emitted struct \
                              rather than assumed",
                kind: MutationKind::ReplaceOnce {
                    path: "rust/crates/xtask/src/corpus/emit_shape.rs",
                    from: ".map(|fs| fs == vec![\"Alpha\", \"Beta\", \"Gamma\"])",
                    to: ".map(|fs| fs == vec![\"Gamma\", \"Beta\", \"Alpha\"])",
                },
            },
            Mutation {
                id: "corpus-emit-shape.delete-the-probe-use",
                description: "stop `main` consuming the probe. Dead-code elimination \
                              then removes the function entirely and every property \
                              over it would be VACUOUSLY true — the presence probe must \
                              turn that into a FAIL rather than a pass",
                kind: MutationKind::ReplaceOnce {
                    path: "rust/crates/xtask/src/corpus/emit_shape.rs",
                    from: "main =\\n    println (String.fromInt ({call}){collider_use})\\n\"",
                    to: "main =\\n    println (String.fromInt (0){collider_use})\\n\"",
                },
            },
        ]),
        body: bodies::corpus_emit_shape,
    },
    // ---- the behavioural corpus, in four shards ----------------------------
    //
    // Was one gate, `corpus`. 1800 s held 341 cases, 3000 s held 373, 4000 s
    // held 468. At 554 cases a CI runner reached about case 350 when the
    // harness killed it at 4000 s (release run, 2026-10-14): about 11.4 s of
    // wall clock per case with the Go build cache restored, so the whole
    // corpus needs about 6,300 s on one runner and keeps growing.
    //
    // Each shard is a gate of its own, so each keeps the harness rules: an
    // exact assertion count (`bodies::corpus_shard_expected`, 139 / 139 / 138
    // / 138 at 554 cases), a killpg budget, and its own falsifier proof. A
    // shard runs every behavioural case whose index is k mod 4
    // (`corpus::shard_slice`, interleaved like `repro --shard`), so the four
    // are disjoint and their union is the corpus.
    //
    // Budget: the v0.27.9 build-speed work took the per-case cost from about
    // 11.4 s to about 0.8 s on a runner (the whole corpus, 530 cases, in 422 s:
    // release run 38922351710), so a 139-case shard needs about 110 s. 1200 s
    // keeps about ten times that, and the four together hold the 4000 s the
    // single gate had. CI runs the four in one job (release.yml
    // `gate-t2-corpus`). If a shard nears half its budget, give each shard
    // its own job before raising the budget.
    Gate {
        name: "corpus-1",
        tier: Tier::T2,
        platforms: UNIX,
        budget_s: 1200,
        expected: bodies::corpus_shard_expected(0),
        expect: Expect::Falsifiable,
        summary: "behavioural corpus shard 0 of 4: each case built + run; values compared \
                  against the generator's own",
        mutations: corpus_shard_mutations!("corpus-1"),
        body: bodies::corpus_1,
    },
    Gate {
        name: "corpus-2",
        tier: Tier::T2,
        platforms: UNIX,
        budget_s: 1200,
        expected: bodies::corpus_shard_expected(1),
        expect: Expect::Falsifiable,
        summary: "behavioural corpus shard 1 of 4: each case built + run; values compared \
                  against the generator's own",
        mutations: corpus_shard_mutations!("corpus-2"),
        body: bodies::corpus_2,
    },
    Gate {
        name: "corpus-3",
        tier: Tier::T2,
        platforms: UNIX,
        budget_s: 1200,
        expected: bodies::corpus_shard_expected(2),
        expect: Expect::Falsifiable,
        summary: "behavioural corpus shard 2 of 4: each case built + run; values compared \
                  against the generator's own",
        mutations: corpus_shard_mutations!("corpus-3"),
        body: bodies::corpus_3,
    },
    Gate {
        name: "corpus-4",
        tier: Tier::T2,
        platforms: UNIX,
        budget_s: 1200,
        expected: bodies::corpus_shard_expected(3),
        expect: Expect::Falsifiable,
        summary: "behavioural corpus shard 3 of 4: each case built + run; values compared \
                  against the generator's own",
        mutations: corpus_shard_mutations!("corpus-4"),
        body: bodies::corpus_4,
    },
    Gate {
        name: "corpus-isolation",
        tier: Tier::T2,
        platforms: UNIX,
        budget_s: 900,
        expected: bodies::CORPUS_ISOLATION_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "sampled cases give identical verdicts alone / in-batch / shuffled (v2 §3.2)",
        mutations: Mutations::new(&[Mutation {
            id: "corpus-isolation.perturb-batch",
            description: "make the batched build report a different value than the \
                          alone build; the three-way comparison must detect the \
                          divergence",
            kind: MutationKind::ReplaceOnce {
                path: "rust/crates/xtask/src/corpus/isolation.rs",
                from: "prints.push(format!(\"\\\"{id}\\\\t\\\" ++ {leaf}.checkValue\"));",
                to: "prints.push(format!(\"\\\"{id}\\\\t\\\" ++ {leaf}.checkValue ++ \\\"X\\\"\"));",
            },
        }]),
        body: bodies::corpus_isolation,
    },
    Gate {
        name: "corpus-witness",
        tier: Tier::T2,
        platforms: UNIX,
        budget_s: 900,
        expected: bodies::CORPUS_WITNESS_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "each case emits different Go from its axis-neutralised twin (v2 §4.4)",
        mutations: Mutations::new(&[Mutation {
            id: "corpus-witness.compare-against-itself",
            description: "build the 'neutralised twin' from the case's OWN axes, so \
                          the two fingerprints are identical by construction; every \
                          case must then report NOT WITNESSED",
            kind: MutationKind::ReplaceOnce {
                path: "rust/crates/xtask/src/corpus/witness.rs",
                from: "let baseline = gen::build(stratum, neutralised);",
                to: "let baseline = gen::build(stratum, &case.axes);",
            },
        }]),
        body: bodies::corpus_witness,
    },
    // ---- Layer 2: real-world projects (v2 §6) ------------------------------
    Gate {
        name: "apps-bundled",
        tier: Tier::T1,
        platforms: UNIX,
        // Three full `go build`s from a wiped slate (console, doc, and since
        // v0.28.0 the `sky ai` program). Measured ~13 s warm for the first two
        // on the dev host; the ceiling is sized for a cold CI runner
        // with no Go build cache.
        budget_s: 900,
        expected: bodies::APPS_BUNDLED_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "member F — the Sky apps shipped inside the compiler build from a wiped slate",
        mutations: Mutations::new(&[Mutation {
            id: "apps-bundled.reintroduce-missing-field",
            description: "rename the field MainTui's init supplies, so the shared \
                          Model is constructed incomplete again — the exact defect \
                          this gate found on its first run; the build assertion \
                          must go red",
            kind: MutationKind::ReplaceOnce {
                path: "sky-bundled/console/src/MainTui.sky",
                from: ", logoutUrl = \"\"",
                to: ", logoutUrlNotAField = \"\"",
            },
        }]),
        body: bodies::apps_bundled,
    },
    Gate {
        name: "cli-verbs",
        tier: Tier::T1,
        platforms: ALL_PLATFORMS,
        // The suite itself runs in ~0.1 s; the ceiling is for the `cargo test`
        // compile on a cold CI target dir.
        budget_s: 900,
        expected: bodies::CLI_VERBS_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "member G — sky CLI verbs (init/clean/watch/db/install/update/upgrade/dispatch)",
        mutations: Mutations::new(&[Mutation {
            id: "cli-verbs.break-an-expectation",
            description: "corrupt the string `sky clean` must print when there is \
                          nothing to remove; the clean test must go red and take \
                          the suite's exit status with it",
            kind: MutationKind::ReplaceOnce {
                path: "rust/crates/sky/tests/cli_verb_flow.rs",
                from: "out.contains(\"nothing to remove\")",
                to: "out.contains(\"nothing to remove NEVER\")",
            },
        }]),
        body: bodies::cli_verbs,
    },
    // ---- build speed: counted guards (wall time is the `build-perf` CI job) ---
    Gate {
        name: "build-growth-linear",
        tier: Tier::T1,
        platforms: ALL_PLATFORMS,
        // ~10 s of split + emit (no `go build`); the ceiling is for the
        // `cargo test` compile on a cold CI target dir.
        budget_s: 600,
        expected: bodies::BUILD_GROWTH_LINEAR_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "the build-speed benchmark app at N and 2N fields grows generated Sky and emitted Go linearly",
        // The mutation brings back the shape the wire dedupe removed: every
        // whole-model arm with Msg args declares its own copy of the Model's
        // field list. Generated Sky then grows as arms x fields (measured
        // 2.54x from N=80 to N=160, against 1.80x without it).
        mutations: Mutations::new(&[Mutation {
            id: "build-growth.one-model-wire-per-arm",
            description: "declare a new SpaModelWire for every whole-model arm instead \
                          of reusing the one for the same Model shape; the split's \
                          generated lines must exceed the linear bound",
            kind: MutationKind::ReplaceOnce {
                path: "rust/crates/project/src/spa_split.rs",
                from: "        if let Some(found) = self.models.get(&key) {\n            return found.clone();\n        }\n        let n = self.models.len();",
                to: "        let n = self.model_decls.len();",
            },
        }]),
        body: bodies::build_growth_linear,
    },
    Gate {
        name: "build-new-dir-compiles-nothing",
        tier: Tier::T2,
        platforms: UNIX,
        // Two `go build`s of a small Sky.Live app, the second a cache hit,
        // plus the `cargo test` compile.
        budget_s: 900,
        expected: bodies::BUILD_NEW_DIR_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "a copy of a built project in a new directory compiles zero Go packages",
        mutations: Mutations::new(&[Mutation {
            id: "build-new-dir.no-trimpath",
            description: "build without -trimpath: Go keys each package on its absolute \
                          directory again, and the copy recompiles every package",
            kind: MutationKind::ReplaceOnce {
                path: "rust/crates/project/src/go_cmd.rs",
                from: ".args(self.args_for(trimpath(), goflags));",
                to: ".args(self.args_for(false, goflags));",
            },
        }]),
        body: bodies::build_new_dir_compiles_nothing,
    },
    Gate {
        name: "apps-ledger",
        tier: Tier::T1,
        platforms: UNIX,
        // Measured: 19 s cold build, 0.08 s to listening, plus migrate + seed.
        budget_s: 900,
        expected: bodies::APPS_LEDGER_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "member A (SQLite arm) — migrations, auth, journal ordering, money residue",
        mutations: Mutations::new(&[Mutation {
            id: "apps-ledger.drop-the-ordering",
            description: "order the journal by id instead of (entry_date, id); the \
                          by-value ordering assertion must go red, because insertion \
                          order cannot produce the expected sequence",
            kind: MutationKind::ReplaceOnce {
                path: "apps/ledger/src/Repo.sky",
                from: "|> Store.orderAsc \"entryDate\"\n            |> Store.orderAsc \"id\"\n            |> Store.limit 500",
                to: "|> Store.limit 500",
            },
        }]),
        body: bodies::apps_ledger,
    },
    Gate {
        name: "apps-ledger-postgres",
        tier: Tier::T3,
        platforms: UNIX,
        budget_s: 900,
        expected: bodies::APPS_LEDGER_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "member A (Postgres arm) — identical source, identical assertions, real pgx",
        mutations: Mutations::new(&[Mutation {
            id: "apps-ledger-postgres.break-health-driver",
            description: "stop recognising a postgres:// DSN, so the app misreports \
                          which backend it is on; the arm can then no longer prove \
                          it ran against Postgres and the driver assertion must go \
                          red (the SQLite arm is unaffected, which is the point)",
            kind: MutationKind::ReplaceOnce {
                path: "apps/ledger/src/Api.sky",
                from: "String.startsWith \"postgres://\" low",
                to: "String.startsWith \"nomatch://\" low",
            },
        }]),
        body: bodies::apps_ledger_postgres,
    },
    Gate {
        name: "store-query-postgres",
        tier: Tier::T3,
        platforms: UNIX,
        // One `sky test` build (cold Go cache) plus 80 cases on PostgreSQL.
        budget_s: 900,
        expected: bodies::STORE_QUERY_POSTGRES_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "Std.Db.Store query path (aggregates, select, latestPer, text match, jsonText) on PostgreSQL",
        mutations: Mutations::new(&[Mutation {
            id: "store-query-postgres.drop-rows-err",
            description: "revert B1: drop the rows.Err() check after the dbQueryRows loop. \
                          pgx then loses the error a malformed JSON row raises after row 1, \
                          and the jsonText `a malformed JSON row is Err` case must go red",
            kind: MutationKind::ReplaceOnce {
                path: "runtime-go/rt/db_auth.go",
                from: "\t\t\tif err := rows.Err(); err != nil {\n\t\t\t\treturn Err[any, any](ErrIo(\"db.query: \" + err.Error()))\n\t\t\t}\n\t\t\treturn Ok[any, any](out)",
                to: "\t\t\treturn Ok[any, any](out)",
            },
        }]),
        body: bodies::store_query_postgres,
    },
    Gate {
        name: "apps-dispatch",
        tier: Tier::T1,
        platforms: UNIX,
        // migrate + status x2 + seed + a cold build + the worker poll windows.
        budget_s: 900,
        expected: bodies::APPS_DISPATCH_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "member H (SQLite arm) — Std.Jobs, Std.Db.Schema/Migrate, Std.Markdown, Std.Email",
        mutations: Mutations::new(&[Mutation {
            id: "apps-dispatch.swallow-the-job-failure",
            description: "make the always-failing job SUCCEED; the queue ledger then \
                          records no failure at all, and the \"a failing job is \
                          observable\" assertion must go red. This is the exact shape \
                          of a worker that swallows errors — the state the gate exists \
                          to make inexpressible",
            kind: MutationKind::ReplaceOnce {
                path: "apps/dispatch/src/Work.sky",
                from: "failHandler n =\n    Task.fail",
                to: "failHandler n =\n    alwaysOk n\n\n\nalwaysOk : Int -> Task Error ()\nalwaysOk _ =\n    Task.succeed ()\n\n\nunusedFail : Int -> Task Error ()\nunusedFail n =\n    Task.fail",
            },
        }]),
        body: bodies::apps_dispatch,
    },
    Gate {
        name: "apps-dispatch-destructive",
        tier: Tier::T1,
        platforms: UNIX,
        // One baseline migrate + one --gen, both on a scratch copy.
        budget_s: 600,
        expected: bodies::APPS_DISPATCH_DESTRUCTIVE_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "a destructive schema diff is quarantined, never applied",
        mutations: Mutations::new(&[Mutation {
            id: "apps-dispatch-destructive.rename-the-quarantine-target",
            description: "rename the column the gate drops, so the staged edit no longer \
                          matches any declaration and the diff becomes empty; the \
                          needle-present assertion must go red rather than let the gate \
                          silently test nothing",
            kind: MutationKind::ReplaceOnce {
                path: "apps/dispatch/src/Schema.sky",
                from: ", Schema.text \"detail\" |> Schema.notNull |> Schema.defaultText \"\"",
                to: ", Schema.text \"detail2\" |> Schema.notNull |> Schema.defaultText \"\"",
            },
        }]),
        body: bodies::apps_dispatch_destructive,
    },
    Gate {
        name: "apps-dispatch-postgres",
        tier: Tier::T3,
        platforms: UNIX,
        budget_s: 900,
        expected: bodies::APPS_DISPATCH_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "member H (Postgres arm) — the same source and assertions on real pgx",
        mutations: Mutations::new(&[Mutation {
            id: "apps-dispatch-postgres.break-health-driver",
            description: "stop recognising a postgres:// DSN, so the app misreports \
                          which backend it is on; the arm can no longer prove it ran \
                          against Postgres and the driver assertion must go red",
            kind: MutationKind::ReplaceOnce {
                path: "apps/dispatch/src/Api.sky",
                from: "String.startsWith \"postgres://\" low",
                to: "String.startsWith \"nomatch://\" low",
            },
        }]),
        body: bodies::apps_dispatch_postgres,
    },
    Gate {
        name: "apps-fleet",
        tier: Tier::T3,
        platforms: UNIX,
        budget_s: 900,
        expected: bodies::APPS_FLEET_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "member E — Ledger as a multi-replica topology over one shared session store",
        mutations: Mutations::new(&[Mutation {
            id: "apps-fleet.drop-the-production-gate",
            description: "run the unreachable-store probe in dev instead of \
                          production, where the runtime warns and falls back to an \
                          in-memory store instead of refusing; the silent-fallback \
                          assertion must go red",
            kind: MutationKind::ReplaceOnce {
                path: "rust/crates/xtask/src/harness/bodies.rs",
                from: "const FLEET_PROD_ENV: &str = \"production\";",
                to: "const FLEET_PROD_ENV: &str = \"\";",
            },
        }]),
        body: bodies::apps_fleet,
    },
    Gate {
        name: "apps-relay",
        tier: Tier::T1,
        platforms: UNIX,
        // Measured: 2.5 s clean rebuild + 0.16 s to first 200 + <1 s of probes.
        budget_s: 600,
        expected: bodies::APPS_RELAY_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "member B — headless HTTP: auth refusal, rate limiting, CORS, asserted live",
        mutations: Mutations::new(&[
            Mutation {
                id: "apps-relay.break-health-identity",
                description: "change the service name /health reports; the body \
                              assertion must go red (proves the gate reads the \
                              response, not just the status)",
                kind: MutationKind::ReplaceOnce {
                    path: "apps/relay/src/Handlers.sky",
                    from: "\\\"service\\\":\\\"relay\\\"",
                    to: "\\\"service\\\":\\\"not-relay\\\"",
                },
            },
            Mutation {
                id: "apps-relay.allow-private-fetch",
                description: "drop `Http.publicOnly` from the request of a caller \
                              URL; the refusal of a private address must go red",
                kind: MutationKind::ReplaceOnce {
                    path: "apps/relay/src/Handlers.sky",
                    from: "Http.defaultRequest given |> Http.publicOnly",
                    to: "Http.defaultRequest given",
                },
            },
            Mutation {
                id: "apps-relay.read-any-import-path",
                description: "read the caller's `?file=` path as given, without \
                              `File.resolveWithin` in imports/; the import probes \
                              (a name in imports/ read, a path out of it refused) \
                              must go red",
                kind: MutationKind::ReplaceOnce {
                    path: "apps/relay/src/Handlers.sky",
                    from: "File.resolveWithin importRoot path",
                    to: "Task.succeed path",
                },
            },
            Mutation {
                id: "apps-relay.join-import-path",
                description: "join the caller's `?file=` onto imports/ by text \
                              instead of `File.resolveWithin`; sample.csv is still \
                              read, so only the refusal of a path out of imports/ \
                              (PermissionDenied) can turn the gate red",
                kind: MutationKind::ReplaceOnce {
                    path: "apps/relay/src/Handlers.sky",
                    from: "File.resolveWithin importRoot path",
                    to: "Task.succeed (importRoot ++ \"/\" ++ path)",
                },
            },
            Mutation {
                id: "apps-relay.disable-rate-limiting",
                description: "raise the default bucket capacity far above the burst \
                              the gate sends, so the limiter never refuses; the \
                              429 assertion must go red",
                kind: MutationKind::ReplaceOnce {
                    path: "apps/relay/src/Config.sky",
                    from: "capacity = 5",
                    to: "capacity = 100000",
                },
            },
        ]),
        body: bodies::apps_relay,
    },
    Gate {
        name: "leak-idle",
        tier: Tier::T1,
        platforms: UNIX,
        // Measured: 167 s on the dev host for six clean builds plus four
        // rounds each and a 10 s idle window; the ceiling is for a cold Go
        // build cache on a CI runner.
        budget_s: 900,
        expected: bodies::LEAK_IDLE_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "six built Sky apps return to their goroutine, fd and heap baseline and idle CPU after load",
        mutations: Mutations::new(&[
            Mutation {
                id: "leak-idle.leak-a-goroutine-per-session",
                description: "start a task that never ends in every Sky.Live session's \
                              init, so each session leaves a goroutine behind; the \
                              goroutine assertion must go red",
                kind: MutationKind::ReplaceOnce {
                    path: "tests/leak/live/src/Main.sky",
                    from: "( { count = 0, ticks = 0 }, Cmd.none )",
                    to: "( { count = 0, ticks = 0 }, Cmd.perform (Task.spawn (Task.forever (Time.sleep 60000))) (\\_ -> Tick) )",
                },
            },
            Mutation {
                id: "leak-idle.spin-when-idle",
                description: "spawn a second worker loop that never blocks, so the \
                              process spins after load stops; the idle CPU assertion \
                              must go red",
                kind: MutationKind::ReplaceOnce {
                    path: "tests/leak/worker/src/Main.sky",
                    from: "_ <- Task.spawn (Task.forever (work w))",
                    to: "_ <- Task.spawn (Task.forever (work w))\n                _ <- Task.spawn (Task.forever (Task.succeed ()))",
                },
            },
        ]),
        body: bodies::leak_idle,
    },
    Gate {
        name: "emit-diff",
        // Pre-release: it builds every example twice, so it runs in its own
        // release job (gate-emit-diff), not in a per-push or nightly sweep.
        tier: Tier::T4,
        platforms: UNIX,
        // Every example (76 projects) and the large Sky.Spa app at N = 24 and
        // 160, each built twice (base and tree). The FFI examples' Go build
        // (13-skyshop) dominates a cold runner; the release job gives it room.
        budget_s: 5400,
        expected: bodies::EMIT_DIFF_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "the tree's compiler emits byte for byte the Go (and the .split Sky) of the base compiler",
        mutations: Mutations::new(&[Mutation {
            id: "emit-diff.one-more-comment-in-main-go",
            description: "add a Go comment to a line every main.go carries; the program \
                          still builds and runs the same, and every project's main.go \
                          must differ from the base",
            kind: MutationKind::ReplaceOnce {
                path: "rust/crates/codegen/src/lib.rs",
                from: "out.line(\"var _ = rt.AsInt\");",
                to: "out.line(\"var _ = rt.AsInt // emit-diff falsifier\");",
            },
        }]),
        body: bodies::emit_diff,
    },
    Gate {
        name: "apps-fieldbook",
        tier: Tier::T2,
        platforms: UNIX,
        // Measured: 6.7 s clean rebuild + ~130 ms across four dump invocations.
        budget_s: 900,
        expected: bodies::APPS_FIELDBOOK_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "member C — one Std.Ui view renders identically across backends",
        mutations: Mutations::new(&[Mutation {
            id: "apps-fieldbook.diverge-one-backend",
            description: "map one Std.Ui Region to a different tag on the Html side \
                          only, so the same view canonicalises differently for Live \
                          than for Tui; the structural-parity assertion must go red",
            kind: MutationKind::ReplaceOnce {
                path: "apps/fieldbook/src/Structure.sky",
                from: "Ui.DescContentInfo ->\n            \"footer\"",
                to: "Ui.DescContentInfo ->\n            \"div\"",
            },
        }]),
        body: bodies::apps_fieldbook,
    },
    Gate {
        name: "apps-ffi-scale",
        tier: Tier::T4,
        platforms: UNIX,
        // Measured cold on the dev host: install 131 s + build 105 s = 236 s.
        // The ceiling allows for a slower runner and a cold Go module cache.
        budget_s: 1800,
        expected: bodies::APPS_FFI_SCALE_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "member D — Go FFI at 76k-symbol scale (install + build, pre-release)",
        mutations: Mutations::new(&[Mutation {
            id: "apps-ffi-scale.break-an-ffi-symbol",
            description: "call a Stripe SDK symbol that does not exist; resolution \
                          against the 76k-symbol FFI surface must fail, which is \
                          the scale path this gate exists to exercise",
            kind: MutationKind::ReplaceOnce {
                path: "examples/13-skyshop/src/Lib/Stripe.sky",
                from: "Stripe.setKey key",
                to: "Stripe.setKeyNotASymbol key",
            },
        }]),
        body: bodies::apps_ffi_scale,
    },
    Gate {
        name: "sky-suites",
        tier: Tier::T1,
        platforms: UNIX,
        // Measured warm on the dev host: 91 s for all 22 suites (each `sky test`
        // re-type-checks the whole `tests/` project and runs `go build`). The
        // ceiling is set for a COLD Go build cache on a slower runner, where the
        // per-suite `go build` dominates — the same reason `conformance` (a
        // comparable 20-suite Sky.Test run) sits at 2400.
        budget_s: 1800,
        expected: bodies::SKY_SUITES_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "root tests/ Sky.Test suites (pure seams: patterns, TEA, routing, Std.Db, Std.Ui)",
        mutations: Mutations::new(&[Mutation {
            id: "sky-suites.break-expectation",
            description: "corrupt one status-classification expectation; the suite's \
                          own assertion must go red and the wrapper must see it in \
                          the per-case JSON. Chosen over deleting a case on purpose: \
                          it leaves the case COUNT at its pinned value, so the gate \
                          can only go red by reading pass/fail, not by counting",
            kind: MutationKind::ReplaceOnce {
                path: "tests/Server/HttpServerTest.sky",
                from: "Test.equal 401 (statusForCategory \"auth\")",
                to: "Test.equal 402 (statusForCategory \"auth\")",
            },
        }]),
        body: bodies::sky_suites,
    },
    // ---- analytics observability -------------------------------------------
    //
    // Two defects, four gates. Both were found by adversarial review rather
    // than by anything failing, which is the point: the retention pruner's
    // failure mode is SILENCE (a dead goroutine and a discarded error), and the
    // console's is a slow query on somebody else's connection — neither has a
    // symptom the existing suites could have noticed.
    Gate {
        name: "analytics-retention-survives-a-panic",
        tier: Tier::T1,
        platforms: ALL_PLATFORMS,
        // Sub-second; the ceiling is for a cold `go test` compile of `rt`.
        budget_s: 600,
        expected: bodies::ANALYTICS_RETENTION_PANIC_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "a panic in an analytics retention cycle costs the cycle, not the goroutine",
        // The mutation takes the recover OUT of the prune cycle, which is the
        // defect's substance: the panic then escapes the ticker loop and the
        // goroutine unwinds. The test's own goroutine carries a recover that
        // stands in for the one the shipped code had at the top level, so the
        // consequence lands as a red assertion rather than a crashed binary.
        //
        // Re-adding a top-level recover was tried first and reported VACUOUS —
        // correctly. With a recover still inside the cycle, the outer one is
        // unreachable, so that "mutation" changed no behaviour at all. The
        // falsifier runner caught a mutation that was a lie, which is the job.
        mutations: Mutations::new(&[Mutation {
            id: "analytics-retention.no-recover-inside-the-cycle",
            description: "stop recovering inside the prune cycle — the shipped defect. \
                          The first panic then unwinds past the ticker loop, retention \
                          is dead for the process lifetime, and both the second-cycle \
                          assertion and the panic-warn assertion must go red",
            kind: MutationKind::ReplaceOnce {
                path: "runtime-go/rt/analytics_store.go",
                from: "if r := recover(); r != nil {",
                to: "if r := any(nil); r != nil {",
            },
        }]),
        body: bodies::analytics_retention_survives_a_panic,
    },
    Gate {
        name: "analytics-prune-errors-are-reported",
        tier: Tier::T1,
        platforms: ALL_PLATFORMS,
        budget_s: 600,
        expected: bodies::ANALYTICS_PRUNE_ERRORS_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "a failing analytics retention DELETE produces a warn, not silence",
        mutations: Mutations::new(&[Mutation {
            id: "analytics-prune.discard-the-exec-error",
            description: "restore `_, _ = db.Exec(...)` — the shipped defect. A \
                          permissions failure, a lock timeout and a successful \
                          zero-row delete become indistinguishable; the warn \
                          assertion must go red",
            kind: MutationKind::ReplaceOnce {
                path: "runtime-go/rt/analytics_store.go",
                from: "if _, err := db.Exec(analyticsQ(qAnalyticsRetentionPrune), cutoff); err != nil {",
                to: "if _, err := db.Exec(analyticsQ(qAnalyticsRetentionPrune), cutoff); false && err != nil {",
            },
        }]),
        body: bodies::analytics_prune_errors_are_reported,
    },
    Gate {
        name: "console-analytics-queries-are-bounded",
        tier: Tier::T1,
        platforms: ALL_PLATFORMS,
        // ~2 s on the dev host, of which the 200k-row fixture is the bulk.
        // The ceiling covers a cold `go test` compile on a slow runner.
        budget_s: 900,
        expected: bodies::CONSOLE_ANALYTICS_BOUNDED_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "every console Analytics query is windowed, row-capped, and plans off an index",
        mutations: Mutations::new(&[Mutation {
            id: "console-analytics.unbound-the-revenue-scan",
            description: "restore the unbounded revenue scan — no window, no LIMIT, \
                          the shipped defect. Its plan becomes a full table scan of \
                          analytics_events on a pool shared with the session store, \
                          and the plan assertion must go red. Note the TIMING \
                          assertion alone does NOT catch this (354 ms over 200k rows, \
                          against a 3 s budget) — which is exactly why the gate asserts \
                          the PLAN and not only the clock",
            kind: MutationKind::ReplaceOnce {
                path: "runtime-go/rt/console_analytics.go",
                from: "WHERE props IS NOT NULL AND ts >= ? ORDER BY ts DESC LIMIT ?",
                to: "WHERE props IS NOT NULL AND ? >= 0 AND 0 < ?",
            },
        }]),
        body: bodies::console_analytics_queries_are_bounded,
    },
    Gate {
        name: "erasure-path-uses-an-index",
        tier: Tier::T1,
        platforms: ALL_PLATFORMS,
        budget_s: 600,
        expected: bodies::ERASURE_INDEX_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "Analytics.erase — the right-to-erasure DELETE — resolves through indexes, not a full scan",
        mutations: Mutations::new(&[Mutation {
            id: "erasure-index.drop-the-anonymous-id-index",
            description: "drop the `anonymous_id` index from the shipped schema — the \
                          state this path was in. SQLite's MULTI-INDEX OR collapses to \
                          `SCAN analytics_events` and the plan assertion must go red. \
                          This is a compliance path: a deletion request slow enough to \
                          time out is a deletion that did not happen",
            kind: MutationKind::ReplaceOnce {
                path: "runtime-go/rt/analytics_store.go",
                from: "`CREATE INDEX IF NOT EXISTS idx_analytics_anonymous_id ON analytics_events(anonymous_id)`,",
                to: "`SELECT 1`,",
            },
        }]),
        body: bodies::erasure_path_uses_an_index,
    },
    // ---- periodic background goroutines ------------------------------------
    //
    // The class the analytics retention pruner turned out to be an instance of.
    // Eight sites carried it; these three close the CLASS rather than one
    // instance, which is why they are the ones registered.
    Gate {
        name: "periodic-loops-recover-per-cycle",
        tier: Tier::T1,
        platforms: ALL_PLATFORMS,
        // Sub-second (an AST walk); the ceiling is for a cold `go test`
        // compile of `rt`.
        budget_s: 600,
        expected: bodies::PERIODIC_LOOP_AUDIT_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "every detached periodic loop in runtime-go recovers per cycle, and none discards a write's error",
        // Reintroducing the shipped shape — recover at the function's top
        // level, outside the ticker loop — is the defect's whole substance.
        // The audit reports "recover is deferred at the function's top level"
        // and goes red.
        //
        // Note this mutation was itself the thing that caught a hole in the
        // audit: the first version reported PASS against it, because
        // `go s.cleanupLoop()` delegates to `runCleanupLoop` and no `go`
        // statement names the delegate, so the walk was skipping every loop it
        // had been written to protect. goLaunched now propagates along calls.
        mutations: Mutations::new(&[Mutation {
            id: "periodic-loops.recover-at-the-goroutine-top-level",
            description: "put the session-cleanup loop's recover back at the function's \
                          top level, outside the ticker loop — the shipped defect. One \
                          panic then ends the loop for the process lifetime and the \
                          audit must name it",
            kind: MutationKind::ReplaceOnce {
                path: "runtime-go/rt/live_store.go",
                from: "func (s *sqliteStore) runCleanupLoop(db liveStoreExecer, interval time.Duration) {\n\tperiodic.Every(periodic.Config{",
                to: "func (s *sqliteStore) runCleanupLoop(db liveStoreExecer, interval time.Duration) {\n\tdefer func() { _ = recover() }()\n\tfor range time.NewTicker(interval).C {\n\t\t_ = s.cleanupOnce(db, time.Now())\n\t}\n\tperiodic.Every(periodic.Config{",
            },
        }]),
        body: bodies::periodic_loops_recover_per_cycle,
    },
    // ---- v0.33.0 C4: the runtime's stack guards are complete --------------
    Gate {
        name: "runtime-stack-guards",
        tier: Tier::T1,
        platforms: ALL_PLATFORMS,
        // About 30 s warm (four targets type-checked in parallel, one -S
        // compile for the frame sizes); the ceiling is for a cold `go list
        // -export` of the runtime's dependencies.
        budget_s: 900,
        expected: bodies::STACK_GUARD_LINT_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "every runtime function that can take part in a recursion opens with a stack guard, every unbounded stdlib walk checks its value's depth, and no runtime frame passes 64 KiB",
        // Removing the guard of the view renderer is the shipped defect's
        // shape: a deep view stopped the process with a Go stack overflow.
        mutations: Mutations::new(&[Mutation {
            id: "runtime-stack-guards.unguarded-view-render",
            description: "remove the stack guard of renderVNodeInto, the recursive \
                          view renderer: a 10M-deep view then overflows the Go stack, \
                          and the lint must name the function",
            kind: MutationKind::ReplaceOnce {
                path: "runtime-go/rt/live_core.go",
                from: "func renderVNodeInto(sb *strings.Builder, n VNode, handlers map[string]any) {\n\tStackGuard()\n",
                to: "func renderVNodeInto(sb *strings.Builder, n VNode, handlers map[string]any) {\n",
            },
        }]),
        body: bodies::stack_guard_lint,
    },
    // ---- v0.33.0 P15a1: the untrusted-input decoder fuzz targets ----------
    Gate {
        name: "fuzz-decoder-seeds",
        tier: Tier::T1,
        platforms: ALL_PLATFORMS,
        // The seeds run in under a minute; the ceiling is for a cold `go test`
        // compile of `rt`.
        budget_s: 900,
        expected: bodies::FUZZ_DECODER_SEEDS_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "every decoder of untrusted input answers (Ok or Err, never a panic) on its fuzz seeds and every crash input found before",
        mutations: Mutations::new(&[Mutation {
            id: "fuzz-seeds.build-the-canary-decoder",
            description: "build the canary decoder (rt/fuzz_canary_test.go) into the \
                          ordinary test run by inverting its build tag: its seed `SKY!` \
                          indexes past a slice, and a gate that stays green with it is \
                          not running the fuzz targets",
            kind: MutationKind::ReplaceOnce {
                path: "runtime-go/rt/fuzz_canary_test.go",
                from: "//go:build skyfuzzcanary\n",
                to: "//go:build !skyfuzzcanary\n",
            },
        }]),
        body: bodies::fuzz_decoder_seeds,
    },
    // ---- v0.33.0 P13: strict runtime narrowing at the floor (doc 14 §9.9) ----
    Gate {
        name: "strict-runtime-narrowing",
        tier: Tier::T1,
        platforms: ALL_PLATFORMS,
        // The subtests run in well under a second; the ceiling is for a cold
        // `go test` compile of `rt`.
        budget_s: 600,
        expected: bodies::STRICT_NARROWING_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "the runtime narrowers refuse a value that does not fit its slot (a classified CoerceFailure naming the field), and a missing Maybe field is Nothing",
        mutations: Mutations::new(&[Mutation {
            id: "strict-narrowing.missing-maybe-field-left-at-zero",
            description: "restore the old `continue` on a missing Maybe field in the \
                          record rebuild, so the field stays the zero SkyMaybe (`Just` of \
                          the zero value) and an absent optional field reads as present; \
                          the Maybe-is-Nothing subtest must go red",
            kind: MutationKind::ReplaceOnce {
                path: "runtime-go/rt/rt.go",
                from: "\t\t\t\tout.Field(i).Set(nothingValue(fld.Type))\n\t\t\t\tcontinue",
                to: "\t\t\t\tcontinue",
            },
        }]),
        body: bodies::strict_runtime_narrowing,
    },
    // ---- Std.Ai.Train: a relaunched trainer resumes from the newest
    // verified checkpoint ---------------------------------------------------
    Gate {
        name: "ai-train-resume",
        tier: Tier::T1,
        // The test runs a real trainer process (the runtime's Fake trainer:
        // the test binary started again with --sky-ai-fake-trainer) in its
        // own session and signals its process group: Unix.
        platforms: UNIX,
        budget_s: 600,
        expected: bodies::AI_TRAIN_RESUME_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "a Std.Ai.Train relaunch resumes from the newest verified checkpoint, skipping a torn one",
        mutations: Mutations::new(&[Mutation {
            id: "ai-train-resume.from-the-oldest-checkpoint",
            description: "sort the verified checkpoints oldest first, so a relaunched \
                          trainer resumes from the first checkpoint and repeats every step \
                          after it; the newest-first assertion must go red",
            kind: MutationKind::ReplaceOnce {
                path: "runtime-go/rt/ai_train.go",
                from: "sort.Slice(out, func(i, j int) bool { return out[i].step > out[j].step })",
                to: "sort.Slice(out, func(i, j int) bool { return out[i].step < out[j].step })",
            },
        }]),
        body: bodies::ai_train_resumes_from_the_newest_checkpoint,
    },
    // ---- Std.Ai.Train on Vertex AI: a launch is exactly once ----------------
    Gate {
        name: "ai-train-exactly-once",
        tier: Tier::T1,
        // `sky test` of the fixture against the runtime's in-process emulator:
        // no network, no account.
        platforms: UNIX,
        budget_s: 600,
        expected: bodies::AI_TRAIN_EXACTLY_ONCE_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "a Vertex launch whose journal row was lost attaches to its job: one create, never two",
        mutations: Mutations::new(&[Mutation {
            id: "ai-train-exactly-once.ignore-the-intent",
            description: "create the Vertex job whether or not this attempt's create-only \
                          intent object was ours, so a launch replayed after a lost journal \
                          row creates a second paid job; the one-create assertion must go red",
            kind: MutationKind::ReplaceOnce {
                path: "sky-stdlib/Std/Ai/Train.sky",
                from: "if mine then",
                to: "if True then",
            },
        }]),
        body: bodies::ai_train_vertex_launches_exactly_once,
    },
    // ---- Std.Ai.Serve: a promotion is hot-loaded with no failed request ----
    Gate {
        name: "ai-serve-hot-load",
        tier: Tier::T1,
        // The test runs the fake vLLM (testdata/fakevllm) as a process.
        platforms: UNIX,
        budget_s: 300,
        expected: bodies::AI_SERVE_HOT_LOAD_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "a GPU tier hot-loads a promoted adapter and drains the old one with no failed request",
        mutations: Mutations::new(&[Mutation {
            id: "ai-serve-hot-load.unload-while-in-use",
            description: "let drain unload a retired adapter while a request still uses it; \
                          the in-flight requests for v1 lose their adapter and the \
                          v1-stays-loaded assertion must go red",
            kind: MutationKind::ReplaceOnce {
                path: "runtime-go/rt/ai_serve.go",
                from: "if r.retired && !pinned[r.served] && r.inflight == 0 && r.loading == nil {",
                to: "if r.retired && !pinned[r.served] && r.loading == nil {",
            },
        }]),
        body: bodies::ai_serve_hot_loads_without_dropping_a_request,
    },
    // ---- Std.Ai.Device (v0.28.0 phase 5) --------------------------------
    Gate {
        name: "ai-device-decide",
        tier: Tier::T1,
        platforms: UNIX,
        budget_s: 120,
        expected: bodies::AI_DEVICE_DECIDE_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "Std.Ai.Device's decision: every rule, in order, as a pure function",
        mutations: Mutations::new(&[Mutation {
            id: "ai-device-decide.no-storage-margin",
            description: "drop the 1.1x storage margin, so a download that fills the \
                          device to the last byte is offered; the margin cases must go red",
            kind: MutationKind::ReplaceOnce {
                path: "sky-stdlib/Std/Ai/Device.sky",
                from: "if missing > 0 && missing + missing // 10 > caps.storageAvailableBytes then",
                to: "if missing > 0 && missing > caps.storageAvailableBytes then",
            },
        }]),
        body: bodies::ai_device_decide,
    },
    Gate {
        name: "ai-device-no-silent-fallback",
        tier: Tier::T1,
        platforms: UNIX,
        budget_s: 120,
        expected: bodies::AI_DEVICE_NO_SILENT_FALLBACK_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "a WebGPU engine that registers no GPU device is DeviceUnsupported, never a silent CPU run",
        mutations: Mutations::new(&[Mutation {
            id: "ai-device-no-silent-fallback.run-without-a-gpu",
            description: "let the worker load the model on a WebGPU engine with no GPU \
                          device (ggml then runs it on the CPU in silence); the \
                          DeviceUnsupported assertions must go red",
            kind: MutationKind::ReplaceOnce {
                path: "runtime-go/rt/ai_device_worker.go",
                from: "    if (gpus === 0) {",
                to: "    if (gpus < 0) {",
            },
        }]),
        body: bodies::ai_device_no_silent_fallback,
    },
    Gate {
        name: "ai-device-digest",
        tier: Tier::T1,
        platforms: UNIX,
        budget_s: 120,
        expected: bodies::AI_DEVICE_DIGEST_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "a device stores a downloaded file only after every chunk and the whole file match their SHA-256",
        mutations: Mutations::new(&[Mutation {
            id: "ai-device-digest.skip-the-chunk-check",
            description: "accept a chunk whatever its digest; a chunk list that does not \
                          describe the bytes is then stored, and the corrupt-chunk \
                          assertions must go red",
            kind: MutationKind::ReplaceOnce {
                path: "runtime-go/rt/ai_device_worker.go",
                from: "    if (got !== list.chunks[i]) {",
                to: "    if (false && got !== list.chunks[i]) {",
            },
        }]),
        body: bodies::ai_device_digest,
    },
    Gate {
        name: "ai-stream-pieces",
        tier: Tier::T1,
        platforms: UNIX,
        budget_s: 120,
        expected: bodies::AI_STREAM_PIECES_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "a streamed answer arrives piece by piece, from a server slot and from the browser worker",
        mutations: Mutations::new(&[Mutation {
            id: "ai-stream-pieces.buffer-the-answer",
            description: "keep every piece of a server's event stream and send none until the \
                          end (a silent non-stream); the arrived-in-pieces assertion must go red",
            kind: MutationKind::ReplaceOnce {
                path: "runtime-go/rt/ai_stream.go",
                from: "\t\t\t\t\tst.content.WriteString(d)\n\t\t\t\t\tst.pieceSeen()\n\t\t\t\t\treturn aiDeltaEvent(d), false, nil",
                to: "\t\t\t\t\tst.content.WriteString(d)\n\t\t\t\t\tcontinue",
            },
        }]),
        body: bodies::ai_stream_pieces,
    },
    Gate {
        name: "spa-wasm-server-only",
        tier: Tier::T1,
        platforms: UNIX,
        budget_s: 180,
        expected: bodies::SPA_WASM_SERVER_ONLY_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "a Sky.Spa wasm client links no server-only package (encoding/xml, archive/zip, database drivers, ...)",
        mutations: Mutations::new(&[Mutation {
            id: "spa-wasm-server-only.import-archive-zip-on-the-client",
            description: "import archive/zip from zip_safe.go, which has no build tag and so \
                          is compiled into every wasm client; the import-graph and \
                          function-name assertions for archive/zip must go red",
            kind: MutationKind::ReplaceOnce {
                path: "runtime-go/rt/zip_safe.go",
                from: "import (\n\t\"path\"\n",
                to: "import (\n\t_ \"archive/zip\"\n\t\"path\"\n",
            },
        }]),
        body: bodies::spa_wasm_server_only,
    },
    Gate {
        name: "xwing-vectors",
        tier: Tier::T1,
        platforms: UNIX,
        budget_s: 180,
        expected: bodies::XWING_VECTORS_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "Std.Crypto.Kx.Hybrid matches the X-Wing draft's vectors byte for byte",
        mutations: Mutations::new(&[Mutation {
            id: "xwing-vectors.swap-the-combiner-inputs",
            description: "hash the X25519 shared secret before the ML-KEM one in the \
                          X-Wing combiner; every shared-secret assertion must go red",
            kind: MutationKind::ReplaceOnce {
                path: "runtime-go/rt/crypto_xwing.go",
                from: "\t_, _ = h.Write(ssM)\n\t_, _ = h.Write(ssX)\n",
                to: "\t_, _ = h.Write(ssX)\n\t_, _ = h.Write(ssM)\n",
            },
        }]),
        body: bodies::xwing_vectors,
    },
    Gate {
        name: "ai-device-blob-allowlist",
        tier: Tier::T1,
        platforms: UNIX,
        budget_s: 120,
        expected: bodies::AI_DEVICE_BLOB_ALLOWLIST_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "the blob route serves only the digests a current offer names",
        mutations: Mutations::new(&[Mutation {
            id: "ai-device-blob-allowlist.serve-the-store",
            description: "serve any model the host holds when no offer names the digest; \
                          the not-offered assertion must go red",
            kind: MutationKind::ReplaceOnce {
                path: "runtime-go/rt/ai_device_serve.go",
                from: "\t\tif p := e.fileFor(sum); p != \"\" {\n\t\t\treturn p\n\t\t}\n\t}\n\treturn \"\"",
                to: "\t\tif p := e.fileFor(sum); p != \"\" {\n\t\t\treturn p\n\t\t}\n\t}\n\tif fileExists(aiModelStorePath(sum)) {\n\t\treturn aiModelStorePath(sum)\n\t}\n\treturn \"\"",
            },
        }]),
        body: bodies::ai_device_blob_allowlist,
    },
    Gate {
        name: "ai-device-partition",
        tier: Tier::T2,
        platforms: UNIX,
        budget_s: 600,
        expected: bodies::AI_DEVICE_PARTITION_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "the AiDevice kernels run in the Sky.Spa client and the slot registers on the server",
        mutations: Mutations::new(&[Mutation {
            id: "ai-device-partition.server-side-device",
            description: "classify the AiDevice kernels as server effects, so a device call \
                          becomes an RPC to the server; the split assertions must go red",
            kind: MutationKind::ReplaceOnce {
                path: "rust/crates/project/src/spa_partition.rs",
                from: "const CLIENT_EFFECT_KERNELS: &[&str] = &[\"Native\", \"WebSocket\", \"Nav\", \"AiDevice\"];",
                to: "const CLIENT_EFFECT_KERNELS: &[&str] = &[\"Native\", \"WebSocket\", \"Nav\"];",
            },
        }]),
        body: bodies::ai_device_partition,
    },
    Gate {
        name: "ai-device-privacy",
        tier: Tier::T4,
        platforms: UNIX,
        budget_s: 2400,
        expected: bodies::AI_DEVICE_BROWSER_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "a call that runs on the device sends nothing to the server (Chromium, strict CSP)",
        mutations: Mutations::new(&[Mutation {
            id: "ai-device-privacy.device-calls-the-server",
            description: "send an on-device call to the server's fallback as well; the \
                          no-call-reached-the-server check must go red",
            kind: MutationKind::ReplaceOnce {
                path: "sky-stdlib/Std/Ai/Device.sky",
                from: "runRaw (backendText b) ctx.slot ctx.offerJson path body",
                to: "serverRaw ctx.slot path body |> Task.andThen (\\_ -> runRaw (backendText b) ctx.slot ctx.offerJson path body)",
            },
        }]),
        body: bodies::ai_device_browser,
    },
    Gate {
        name: "ai-device-csp",
        tier: Tier::T4,
        platforms: UNIX,
        budget_s: 2400,
        expected: bodies::AI_DEVICE_BROWSER_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "the device worker and engines run under script-src 'self' 'wasm-unsafe-eval' with no violation",
        mutations: Mutations::new(&[Mutation {
            id: "ai-device-csp.evaluate-a-string",
            description: "make the worker evaluate a string; the strict policy refuses it, \
                          the worker never answers on the device and the run goes red",
            kind: MutationKind::ReplaceOnce {
                path: "runtime-go/rt/ai_device_worker.go",
                from: "'use strict';\nconst CHUNK = 64 * 1024 * 1024;",
                to: "'use strict';\nnew Function('return 1')();\nconst CHUNK = 64 * 1024 * 1024;",
            },
        }]),
        body: bodies::ai_device_browser,
    },
    Gate {
        name: "ai-device-ios-sim",
        tier: Tier::T4,
        platforms: MACOS,
        budget_s: 2400,
        expected: bodies::AI_DEVICE_IOS_SIM_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "the iOS simulator runs a device slot on its own llama.cpp",
        mutations: Mutations::new(&[Mutation {
            id: "ai-device-ios-sim.shell-ignores-the-ai-ops",
            description: "make the iOS shell answer the capability op as unknown, so the \
                          client falls back to the worker; the native-backend \
                          assertions must go red",
            kind: MutationKind::ReplaceOnce {
                path: "rust/crates/sky/src/main.rs",
                from: "case \"sky:aiCaps\", \"sky:aiPrepare\", \"sky:aiStatus\", \"sky:aiChat\", \"sky:aiEvict\",",
                to: "case \"sky:aiCapsOff\", \"sky:aiPrepare\", \"sky:aiStatus\", \"sky:aiChat\", \"sky:aiEvict\",",
            },
        }]),
        body: bodies::ai_device_ios_sim,
    },
    Gate {
        name: "live-time-every-mutex-survives-a-panic",
        tier: Tier::T1,
        platforms: ALL_PLATFORMS,
        budget_s: 600,
        expected: bodies::TIME_EVERY_MUTEX_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "a panicking Time.every tick leaves the session mutex acquirable",
        // The manual Unlock is the defect. A per-cycle recover WITHOUT it
        // converts a permanent wedge into a different permanent wedge — the
        // ticker survives and every later tick, dispatch and SSE resync blocks
        // forever on a mutex nobody will release — so the mutation removes the
        // `defer` rather than the recover, which is the half that actually
        // matters here.
        mutations: Mutations::new(&[Mutation {
            id: "time-every.unlock-only-on-the-happy-path",
            description: "drop `defer sess.mu.Unlock()` from timeEveryDispatch — the \
                          shipped defect. A tick that panics inside the locked region \
                          then leaves sess.mu held for the lifetime of the process and \
                          the user's tab is frozen; the acquirability assertion must go \
                          red",
            kind: MutationKind::ReplaceOnce {
                path: "runtime-go/rt/live.go",
                from: "\tsess.mu.Lock()\n\tdefer sess.mu.Unlock()\n\t// The timer is stopped under sess.mu",
                to: "\tsess.mu.Lock()\n\t// The timer is stopped under sess.mu",
            },
        }]),
        body: bodies::time_every_panic_leaves_the_mutex_acquirable,
    },
    Gate {
        name: "jobs-complete-failure-is-reported",
        tier: Tier::T1,
        platforms: ALL_PLATFORMS,
        budget_s: 600,
        expected: bodies::JOBS_COMPLETE_FAILURE_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "a failing jobs Complete is reported, not discarded into an infinite redelivery loop",
        mutations: Mutations::new(&[Mutation {
            id: "jobs-complete.discard-the-store-error",
            description: "restore `_ = w.store.Complete(rec.ID)` — the shipped defect. A \
                          job whose handler SUCCEEDED but whose completion write failed \
                          stays claimed, is redelivered when its lease expires, succeeds \
                          again and fails to complete again — at-least-once delivery \
                          becomes an infinite redelivery loop re-running the handler's \
                          side effects forever. dispatch must return the error",
            kind: MutationKind::ReplaceOnce {
                path: "runtime-go/rt/jobs/jobs.go",
                from: "\t\tcompleteErr := w.store.Complete(rec.ID)",
                to: "\t\tvar completeErr error\n\t\t_ = w.store.Complete(rec.ID)",
            },
        }]),
        body: bodies::jobs_complete_failure_is_reported,
    },
    // ---- harness self-verification ----------------------------------------
    //
    // `selftest-hang` is deliberately registered BEFORE `canary`. Registry order
    // is render order and therefore run order, so `--only selftest-hang,canary
    // --fail-fast` leaves `canary` selected-but-unreached — which is the only
    // honest way to produce a NOT RUN row and demonstrate that it exits
    // non-zero. Reversing these two silently deletes that demonstration.
    Gate {
        name: "selftest-hang",
        tier: Tier::SelfTest,
        platforms: UNIX,
        budget_s: 3,
        expected: 1,
        expect: Expect::Falsifiable,
        summary: "SELF-TEST — hangs on purpose, with a grandchild, to prove killpg works",
        mutations: Mutations::new(&[Mutation {
            id: "selftest-hang.always",
            description: "this gate never passes; it exists to be timed out",
            kind: MutationKind::NoOp,
        }]),
        body: bodies::selftest_hang,
    },
    Gate {
        name: "canary",
        tier: Tier::SelfTest,
        platforms: ALL_PLATFORMS,
        budget_s: 30,
        expected: 1,
        // The one gate whose falsifier result is inverted. See `Expect::Vacuous`.
        expect: Expect::Vacuous,
        summary: "PERMANENT CANARY — deliberately vacuous; the falsifier MUST report VACUOUS",
        mutations: Mutations::new(&[Mutation {
            id: "canary.noop",
            description: "a no-op patch: a correct runner reports VACUOUS, \
                          a runner that applies patches in the wrong tree \
                          (or never looks) reports PROVEN",
            kind: MutationKind::NoOp,
        }]),
        body: bodies::canary,
    },
    Gate {
        name: "lsp",
        tier: Tier::T1,
        // The suite is a bash script driving Neovim headless; `killpg`, the PTY
        // and the shell are all assumed.
        platforms: UNIX,
        // Measured 2026-08-12 on a debug `sky`: ~250 s for 49 cases (17 legacy
        // at ~8.5 s each, 32 corpus at ~1.6 s each — the corpus groups share one
        // LSP session). The 3 realffi cases (v0.29.0) share one session on
        // 13-skyshop and add the time to index its Stripe surface. 900 leaves
        // room for a cold session on a slow runner without turning a hang into
        // a 15-minute wait.
        budget_s: 900,
        expected: bodies::LSP_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "the editor answers hover / goto-def / completion / diagnostics \
                  through a REAL Neovim LSP client, on fixtures and a real app",
        // The mutation is the defect this gate's registration was prompted by:
        // hover that returns the identifier instead of its type. It is the
        // cheapest honest one because it is not hypothetical — 4 of the 18 hover
        // cases passed against exactly this behaviour until their needles were
        // strengthened, and this mutation is what proves they no longer do.
        //
        // `type_def_markdown`'s declaration render is the target: its output
        // (`type alias Model = …`, read from the type's home module) differs from
        // the source token (`Model`), so rendering the bare name instead is a
        // one-token change with no side effects on any other path.
        mutations: Mutations::new(&[
            Mutation {
                id: "lsp.hover-echoes-the-token",
                description: "make hover on a TYPE return the bare identifier instead \
                              of its declaration; the two type-hover cases must go red \
                              (they did not, before their needles were strengthened)",
                kind: MutationKind::ReplaceOnce {
                    path: "rust/crates/sky-lsp/src/lib.rs",
                    from: "format!(\"```sky\\n{decl_src}\\n```\")",
                    to: "format!(\"```sky\\n{name}\\n```\")",
                },
            },
            // The `realffi` group (examples/13-skyshop's Stripe surface) is the
            // only part of the suite that hovers a Go-FFI binding. Dropping the
            // FFI signature from hover is the defect it exists to catch: both
            // of its hover cases must go red.
            Mutation {
                id: "lsp.ffi-hover-drops-the-signature",
                description: "make hover on a Go-FFI binding render no signature; the \
                              realffi hover cases on 13-skyshop's Stripe surface must \
                              go red",
                kind: MutationKind::ReplaceOnce {
                    path: "rust/crates/sky-lsp/src/lib.rs",
                    from: ".map(|f| f.sky_type.clone())",
                    to: ".map(|_| String::new())",
                },
            },
        ]),
        body: bodies::lsp,
    },
    Gate {
        name: "coverage-ledger",
        tier: Tier::T1,
        platforms: ALL_PLATFORMS,
        budget_s: 300,
        expected: bodies::COVERAGE_LEDGER_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "the coverage ledger is current, and no surface got weaker unaccounted",
        // The ledger is the thing every coverage CLAIM rests on, so it needs the
        // same treatment as the claims: a mutation that proves it can go red.
        // Removing a sole owner's import is the cheapest honest one — it is
        // exactly the event the ledger exists to notice.
        mutations: Mutations::new(&[Mutation {
            id: "coverage-ledger.drop-a-sole-owner-import",
            description: "delete the ONLY import of `Sky.Core.Set` in the repo; \
                          it drops out of the covered set (imported-by-nothing \
                          rises) and the checked-in ledger must go stale",
            // Was `Std.Cli` in 20-cli-counter, but that example migrated to
            // `App.cli` (Std.App now owns the terminal String view). `Std.Bundle`
            // in 64-app-native looked like a sole-owner but is a NATIVE app whose
            // generated sub-project re-imports it, so the mutation stayed VACUOUS.
            // `Sky.Core.Set` is imported by exactly one plain unit — the
            // DictSet conformance suite — with no generated duplicate, so removing
            // it genuinely raises imported-by-nothing (verified 9 -> 10).
            kind: MutationKind::ReplaceOnce {
                path: "tests/conformance/tests/DictSetConformanceTest.sky",
                from: "import Sky.Core.Set",
                to: "-- import Sky.Core.Set",
            },
        }]),
        body: bodies::coverage_ledger,
    },
    Gate {
        name: "config-surface",
        tier: Tier::T1,
        platforms: ALL_PLATFORMS,
        budget_s: 120,
        expected: bodies::CONFIG_SURFACE_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "the configuration surface is measured, current, and no defect count rose",
        // The mutation is the defect the gate exists to catch, not a proxy for
        // it: a seeded env suffix nothing reads. `[auth]` was exactly this for
        // four minor versions — parsed, validated, emitted into every binary's
        // prologue, and read by nothing — and two shipped examples advertised a
        // 24-hour session while silently getting the default.
        //
        // The mutation edits SOURCE that the gate READS (lower.rs's emission
        // site), not source the gate is compiled from, so no rebuild stands
        // between applying it and observing red.
        mutations: Mutations::new(&[Mutation {
            id: "config-surface.seed-a-suffix-nothing-reads",
            description: "misspell the LIVE_TTL default lower.rs seeds into every \
                          program; `seeded_without_reader` must rise 3 -> 4 and the \
                          checked-in measurement must go stale",
            kind: MutationKind::ReplaceOnce {
                path: "rust/crates/lower/src/lower.rs",
                from: "&[\"LIVE_TTL\", \"1800\"]",
                to: "&[\"LIVE_TTL_TYPO\", \"1800\"]",
            },
        }]),
        body: bodies::config_surface,
    },
    Gate {
        name: "fmt-clean",
        tier: Tier::T1,
        platforms: ALL_PLATFORMS,
        // A pure in-process scan: `git ls-files` plus one format pass per file.
        budget_s: 120,
        expected: bodies::FMT_CLEAN_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "every tracked .sky file in sky-stdlib/, sky-bundled/, apps/, examples/ \
                  and templates/ is already `sky fmt`-clean",
        // The mutation is the defect the gate exists to catch: a tracked file
        // that `sky fmt` would rewrite. The gate READS the file at run time, so
        // no rebuild stands between the mutation and red.
        mutations: Mutations::new(&[Mutation {
            id: "fmt-clean.unformat-a-tracked-file",
            description: "put extra spaces into a call in examples/01-hello-world; \
                          `sky fmt` would rewrite the file, so the gate must go red",
            kind: MutationKind::ReplaceOnce {
                path: "examples/01-hello-world/src/Main.sky",
                from: "    println \"Hello from Sky!\"",
                to: "    println   \"Hello from Sky!\"",
            },
        }]),
        body: bodies::fmt_clean,
    },
    Gate {
        name: "kernel-members",
        tier: Tier::T1,
        platforms: ALL_PLATFORMS,
        budget_s: 120,
        expected: bodies::KERNEL_MEMBERS_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "the kernel-member tables + .sky exposing are a faithful superset of the runtime",
        // The mutation is the exact defect the gate exists to catch: a real
        // runtime-backed member dropped from `KERNEL_FUNCTIONS`. `RealMembers`
        // still carries `sortBy` (from `List.sky` + the lower KERNEL_TABLE +
        // `rt.List_sortBy`), so `KERNEL_FUNCTIONS[List] == RealMembers` breaks —
        // and had this shipped, the qualified-member reject would have wrongly
        // refused `List.sortBy`. `KERNEL_FUNCTIONS` is compiled into xtask, so
        // the harness's `rebuild_xtask` (falsify.rs) is what makes the mutation
        // observable — it is designed to rebuild before re-running the gate.
        mutations: Mutations::new(&[Mutation {
            id: "kernel-members.drop-a-real-member",
            description: "delete `sortBy` from KERNEL_FUNCTIONS[List]; the tables \
                          then under-cover the runtime and the superset assertion \
                          must go red",
            kind: MutationKind::ReplaceOnce {
                path: "rust/crates/hir/src/kernel.rs",
                from: "            \"sortBy\",\n",
                to: "",
            },
        }]),
        body: bodies::kernel_members,
    },
    Gate {
        name: "kernel-shape",
        tier: Tier::T1,
        // Runs `go test` on the runtime package with a generated test.
        platforms: UNIX,
        budget_s: 900,
        expected: bodies::KERNEL_SHAPE_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "every stdlib kernel returns the shape its Sky annotation says, and each \
                  typed twin's Go result is the annotation's Go type",
        // The defect the gate exists to catch: an annotation that disagrees
        // with the runtime. `String.length` annotated `String -> String`
        // returns a Go int, and its typed twin `rt.String_lengthT` returns
        // `int`, so both halves of the gate must go red.
        mutations: Mutations::new(&[Mutation {
            id: "kernel-shape.flip-string-length",
            description: "annotate `String.length` as `String -> String`; the runtime \
                          returns an Int, so the call check and the twin check must go red",
            kind: MutationKind::ReplaceOnce {
                path: "sky-stdlib/Sky/Core/String.sky",
                from: "length : String -> Int\n",
                to: "length : String -> String\n",
            },
        }]),
        body: bodies::kernel_shape,
    },
    Gate {
        name: "config-matrix",
        tier: Tier::T1,
        // Builds and runs five real Sky.Live apps and binds real ports;
        // `killpg` and `process_group(0)` are what teardown depends on.
        platforms: UNIX,
        // Five `sky build`s (~8 s each warm, slower cold), ten
        // start/observe/kill cycles, and — since the gate now establishes that
        // the compiler it measures was built from THIS tree — a
        // `cargo build --release -p sky` whenever it was not. Generous, because
        // the alternative to a generous budget on a build-and-run gate is a
        // flaky one, and a timeout here renders FAIL, never a fabricated pass.
        budget_s: 1800,
        expected: bodies::CONFIG_MATRIX_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "every covered setting's EFFECTIVE value, observed from running binaries, \
                  matches the baseline in every arm combination",
        // THE mutation, and it is now a SOURCE mutation — the precedence rule
        // itself, in the one file that holds it.
        //
        // Every previous version of this falsifier edited the gate's own TOML,
        // and the comment here said why: a mutation in `lower.rs` or
        // `runtime-go/` "would leave it measuring the unmutated tree and report
        // VACUOUS", because both reach the gate only through an
        // already-built `sky` binary. That was true, and it meant
        // `--verify-falsifiers` proved the gate could catch a lie in its own
        // manifest and NOTHING about production code. Demonstrated: reverting
        // the stage-3 fix without rebuilding gave `config-matrix: OK` in 49 s;
        // the same edit after a 17.8 s `cargo build` gave six findings.
        //
        // `config_matrix::sky_binary` now establishes that the compiler it
        // measures was built from this tree and rebuilds it when it was not, so
        // a `runtime-go/` mutation reaches the observation. Inverting
        // `operatorSet`'s provenance test makes an operator's environment stop
        // outranking a `withX` builder — the exact regression stage 3 closed —
        // and moves `live.storePath/env+builder` and `live.ttl/env+builder`,
        // which the unlisted-difference scan reports as named cell
        // differences.
        mutations: Mutations::new(&[Mutation {
            id: "config-matrix.invert-operator-env-provenance",
            description: "invert the provenance test that makes an operator's env outrank a \
                          `withX` builder (live_config_precedence.go); the env+builder cells \
                          must move and the unlisted-difference scan must go red",
            kind: MutationKind::ReplaceOnce {
                path: "runtime-go/rt/live_config_precedence.go",
                from: "operatorSet := envSet && envVal != \"\" && !isSeededDefault(name)",
                to: "operatorSet := envSet && envVal != \"\" && isSeededDefault(name)",
            },
        }]),
        body: bodies::config_matrix,
    },
    Gate {
        name: "config-migration",
        tier: Tier::T1,
        platforms: ALL_PLATFORMS,
        budget_s: 60,
        expected: bodies::CONFIG_MIGRATION_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "the legacy→withX migration table covers every Sky.Config env target and \
                  every legacy key it names is one the compiler accepts",
        // The mutation edits SOURCE the gate READS — the runtime's builder-label
        // map — not source the gate is compiled from, so red is observable
        // without a rebuild standing between. Emptying the `Csrf` builder label
        // makes `parse_go_string_map` drop the key (it skips empty values), so
        // the runtime could no longer name a builder for the seeded `CSRF`
        // suffix: clause 2 (builder-label completeness) goes red. This is the
        // exact defect the gate exists to catch — a suffix whose legacy key
        // would be silently dropped from the migration LIST.
        mutations: Mutations::new(&[Mutation {
            id: "config-migration.drop-a-builder-label",
            description: "empty the Csrf builder label in sky_config.go; the runtime migration \
                          list could no longer name a builder for the seeded CSRF suffix, so \
                          the builder-label coverage clause must go red",
            kind: MutationKind::ReplaceOnce {
                path: "runtime-go/rt/sky_config.go",
                from: "\"Sky.Config.withCsrf\"",
                to: "\"\"",
            },
        }]),
        body: bodies::config_migration,
    },
    Gate {
        name: "config-migrate",
        tier: Tier::T1,
        platforms: ALL_PLATFORMS,
        budget_s: 60,
        expected: bodies::CONFIG_MIGRATE_EXPECTED,
        expect: Expect::Falsifiable,
        summary: "sky config migrate rewrites a legacy fixture end-to-end (every key leaves \
                  sky.toml, the builders land in the right destination, a re-check is clean) and \
                  proposes zero undeclared changes when planning a copy of examples/19-skyforum",
        // The mutation edits a file the gate READS at run time — the real
        // examples/19-skyforum/sky.toml it copies — so red is observable without
        // a rebuild. Renaming its `port` key leaves the real project with only
        // one migratable key, so clause 4's "port + input are both recognised"
        // assertion goes red. This is the exact defect the clause exists to
        // catch: a runtime key the rewriter would fail to see.
        mutations: Mutations::new(&[Mutation {
            id: "config-migrate.hide-a-real-legacy-key",
            description: "rename the config-migrate-legacy fixture's [live] port key so the \
                          rewriter no longer sees it; the real-project plan clause must go red",
            // Was examples/19-skyforum, but that example migrated to `App.app`
            // (no more `Live.config`), so the gate moved to a dedicated fixture.
            kind: MutationKind::ReplaceOnce {
                path: "rust/crates/xtask/fixtures/config-migrate-legacy/sky.toml",
                from: "port = 8000",
                to: "porto = 8000",
            },
        }]),
        body: bodies::config_migrate,
    },
    Gate {
        name: "selftest-blocked",
        tier: Tier::SelfTest,
        platforms: ALL_PLATFORMS,
        budget_s: 30,
        expected: 1,
        expect: Expect::Falsifiable,
        summary: "PERMANENT WITNESS for the BLOCKED state — its body would PASS, \
                  and the BLOCKED declaration must stop it rendering PASS anyway",
        // The body is a plain passing assertion ON PURPOSE. A body that failed
        // would make BLOCKED indistinguishable from FAIL, and the property under
        // test is precisely that a gate which WOULD pass still does not render
        // PASS while it is blocked.
        mutations: Mutations::new(&[Mutation {
            id: "selftest-blocked.expire-the-block",
            description: "move this gate's BLOCKED expiry into the past; the gate \
                          must flip from BLOCKED to FAIL with no human action",
            kind: MutationKind::ReplaceOnce {
                path: "rust/crates/xtask/src/harness/registry.rs",
                from: "\"2999-01-01\"",
                to: "\"2000-01-01\"",
            },
        }]),
        body: bodies::canary,
    },
];

/// Look a gate up by name.
pub fn find(name: &str) -> Option<&'static Gate> {
    GATES.iter().find(|g| g.name == name)
}

// ─────────────────────────────────────────────────────────────────────────────
// BLOCKED — the declared, expiring, coverage-losing block (v2 §7.2)
// ─────────────────────────────────────────────────────────────────────────────

/// A gate that is structurally impossible to run right now.
///
/// v2 §7.2 declares a `BLOCKED` state; the first cut of the harness deliberately
/// did not implement one, on the correct grounds that a soft block is
/// indistinguishable from the `SKIP counted as pass` class. The state is
/// admitted here only with the four teeth that make it distinguishable —
/// enumerated on [`crate::harness::state::GateState::Blocked`] — of which the
/// load-bearing two are:
///
/// * **`expires` is mandatory and self-enforcing.** Past that date the gate
///   renders `FAIL` with no human in the loop. A block is a deadline.
/// * **A blocked gate's surfaces count as UNCOVERED** in the coverage ledger, so
///   blocking never preserves a coverage number.
///
/// Every field is required, and empty fields fail the **build** — not a test —
/// via the `const fn` constructor, for the same reason `Mutations::new(&[])`
/// does: a block without an owner, a reason and a deadline is just a skip
/// wearing a label.
pub struct Blocked {
    pub gate: &'static str,
    /// Issue URL or `owner/repo#N`. Where the work to unblock is tracked.
    pub issue: &'static str,
    /// `YYYY-MM-DD`. **The gate FAILs from this date onward.**
    pub expires: &'static str,
    /// Why it cannot run — the structural obstacle, not "flaky" or "todo".
    pub reason: &'static str,
}

impl Blocked {
    pub const fn new(
        gate: &'static str,
        issue: &'static str,
        expires: &'static str,
        reason: &'static str,
    ) -> Blocked {
        assert!(!gate.is_empty(), "a BLOCKED row must name its gate");
        assert!(
            !issue.is_empty(),
            "a BLOCKED row must carry an issue link — a block nobody tracks is a skip"
        );
        assert!(
            expires.len() == 10,
            "a BLOCKED row must carry a YYYY-MM-DD expiry — a block without a deadline is a parking space"
        );
        assert!(
            !reason.is_empty(),
            "a BLOCKED row must state the structural obstacle"
        );
        Blocked {
            gate,
            issue,
            expires,
            reason,
        }
    }

    /// Days since the Unix epoch for this row's `expires` date, or `None` if it
    /// is not a well-formed `YYYY-MM-DD`.
    ///
    /// A malformed date is NOT treated as "far future". [`block_for`]'s caller
    /// turns `None` into a FAIL, because a block whose deadline cannot be read
    /// has no deadline.
    pub fn expires_epoch_day(&self) -> Option<i64> {
        parse_ymd(self.expires)
    }
}

/// THE blocked list. Empty is the healthy state.
///
/// `selftest-blocked` is the mechanism's live witness and is deliberately
/// permanent: with an empty list, nothing would exercise the state and it would
/// rot exactly like the gates this harness exists to police. It is `SelfTest`
/// tier, so it never touches a product tier.
pub static BLOCKED: &[Blocked] = &[Blocked::new(
    "selftest-blocked",
    "https://github.com/anzellai/sky/blob/main/docs/tooling/gate-harness.md#blocked",
    "2999-01-01",
    "the permanent witness for the BLOCKED mechanism: it proves a blocked gate \
     renders BLOCKED, never PASS, and is counted as uncovered by the ledger. \
     Its expiry is deliberately unreachable because the mechanism, unlike a \
     real block, is not work anybody is going to finish",
)];

/// The blocked declaration for `gate`, if any.
pub fn block_for(gate: &str) -> Option<&'static Blocked> {
    BLOCKED.iter().find(|b| b.gate == gate)
}

/// `YYYY-MM-DD` → days since the Unix epoch. `None` on any malformation.
///
/// Hand-rolled rather than pulling a date crate into `xtask`: the harness is
/// the thing that decides whether CI is green, and its dependency surface is
/// kept deliberately small.
pub fn parse_ymd(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<i64> { s.get(r)?.parse::<i64>().ok() };
    let (y, m, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // Howard Hinnant's days_from_civil. Exact for the proleptic Gregorian
    // calendar; no leap-year special-casing to get wrong.
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

/// Has this block expired as of `today` (both in epoch days)?
///
/// A **malformed** `expires` is reported as EXPIRED, deliberately. The
/// alternative — treating an unreadable date as "not yet" — would make a typo
/// into an unbounded block, which is the parking space the expiry exists to
/// forbid. Fail toward noticing.
pub fn block_is_expired(b: &Blocked, today: i64) -> bool {
    match b.expires_epoch_day() {
        Some(day) => today >= day,
        None => true,
    }
}

/// Today, as days since the Unix epoch, from the system clock.
pub fn today_epoch_day() -> i64 {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    secs.div_euclid(86_400)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn gate_names_are_unique() {
        let mut seen = HashSet::new();
        for g in GATES {
            assert!(seen.insert(g.name), "duplicate gate name `{}`", g.name);
        }
    }

    /// The corpus shard gates are exactly `corpus::SHARDS` registered T2 gates,
    /// one per shard, whose exact counts sum to the whole behavioural corpus.
    /// A shard missing from the registry (or a fifth shard nobody declared)
    /// would leave cases that no gate runs.
    #[test]
    fn the_corpus_shard_gates_cover_the_behavioural_corpus_exactly_once() {
        assert_eq!(
            CORPUS_SHARD_GATES.len(),
            crate::corpus::SHARDS,
            "CORPUS_SHARD_GATES must name one gate per corpus shard"
        );
        let mut sum = 0u64;
        for (k, name) in CORPUS_SHARD_GATES.iter().enumerate() {
            let g = find(name)
                .unwrap_or_else(|| panic!("corpus shard gate `{name}` is not registered"));
            assert_eq!(
                g.tier,
                Tier::T2,
                "`{name}` must run at T2 with the other corpus shards"
            );
            assert_eq!(
                g.expected,
                bodies::corpus_shard_expected(k),
                "`{name}` must declare the exact size of shard {k}"
            );
            assert!(
                g.mutations
                    .as_slice()
                    .iter()
                    .all(|m| m.id.starts_with(&format!("{name}."))),
                "`{name}` carries a mutation id that names another gate"
            );
            sum += g.expected;
        }
        assert_eq!(
            sum,
            bodies::CORPUS_BEHAVIOURAL_EXPECTED,
            "the corpus shards' exact counts must sum to the whole behavioural corpus"
        );
        // No stray shard-shaped gate outside the list, and the unsharded name is gone.
        for g in GATES {
            let shard_shaped = g
                .name
                .strip_prefix("corpus-")
                .is_some_and(|r| r.chars().all(|c| c.is_ascii_digit()));
            assert!(
                g.name != "corpus" && (!shard_shaped || CORPUS_SHARD_GATES.contains(&g.name)),
                "gate `{}` looks like a corpus shard but is not in CORPUS_SHARD_GATES",
                g.name
            );
        }
    }

    #[test]
    fn every_gate_declares_at_least_one_mutation() {
        // `Mutations::new` already makes the empty case a *compile* error; this
        // asserts the invariant survives at run time too (e.g. if the registry
        // were ever built dynamically).
        for g in GATES {
            assert!(
                !g.mutations.as_slice().is_empty(),
                "gate `{}` declares no falsifying mutation",
                g.name
            );
        }
    }

    #[test]
    fn every_gate_declares_a_positive_budget() {
        for g in GATES {
            assert!(g.budget_s > 0, "gate `{}` has a zero budget", g.name);
        }
    }

    #[test]
    fn every_gate_expects_a_positive_assertion_count() {
        // `expected == 0` would be a gate that passes having checked nothing —
        // the `0/0 … GATE: PASS` class, declared rather than accidental.
        for g in GATES {
            assert!(
                g.expected > 0,
                "gate `{}` expects zero assertions; a gate that asserts nothing cannot pass",
                g.name
            );
        }
    }

    #[test]
    fn every_gate_is_applicable_somewhere() {
        for g in GATES {
            let anywhere = [Platform::Linux, Platform::Macos, Platform::Windows]
                .into_iter()
                .any(|p| g.platforms.contains(p));
            assert!(anywhere, "gate `{}` is applicable on no platform", g.name);
        }
    }

    #[test]
    fn exactly_one_canary_exists_and_it_is_the_only_inverted_gate() {
        let inverted: Vec<&str> = GATES
            .iter()
            .filter(|g| g.expect == Expect::Vacuous)
            .map(|g| g.name)
            .collect();
        assert_eq!(
            inverted,
            vec!["canary"],
            "exactly one gate may invert the falsifier contract"
        );
    }

    #[test]
    fn non_canary_mutations_are_never_noop() {
        // A `NoOp` mutation on a real gate would report VACUOUS forever and be
        // mistaken for a gate defect. Only the canary and the never-passing
        // hang self-test may carry one.
        for g in GATES {
            if g.name == "canary" || g.name == "selftest-hang" {
                continue;
            }
            for m in g.mutations.as_slice() {
                assert!(
                    !matches!(m.kind, MutationKind::NoOp),
                    "gate `{}` mutation `{}` is a no-op",
                    g.name,
                    m.id
                );
            }
        }
    }

    #[test]
    fn every_replace_once_mutation_targets_a_real_unique_site() {
        // A mutation whose `from` is missing (a file was renamed, a literal was
        // reworded) silently stops falsifying its gate. That is the precedent's
        // "7 of 48 verified" failure mode, caught here as a unit test instead of
        // by a 2-3 h falsifier sweep.
        let root = crate::repo_root();
        for g in GATES {
            for m in g.mutations.as_slice() {
                let MutationKind::ReplaceOnce { path, from, .. } = m.kind else {
                    continue;
                };
                let full = root.join(path);
                let src = std::fs::read_to_string(&full).unwrap_or_else(|e| {
                    panic!(
                        "gate `{}` mutation `{}` targets {} which cannot be read: {e}",
                        g.name, m.id, path
                    )
                });
                let hits = src.matches(from).count();
                assert_eq!(
                    hits, 1,
                    "gate `{}` mutation `{}`: pattern {from:?} occurs {hits}x in {path} \
                     (must be exactly 1 — 0 means the mutation is dead, >1 means it is ambiguous)",
                    g.name, m.id
                );
            }
        }
    }

    // ── BLOCKED ─────────────────────────────────────────────────────────────

    #[test]
    fn every_blocked_row_names_a_registered_gate() {
        // A block on a gate that does not exist is an invisible absence: the
        // row renders nowhere and nobody is reminded it is owed.
        for b in BLOCKED {
            assert!(
                find(b.gate).is_some(),
                "BLOCKED names `{}`, which is not a registered gate",
                b.gate
            );
        }
    }

    #[test]
    fn every_blocked_row_carries_a_readable_deadline() {
        for b in BLOCKED {
            assert!(
                b.expires_epoch_day().is_some(),
                "BLOCKED row for `{}` has an unparseable expiry {:?} \
                 (must be YYYY-MM-DD)",
                b.gate,
                b.expires
            );
        }
    }

    #[test]
    fn no_product_tier_gate_is_blocked() {
        // A block is affordable because it costs coverage, not because it is
        // free. Blocking a T0-T4 gate is a real decision and must be argued in
        // review; this test makes it impossible to do quietly. Raise it only
        // together with a ledger row showing the surface going uncovered.
        for b in BLOCKED {
            let g = find(b.gate).expect("checked by every_blocked_row_names_a_registered_gate");
            assert_eq!(
                g.tier,
                Tier::SelfTest,
                "gate `{}` is blocked but sits in product tier {} — a blocked \
                 product gate silently removes coverage. If this is intended, \
                 land the coverage-ledger row that shows the surface uncovered \
                 in the SAME commit, then relax this test deliberately.",
                b.gate,
                g.tier.label()
            );
        }
    }

    /// THE demonstrated falsifier for the BLOCKED mechanism.
    ///
    /// `selftest-blocked`'s declared mutation is "move the expiry into the
    /// past". This asserts the consequence directly, on the same pure function
    /// the run loop calls — so the mechanism is proven red-able without a
    /// 2-3 h falsifier sweep, and without depending on the system clock.
    #[test]
    fn an_expired_block_flips_from_blocked_to_fail() {
        let b = block_for("selftest-blocked").expect("the permanent witness must be declared");
        let deadline = b.expires_epoch_day().unwrap();

        // The day before the deadline: still blocked.
        assert!(!block_is_expired(b, deadline - 1));
        // The deadline itself, and after: expired. `>=`, not `>` — a block
        // expires ON its date, not the day after.
        assert!(block_is_expired(b, deadline));
        assert!(block_is_expired(b, deadline + 1));

        // And the mutation's own effect, applied to a copy of the row.
        let mutated = Blocked::new(b.gate, b.issue, "2000-01-01", b.reason);
        assert!(
            block_is_expired(&mutated, today_epoch_day()),
            "the declared mutation must make the block expired TODAY"
        );
    }

    #[test]
    fn a_malformed_expiry_is_expired_not_forever() {
        // Fail toward noticing: a typo must not buy an unbounded block.
        let bad = Blocked::new("selftest-blocked", "issue", "not-a-date", "typo");
        assert!(bad.expires_epoch_day().is_none());
        assert!(block_is_expired(&bad, 0));
    }

    #[test]
    fn parse_ymd_matches_known_epoch_days() {
        assert_eq!(parse_ymd("1970-01-01"), Some(0));
        assert_eq!(parse_ymd("1970-01-02"), Some(1));
        assert_eq!(parse_ymd("2000-03-01"), Some(11017));
        assert_eq!(parse_ymd("2024-02-29"), Some(19782)); // a real leap day
        assert_eq!(parse_ymd("2026-08-10"), Some(20675));
        // Malformations, each of which would otherwise become a silent block.
        assert_eq!(parse_ymd(""), None);
        assert_eq!(parse_ymd("2026-8-10"), None);
        assert_eq!(parse_ymd("2026/08/10"), None);
        assert_eq!(parse_ymd("2026-13-01"), None);
        assert_eq!(parse_ymd("2026-00-01"), None);
        assert_eq!(parse_ymd("2026-01-00"), None);
    }
}
