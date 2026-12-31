//! Family **S** — stdlib behaviour, every covered public symbol at its edge
//! classes (v2 §3.1).
//!
//! # Why this family exists
//!
//! The mandate: *"compiler + standard lib + built-in 100 % coverage with many
//! use cases … we could've caught them if our tests include different variation
//! of usage of those syntax + imports etc."*
//!
//! Before this family the whole Layer-1 corpus imported exactly two modules —
//! `Sky.Core.Prelude` and `Std.Log`. Every other stdlib module was dark to it.
//! The coverage ledger derives a module's `corpus`-gate coverage from the
//! imports its generator templates emit (`coverage_ledger.rs:2164-2170`), so
//! "dark to the corpus" was also *counted* as dark — correctly. This family is
//! what changes that number, and it changes it by asserting VALUES, not by
//! adding imports.
//!
//! # The honesty constraint, applied to a stdlib
//!
//! `gen.rs`'s module docstring states the rule: only assert values the
//! generator constructed itself, known before the compiler runs. For stdlib
//! behaviour there are exactly three legitimate sources of such a value, and
//! every expectation in this file comes from one of them:
//!
//! 1. **Universal, published constants.** `sha256 ""` is
//!    `e3b0c442…7852b855` because SHA-256 says so; `base64 "Hello"` is
//!    `SGVsbG8=` because RFC 4648 says so. No Sky artefact is consulted.
//! 2. **Elm semantics.** Sky is an Elm-family language (`AGENTS.md`), so
//!    `String.length "世界" == 2` (code points, not bytes), `List.take -1 xs ==
//!    []`, `modBy 3 -1 == 2` (floored) are known from the language family the
//!    surface deliberately copies.
//! 3. **The module's own written promise** — its `-- |` docstring, or, for the
//!    pure-Sky modules (`Sky.Core.Error`, `Sky.Core.Basics`, `Sky.Core.Maybe`,
//!    …), its Sky source, which IS the specification the compiler must
//!    faithfully compile. Asserting `Error.toString (Error.io "boom") == "IO:
//!    boom"` tests that the compiler compiles `Error.sky` correctly; it is not
//!    a snapshot of what the compiler happened to print.
//!
//! What is **NOT** a legitimate source, and appears nowhere below: the Go
//! runtime's implementation. Where a docstring and the Go body disagree, this
//! file asserts the **docstring**, because that is the promise the product
//! made. A resulting red is a finding, which is the point.
//!
//! Values that could only be obtained by running the compiler are not asserted
//! at all — they are omitted and named in the report, rather than admitted as
//! [`Class::D`] filler that would inflate the coverage numerator (v2 §5.5).
//!
//! # The axis witness
//!
//! `stdlib_edge`'s axis-under-test is `edge`, neutralised at `nominal`. Moving
//! from the nominal input to an empty / boundary / unicode / failure input
//! changes both the emitted Go (different literals, different branches) and the
//! value — so this stratum witnesses its axis by emit-shape AND carries an
//! independent oracle, which is the strongest form available here.
//!
//! `stdlib_import`'s axis-under-test is `shadow`, neutralised at `none`, for a
//! reason `witness.rs` already documents at length: **import syntax is erased by
//! name resolution**, so five spellings of the same import emit byte-identical
//! Go and no emit-shape witness for `import_shape` can ever exist. `shadow` is
//! the axis that does reach the compiler, and — unlike the inert `collision`
//! axis on the older `import_shape` stratum — its values produce genuinely
//! different programs with genuinely different, generator-predicted values.

use super::axes::*;
use super::gen::{Body, Expect};

// ---------------------------------------------------------------------------
// One assertion
// ---------------------------------------------------------------------------

/// One battery item: a Sky expression, and the `String` the generator predicts
/// it will render to.
///
/// `render` is the *rendering* of the expression down to a `String` — the case
/// prints `String`s only, so a `Bool` becomes `"T"`/`"F"`, a `Maybe Int` becomes
/// its digits or `"N"`, a `Result` becomes its payload or `"E"`. The rendering
/// is chosen by the constructor, so a battery author cannot accidentally
/// compare an `Int` against a `Bool`'s spelling.
#[derive(Clone, Debug)]
pub struct Check {
    /// The Sky expression, already rendered to `String`.
    body: String,
    /// The value the generator predicted, before any compiler ran.
    expect: String,
    /// `Module.symbol` this item exercises — the coverage claim, per item.
    covers: &'static [&'static str],
}

impl Check {
    /// The Sky expression, already rendered to `String`.
    pub fn body(&self) -> &str {
        &self.body
    }
    /// The value the generator predicted, before any compiler ran.
    pub fn expect(&self) -> &str {
        &self.expect
    }
    /// `Module.symbol` this item exercises — the coverage claim, per item.
    pub fn covers(&self) -> &'static [&'static str] {
        self.covers
    }
}

/// A `String`-valued expression.
pub fn s(covers: &'static [&'static str], expr: &str, expect: &str) -> Check {
    Check {
        body: expr.to_string(),
        expect: expect.to_string(),
        covers,
    }
}

/// An `Int`-valued expression.
pub fn i(covers: &'static [&'static str], expr: &str, expect: i64) -> Check {
    Check {
        body: format!("String.fromInt ({expr})"),
        expect: expect.to_string(),
        covers,
    }
}

/// A `Float`-valued expression, rendered through `String.fromFloat`.
pub fn f(covers: &'static [&'static str], expr: &str, expect: &str) -> Check {
    Check {
        body: format!("String.fromFloat ({expr})"),
        expect: expect.to_string(),
        covers,
    }
}

/// A `Bool`-valued expression. `"T"` / `"F"` rather than `toString`, so the
/// assertion does not also depend on how `Bool` renders.
pub fn bo(covers: &'static [&'static str], expr: &str, expect: bool) -> Check {
    Check {
        body: format!("if {expr} then\n        \"T\"\n\n    else\n        \"F\""),
        expect: if expect { "T" } else { "F" }.to_string(),
        covers,
    }
}

/// A `Maybe Int`. `Nothing` renders as `"N"`.
pub fn mi(covers: &'static [&'static str], expr: &str, expect: Option<i64>) -> Check {
    Check {
        body: format!(
            "case {expr} of\n        Just v ->\n            String.fromInt v\n\n        Nothing ->\n            \"N\""
        ),
        expect: expect.map(|v| v.to_string()).unwrap_or_else(|| "N".into()),
        covers,
    }
}

/// A `Maybe String`. `Nothing` renders as `"N"`.
pub fn ms(covers: &'static [&'static str], expr: &str, expect: Option<&str>) -> Check {
    Check {
        body: format!(
            "case {expr} of\n        Just v ->\n            v\n\n        Nothing ->\n            \"N\""
        ),
        expect: expect.unwrap_or("N").to_string(),
        covers,
    }
}

/// A `Result Error String`. `Err` renders as `"E"` — the case asserts THAT the
/// failure branch was taken, never the message, because a message is not a
/// value the generator constructed.
pub fn rs(covers: &'static [&'static str], expr: &str, expect: Option<&str>) -> Check {
    Check {
        body: format!(
            "case {expr} of\n        Ok v ->\n            v\n\n        Err _ ->\n            \"E\""
        ),
        expect: expect.unwrap_or("E").to_string(),
        covers,
    }
}

/// A `Result Error Int`.
pub fn ri(covers: &'static [&'static str], expr: &str, expect: Option<i64>) -> Check {
    Check {
        body: format!(
            "case {expr} of\n        Ok v ->\n            String.fromInt v\n\n        Err _ ->\n            \"E\""
        ),
        expect: expect.map(|v| v.to_string()).unwrap_or_else(|| "E".into()),
        covers,
    }
}

/// A `List Int`, rendered comma-joined.
pub fn li(covers: &'static [&'static str], expr: &str, expect: &str) -> Check {
    Check {
        body: format!("String.join \",\" (List.map String.fromInt ({expr}))"),
        expect: expect.to_string(),
        covers,
    }
}

/// A `List String`, rendered comma-joined.
pub fn ls(covers: &'static [&'static str], expr: &str, expect: &str) -> Check {
    Check {
        body: format!("String.join \",\" ({expr})"),
        expect: expect.to_string(),
        covers,
    }
}

/// The LENGTH of a list. Used where the elements' order or spelling is not a
/// promise the surface makes, so asserting them would be asserting the
/// implementation.
pub fn ln(covers: &'static [&'static str], expr: &str, expect: i64) -> Check {
    Check {
        body: format!("String.fromInt (List.length ({expr}))"),
        expect: expect.to_string(),
        covers,
    }
}

// ---------------------------------------------------------------------------
// The covered surfaces
// ---------------------------------------------------------------------------

/// One stdlib module this family covers, and how the generated case reaches it.
#[derive(Clone, Copy, Debug)]
pub struct Surface {
    /// The `surface` axis value.
    pub slug: &'static str,
    /// The real module path — drawn from `sky-stdlib/`, never invented. The
    /// ledger parses this out of the emitted import line to charge the `corpus`
    /// gate with the module.
    pub module: &'static str,
    /// Extra modules the battery needs in scope.
    pub also: &'static [&'static str],
}

const fn sf(slug: &'static str, module: &'static str) -> Surface {
    Surface {
        slug,
        module,
        also: &[],
    }
}

const fn sf2(slug: &'static str, module: &'static str, also: &'static [&'static str]) -> Surface {
    Surface { slug, module, also }
}

/// Every surface Family S covers today.
///
/// This is deliberately the **pure, value-assertable** part of the stdlib: a
/// module whose surface is `Task Error a` cannot be asserted from a plain
/// `checkValue : String`, and a module whose output is a `VNode` / `Element` is
/// covered by Layer 2, not here. What is NOT in this list is dark to Family S,
/// and the gap is reported rather than papered over.
pub const SURFACES: &[Surface] = &[
    sf("string", "Sky.Core.String"),
    sf("list", "Sky.Core.List"),
    sf("dict", "Sky.Core.Dict"),
    sf("set", "Sky.Core.Set"),
    sf("maybe", "Sky.Core.Maybe"),
    sf("result", "Sky.Core.Result"),
    // `Sky.Core.Tuple` (v0.27) is pure Sky with Elm's `Tuple` semantics, so
    // every member is value-assertable (the ratchet named it dark when it
    // landed; this is the cover).
    sf("tuple", "Sky.Core.Tuple"),
    // `Sky.Core.Array` (v0.29.0): Elm's persistent array, pure, so every
    // member is value-assertable. `List` folds a `toIndexedList`.
    sf2("array", "Sky.Core.Array", &["Sky.Core.List as List"]),
    sf("char", "Sky.Core.Char"),
    sf("encoding", "Sky.Core.Encoding"),
    sf("crypto", "Sky.Core.Crypto"),
    sf("secret", "Sky.Core.Secret"),
    // `Sky.Core.Http.Origin` (v0.35.6): the canonical text of a literal origin
    // and the URL that `Http.atOrigin` builds are pure values.
    sf2("origin", "Sky.Core.Http.Origin", &["Sky.Core.Http as Http"]),
    sf("math", "Sky.Core.Math"),
    sf("basics", "Sky.Core.Basics"),
    sf("tostring", "Sky.Core.ToString"),
    sf("path", "Sky.Core.Path"),
    sf("error", "Sky.Core.Error"),
    sf("decimal", "Std.Decimal"),
    sf2("money", "Std.Money", &["Sky.Core.Maybe as Maybe"]),
    sf("csv", "Std.Csv"),
    sf("regex", "Sky.Core.Regex"),
    sf2(
        "json",
        "Sky.Core.Json.Encode",
        &["Sky.Core.Json.Decode as Decode"],
    ),
    // ---- the five modules the ledger named as dark-but-assertable ----------
    //
    // `.claude/AUTONOMOUS_GOAL.md`: *"67 of 87 stdlib modules are dark to Family
    // S. Most are `Task`-valued or render `Element`s, which a value assertion
    // cannot reach. `Sky.Core.Bytes`, `Sky.Core.Jwt`, `Std.Codec`,
    // `Std.Markdown`, `Std.Compression` are pure and assertable — real,
    // closeable gaps."* These are those five, and two of them needed a way in
    // that did not exist for the modules above:
    //
    // * `Std.Compression` is entirely `Task Error a`. `Task.run : Task e a ->
    //   Result e a` is the bridge, and the operations are deterministic, so a
    //   `Result` assertion is a value assertion.
    // * `Std.Markdown` returns `Element msg`. The case walks the tree with its
    //   own fold over `Std.Ui`'s exposed constructors — which also makes the
    //   module's SECURITY promise ("never emits raw HTML, scripts, or event
    //   handlers") assertable, by counting `Raw` nodes.
    sf2("bytes", "Sky.Core.Bytes", &["Sky.Core.Maybe as Maybe"]),
    sf2("jwt", "Sky.Core.Jwt", &["Sky.Core.Json.Encode as Encode"]),
    sf("codec", "Std.Codec"),
    // `Std.Ui` for the `Element` fold (the `Raw`-node count) and for
    // `Ui.layout`; `Std.Html` for `render`, which is what turns the tree into
    // the HTML string the security assertions are actually about.
    sf2("markdown", "Std.Markdown", &["Std.Ui", "Std.Html as Html"]),
    sf2(
        "compression",
        "Std.Compression",
        &["Sky.Core.Task as Task", "Sky.Core.Bytes as Bytes"],
    ),
    sf2(
        "image",
        "Std.Image",
        &["Sky.Core.Task as Task", "Sky.Core.Encoding as Encoding"],
    ), // v0.27.0 crypto and QR modules. Sign / Kx / Kdf / Qr are pure and
    // byte-assertable against published vectors; Noise / CPace and key
    // generation are `Task`s bridged with `Task.run`, asserted by the
    // property the protocol promises (see the batteries).
    sf2(
        "sign",
        "Std.Crypto.Sign",
        &[
            "Sky.Core.Secret as Secret",
            "Sky.Core.Bytes as Bytes",
            "Sky.Core.Task as Task",
        ],
    ),
    sf2(
        "kx",
        "Std.Crypto.Kx",
        &[
            "Sky.Core.Secret as Secret",
            "Sky.Core.Bytes as Bytes",
            "Sky.Core.Task as Task",
        ],
    ),
    // v0.33.0: the X-Wing hybrid KEM, against the draft-11 vector 1.
    sf2(
        "hybrid",
        "Std.Crypto.Kx.Hybrid",
        &[
            "Sky.Core.Secret as Secret",
            "Sky.Core.Bytes as Bytes",
            "Sky.Core.Crypto as Crypto",
            "Sky.Core.Task as Task",
        ],
    ),
    sf2(
        "kdf",
        "Std.Crypto.Kdf",
        &["Sky.Core.Secret as Secret", "Sky.Core.Bytes as Bytes"],
    ),
    sf2(
        "noise",
        "Std.Crypto.Noise",
        &["Std.Crypto.Kx as Kx", "Sky.Core.Task as Task"],
    ),
    sf2(
        "cpace",
        "Std.Crypto.Cpace",
        &["Sky.Core.Secret as Secret", "Sky.Core.Task as Task"],
    ),
    sf("qr", "Std.Qr"),
    // v0.29.0 Std.Xml (with Decode and Encode) and Std.Zip: parsing and
    // building are pure `Result`s, so every member is value-assertable.
    sf2(
        "xml",
        "Std.Xml",
        &["Std.Xml.Decode as XD", "Std.Xml.Encode as XE"],
    ),
    sf("zip", "Std.Zip"),
    // v0.29.0 Std.Office.Xlsx and Std.Office.Docx: read and write are pure
    // `Result`s over bytes, so a write read back is value-assertable.
    sf2("office", "Std.Office.Xlsx", &["Std.Office.Docx as Docx"]),
    // v0.29.0 Std.Image.Canvas: drawings asserted by their encoded size and
    // by pixelDiff against a base canvas (`Task`s bridged with `Task.run`).
    sf2(
        "imagecanvas",
        "Std.Image.Canvas",
        &[
            "Sky.Core.Task as Task",
            "Std.Image as Image",
            "Sky.Core.Error as Error",
        ],
    ),
    // v0.27.0 streaming child processes and file watching. Both surfaces are
    // `Task`s bridged with `Task.run`; the expected values are what the
    // spawned POSIX tools (`sh`, `cat`, `stty`) and the documented coalescing
    // rules promise, not observations of this runtime.
    sf2("process", "Sky.Core.Process", &["Sky.Core.Task as Task"]),
    sf2(
        "watch",
        "Std.Watch",
        &["Sky.Core.Task as Task", "Sky.Core.File as File"],
    ),
    // v0.27.0 Std.Sync: Ref / Mutex / Queue, bridged with `Task.run`. The
    // expected values are the documented semantics (an atomic update loses
    // no write, FIFO order, Nothing once closed and empty, Err on a push to a
    // closed queue), not observations of this runtime.
    sf2("sync", "Std.Sync", &["Sky.Core.Task as Task"]),
    // v0.30.0 Task.timeout / Task.remaining: a deadline that travels with a
    // Task. The expected values are the documented contract (a result in
    // time unchanged, a missed deadline is `task` / `DeadlineExceeded`, the
    // earlier outer deadline wins, `remaining` is Nothing outside a timeout),
    // not observations of this runtime.
    sf2(
        "deadline",
        "Sky.Core.Task",
        &["Sky.Core.Time as Time", "Sky.Core.Error as Error"],
    ),
    // v0.30.0 Std.Breaker: a circuit breaker on Std.Sync. The expected values
    // are the documented contract (closed until `failures` counting failures,
    // an open breaker refuses with `breaker` / `Open` and does not run the
    // call, a non-counting error leaves it closed, a trial success closes it),
    // not observations of this runtime.
    sf2(
        "breaker",
        "Std.Breaker",
        &["Sky.Core.Task as Task", "Sky.Core.Error as Error"],
    ),
    // v0.34.0 Std.Audit (#410): the event builders and the back-pressure
    // predicate are pure Sky. The expected values are the module's written
    // promise (the fields an event carries, the last detail for a key wins
    // on write, `isBackpressure` is `"audit"` / `"Backpressure"` only).
    sf2("audit", "Std.Audit", &["Sky.Core.Error as Error"]),
    // v0.34.0 Std.Auth.Totp (#411): `Totp.code` is pure, asserted against
    // the published RFC 6238 (Appendix B) and RFC 4226 (Appendix D) vectors.
    sf2("totp", "Std.Auth.Totp", &["Sky.Core.Secret as Secret"]),
    // v0.34.0 Std.Auth.Passkey (#411): the relying party, the browser half's
    // names and the island answer decoder are pure. The expected values are
    // the module's written promise.
    sf2(
        "passkey",
        "Std.Auth.Passkey",
        &["Sky.Core.Json.Decode as Decode", "Sky.Core.Error as Error"],
    ),
    // v0.31.0 Std.I18n / Std.I18n.Format: locales, CLDR plural rules,
    // overrides and CLDR formatting are pure. The program has no [i18n]
    // section, so its locale is en and it carries English CLDR data only. The
    // expected values are CLDR's own (plural categories, en patterns) and the
    // documented refusals, not observations of this runtime.
    sf2(
        "i18n",
        "Std.I18n",
        &[
            "Std.I18n.Format as Format",
            "Std.Money as Money",
            "Sky.Core.Error as Error",
        ],
    ),
    // v0.28.0 Std.Ai.Local: a model reference and a spec are pure values (the
    // reference string IS the pinning contract: it carries the digest), and a
    // refusal of an unpinned model is decided before any fetch, so the
    // failure edge needs no network and no engine. The expected values are
    // the documented reference syntax, not observations of this runtime.
    sf2("ailocal", "Std.Ai.Local", &["Sky.Core.Task as Task"]),
    // v0.28.0 Std.Ai.Failure: the typed view of an AI failure is pure. A
    // failure built with `toError` reads back through `fromError` (the same
    // path a runtime failure takes), with the documented kind and retry flag;
    // another domain and an unknown code read as `Nothing`. The expected
    // values are the documented table (docs/ai/local.md), not observations.
    sf2(
        "aifailure",
        "Std.Ai.Failure",
        &["Sky.Core.Error as Error", "Std.Money as Money"],
    ),
    // v0.28.0 Std.Ai.Eval: a suite run against a `Provider.custom` that
    // answers from a table, so every expected value follows from the table
    // and the documented scorers (exact, contains, regex), the gate and the
    // exact McNemar p-value, not from a model.
    // v0.28.0 Std.Ai.Store: the pure part of the registry's artefact store —
    // AWS Signature Version 4 against the published AWS "GET Object" example,
    // a location's round trip, and the typed refusal of an unknown scheme.
    sf2(
        "aistore",
        "Std.Ai.Store",
        &[
            "Sky.Core.Secret as Secret",
            "Sky.Core.Error as Error",
            "Sky.Core.Crypto as Crypto",
        ],
    ),
    // v0.28.0 Std.Ai.Registry: its pure naming — a version's label (the
    // candidate a suite runs under) and its served name (the model a server
    // knows the adapter by).
    sf2("airegistry", "Std.Ai.Registry", &[]),
    // v0.28.0 Std.Ai.Train: the trainer's protocol and the progress fold are
    // pure. A protocol line decodes to its event, a run's lines fold into its
    // progress (steps, a relaunch and the step it resumed from), and a line of
    // another protocol version is the typed ToolchainFailed. The expected
    // values follow from the documented protocol (docs/ai/train.md), not from
    // a trainer.
    sf2(
        "aitrain",
        "Std.Ai.Train",
        &[
            "Std.Ai.Failure as Failure",
            "Sky.Core.String as String",
            "Sky.Core.List as List",
            "Sky.Core.Maybe as Maybe",
        ],
    ),
    // v0.28.0 phase 4 Std.Ai.Serve: the tier's pure parts. vLLM's command line
    // for a tier, the base id an adapter must match, and a Cloud Run
    // service's resource name. The expected values follow from the documented
    // tier (docs/ai/serve.md) and the Cloud Run API's resource names.
    sf2(
        "aiserve",
        "Std.Ai.Serve",
        &["Sky.Core.String as String", "Sky.Core.List as List"],
    ),
    // v0.28.0 phase 4 Std.Ai.Cloud.Google: the pure helpers. A machine type's
    // accelerator, Google's label rule, and the typed failure a refusal is: a
    // quota is QuotaExceeded, a stockout CapacityUnavailable, anything else
    // RemoteRejected. The expected values follow from Google's documented
    // machine table and label rule, not from a call.
    sf2(
        "aigooglecloud",
        "Std.Ai.Cloud.Google",
        &[
            "Std.Ai.Failure as Failure",
            "Sky.Core.String as String",
            "Sky.Core.List as List",
            "Sky.Core.Maybe as Maybe",
        ],
    ),
    // v0.28.0 Std.Ai.Device: the decision is a pure function of the device's
    // capabilities, the server's offer and the prompt's length; its expected
    // values follow from the rules in docs/ai/device.md, not from a device.
    sf2(
        "aidevice",
        "Std.Ai.Device",
        &[
            "Std.Ai.Failure as Failure",
            "Sky.Core.String as String",
            "Sky.Core.List as List",
            "Sky.Core.Maybe as Maybe",
        ],
    ),
    sf2(
        "aieval",
        "Std.Ai.Eval",
        &[
            "Std.Ai.Provider as Provider",
            "Std.Db as Db",
            "Sky.Core.Task as Task",
            "Sky.Core.Error as Error",
        ],
    ),
    // v0.28.0 Std.Ai.Dataset.Scrub: pure text rules. The expected values are
    // published test numbers (card test numbers pass Luhn, the ISO 13616
    // example IBAN passes mod 97) and the documented placeholders, not
    // observations of this runtime.
    sf2(
        "aiscrub",
        "Std.Ai.Dataset.Scrub",
        &[
            "Sky.Core.Dict as Dict",
            "Sky.Core.Tuple as Tuple",
            "Sky.Core.Error as Error",
        ],
    ),
    // v0.28.0 Std.Ai.Dataset: the split is a documented pure function (the
    // first 28 bits of sha256 "<seed>:<key>" modulo the weights), so the
    // expected parts are computed outside Sky; canonical JSONL has sorted keys;
    // a chat that breaks the limits is the typed DatasetInvalid.
    sf2(
        "aidataset",
        "Std.Ai.Dataset",
        &[
            "Sky.Core.Task as Task",
            "Sky.Core.Error as Error",
            "Sky.Core.Result as Result",
            "Std.Ai.Failure as Failure",
        ],
    ),
    // v0.28.0 Std.Ai.Dataset.Synthetic: a plan is pure, and a run against a
    // `Provider.custom` teacher that answers from the request gives counts that
    // follow from the generator, not from a model.
    sf2(
        "aisynthetic",
        "Std.Ai.Dataset.Synthetic",
        &[
            "Std.Ai.Provider as Provider",
            "Std.Ai.Dataset as Dataset",
            "Sky.Core.Task as Task",
            "Sky.Core.Error as Error",
            "Sky.Core.Dict as Dict",
        ],
    ),
    // v0.28.0 Std.Ai.Pipeline: a pipeline's members, a suite evaluated on a
    // `suiteWith` provider that answers by adapter (so the verdict follows
    // from the provider, not a model), and the typed refusals of an unknown
    // member and a bad verb.
    sf2(
        "aipipeline",
        "Std.Ai.Pipeline",
        &[
            "Std.Ai.Provider as Provider",
            "Std.Ai.Eval as Eval",
            "Std.Ai.Failure as Failure",
            "Std.Db as Db",
            "Sky.Core.Task as Task",
            "Sky.Core.Error as Error",
        ],
    ),
    // v0.27.0 Std.Ui.Canvas and Std.Ui.Terminal. A scene is asserted as the
    // SVG it renders (`Html.render (Canvas.toSvg …)`), which is exactly what
    // every web backend draws; the terminal as the island element it renders
    // (`Html.render (Ui.layout [] (Terminal.view …))`). The expected
    // markup follows the renderer's rules (attributes in name order, text
    // escaped), not an observation of it.
    sf2(
        "canvas",
        "Std.Ui.Canvas",
        &["Std.Html as Html", "Std.Ui as Ui"],
    ),
    sf2(
        "terminal",
        "Std.Ui.Terminal",
        &["Std.Html as Html", "Std.Ui as Ui"],
    ),
];

pub fn surface(slug: &str) -> &'static Surface {
    SURFACES
        .iter()
        .find(|s| s.slug == slug)
        .unwrap_or_else(|| panic!("no stdlib surface for slug {slug:?}"))
}

/// The qualifier a `import <module>` puts in scope: the module's LAST path
/// segment, unless the case imports it under an alias.
///
/// Used by the coverage report to turn a `covers` tag such as
/// `"String.toUpper"` back into the `(module, symbol)` pair the real inventory
/// is keyed on.
pub fn qualifier_of(module: &str) -> &str {
    match import_alias(module) {
        Some(a) => a,
        None => module.rsplit('.').next().expect("module has a segment"),
    }
}

// ---------------------------------------------------------------------------
// The coverage report
// ---------------------------------------------------------------------------

/// Which `(module, symbol)` pairs Family S actually asserts something about.
///
/// Derived from the per-item `covers` tags, not from the imports — importing a
/// module proves nothing about it. This is the numerator of any claim this
/// family makes, and it is deliberately smaller than "every module we import".
pub fn covered_symbols() -> std::collections::BTreeSet<(String, String)> {
    let mut out = std::collections::BTreeSet::new();
    for s in SURFACES {
        // The qualifier a `covers` tag is written against, mapped back to the
        // module that actually owns the symbol.
        let mut owners: Vec<(&str, &str)> = vec![(qualifier_of(s.module), s.module)];
        for m in s.also {
            // `also` entries may carry their own alias, e.g.
            // `Sky.Core.Json.Decode as Decode`.
            let (path, alias) = match m.split_once(" as ") {
                Some((p, a)) => (p, a),
                None => (*m, m.rsplit('.').next().unwrap()),
            };
            owners.push((alias, path));
        }
        for e in EDGE.values {
            for c in battery(s.slug, e) {
                for tag in c.covers {
                    let Some((q, sym)) = tag.split_once('.') else {
                        continue;
                    };
                    // `JsonEncode` / `JsonDecode` are written in the tags
                    // because `Encode` / `Decode` alone do not say which module
                    // a symbol belongs to.
                    // `Kernel.<Pseudo>.<name>` — a member of a KERNEL
                    // pseudo-module (`hir::KERNEL_FUNCTIONS`), not a symbol in
                    // any `.sky` module's `exposing` list. `toString`, `modBy`,
                    // `compare`, `negate`, `List.sort`, … are reachable in
                    // every Sky program and appear in NO `api/symbols.json`
                    // entry, because that manifest is built entirely from
                    // `sky-stdlib/**.sky` headers + `exposing` lists.
                    //
                    // Until 2026-08-11 they were tagged `Prelude.*` and mapped
                    // to `Sky.Core.Prelude`, a module the inventory does not
                    // contain — so they contributed to NEITHER the numerator
                    // nor the denominator and simply vanished. They are now
                    // attributed to a `kernel:<Pseudo>` namespace which
                    // [`kernel_inventory`] gives a real denominator, so the
                    // report divides them by something instead of dropping
                    // them. See `report`'s KERNEL section.
                    if q == "Kernel" {
                        if let Some((pseudo, name)) = sym.split_once('.') {
                            out.insert((format!("kernel:{pseudo}"), name.to_string()));
                        }
                        continue;
                    }
                    let module = match q {
                        // `JsonEncode` / `JsonDecode` are written in the tags
                        // because `Encode` / `Decode` alone do not say which
                        // module a symbol belongs to.
                        "JsonEncode" => "Sky.Core.Json.Encode",
                        "JsonDecode" => "Sky.Core.Json.Decode",
                        other => owners
                            .iter()
                            .find(|(alias, _)| *alias == other)
                            .map(|(_, m)| *m)
                            .unwrap_or(s.module),
                    };
                    out.insert((module.to_string(), sym.to_string()));
                }
            }
        }
    }
    // The `dict_key_crossing` stratum is Family S too, and its claim is the same
    // shape: `(module, symbol)` derived from per-item `covers` tags, never from
    // the fact that it imports `Sky.Core.Dict`.
    out.extend(super::dict_crossing::covered_symbols());
    out
}

/// The KERNEL pseudo-module surface: pseudo-module -> every member it
/// advertises, read from `hir::KERNEL_FUNCTIONS` through the same accessor the
/// `exposing (..)` binder uses.
///
/// **This is the answer to a denominator that omitted real symbols.**
/// `api/symbols.json` is built entirely from `sky-stdlib/**.sky` module headers
/// and `exposing` lists (`project::render_doc_site_export`), so a symbol that
/// exists only as a kernel-qualifier member — `toString`, `modBy`, `compare`,
/// `negate`, `List.sort`, `List.sortBy`, and 90-odd others — has no entry, is
/// invisible to `sky doc`, and cannot be divided by. The bridge that once
/// carried kernel metadata into the doc path (`project/src/kernel_api.rs`) was
/// deleted in `054f6d26`, so nothing has fed it since v0.19.
///
/// The honest repair is not to invent `.sky` signatures for them — that is a
/// per-module typing project with its own ratchet
/// (`project/tests/kernel_signature_coverage.rs`) and its own regression
/// history — but to COUNT them, in their own namespace, against their own
/// denominator. `hir` is the single source of truth for both, so this table
/// cannot drift from what the surface advertises.
pub fn kernel_inventory() -> std::collections::BTreeMap<String, std::collections::BTreeSet<String>>
{
    let mut out: std::collections::BTreeMap<String, std::collections::BTreeSet<String>> =
        Default::default();
    for (_, pseudo) in hir::KERNEL_MODULES {
        let Some(members) = hir::kernel_functions(pseudo) else {
            continue;
        };
        out.entry((*pseudo).to_string())
            .or_default()
            .extend(members.iter().map(|m| (*m).to_string()));
    }
    for (pseudo, member) in ROUTED_ONLY_KERNEL_MEMBERS {
        out.entry((*pseudo).to_string())
            .or_default()
            .insert((*member).to_string());
    }
    out
}

/// Kernel members that a user can CALL but that `hir::KERNEL_FUNCTIONS` does not
/// advertise — the surface is bounded by the LOWERER's routing table, not by
/// `hir`'s, and the two have drifted.
///
/// Found by this file's own `every_kernel_covers_tag_is_advertised_by_hir` test
/// on its first run. `List.sortWith` type-checks, lowers, builds and runs:
///
/// ```text
/// import Sky.Core.List as List
/// main = println (String.join "," (List.map String.fromInt
///          (List.sortWith (\a b -> b - a) [ 2, 10, 9 ])))   -- prints 10,9,2
/// ```
///
/// …yet it is in neither `KERNEL_FUNCTIONS` nor `PRELUDE_QUALIFIERS`. It
/// resolves because the qualifier surface is only checked at CODEGEN
/// (`[E4005] List has no member notAThing (the Sky runtime exports no
/// rt.List_notAThing)`), against `lower::kernel`'s table — which does route it
/// (`rust/crates/lower/src/kernel.rs:206`).
///
/// The consequence for a coverage number: a symbol users call is in no
/// inventory at all, so it can be neither covered nor reported as uncovered.
/// That is the same dishonesty class this whole section exists to remove, one
/// layer down, so it is DECLARED here rather than dropped — and the declaration
/// is checked from both ends (see
/// `every_routed_only_member_is_really_routed_and_really_unadvertised`), so a
/// row cannot rot into a lie either by the member disappearing or by `hir`
/// catching up.
///
/// The fix belongs in `hir` (advertise it) plus a `.sky` signature, which is the
/// declared "93 kernel members have no Sky signature" work with its own ratchet
/// (`project/tests/kernel_signature_coverage.rs`) — not a coverage-accounting
/// change, and not something to smuggle in here.
///
/// **Currently empty — the one member it held (`List.sortWith`) was closed the
/// way this docstring prescribed.** The kernel-metadata unification advertised
/// `sortWith` in `hir::KERNEL_FUNCTIONS[List]` (`crates/hir/src/kernel.rs`) and
/// gave it a `.sky` signature (`sky-stdlib/Sky/Core/List.sky`), so it now lives
/// in the ordinary `kernel_inventory()` and is rejected at type-check, not
/// codegen, when misspelled. `every_routed_only_member_is_really_routed_and_
/// really_unadvertised` flagged the leftover row as a lie; it is removed here.
/// The mechanism stays: a genuinely routed-but-unadvertised member found later
/// is DECLARED here (and checked from both ends) until `hir` catches up.
const ROUTED_ONLY_KERNEL_MEMBERS: &[(&str, &str)] = &[];

/// The stdlib inventory: module → its public `exposing` surface, read from the
/// SAME `api/symbols.json` the coverage ledger uses (the `sky doc --export`
/// code path, in process — no `sky` binary, ~60 ms).
///
/// Extracted from [`report`] so the RATCHET below and the printed report share
/// one definition of the denominator. Two readings of "what is public" is how
/// a report and its gate come to disagree while both stay green.
pub fn inventory(
    root: &std::path::Path,
) -> Result<std::collections::BTreeMap<String, std::collections::BTreeSet<String>>, String> {
    let tmp = std::env::temp_dir().join(format!(
        "sky-familyS-inventory-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&tmp);
    let (proj, out) = (tmp.join("project"), tmp.join("site"));
    std::fs::create_dir_all(&proj)
        .and(std::fs::create_dir_all(&out))
        .map_err(|e| format!("cannot create {}: {e}", tmp.display()))?;
    let manifest = project::render_doc_site_export(root, &proj, &out)
        .map_err(|e| format!("sky doc --export code path FAILED: {e}"))
        .and_then(|()| {
            std::fs::read_to_string(out.join("api").join("symbols.json"))
                .map_err(|e| format!("no api/symbols.json: {e}"))
        });
    let _ = std::fs::remove_dir_all(&tmp);
    let json: serde_json::Value =
        serde_json::from_str(&manifest?).map_err(|e| format!("symbols.json is not JSON: {e}"))?;
    let mut inventory: std::collections::BTreeMap<String, std::collections::BTreeSet<String>> =
        Default::default();
    for e in json["entries"]
        .as_array()
        .map(|a| a.as_slice())
        .unwrap_or(&[])
    {
        let (m, n) = (
            e["module"].as_str().unwrap_or_default(),
            e["name"].as_str().unwrap_or_default(),
        );
        if !m.is_empty() && !n.is_empty() {
            inventory
                .entry(m.to_string())
                .or_default()
                .insert(n.to_string());
        }
    }
    Ok(inventory)
}

// ---------------------------------------------------------------------------
// THE RATCHET — what makes item 3's number load-bearing
// ---------------------------------------------------------------------------
//
// `.claude/AUTONOMOUS_GOAL.md` item 3 claims *"67 of 87 stdlib modules are dark
// to Family S … `Sky.Core.Bytes`, `Sky.Core.Jwt`, `Std.Codec`, `Std.Markdown`,
// `Std.Compression` are pure and assertable — real, closeable gaps."* Those five
// were closed, and the CASE COUNTS behind them are pinned exactly
// (`CORPUS_EXPECTED` / `CORPUS_BEHAVIOURAL_EXPECTED`). The MODULE number was
// not pinned by anything: `report` computed it, printed it, and returned 0 no
// matter what it said, and no workflow or script ran the subcommand at all. It
// could have gone back to 67 in silence.
//
// Two things are pinned here, and both are checked from `cargo test -p xtask`
// (already in CI: `cargo test --workspace --exclude ty --locked`) as well as by
// `report`'s exit code, so the number fails in CI without costing a tier gate.
// The whole computation is ~60 ms.
//
// WHY A SET AND A CEILING, NOT A PERCENTAGE. `kernel_signature_coverage.rs` is
// the precedent: it freezes the exact membership that is untyped today and
// ratchets DOWN only. A set says which module regressed; a percentage says only
// that something did.

/// Every stdlib module Family S asserts **at least one public symbol** in.
/// **Ratchets: this set may only GROW.**
///
/// A module dropping out is the regression item 3's number describes, and it is
/// checked by exact equality — so covering a new module also fails here, asking
/// for the row (and for item 3's number to be restated). Both directions matter:
/// an un-updated list is how a coverage claim goes stale while staying green.
///
/// This counts ASSERTION, not mention. `Sky.Core.Task`, `Std.Html` and `Std.Ui`
/// appear in `SURFACES`'s `also` lists — they are imported so the `markdown` /
/// `compression` batteries can reach `Task.run` and fold an `Element` — but no
/// battery asserts a value ABOUT a symbol of theirs, so they are NOT here. The
/// printed report used to count them as touched, which understated the dark set
/// by exactly those 3 (it said 59; the honest number is 62). `Sky.Core.Task`
/// has been asserted since v0.30.0 (the `deadline` surface).
pub const ASSERTED_MODULES: &[&str] = &[
    "Sky.Core.Array",
    "Sky.Core.Basics",
    "Sky.Core.Bytes",
    "Sky.Core.Char",
    "Sky.Core.Crypto",
    "Sky.Core.Dict",
    "Sky.Core.Encoding",
    "Sky.Core.Error",
    // v0.35.6: Sky.Core.Http.Origin lands covered, not dark.
    "Sky.Core.Http.Origin",
    "Sky.Core.Json.Decode",
    "Sky.Core.Json.Encode",
    "Sky.Core.Jwt",
    "Sky.Core.List",
    "Sky.Core.Math",
    "Sky.Core.Maybe",
    "Sky.Core.Path",
    "Sky.Core.Regex",
    "Sky.Core.Result",
    "Sky.Core.Secret",
    "Sky.Core.Set",
    "Sky.Core.String",
    "Sky.Core.ToString",
    "Sky.Core.Tuple",
    "Std.Codec",
    "Std.Compression",
    // v0.27.0: the crypto and QR modules land covered, not dark.
    "Std.Crypto.Cpace",
    "Std.Crypto.Kdf",
    "Std.Crypto.Kx",
    // v0.33.0: the X-Wing hybrid KEM lands covered, not dark.
    "Std.Crypto.Kx.Hybrid",
    "Std.Crypto.Noise",
    "Std.Crypto.Sign",
    "Std.Csv",
    "Std.Decimal",
    "Std.Image",
    "Std.Markdown",
    "Std.Money",
    "Std.Qr",
    // v0.29.0: Std.Xml, its Decode and Encode, and Std.Zip land covered
    // (`xml` and `zip` surfaces).
    "Std.Xml",
    "Std.Xml.Decode",
    "Std.Xml.Encode",
    "Std.Zip",
    // v0.29.0: Std.Office.Xlsx and Std.Office.Docx land covered (`office`).
    "Std.Office.Xlsx",
    "Std.Office.Docx",
    // v0.29.0: Std.Image.Canvas lands covered (`imagecanvas`).
    "Std.Image.Canvas",
    // v0.27.0: the streaming process surface and Std.Watch land covered.
    "Sky.Core.Process",
    "Std.Watch",
    // v0.27.0: Std.Sync lands covered (`sync` surface).
    "Std.Sync",
    // v0.30.0: Sky.Core.Task is asserted by the `deadline` surface
    // (`Task.timeout`, `Task.remaining`).
    "Sky.Core.Task",
    // v0.30.0: Std.Breaker lands covered (`breaker` surface).
    "Std.Breaker",
    // v0.34.0: Std.Audit (#410), Std.Auth.Totp and Std.Auth.Passkey (#411).
    "Std.Audit",
    "Std.Auth.Totp",
    "Std.Auth.Passkey",
    // v0.31.0: Std.I18n and Std.I18n.Format land covered (`i18n` surface).
    "Std.I18n",
    "Std.I18n.Format",
    // v0.28.0: Std.Ai.Local lands covered (`ailocal` surface).
    "Std.Ai.Local",
    // v0.28.0: Std.Ai.Failure lands covered (`aifailure` surface).
    "Std.Ai.Failure",
    // v0.28.0: Std.Ai.Eval lands covered (`aieval` surface).
    "Std.Ai.Eval",
    // v0.28.0: Std.Ai.Store and Std.Ai.Registry land covered (`aistore`,
    // `airegistry` surfaces).
    "Std.Ai.Store",
    "Std.Ai.Registry",
    // v0.28.0: Std.Ai.Train lands covered (`aitrain` surface).
    "Std.Ai.Train",
    // v0.28.0 phase 4: Std.Ai.Serve and Std.Ai.Cloud.Google land covered
    // (`aiserve`, `aigooglecloud` surfaces).
    "Std.Ai.Serve",
    "Std.Ai.Cloud.Google",
    // v0.28.0: Std.Ai.Device lands covered (`aidevice` surface).
    "Std.Ai.Device",
    // v0.28.0: Std.Ai.Dataset, its Scrub and Synthetic modules land covered
    // (`aidataset`, `aiscrub`, `aisynthetic` surfaces).
    "Std.Ai.Dataset",
    "Std.Ai.Dataset.Scrub",
    "Std.Ai.Dataset.Synthetic",
    // v0.28.0: Std.Ai.Pipeline lands covered (`aipipeline` surface).
    "Std.Ai.Pipeline",
    // v0.27.0: Std.Ui.Canvas (its SVG) and Std.Ui.Terminal (its widget
    // payloads) land covered, not dark.
    "Std.Ui.Canvas",
    "Std.Ui.Terminal",
];

/// Stdlib modules with NO Family-S assertion at all — item 3's "dark" number.
/// **FAIL-ON-INCREASE**, like `coerce-floor`.
///
/// 87 modules in the inventory, 25 asserted ⇒ 62 dark. Item 3 was written when
/// it was 67 and predicted "~62"; this is that number, measured rather than
/// estimated. A new stdlib module that nothing asserts pushes it up and turns
/// this red — which is the intended conversation, not an accident: the module is
/// either coverable (cover it) or it is `Task`/`Element`-shaped (say so here and
/// raise the ceiling in the same commit).
///
/// Raised 62 → 63 (2026-08-18) for `Sky.Config`: it is config-shaped, not
/// value-producing. Its surface is `default` + `withX` builders that produce an
/// opaque `Config` consumed for its EFFECT by the compiler-emitted
/// `rt.ApplyConfig(Main_config())`, exactly the `Task`/`Element`-shaped case
/// this comment names — the Family-S value corpus has no value to assert on. Its
/// behaviour is covered instead by `runtime-go/rt/sky_config_test.go` (the
/// precedence gate + mutation proof + behavioural oracle) and
/// `rust/crates/project/tests/sky_config_entry.rs` (discovery / DCE / emission).
///
/// Raised 63 → 64 (2026-08-22) for `Std.Spa`: it is the client-side TEA entry
/// module (Sky.Spa), config-shaped in exactly the same way. Its surface is
/// `config` (produces an opaque `AppConfig` consumed for its EFFECT by
/// `Spa_app`) + `app` (returns `Task Error ()`, forced at `main`), so the
/// Family-S value corpus has no value to assert on. Its behaviour is covered
/// instead by the Sky.Spa examples (`examples/60-spa-todos` … `64-app-native` —
/// real Sky.Spa apps compiled to `GOOS=js GOARCH=wasm`) and the kernel-surface
/// gate
/// (`rust/crates/project/tests/kernel_surface.rs`, which pins `Std/Spa.sky`'s
/// `config`/`app` bindings + `Spa_config`/`Spa_app` runtime symbols in sync).
///
/// Raised 64 → 66 (2026-08-24) for `Std.Native` + `Std.Bundle` (exp/spa):
///   * `Std.Native` is client device capabilities, every binding an effect
///     (`geolocation`/`clipboard*`/`share`/`storage*`/`notify`/`pick*`/`bridge`,
///     each `Ffi.kernel "Native_*"` → `Task Error a`). There is no pure value for
///     a Family-S corpus to assert; the effects are covered e2e by
///     `examples/64-app-native` (browser + iOS + Android) and the `!js` Err-stub
///     tests in `runtime-go/rt/native_test.go`.
///   * `Std.Bundle` is BUILD-TIME packaging identity — an opaque `Bundle` built
///     by the `withX` builder, read at `sky build --target` time, not at runtime.
///     It has no runtime value semantics to assert; it is covered by the bundle
///     unit tests + `--target` build tests in `rust/crates/sky/src/main.rs`.
///
/// Raised 66 → 67 (2026-08-27) for `Std.App` (unified-app-builder):
///   * `Std.App` is the app builder — `App.app`/`web`/`cli`/`tui` produce an
///     opaque `App` value, refined by `withX` builders, run by `App.run` to a
///     `Task Error ()`; the view is an `Element`/`Html`/`String`. There is no
///     pure value a Family-S corpus can assert. It is covered by the `--target`
///     dispatch + view-adapter build/run tests (`rust/crates/sky` `*_flow.rs`,
///     `check_std_app`) and the migrated example sweep, not here.
///   * `Sky.Core.Secret`, added in the same window, is NOT dark — its
///     `reveal ∘ fromString` boundary is a pure value assertion (`secret_battery`).
///
/// Raised 67 → 74 (2026-09-14) for `Std.Durable` + the six `Std.Ai.*` modules —
/// the durable-execution and LLM/agentic substrate. Every one is EFFECT-shaped:
/// its reason to exist is a `Task Error a` boundary, not a pure value the
/// Family-S value corpus can generate and print. Each is proven instead by a
/// dedicated Layer-2 integration test (`rust/crates/sky/tests/*_flow.rs`), which
/// asserts the property that actually matters — exactly-once resume, a firewall
/// decision, an exact cost total, nearest-neighbour recall — far more than a
/// value snippet could:
///   * `Std.Durable` — the workflow engine. `register`/`start`/`poll`/`step`/
///     `sleep`/`signal` are all `Task`-returning; `conn`/`runId`/`isSuspend` are
///     internal accessors over an opaque `Ctx` a corpus cannot construct. Its
///     exactly-once step-journalling is proven by `durable_flow.rs`
///     ("poll1 charges=1 / poll2 charges=1 status=done").
///   * `Std.Ai.Provider` — a chat backend over `Sky.Core.Http`; `chat` is the
///     `Task`. Proven by `ai_policy_router_flow.rs` (router dispatch) and the
///     durable-agent flows (the model call as a journalled step).
///   * `Std.Ai.Agent` — `oneShot`/`toolLoop` build opaque `WorkflowDef`s run as
///     durable workflows. Proven by `durable_agent_flow.rs` +
///     `durable_agent_tools_flow.rs`.
///   * `Std.Ai.Tool` — the tool protocol; `run`/`exec` are `Task`. Proven by
///     `durable_agent_tools_flow.rs` ("tools records=1 status=done").
///   * `Std.Ai.Policy` — the action firewall; `gate` is `Task Error (Outcome a)`.
///     Its decision logic is proven by `ai_policy_router_flow.rs` ("policy-allow:
///     ran:ok" / "policy-high: pending" — the High-risk effect did NOT run).
///   * `Std.Ai.Trace` — the token+cost ledger; `setup`/`record`/`totalCost` are
///     `Task` over `Std.Db`. The exact-decimal cost roll-up is proven by
///     `ai_trace_flow.rs` ("total=1.05", summed over `Std.Decimal`, never float).
///   * `Std.Ai.Memory.Pg` — pgvector storage; `search`/`hybridSearch` are `Task`.
///     Proven against a REAL cluster by `ai_memory_pg_flow.rs` ("search=a
///     hybrid=b"). The whole stack is exercised end-to-end by the
///     `examples/66-slack-agent` capstone via `slack_agent_flow.rs`.
///
/// Lowered 74 -> 73 (v0.27.0 phase 5B): `Sky.Core.Process`, dark until now,
/// gained the `process` surface with the streaming API, and the new
/// `Std.Watch` landed covered (`watch` surface), so the dark set shrank by one.
/// A ceiling that stays above the measured number would let a module go dark
/// again unnoticed.
///
/// Raised 73 -> 74 (v0.27.0 downstream round 5): the new `Std.Nav`. Its whole
/// surface is `Cmd` values (`pushUrl`, `replaceUrl`, `clearFragment`); a
/// command has no pure String rendering for a Family-S assertion, and what it
/// does happens in a browser. It is covered instead by
/// `runtime-go/rt/nav_test.go` (the URL rule, the Sky.Live tab delivery),
/// `nav_client_test.go` (the browser client in node), the `spa_split_flow.rs`
/// `a_server_arm_navigation_*` tests and the browser e2e `scripts/nav-e2e.sh`
/// (Sky.Live and web:app, Chrome and WebKit, strict CSP).
///
/// Raised 74 -> 75 (v0.28.0): the new `Std.Ai.Endpoint`. Its whole surface is
/// an opaque `Endpoint` built by `withX` builders and consumed for its EFFECT:
/// `provider` (calls go through a runtime-resolved slot and queue), `warm` and
/// `describe` are `Task`s whose answer depends on the process environment.
/// There is no pure value a Family-S assertion can print. It is covered by
/// `runtime-go/rt/ai_test.go` (the resolution rule, precedence, prefix, queue,
/// retries, no fallback), `tests/Std/Ai/ProviderEndpointTest.sky` (the
/// `sky-suites` gate) and `rust/crates/sky/tests/ai_cli_flow.rs` /
/// `ai_local_live.rs` (a compiled program's slots on a fake and on the real
/// engine). `Std.Ai.Local`, added in the same release, lands covered
/// (`ailocal` surface).
///
/// Raised 75 -> 76 (v0.29.0): the new `Sky.Core.Array`. It IS pure and
/// value-assertable, so this raise is a gap, not a property of the module: no
/// Family-S battery was written for it in the collection-performance batch.
/// It is covered by `tests/conformance/tests/ArrayConformanceTest.sky` (12
/// cases in the `conformance` gate, including an edit-distance table) and by
/// `runtime-go/rt/array_trie_test.go` (a 20,000-step model test against a Go
/// slice with every old version re-checked). Adding an `array` surface here
/// lowers the ceiling back to 75.
///
/// Lowered 76 -> 75 (v0.29.0): `Sky.Core.Array` gained the `array` surface
/// (every export asserted at the nominal, empty, boundary, unicode and
/// failure edges, including pushes across the 32 and 1,024 trie boundaries).
///
/// Raised 75 -> 76 (v0.30.0): the new `Std.Admission`. It is config-shaped,
/// like `Sky.Config`: an opaque `Policy` built by `withX` builders and consumed
/// for its EFFECT by `install` (a `Task`) and `App.withAdmission`. What it does
/// happens to HTTP requests under load, so it is covered by
/// `runtime-go/rt/admission_test.go` (limit, Retry-After, origin first, slot
/// released after a panic, hook decisions, env over code, the Sky.Live api
/// path) and `spa_split_flow.rs`
/// `an_admission_policy_gates_api_routes_on_live_and_on_the_split_backend`
/// (the Sky hook on Sky.Live and the split backend), not here.
///
/// Lowered 75 -> 74 (v0.30.0): `Sky.Core.Task`, imported by many batteries
/// but asserted by none, gained the `deadline` surface (`Task.timeout`,
/// `Task.remaining`).
/// Net (v0.30.0): 75 + 1 (Std.Admission) - 1 (Sky.Core.Task) = 75.
///
/// Raised 75 -> 76 (v0.31.0): the new `Std.Html.Document`. Its `Attribute` is
/// opaque and Sky has no reader for it: the values exist only to be written on
/// the root `<html>` element, which a Sky program cannot observe. Its
/// behaviour is covered where it happens, by
/// `runtime-go/rt/document_attrs_test.go` (BCP 47 check, data-name rules,
/// last-wins, escaping), `live_document_test.go`, `spa_ssr_document_test.go`,
/// `webview_document_test.go`, `live_doc_client_test.go` and the browser
/// gate `scripts/document-e2e.sh` (Sky.Live and web:app), not here.
///
/// Raised 76 -> 78 (v0.33.0, measured 2026-12-03): the new `Std.Csp` and
/// `Std.Hsts`. Each builds an opaque header value that only `App.withCsp` /
/// `App.withHsts` (and the `Std.Live` / `Sky.Http.Server` twins) read, and
/// the header is observable only on a served response. It is covered where
/// it happens: `runtime-go/rt/app_security_config_test.go` (source checks,
/// header text) and `rust/crates/sky/tests/app_builders_reach_web_app.rs`
/// (the installed `Hsts` / `Csp` settings on `web` and `web:app`), not here.
///
/// Raised 78 -> 79 (v0.33.0): the new
/// `Std.Session`. Its state exists only inside a served web request: `[E2020]`
/// refuses a `Session` call in a program that declares no state, and outside a
/// request `get` / `update` give `NoSession`, so a plain Family S program has
/// no normal path to assert. It is covered where it happens:
/// `runtime-go/rt/session_state_test.go`, `session_state_store_test.go` and
/// `session_state_p6_test.go` (store contract on every backend, CAS,
/// concurrency, sign-out, rotation, size limit), and
/// `rust/crates/sky/tests/spa_session_state_flow.rs` and
/// `spa_session_state_e2e_flow.rs` (served Sky.Spa and Sky.Live, wire canary,
/// replicas), not here.
pub const DARK_MODULE_CEILING: usize = 79;

/// The five modules item 3 named, with the EXACT number of their public symbols
/// Family S asserts. **Exact, never `>=`** (registry.rs: *"`ty/tests/reject.rs`
/// USED to assert `>= 13` against an actual 63 — deleting 50 corpus files kept
/// it green"*).
///
/// [`ASSERTED_MODULES`] alone would let a module keep its seat with one surviving
/// assertion after the rest were deleted. These five are the closure item 3 is
/// measured on, so they are pinned symbol-count-exact as well.
pub const ITEM3_ASSERTED_COUNTS: &[(&str, usize)] = &[
    ("Sky.Core.Bytes", 11),
    ("Sky.Core.Jwt", 13),
    ("Std.Codec", 18),
    ("Std.Compression", 5),
    ("Std.Markdown", 2),
];

/// Modules with >= 1 asserted PUBLIC symbol, and the count per module.
///
/// Intersected with the inventory on purpose: a `covers` tag naming a symbol
/// that is not public must not buy a module a seat.
pub fn asserted_per_module(
    inventory: &std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
) -> std::collections::BTreeMap<String, usize> {
    let covered = covered_symbols();
    let mut out = std::collections::BTreeMap::new();
    for (module, public) in inventory {
        let n = covered
            .iter()
            .filter(|(m, s)| m == module && public.contains(s))
            .count();
        if n > 0 {
            out.insert(module.clone(), n);
        }
    }
    out
}

/// Check the three pins above. Empty means the ratchet holds.
///
/// Shared by [`report`]'s exit code and by the `cargo test` below, so the CLI
/// and CI cannot disagree about whether coverage regressed.
pub fn ratchet_failures(
    inventory: &std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
) -> Vec<String> {
    check_pins(&asserted_per_module(inventory), inventory.len())
}

/// The pin check itself, over plain data.
///
/// Split from [`ratchet_failures`] so the tests can hand it a perturbed
/// coverage picture directly. A ratchet whose only test feeds it the real,
/// passing tree proves nothing about whether it can fail.
pub fn check_pins(
    asserted: &std::collections::BTreeMap<String, usize>,
    inventory_modules: usize,
) -> Vec<String> {
    let mut fails = Vec::new();

    let pinned: std::collections::BTreeSet<&str> = ASSERTED_MODULES.iter().copied().collect();
    let live: std::collections::BTreeSet<&str> = asserted.keys().map(|s| s.as_str()).collect();
    for lost in pinned.difference(&live) {
        fails.push(format!(
            "REGRESSION: `{lost}` is pinned in ASSERTED_MODULES but Family S now asserts \
             NOTHING public in it. The dark-module count went UP. Restore the battery's \
             `covers` tags — do not delete the row."
        ));
    }
    for gained in live.difference(&pinned) {
        fails.push(format!(
            "STALE PIN: Family S now asserts symbols in `{gained}`, which is not in \
             ASSERTED_MODULES. Add the row and restate item 3's dark-module number \
             (this is good news the pin has to record, or the claim goes stale)."
        ));
    }

    let dark = inventory_modules.saturating_sub(asserted.len());
    if dark > DARK_MODULE_CEILING {
        fails.push(format!(
            "REGRESSION: {dark} of {inventory_modules} stdlib modules are dark to Family S; \
             the ceiling is {DARK_MODULE_CEILING} (FAIL-ON-INCREASE). Cover the new module, \
             or raise the ceiling in the same commit with the reason."
        ));
    }

    for (module, want) in ITEM3_ASSERTED_COUNTS {
        let got = asserted.get(*module).copied().unwrap_or(0);
        if got != *want {
            fails.push(format!(
                "ITEM-3 MODULE `{module}`: Family S asserts {got} public symbols, pinned at \
                 {want}. Lower means the closure thinned out; higher means it grew and the \
                 pin must be raised in the same commit."
            ));
        }
    }
    fails
}

/// Print what Family S covers, against the SAME stdlib inventory the coverage
/// ledger uses ([`inventory`]), and RETURN A VERDICT.
///
/// One inventory, not two — v2 §5.3's denominator contract. A second,
/// hand-maintained symbol table would drift, and a coverage number computed
/// against a drifting denominator records a coin toss as a fact.
///
/// The report names the UNCOVERED symbols of every module the family touches.
/// That is the point: a family that imports 20 modules and asserts 300 things
/// about them is not "the stdlib covered", and the honest number is the one
/// that says so out loud.
///
/// The exit code is [`ratchet_failures`]. Until 2026-08-12 this function ended
/// `0` unconditionally and no workflow or script invoked it, so the number it
/// printed could regress in silence.
///
/// One inventory, not two — v2 §5.3's denominator contract. A second,
/// hand-maintained symbol table would drift, and a coverage number computed
/// against a drifting denominator records a coin toss as a fact.
///
/// The report names the UNCOVERED symbols of every module the family touches.
/// That is the point: a family that imports 20 modules and asserts 300 things
/// about them is not "the stdlib covered", and the honest number is the one
/// that says so out loud.
pub fn report(root: &std::path::Path) -> i32 {
    let inventory = match inventory(root) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("corpus.stdlib: {e}");
            return 1;
        }
    };

    let covered = covered_symbols();
    println!("FAMILY S — stdlib coverage (against api/symbols.json, the ledger's own inventory)");
    println!();
    println!(
        "  {:<26} {:>9} {:>9} {:>7}",
        "module", "asserted", "public", "%"
    );
    println!("  {}", "-".repeat(56));

    let mut tot_cov = 0usize;
    let mut tot_pub = 0usize;
    let mut gaps: Vec<(String, Vec<String>)> = Vec::new();
    let mut modules: Vec<&str> = SURFACES.iter().map(|s| s.module).collect();
    for s in SURFACES {
        for m in s.also {
            modules.push(m.split_once(" as ").map(|(p, _)| p).unwrap_or(m));
        }
    }
    modules.sort();
    modules.dedup();

    for m in &modules {
        let public = inventory.get(*m).cloned().unwrap_or_default();
        let mine: std::collections::BTreeSet<&str> = covered
            .iter()
            .filter(|(mm, _)| mm == m)
            .map(|(_, s)| s.as_str())
            .collect();
        // Only count assertions against symbols the inventory agrees exist —
        // a tag naming a symbol that is not public would otherwise inflate the
        // numerator with something no user can call.
        let hit = public.iter().filter(|s| mine.contains(s.as_str())).count();
        tot_cov += hit;
        tot_pub += public.len();
        println!(
            "  {m:<26} {hit:>9} {:>9} {:>6.0}%",
            public.len(),
            if public.is_empty() {
                100.0
            } else {
                hit as f64 / public.len() as f64 * 100.0
            }
        );
        let missing: Vec<String> = public
            .iter()
            .filter(|s| !mine.contains(s.as_str()))
            .cloned()
            .collect();
        if !missing.is_empty() {
            gaps.push((m.to_string(), missing));
        }
    }

    println!("  {}", "-".repeat(56));
    println!(
        "  {:<26} {tot_cov:>9} {tot_pub:>9} {:>6.0}%",
        "TOTAL (touched modules)",
        if tot_pub == 0 {
            0.0
        } else {
            tot_cov as f64 / tot_pub as f64 * 100.0
        }
    );
    let all_modules = inventory.len();
    // ASSERTS, not "touches". This line used to divide by `modules.len()` — the
    // SURFACES list, which includes `also` imports (`Sky.Core.Task`, `Std.Html`,
    // `Std.Ui`) that no battery asserts anything about. Counting an import as
    // coverage understated the dark set by 3 and made the reported number
    // kinder than the truth. `ASSERTED_MODULES` is what the ratchet pins.
    let asserted_modules = asserted_per_module(&inventory);
    println!();
    println!(
        "  Family S ASSERTS a public symbol in {} of {all_modules} stdlib modules. The other \
         {} are dark to this family (ceiling {DARK_MODULE_CEILING}, FAIL-ON-INCREASE).",
        asserted_modules.len(),
        all_modules.saturating_sub(asserted_modules.len())
    );
    if !gaps.is_empty() {
        println!();
        println!("  ---- symbols with no Family-S assertion ----");
        for (m, missing) in &gaps {
            println!("  {m} ({}):", missing.len());
            println!("      {}", missing.join(", "));
        }
    }
    println!();
    println!(
        "  This number counts a symbol only when a battery item asserts a value \
         ABOUT it. Importing a module is not covering it."
    );

    // ---- the KERNEL surface, counted separately and never merged -----------
    //
    // Two inventories with two denominators, reported apart. Merging them would
    // dilute one number with the other's shape; omitting the kernel one is what
    // the ledger's own gap list called out, and it is what this section closes.
    let kernel = kernel_inventory();
    let mut k_cov = 0usize;
    let mut k_pub = 0usize;
    let mut k_gaps: Vec<(String, Vec<String>)> = Vec::new();
    println!();
    println!("KERNEL pseudo-modules (hir::KERNEL_FUNCTIONS) — a SEPARATE denominator.");
    println!("  These members are reachable in every Sky program and appear in NO");
    println!("  `api/symbols.json` entry: that manifest is built from `sky-stdlib/**.sky`");
    println!("  `exposing` lists alone. Reported here so the count is stated rather than");
    println!("  silently dropped. NOT added to the stdlib totals above.");
    println!();
    println!(
        "  {:<26} {:>9} {:>9} {:>7}",
        "pseudo-module", "asserted", "advertised", "%"
    );
    println!("  {}", "-".repeat(56));
    for (pseudo, members) in &kernel {
        let key = format!("kernel:{pseudo}");
        let mine: std::collections::BTreeSet<&str> = covered
            .iter()
            .filter(|(mm, _)| *mm == key)
            .map(|(_, s)| s.as_str())
            .collect();
        let hit = members.iter().filter(|s| mine.contains(s.as_str())).count();
        k_cov += hit;
        k_pub += members.len();
        if hit > 0 {
            println!(
                "  {pseudo:<26} {hit:>9} {:>9} {:>6.0}%",
                members.len(),
                hit as f64 / members.len() as f64 * 100.0
            );
        }
        let missing: Vec<String> = members
            .iter()
            .filter(|s| !mine.contains(s.as_str()))
            .cloned()
            .collect();
        if !missing.is_empty() && hit > 0 {
            k_gaps.push((pseudo.clone(), missing));
        }
    }
    println!("  {}", "-".repeat(56));
    println!(
        "  {:<26} {k_cov:>9} {k_pub:>9} {:>6.0}%",
        "TOTAL (all kernel pseudos)",
        if k_pub == 0 {
            0.0
        } else {
            k_cov as f64 / k_pub as f64 * 100.0
        }
    );
    if !k_gaps.is_empty() {
        println!();
        println!(
            "  ---- kernel members with no Family-S assertion, in a pseudo-module we touch ----"
        );
        for (m, missing) in &k_gaps {
            println!("  {m} ({}):", missing.len());
            println!("      {}", missing.join(", "));
        }
    }

    // ---- the verdict --------------------------------------------------------
    //
    // This subcommand used to end `0` here regardless of every number above it,
    // and nothing in `.github/**` or `scripts/**` invoked it. It printed a
    // coverage claim that nothing could falsify. Now it has a verdict, and the
    // same verdict is asserted from `cargo test -p xtask` so CI carries it.
    let fails = ratchet_failures(&inventory);
    println!();
    if fails.is_empty() {
        println!(
            "corpus.stdlib: PASS — {} asserted module(s), {} dark (ceiling {DARK_MODULE_CEILING}), \
             item-3 module counts exact.",
            asserted_modules.len(),
            all_modules.saturating_sub(asserted_modules.len())
        );
        return 0;
    }
    eprintln!("corpus.stdlib: FAIL — the stdlib-coverage ratchet does not hold:");
    for f in &fails {
        eprintln!("  * {f}");
    }
    1
}

#[cfg(test)]
mod ratchet_tests {
    //! The CI face of the ratchet.
    //!
    //! `cargo test --workspace --exclude ty --locked` already runs on every push
    //! (`.github/workflows/rust-ci.yml`), so item 3's module number now fails a
    //! per-push job without adding a gate to the T1 tier or a second in the
    //! workflow to forget to add. The whole check is ~60 ms: the inventory comes
    //! from `project::render_doc_site_export` in process, not from a `sky`
    //! binary, so there is nothing to build and nothing to go stale.

    fn repo_root() -> std::path::PathBuf {
        // crates/xtask -> crates -> rust -> repo
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(3)
            .expect("repo root from crates/xtask")
            .to_path_buf()
    }

    /// The pins hold: no module lost its assertions, the dark count did not
    /// rise, and the five modules item 3 named still assert exactly what they
    /// asserted when it was closed.
    #[test]
    fn stdlib_coverage_ratchet_holds() {
        let inv = super::inventory(&repo_root()).expect("stdlib inventory");
        let fails = super::ratchet_failures(&inv);
        assert!(
            fails.is_empty(),
            "the Family-S stdlib-coverage ratchet broke:\n  * {}",
            fails.join("\n  * ")
        );
    }

    /// The live tree's asserted picture, as [`super::check_pins`] sees it.
    fn live() -> std::collections::BTreeMap<String, usize> {
        let inv = super::inventory(&repo_root()).expect("stdlib inventory");
        super::asserted_per_module(&inv)
    }

    /// The inventory really does contain the 87 modules the dark count divides
    /// by, and the five item-3 modules are really in it.
    ///
    /// Without this, every arm below could be measuring an empty inventory and
    /// agreeing with itself.
    #[test]
    fn the_inventory_is_real() {
        let inv = super::inventory(&repo_root()).expect("stdlib inventory");
        assert!(
            inv.len() >= 80,
            "the stdlib inventory collapsed to {} modules — the denominator is wrong, \
             not the coverage",
            inv.len()
        );
        for (m, _) in super::ITEM3_ASSERTED_COUNTS {
            assert!(
                inv.contains_key(*m),
                "item-3 module `{m}` is not in the inventory"
            );
        }
    }

    /// ARM 1 — a pinned module losing every assertion is a REGRESSION.
    #[test]
    fn losing_a_module_is_caught() {
        let mut a = live();
        assert!(
            a.remove("Std.Markdown").is_some(),
            "Std.Markdown must start asserted"
        );
        let fails = super::check_pins(&a, 87);
        assert!(
            fails
                .iter()
                .any(|f| f.contains("REGRESSION") && f.contains("Std.Markdown")),
            "a module that went dark must be reported, got: {fails:?}"
        );
    }

    /// ARM 2 — covering a module the pin does not list is a STALE PIN, so the
    /// dark number cannot silently improve either.
    #[test]
    fn covering_a_new_module_is_caught() {
        let mut a = live();
        a.insert("Std.Email".to_string(), 3);
        let fails = super::check_pins(&a, 87);
        assert!(
            fails
                .iter()
                .any(|f| f.contains("STALE PIN") && f.contains("Std.Email")),
            "a newly covered module must demand its row, got: {fails:?}"
        );
    }

    /// ARM 3 — the dark ceiling is FAIL-ON-INCREASE.
    #[test]
    fn a_new_dark_module_is_caught() {
        let a = live();
        // One more uncovered module than the tree actually has: derived from the
        // real inventory so this arm does not rot when a module is added (adding
        // `Sky.Config` moved the total 87 → 88, which is exactly the ceiling
        // bump this arm must stay one ahead of).
        let one_more = super::inventory(&repo_root())
            .expect("stdlib inventory")
            .len()
            + 1;
        let fails = super::check_pins(&a, one_more);
        assert!(
            fails.iter().any(|f| f.contains("dark to Family S")),
            "one more uncovered stdlib module must breach the ceiling, got: {fails:?}"
        );
    }

    /// ARM 4 — an item-3 module keeping its seat while its assertions are
    /// gutted is caught by the exact count, which [`super::ASSERTED_MODULES`]
    /// alone would miss.
    #[test]
    fn thinning_an_item3_module_is_caught() {
        let mut a = live();
        a.insert("Std.Codec".to_string(), 1);
        let fails = super::check_pins(&a, 87);
        assert!(
            fails
                .iter()
                .any(|f| f.contains("ITEM-3 MODULE") && f.contains("Std.Codec")),
            "an item-3 module down to one assertion must be reported, got: {fails:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// The batteries
// ---------------------------------------------------------------------------

/// The battery for one `(surface, edge)` point.
///
/// An empty battery means the point is **not admissible** — the surface has no
/// meaningful case in that edge class (there is no unicode edge for
/// `Sky.Core.Math`). `axes::admissible` drops those points so the manifest
/// records exactly the cases that exist, rather than padding the count with
/// vacuous ones.
pub fn battery(slug: &str, edge: &str) -> Vec<Check> {
    match slug {
        "string" => string_battery(edge),
        "list" => list_battery(edge),
        "dict" => dict_battery(edge),
        "set" => set_battery(edge),
        "maybe" => maybe_battery(edge),
        "result" => result_battery(edge),
        "tuple" => tuple_battery(edge),
        "array" => array_battery(edge),
        "char" => char_battery(edge),
        "encoding" => encoding_battery(edge),
        "crypto" => crypto_battery(edge),
        "secret" => secret_battery(edge),
        "origin" => origin_battery(edge),
        "math" => math_battery(edge),
        "basics" => basics_battery(edge),
        "tostring" => tostring_battery(edge),
        "path" => path_battery(edge),
        "error" => error_battery(edge),
        "decimal" => decimal_battery(edge),
        "money" => money_battery(edge),
        "csv" => csv_battery(edge),
        "regex" => regex_battery(edge),
        "json" => json_battery(edge),
        "bytes" => bytes_battery(edge),
        "jwt" => jwt_battery(edge),
        "codec" => codec_battery(edge),
        "markdown" => markdown_battery(edge),
        "compression" => compression_battery(edge),
        "image" => image_battery(edge),
        "imagecanvas" => imagecanvas_battery(edge),
        "sign" => sign_battery(edge),
        "kx" => kx_battery(edge),
        "hybrid" => hybrid_battery(edge),
        "kdf" => kdf_battery(edge),
        "noise" => noise_battery(edge),
        "cpace" => cpace_battery(edge),
        "qr" => qr_battery(edge),
        "xml" => xml_battery(edge),
        "zip" => zip_battery(edge),
        "office" => office_battery(edge),
        "process" => process_battery(edge),
        "watch" => watch_battery(edge),
        "sync" => sync_battery(edge),
        "deadline" => deadline_battery(edge),
        "breaker" => breaker_battery(edge),
        "audit" => audit_battery(edge),
        "totp" => totp_battery(edge),
        "passkey" => passkey_battery(edge),
        "i18n" => i18n_battery(edge),
        "ailocal" => ailocal_battery(edge),
        "aifailure" => aifailure_battery(edge),
        "aieval" => aieval_battery(edge),
        "aistore" => aistore_battery(edge),
        "airegistry" => airegistry_battery(edge),
        "aitrain" => aitrain_battery(edge),
        "aiserve" => aiserve_battery(edge),
        "aigooglecloud" => aigooglecloud_battery(edge),
        "aidevice" => aidevice_battery(edge),
        "aiscrub" => aiscrub_battery(edge),
        "aidataset" => aidataset_battery(edge),
        "aisynthetic" => aisynthetic_battery(edge),
        "aipipeline" => aipipeline_battery(edge),
        "canvas" => canvas_battery(edge),
        "terminal" => terminal_battery(edge),
        other => panic!("no battery for surface {other:?}"),
    }
}

// --- Sky.Core.Bytes --------------------------------------------------------
//
// The module's whole reason to exist is that `String.length` / `String.slice`
// are RUNE-based and a byte buffer needs BYTE semantics — its docstring says so
// in as many words ("`Bytes.length "世界"` is 6 bytes"). So the unicode edge is
// not decoration here: it is the only place the promise can be checked at all,
// and a `Bytes` that delegated to `String` would pass every ASCII case above it.
//
// Hex and base64 expectations are RFC 4648 / the hex encoding of UTF-8 code
// points — published constants, not observations.

fn bytes_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            i(&["Bytes.length"], "Bytes.length \"abc\"", 3),
            s(&["Bytes.toHex"], "Bytes.toHex \"abc\"", "616263"),
            ms(&["Bytes.fromHex"], "Bytes.fromHex \"616263\"", Some("abc")),
            // RFC 4648 §4: "Hello" is SGVsbG8= — five bytes, one pad char.
            s(&["Bytes.toBase64"], "Bytes.toBase64 \"Hello\"", "SGVsbG8="),
            ms(
                &["Bytes.fromBase64"],
                "Bytes.fromBase64 \"SGVsbG8=\"",
                Some("Hello"),
            ),
            s(&["Bytes.append"], "Bytes.append \"a\" \"b\"", "ab"),
            // End-exclusive, byte-indexed.
            s(&["Bytes.slice"], "Bytes.slice 1 3 \"abcd\"", "bc"),
            s(&["Bytes.fromString"], "Bytes.fromString \"xy\"", "xy"),
            ms(&["Bytes.toString"], "Bytes.toString \"abc\"", Some("abc")),
            bo(&["Bytes.isEmpty"], "Bytes.isEmpty \"a\"", false),
            // `fromHex` is documented case-insensitive; `toHex` is documented
            // lowercase. Both halves in one item.
            ms(
                &["Bytes.fromHex", "Bytes.toHex"],
                "Maybe.map Bytes.toHex (Bytes.fromHex \"ABC1\")",
                Some("abc1"),
            ),
        ],
        "empty" => vec![
            i(
                &["Bytes.length", "Bytes.empty"],
                "Bytes.length Bytes.empty",
                0,
            ),
            bo(
                &["Bytes.isEmpty", "Bytes.empty"],
                "Bytes.isEmpty Bytes.empty",
                true,
            ),
            s(
                &["Bytes.toHex", "Bytes.empty"],
                "Bytes.toHex Bytes.empty",
                "",
            ),
            s(
                &["Bytes.toBase64", "Bytes.empty"],
                "Bytes.toBase64 Bytes.empty",
                "",
            ),
            ms(&["Bytes.fromHex"], "Bytes.fromHex \"\"", Some("")),
            ms(&["Bytes.fromBase64"], "Bytes.fromBase64 \"\"", Some("")),
            s(
                &["Bytes.append", "Bytes.empty"],
                "Bytes.append Bytes.empty \"a\"",
                "a",
            ),
        ],
        "boundary" => vec![
            // Negative indices count from the end (the docstring's promise).
            s(&["Bytes.slice"], "Bytes.slice 1 -1 \"abcd\"", "bc"),
            s(&["Bytes.slice"], "Bytes.slice 0 0 \"abcd\"", ""),
            s(&["Bytes.slice"], "Bytes.slice 0 4 \"abcd\"", "abcd"),
            // hex and base64 are inverses, by the docstring, so a round trip
            // over a non-printable byte must be the identity.
            ms(
                &["Bytes.fromHex", "Bytes.toHex"],
                "Maybe.map Bytes.toHex (Bytes.fromHex \"00ff10\")",
                Some("00ff10"),
            ),
            ms(
                &["Bytes.fromBase64", "Bytes.toBase64"],
                "Maybe.map Bytes.toBase64 (Bytes.fromBase64 \"AP8Q\")",
                Some("AP8Q"),
            ),
        ],
        "unicode" => vec![
            // The load-bearing one. `String.length "世界"` is 2 (code points);
            // `Bytes.length` promises 6 (UTF-8 bytes). A `Bytes` that delegated
            // to `String` is red here and green everywhere else.
            i(&["Bytes.length"], "Bytes.length \"世界\"", 6),
            s(&["Bytes.toHex"], "Bytes.toHex \"世\"", "e4b896"),
            // Slicing on BYTE indices lands exactly on the first code point,
            // which `String.slice 0 3` would not.
            ms(
                &["Bytes.slice", "Bytes.toString"],
                "Bytes.toString (Bytes.slice 0 3 \"世界\")",
                Some("世"),
            ),
            i(
                &["Bytes.length", "Bytes.fromString"],
                "Bytes.length (Bytes.fromString \"🎉\")",
                4,
            ),
        ],
        "failure" => vec![
            // Odd length, and a non-hex character.
            ms(&["Bytes.fromHex"], "Bytes.fromHex \"6\"", None),
            ms(&["Bytes.fromHex"], "Bytes.fromHex \"zz\"", None),
            ms(&["Bytes.fromBase64"], "Bytes.fromBase64 \"!!!!\"", None),
            // `toString` is Nothing on invalid UTF-8 — 0xFF is never a valid
            // lead byte. Constructed through `fromHex` so the case never has to
            // spell an invalid byte in Sky source.
            ms(
                &["Bytes.toString"],
                "Maybe.andThen Bytes.toString (Bytes.fromHex \"ff\")",
                None,
            ),
        ],
        _ => vec![],
    }
}

// --- Sky.Core.Jwt ----------------------------------------------------------
//
// The `nominal` battery asserts a COMPLETE HS256 TOKEN, byte for byte, and the
// bytes were computed outside this repository:
//
//   header  = {"alg":"HS256","typ":"JWT"}      (the shape `Jwt.encode` builds)
//   payload = {"sub":"u1"}                     (the shape `Jwt.subject` builds)
//   token   = b64url(header) "." b64url(payload) "." b64url(HMAC-SHA256(key, …))
//
// computed with `openssl dgst -sha256 -hmac sky-corpus-hs256-key-32-bytes-ok`.
// That makes it a genuine third-party oracle for `encode` — RFC 7515's
// algorithm, not the compiler's answer — which is the strongest form of
// expectation this corpus admits.
//
// The key is 32 bytes: since v0.33.0 `Jwt.hs256` refuses a shorter secret
// (RFC 7518 §3.2), and `Jwt.decode` refuses a token with no `exp`. So every
// token a decode item verifies carries `exp = 2000000000` (far past the `now`
// the items pass), and the short-key and no-`exp` cases are failure items.
//
// `decode`'s time checks are asserted AT their boundaries, because the module's
// own source fixes which side of each is inclusive: `exp` fails when
// `now >= exp`, `nbf` fails when `now < nbf`.

/// The token the generator predicts, computed from RFC 7515 + RFC 4648 outside
/// this repository. See the battery's note.
const JWT_HS256_TOKEN: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiJ1MSJ9.\
                               odr_wZgScGcF25GOXiKo5y6EYJmmAztIkVSUqmlSrpY";

fn jwt_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            rs(
                &["Jwt.encode", "Jwt.hs256", "Jwt.claims", "Jwt.subject"],
                "Jwt.encode (Jwt.hs256 (Secret.unsafeFromString \"sky-corpus-hs256-key-32-bytes-ok\")) (Jwt.subject \"u1\" Jwt.claims)",
                Some(JWT_HS256_TOKEN),
            ),
            // `decode` hands back the VERIFIED payload JSON.
            rs(
                &["Jwt.decode"],
                "Jwt.decode (Jwt.hs256 (Secret.unsafeFromString \"sky-corpus-hs256-key-32-bytes-ok\")) 0 (Secret.fromString tok)",
                Some("{\"sub\":\"u1\",\"exp\":2000000000}"),
            ),
            // The registered-claim builders, in the order `withClaim` appends.
            rs(
                &[
                    "Jwt.issuer",
                    "Jwt.audience",
                    "Jwt.issuedAt",
                    "Jwt.jwtId",
                    "Jwt.withClaim",
                ],
                "Jwt.decode (Jwt.hs256 (Secret.unsafeFromString \"sky-corpus-hs256-key-32-bytes-ok\")) 0 (Secret.fromString (signed (Jwt.claims |> Jwt.issuer \"iss1\" \
                 |> Jwt.audience \"aud1\" |> Jwt.issuedAt 5 |> Jwt.jwtId \"id1\" \
                 |> Jwt.withClaim \"role\" (Encode.string \"admin\") |> Jwt.expiresAt 2000000000)))",
                Some("{\"iss\":\"iss1\",\"aud\":\"aud1\",\"iat\":5,\"jti\":\"id1\",\"role\":\"admin\",\"exp\":2000000000}"),
            ),
        ],
        "empty" => vec![
            // The smallest token `decode` accepts: `exp` and nothing else.
            rs(
                &["Jwt.encode", "Jwt.claims", "Jwt.expiresAt"],
                "Jwt.decode (Jwt.hs256 (Secret.unsafeFromString \"sky-corpus-hs256-key-32-bytes-ok\")) 0 (Secret.fromString (signed (Jwt.expiresAt 2000000000 Jwt.claims)))",
                Some("{\"exp\":2000000000}"),
            ),
            // No claims at all still encodes: `encode` does not require `exp`.
            rs(
                &["Jwt.encode", "Jwt.claims"],
                "Result.map (\\_ -> \"encoded\") (Jwt.encode (Jwt.hs256 (Secret.unsafeFromString \"sky-corpus-hs256-key-32-bytes-ok\")) Jwt.claims)",
                Some("encoded"),
            ),
        ],
        "boundary" => vec![
            // `exp`: `now >= exp` is EXPIRED, so equality fails and one second
            // earlier passes. A `>` instead of `>=` passes the second and fails
            // the first.
            rs(
                &["Jwt.expiresAt", "Jwt.decode"],
                "Jwt.decode (Jwt.hs256 (Secret.unsafeFromString \"sky-corpus-hs256-key-32-bytes-ok\")) 99 (Secret.fromString (signed (Jwt.expiresAt 100 Jwt.claims)))",
                Some("{\"exp\":100}"),
            ),
            rs(
                &["Jwt.expiresAt", "Jwt.decode"],
                "Jwt.decode (Jwt.hs256 (Secret.unsafeFromString \"sky-corpus-hs256-key-32-bytes-ok\")) 100 (Secret.fromString (signed (Jwt.expiresAt 100 Jwt.claims)))",
                None,
            ),
            // `nbf`: `now < nbf` is NOT-YET-VALID, so equality PASSES.
            rs(
                &["Jwt.notBefore", "Jwt.decode"],
                "Jwt.decode (Jwt.hs256 (Secret.unsafeFromString \"sky-corpus-hs256-key-32-bytes-ok\")) 100 (Secret.fromString (signed (Jwt.notBefore 100 Jwt.claims |> Jwt.expiresAt 2000000000)))",
                Some("{\"nbf\":100,\"exp\":2000000000}"),
            ),
            rs(
                &["Jwt.notBefore", "Jwt.decode"],
                "Jwt.decode (Jwt.hs256 (Secret.unsafeFromString \"sky-corpus-hs256-key-32-bytes-ok\")) 99 (Secret.fromString (signed (Jwt.notBefore 100 Jwt.claims |> Jwt.expiresAt 2000000000)))",
                None,
            ),
            // The key length boundary: 31 bytes is refused, 32 signs (nominal).
            rs(
                &["Jwt.hs256", "Jwt.encode"],
                "Jwt.encode (Jwt.hs256 (Secret.unsafeFromString \"sky-corpus-hs256-key-31-bytes-n\")) Jwt.claims",
                None,
            ),
        ],
        "unicode" => vec![
            // base64url is byte-oriented, so a multi-byte claim value must
            // survive the round trip exactly.
            rs(
                &["Jwt.subject", "Jwt.decode"],
                "Jwt.decode (Jwt.hs256 (Secret.unsafeFromString \"sky-corpus-hs256-key-32-bytes-ok\")) 0 (Secret.fromString (signed (Jwt.subject \"世界\" Jwt.claims |> Jwt.expiresAt 2000000000)))",
                Some("{\"sub\":\"世界\",\"exp\":2000000000}"),
            ),
        ],
        "failure" => vec![
            // The security-relevant branches. Each must be `Err`, and a token
            // verifier that returned `Ok` on any of them is a vulnerability
            // rather than a bug.
            rs(&["Jwt.decode"], "Jwt.decode (Jwt.hs256 (Secret.unsafeFromString \"another-32-byte-key-for-corpus!!\")) 0 (Secret.fromString tok)", None),
            rs(&["Jwt.decode"], "Jwt.decode (Jwt.hs256 (Secret.unsafeFromString \"sky-corpus-hs256-key-32-bytes-ok\")) 0 (Secret.fromString (tok ++ \"x\"))", None),
            rs(&["Jwt.decode"], "Jwt.decode (Jwt.hs256 (Secret.unsafeFromString \"sky-corpus-hs256-key-32-bytes-ok\")) 0 (Secret.unsafeFromString \"abc\")", None),
            rs(&["Jwt.decode"], "Jwt.decode (Jwt.hs256 (Secret.unsafeFromString \"sky-corpus-hs256-key-32-bytes-ok\")) 0 (Secret.unsafeFromString \"\")", None),
            // A correctly signed token with no `exp` is refused by `decode`.
            rs(&["Jwt.decode"], "Jwt.decode (Jwt.hs256 (Secret.unsafeFromString \"sky-corpus-hs256-key-32-bytes-ok\")) 0 (Secret.fromString (signed Jwt.claims))", None),
            // An empty secret cannot sign (RFC 7518 §3.2: at least 32 bytes).
            rs(&["Jwt.hs256", "Jwt.encode"], "Jwt.encode (Jwt.hs256 (Secret.unsafeFromString \"\")) Jwt.claims", None),
            // RS256 with a key that is not a PEM cannot sign.
            rs(&["Jwt.encode", "Jwt.rs256"], "Jwt.encode (Jwt.rs256 (Secret.unsafeFromString \"not-a-pem\")) Jwt.claims", None),
        ],
        _ => vec![],
    }
}

// --- Std.Codec -------------------------------------------------------------
//
// Every expectation is JSON (RFC 8259) or the module's own written promise:
// `auto` snake_cases a column name and `autoCamel` "keeps camelCase … priceMinor
// stays", `maybe`'s `Nothing` "encodes as JSON null", `map` adapts "via a
// bijection (`to` on decode, `from` on encode)", `fromJsonSafe` rejects "input
// longer than maxChars BEFORE parsing".

fn codec_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(
                &["Codec.toJson", "Codec.int"],
                "Codec.toJson Codec.int 5",
                "5",
            ),
            s(
                &["Codec.toJson", "Codec.string"],
                "Codec.toJson Codec.string \"a\"",
                "\"a\"",
            ),
            s(&["Codec.bool"], "Codec.toJson Codec.bool True", "true"),
            s(&["Codec.float"], "Codec.toJson Codec.float 1.5", "1.5"),
            s(
                &["Codec.list"],
                "Codec.toJson (Codec.list Codec.int) [ 1, 2 ]",
                "[1,2]",
            ),
            s(
                &["Codec.maybe"],
                "Codec.toJson (Codec.maybe Codec.int) (Just 3)",
                "3",
            ),
            ri(
                &["Codec.fromJson"],
                "Codec.fromJson Codec.int \"5\"",
                Some(5),
            ),
            // The record path: object / field / buildObject.
            s(
                &["Codec.object", "Codec.field", "Codec.buildObject"],
                "Codec.toJson pcodec { name = \"x\", priceMinor = 9 }",
                "{\"name\":\"x\",\"priceMinor\":9}",
            ),
            rs(
                &["Codec.fromJson", "Codec.buildObject"],
                "Result.map (\\p -> p.name ++ \"/\" ++ String.fromInt p.priceMinor) \
                 (Codec.fromJson pcodec \"{\\\"name\\\":\\\"y\\\",\\\"priceMinor\\\":4}\")",
                Some("y/4"),
            ),
            // A nullary enum is stored as its readable TEXT name.
            s(&["Codec.enum"], "Codec.toJson colourCodec Blue", "\"blue\""),
            // `map`'s bijection: `from` runs on ENCODE, so 5 encodes as 4.
            s(
                &["Codec.map"],
                "Codec.toJson (Codec.map (\\n -> n + 1) (\\n -> n - 1) Codec.int) 5",
                "4",
            ),
            // `toValue` is the encoder as a plain function.
            s(
                &["Codec.toValue"],
                "Encode.encode 0 (Codec.toValue Codec.int 7)",
                "7",
            ),
        ],
        "empty" => vec![
            s(
                &["Codec.list"],
                "Codec.toJson (Codec.list Codec.int) emptyInts",
                "[]",
            ),
            s(&["Codec.string"], "Codec.toJson Codec.string \"\"", "\"\""),
            // `Nothing` is JSON null, not an omitted key and not "".
            s(
                &["Codec.maybe"],
                "Codec.toJson (Codec.maybe Codec.int) Nothing",
                "null",
            ),
        ],
        "boundary" => vec![
            // `fromJsonSafe` compares `String.length s > maxChars`, so an input
            // of EXACTLY `maxChars` is accepted and one over is not. Both sides
            // of the inequality, because an off-by-one here silently changes a
            // DoS guard.
            ri(
                &["Codec.fromJsonSafe"],
                "Codec.fromJsonSafe 1 Codec.int \"5\"",
                Some(5),
            ),
            ri(
                &["Codec.fromJsonSafe"],
                "Codec.fromJsonSafe 0 Codec.int \"5\"",
                None,
            ),
            // `auto` derives snake_case column / key names; `autoCamel` keeps
            // the camelCase spelling. The two differ on exactly one field, so
            // this pair is what distinguishes them.
            s(
                &["Codec.auto"],
                "Codec.toJson (Codec.auto blank) { name = \"x\", priceMinor = 9 }",
                "{\"name\":\"x\",\"price_minor\":9}",
            ),
            s(
                &["Codec.autoCamel"],
                "Codec.toJson (Codec.autoCamel blank) { name = \"x\", priceMinor = 9 }",
                "{\"name\":\"x\",\"priceMinor\":9}",
            ),
            // `shape` is what the DB backend derives columns from — a record
            // codec must report its columns in declaration order, a scalar must
            // report its column TYPE.
            ls(
                &["Codec.shape"],
                "List.map fst (recordCols (Codec.shape pcodec))",
                "name,priceMinor",
            ),
            s(
                &["Codec.shape", "Codec.int"],
                "scalarTag (Codec.shape Codec.int)",
                "int",
            ),
        ],
        "unicode" => vec![
            s(
                &["Codec.toJson", "Codec.string"],
                "Codec.toJson Codec.string \"世界\"",
                "\"世界\"",
            ),
            rs(
                &["Codec.fromJson", "Codec.string"],
                "Codec.fromJson Codec.string \"\\\"世界\\\"\"",
                Some("世界"),
            ),
        ],
        "failure" => {
            vec![
            // A type mismatch is an `Err`, never a zero value.
            ri(&["Codec.fromJson", "Codec.int"], "Codec.fromJson Codec.int \"\\\"x\\\"\"", None),
            ri(&["Codec.fromJson"], "Codec.fromJson Codec.int \"{\"", None),
            // A missing record field is an `Err`, not a default.
            rs(
                &["Codec.fromJson", "Codec.field"],
                "Result.map (\\p -> p.name) (Codec.fromJson pcodec \"{\\\"name\\\":\\\"y\\\"}\")",
                None,
            ),
            // An enum name outside the table is an `Err`, not the first variant.
            rs(
                &["Codec.enum"],
                "Result.map colourName (Codec.fromJson colourCodec \"\\\"green\\\"\")",
                None,
            ),
        ]
        }
        _ => vec![],
    }
}

// --- Std.Markdown ----------------------------------------------------------
//
// `render : String -> Element msg`, so the case folds the tree with its own
// walk over `Std.Ui`'s exposed constructors. Two things become assertable that
// way, and the second is the important one:
//
//   `mdText`  — the text content, in order. Enough to say a marker was CONSUMED
//               (`# Title` renders "Title", not "# Title").
//   `mdRaw`   — the number of `Raw` nodes. The module's headline promise is
//               *"the parser never emits raw HTML, scripts, or event handlers …
//               safe to feed UNTRUSTED markdown"*, and `Ui.Raw` is the ONLY
//               constructor that could carry any. Counting it is that promise,
//               stated as a number.
//
// The `failure` edge is where "thin" is made concrete: the module documents
// blockquotes and images as unsupported, and this battery pins what they
// actually do instead — a `> quote` keeps its marker as literal text, an
// `![alt](img.png)` renders as `!` plus the link text. Those are the DECLARED
// gaps, asserted so they cannot change silently.

fn markdown_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(&["Markdown.render"], "mdText \"hello\"", "hello"),
            // Every header level consumes its marker.
            s(&["Markdown.render"], "mdText \"# Title\"", "Title"),
            s(&["Markdown.render"], "mdText \"###### H6\"", "H6"),
            s(&["Markdown.render"], "mdText \"**bold**\"", "bold"),
            s(&["Markdown.render"], "mdText \"*it*\"", "it"),
            s(&["Markdown.render"], "mdText \"`code`\"", "code"),
            // A link renders its TEXT, never its URL.
            s(&["Markdown.render"], "mdText \"[txt](http://x)\"", "txt"),
            s(&["Markdown.render"], "mdText \"```\\nfn x\\n```\"", "fn x"),
            s(&["Markdown.renderInline"], "mdInline \"**b** and `c`\"", "b and c"),
        ],
        "empty" => vec![
            s(&["Markdown.render"], "mdText \"\"", ""),
            i(&["Markdown.render"], "mdRaw \"\"", 0),
            s(&["Markdown.renderInline"], "mdInline \"\"", ""),
            // A horizontal rule is a block with no text.
            s(&["Markdown.render"], "mdText \"---\"", ""),
        ],
        "boundary" => vec![
            // Bullet and ordered lists keep their items in order, with the
            // marker replaced by the renderer's own glyph.
            s(&["Markdown.render"], "mdText \"- a\\n- b\"", "•a•b"),
            s(&["Markdown.render"], "mdText \"1. a\\n2. b\"", "1.a2.b"),
            // Tables ARE rendered — cells in row-major order. The module's
            // docstring said they were "deliberately not supported in v1" while
            // `Block` carried a `TableBlock` and the parser handled it; the
            // docstring is corrected in the same commit as this case.
            s(
                &["Markdown.render"],
                "mdText \"| a | b |\\n| --- | --- |\\n| 1 | 2 |\"",
                "ab12",
            ),
            // ---- constructs that were DECLARED unsupported and now are not --
            //
            // A blockquote consumes its `>` marker (it used to survive as
            // literal text) and its lines join like any wrapped paragraph.
            s(&["Markdown.render"], "mdText \"> quote\"", "quote"),
            s(&["Markdown.render"], "mdText \"> a\\n> b\"", "a b"),
            // Inline markup inside a quote is parsed, so the quote is a block,
            // not an escaped string.
            s(&["Markdown.render"], "mdText \"> **q**\"", "q"),
            // An image is an `img`, so it contributes NO text node — the `!alt`
            // fallback text is gone. The `src` and `alt` are asserted on the
            // rendered HTML, which is where an image is observable at all.
            s(&["Markdown.render"], "mdText \"![alt](img.png)\"", ""),
            bo(
                &["Markdown.render"],
                "String.contains \"src=\\\"img.png\\\"\" (mdHtml \"![alt](img.png)\")",
                true,
            ),
            bo(
                &["Markdown.render"],
                "String.contains \"alt=\\\"alt\\\"\" (mdHtml \"![alt](img.png)\")",
                true,
            ),
            // A malformed image degrades to text rather than swallowing the
            // line — the `!` is kept and the rest parses as ordinary content.
            s(&["Markdown.render"], "mdText \"![alt](broken\"", "![alt](broken"),
            // An ordered list past the tenth item. The prefix test used to be
            // equality against `"1. "`…`"10. "`, so an eleventh item silently
            // became a paragraph mid-list.
            s(
                &["Markdown.render"],
                "mdText \"9. i\\n10. j\\n11. k\"",
                "1.i2.j3.k",
            ),
            // A rule is a RUN of 3+, not one of five hard-coded strings —
            // `------` used to render as a paragraph.
            s(&["Markdown.render"], "mdText \"------\"", ""),
            s(&["Markdown.render"], "mdText \"****\"", ""),
        ],
        "unicode" => vec![
            s(&["Markdown.render"], "mdText \"世界 **粗体**\"", "世界 粗体"),
            i(&["Markdown.render"], "mdRaw \"世界 **粗体**\"", 0),
        ],
        "failure" => vec![
            // **The security promise, as a number.** Untrusted markdown must
            // produce ZERO `Raw` nodes — `Ui.Raw` is the only constructor that
            // can carry unescaped HTML — and the script must survive as literal
            // TEXT, which `Std.Ui` escapes on render.
            i(&["Markdown.render"], "mdRaw \"<script>alert(1)</script>\"", 0),
            s(
                &["Markdown.render"],
                "mdText \"<script>alert(1)</script>\"",
                "<script>alert(1)</script>",
            ),
            i(&["Markdown.render"], "mdRaw \"[x](javascript:alert(1))\"", 0),
            // **The href half of the same promise, and it did NOT hold.**
            // Zero `Raw` nodes is necessary and not sufficient: a link's URL
            // becomes an `href` attribute, and a `javascript:` URL executes on
            // navigation without needing a single metacharacter — so
            // HTML-escaping, which is all `Std.Ui` had, leaves it intact.
            // `Markdown.render "[x](javascript:alert(1))"` emitted
            // `<a href="javascript:alert(1)">` verbatim against a docstring
            // that says "safe to feed UNTRUSTED markdown … no
            // bluemonday-equivalent sanitiser needed".
            //
            // Neutralised in the RUNTIME, at the one place every attribute
            // enters a `VNode` (`rt.SafeAttrURL`), so `Std.Ui`, `Std.Html` and
            // `Std.Markdown` are covered by one guard on both the server-render
            // and the diff/patch path. The assertion is therefore made on the
            // RENDERED HTML — which is the level the promise is about, and the
            // only level that can see a fix living in the renderer.
            //
            // The casing / whitespace variants are here because a browser
            // normalises a URL before resolving its scheme, and a naive prefix
            // test catches none of them.
            bo(&["Markdown.render"], "hasBlank \"[x](javascript:alert(1))\"", true),
            bo(&["Markdown.render"], "hasBlank \"[x](JaVaScRiPt:alert(1))\"", true),
            bo(&["Markdown.render"], "hasBlank \"[x](  javascript:alert(1))\"", true),
            bo(&["Markdown.render"], "hasBlank \"[x](data:text/html,hello)\"", true),
            // The complementary assertion: the payload is GONE, not merely
            // accompanied by an `about:blank` somewhere else in the document.
            bo(&["Markdown.render"], "hasScript \"[x](javascript:alert(1))\"", false),
            bo(&["Markdown.render"], "hasScript \"[x](java\\tscript:alert(1))\"", false),
            // …and an ordinary link is untouched, which is what stops the
            // guard from being a blanket "block every URL" that would pass
            // every assertion above while breaking every app.
            bo(&["Markdown.render"], "hasBlank \"[x](https://ok.example/p)\"", false),
            bo(
                &["Markdown.render"],
                "String.contains \"href=\\\"https://ok.example/p\\\"\" (mdHtml \"[x](https://ok.example/p)\")",
                true,
            ),
            // An image's URL is a URL-bearing attribute too, so the SAME guard
            // must cover it. It does — `src` is on `urlBearingAttr`'s allowlist
            // — but images were not parsed when that guard was written, so
            // nothing had ever asserted it. Adding the construct adds the
            // obligation.
            //
            // `hasBlankSrc`, not `hasBlank`: an image renders `src=`, and
            // `hasBlank` only looks at `href=`, so it answers False here whether
            // the URL was neutralised OR the image was dropped entirely. That
            // distinction is the whole assertion.
            bo(&["Markdown.render"], "hasBlankSrc \"![x](javascript:alert(1))\"", true),
            bo(&["Markdown.render"], "hasScript \"![x](javascript:alert(1))\"", false),
            // `data:image/…` is the one `data:` form the guard permits, and an
            // inline image is exactly why. Blanket-blocking it would pass every
            // assertion above while breaking the feature — so this asserts the
            // src SURVIVES, not merely that it is not blanked.
            bo(
                &["Markdown.render"],
                "hasBlankSrc \"![x](data:image/png;base64,iVBOR)\"",
                false,
            ),
            bo(
                &["Markdown.render"],
                "String.contains \"src=\\\"data:image/png;base64,iVBOR\\\"\" \
                 (mdHtml \"![x](data:image/png;base64,iVBOR)\")",
                true,
            ),
        ],
        _ => vec![],
    }
}

// --- Std.Compression -------------------------------------------------------
//
// Every operation is `Task Error String`, which is why this module was dark:
// `checkValue : String` cannot hold a `Task`. `Task.run : Task e a -> Result e a`
// is the bridge, and gzip / zstd are deterministic, so the `Result` carries a
// value the generator can predict.
//
// Two kinds of expectation, both published:
//
//   * The CONTAINER HEADER. RFC 1952 §2.3.1 fixes gzip's first bytes as
//     `1f 8b` (magic) then `08` (deflate); RFC 8478 §3.1.1 fixes zstd's frame
//     magic as `0xFD2FB528` little-endian, i.e. `28 b5 2f fd`. Neither comes
//     from this repository.
//   * The IDENTITY. `gunzip . gzip == id` is what a compressor means; it needs
//     no oracle at all, and it is the assertion that catches a codec that
//     round-trips through the wrong window size or drops the final block.

fn compression_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            // RFC 1952 §2.3.1: ID1=0x1f, ID2=0x8b, CM=8 (deflate).
            s(&["Compression.gzip"], "headOf (Compression.gzip \"hello\")", "1f8b08"),
            s(
                &["Compression.gzip", "Compression.gunzip"],
                "runOf (Task.andThen Compression.gunzip (Compression.gzip \"hello\"))",
                "hello",
            ),
            // RFC 8478 §3.1.1: frame magic 0xFD2FB528, little-endian.
            s(
                &["Compression.zstdCompress"],
                "headOf (Compression.zstdCompress \"hello\")",
                "28b52f",
            ),
            s(
                &["Compression.zstdCompress", "Compression.zstdDecompress"],
                "runOf (Task.andThen Compression.zstdDecompress (Compression.zstdCompress \"hello\"))",
                "hello",
            ),
        ],
        "empty" => vec![
            // The empty input is a real gzip stream, not an error and not "".
            s(&["Compression.gzip"], "headOf (Compression.gzip \"\")", "1f8b08"),
            s(
                &["Compression.gzip", "Compression.gunzip"],
                "runOf (Task.andThen Compression.gunzip (Compression.gzip \"\"))",
                "",
            ),
            s(
                &["Compression.zstdCompress", "Compression.zstdDecompress"],
                "runOf (Task.andThen Compression.zstdDecompress (Compression.zstdCompress \"\"))",
                "",
            ),
        ],
        "boundary" => vec![
            // A highly compressible input is the case a broken window size or a
            // dropped final block shows up in; the identity must still hold.
            s(
                &["Compression.gzip", "Compression.gunzip"],
                "runOf (Task.andThen Compression.gunzip (Compression.gzip (String.repeat 500 \"ab\")))",
                "1000",
            ),
            s(
                &["Compression.zstdCompress", "Compression.zstdDecompress"],
                "runOf (Task.andThen Compression.zstdDecompress (Compression.zstdCompress (String.repeat 500 \"ab\")))",
                "1000",
            ),            // v0.33.0: an output exactly at `maxBytes` passes.
            s(
                &["Compression.gzip", "Compression.gunzipWith"],
                "runOf (Task.andThen (Compression.gunzipWith { maxBytes = 1000 }) (Compression.gzip (String.repeat 500 \"ab\")))",
                "1000",
            ),
        ],
        "unicode" => vec![
            // gzip and zstd are BYTE codecs, so multi-byte code points must
            // survive unchanged rather than being re-encoded.
            s(
                &["Compression.gzip", "Compression.gunzip"],
                "runOf (Task.andThen Compression.gunzip (Compression.gzip \"世界🎉\"))",
                "世界🎉",
            ),
            s(
                &["Compression.zstdCompress", "Compression.zstdDecompress"],
                "runOf (Task.andThen Compression.zstdDecompress (Compression.zstdCompress \"世界🎉\"))",
                "世界🎉",
            ),
        ],
        "failure" => vec![
            // Input that is not a container at all must FAIL, not return the
            // input unchanged and not panic.
            s(&["Compression.gunzip"], "runOf (Compression.gunzip \"not gzip at all\")", "E"),
            s(&["Compression.zstdDecompress"], "runOf (Compression.zstdDecompress \"nope\")", "E"),
            s(&["Compression.gunzip"], "runOf (Compression.gunzip \"\")", "E"),
            // v0.33.0: an output one byte over `maxBytes` fails (TooLarge), and
            // a limit below 1 is refused.
            s(
                &["Compression.gzip", "Compression.gunzipWith"],
                "runOf (Task.andThen (Compression.gunzipWith { maxBytes = 999 }) (Compression.gzip (String.repeat 500 \"ab\")))",
                "E",
            ),
            s(
                &["Compression.gzip", "Compression.gunzipWith"],
                "runOf (Task.andThen (Compression.gunzipWith { maxBytes = 0 }) (Compression.gzip \"hi\"))",
                "E",
            ),
            // A TRUNCATED gzip stream — a real header, then nothing. The
            // docstring promises `gunzip` "fails on truncated" input, and a
            // decoder that stopped at the header would return "" instead.
            s(
                &["Compression.gunzip"],
                "runOf (Task.andThen (\\b -> Compression.gunzip (Bytes.slice 0 6 b)) (Compression.gzip \"hello\"))",
                "E",
            ),
        ],
        _ => vec![],
    }
}

// --- Std.Image -------------------------------------------------------------
//
// Resize is asserted by the exact output DIMENSIONS (via Image.dimensions), so a
// broken scale shows up as a wrong size, not just a non-empty blob. The source is
// a real 6x4 PNG (`src6x4_`, decoded in the prologue). 6x4 has ratio 3:2, so a
// fit within 3x3 is width-bound to 3x2 and within 2x2 to 2x1 — the arithmetic the
// aspect-preserving, never-upscaling `fitWithin` must produce.
fn image_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(&["Image.dimensions"], "dimsRes src6x4_", "6x4"),
            // The Format constructors (Jpeg/Png/Preserve) are exercised in the
            // expressions; the `covers` tag names the FUNCTION under test (the
            // constructors are exposed via `Format(..)` and credited as part of
            // the module surface).
            s(
                &["Image.resizeToFit"],
                "dimsOf (Image.resizeToFit (Image.Jpeg 85) 3 3 src6x4_)",
                "3x2",
            ),
            s(
                &["Image.thumbnail"],
                "dimsOf (Image.thumbnail Image.Preserve 2 src6x4_)",
                "2x1",
            ),
            // v0.29.0: frames, reduceFrames (a PNG comes back unchanged), and
            // the Gif and WebpLossless formats.
            s(&["Image.frames"], "framesOf src6x4_", "1"),
            s(
                &["Image.reduceFrames"],
                "dimsOf (Image.reduceFrames 2 src6x4_)",
                "6x4",
            ),
            s(
                &["Image.resizeToFit"],
                "dimsOf (Image.resizeToFit Image.Gif 3 3 src6x4_)",
                "3x2",
            ),
            s(
                &["Image.thumbnail"],
                "dimsOf (Image.thumbnail Image.WebpLossless 2 src6x4_)",
                "2x1",
            ),
        ],
        "boundary" => vec![
            // A box larger than the image must NOT upscale — the source size is
            // returned unchanged.
            s(
                &["Image.resizeToFit"],
                "dimsOf (Image.resizeToFit Image.Png 1000 1000 src6x4_)",
                "6x4",
            ),
            // A non-image input is a classified error, not a crash.
            s(&["Image.dimensions"], "dimsRes \"not a real image\"", "E"),
            s(&["Image.frames"], "framesOf \"not a real image\"", "E"),
        ],
        _ => vec![],
    }
}

// --- Std.Image.Canvas (v0.29.0) ----------------------------------------------
//
// A drawing is asserted by its encoded size and by the pixels it changes
// against `base` (Canvas.pixelDiff). The failure edge asserts the refusals
// `encode`, `pixelDiff` and the font readers promise.
fn imagecanvas_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(
                &["Canvas.blank", "Canvas.rgba", "Canvas.encode"],
                "dimsOf (Canvas.encode Image.WebpLossless base)",
                "6x4",
            ),
            s(
                &["Canvas.rect", "Canvas.pixelDiff"],
                "diffOf base (Canvas.rect 1 1 2 2 (Canvas.Fill black) base)",
                "4",
            ),
            s(
                &["Canvas.roundedRect"],
                "diffOf base (Canvas.roundedRect 0 0 6 4 0 (Canvas.Stroke 1 black) base)",
                "16",
            ),
            s(
                &["Canvas.line"],
                "diffOf base (Canvas.line 0 1 5 1 1 black base)",
                "6",
            ),
            s(
                &["Canvas.ellipse", "Canvas.arc", "Canvas.blur"],
                "if diffOf base (base |> Canvas.ellipse 0 0 6 4 (Canvas.Fill black) |> Canvas.arc 3 2 2 0.0 90.0 (Canvas.Fill black) |> Canvas.blur 1.0) == \"0\" then \"F\" else \"T\"",
                "T",
            ),
            s(
                &["Canvas.fromImage", "Canvas.paste", "Canvas.ellipseMask", "Canvas.roundedMask", "Canvas.alphaMask", "Canvas.pasteCanvas"],
                "diffOf (Canvas.fromImage (pngOf base)) (base |> Canvas.paste 0 0 (Just (Canvas.ellipseMask 6 4)) (pngOf base) |> Canvas.paste 0 0 (Just (Canvas.roundedMask 6 4 1)) (pngOf base) |> Canvas.paste 0 0 (Just (Canvas.alphaMask (pngOf base))) (pngOf base) |> Canvas.pasteCanvas 0 0 Nothing base)",
                "0",
            ),
            s(
                &["Canvas.resize"],
                "dimsOf (Canvas.encode Image.Png (Canvas.resize Canvas.Lanczos 3 2 base))",
                "3x2",
            ),
            s(&["Canvas.measure", "Canvas.defaultFont"], "measured", "T"),
            s(
                &["Canvas.text"],
                "if diffOf base (Canvas.text { font = Canvas.defaultFont, size = 8.0, colour = black } 0 0 \"W\" base) == \"0\" then \"F\" else \"T\"",
                "T",
            ),
        ],
        "failure" => vec![
            s(
                &["Canvas.encode", "Canvas.rgba"],
                "codeOf (Canvas.encode Image.Png (Canvas.rect 0 0 1 1 (Canvas.Fill (Canvas.rgba 300 0 0 255)) base))",
                "colour_range",
            ),
            s(
                &["Canvas.pixelDiff"],
                "codeOf (Task.map String.fromInt (Canvas.pixelDiff 0 (pngOf base) (pngOf (Canvas.blank 2 2 black))))",
                "size_mismatch",
            ),
            rs(
                &["Canvas.fontFromBytes"],
                "Result.map (\\_ -> \"ok\") (Canvas.fontFromBytes \"not a font\" 0)",
                None,
            ),
            s(
                &["Canvas.loadFont"],
                "codeOf (Task.map (\\_ -> \"ok\") (Canvas.loadFont \"/no/such/font.ttf\" 0))",
                "E",
            ),
        ],
        _ => vec![],
    }
}

// --- Std.Xml / Std.Xml.Decode / Std.Xml.Encode (v0.29.0) -------------------
//
// Every member returns a value (`Result Error a` for a parse or a decode), so
// each is asserted by what it reads or writes. The failure edge asserts the
// refusals the module promises (a DOCTYPE, a missing element, a character XML
// cannot carry in `encodeStrict`).

fn xml_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            rs(
                &["Xml.parse", "Xml.name"],
                r#"Result.map Xml.name (Xml.parse "<a/>")"#,
                Some("a"),
            ),
            rs(
                &["Xml.namespace"],
                r#"Result.map Xml.namespace (Xml.parse "<a xmlns='urn:x'/>")"#,
                Some("urn:x"),
            ),
            rs(
                &["Xml.text"],
                r#"Result.map Xml.text (Xml.parse "<a>x<b>y</b></a>")"#,
                Some("xy"),
            ),
            rs(
                &["Xml.attributes"],
                r#"Result.map (\n -> String.join "," (List.map (\( k, v ) -> k ++ "=" ++ v) (Xml.attributes n))) (Xml.parse "<a k='1' j='2'/>")"#,
                Some("k=1,j=2"),
            ),
            rs(
                &["Xml.children", "Xml.elements", "Xml.elementsNamed"],
                r#"Result.map (\n -> String.fromInt (List.length (Xml.children n)) ++ "/" ++ String.fromInt (List.length (Xml.elements n)) ++ "/" ++ String.fromInt (List.length (Xml.elementsNamed "b" n))) (Xml.parse "<a>t<b/><c/><b/></a>")"#,
                Some("4/3/2"),
            ),
            rs(
                &["Xml.attribute"],
                r#"Result.map (\n -> Maybe.withDefault "N" (Xml.attribute "k" n)) (Xml.parse "<a k='1'/>")"#,
                Some("1"),
            ),
            rs(
                &["Xml.parseWith", "Xml.defaultLimits"],
                r#"Result.map Xml.text (Xml.parseWith Xml.HtmlEntities Xml.defaultLimits "<a>&amp;&eacute;</a>")"#,
                Some("&é"),
            ),
            rs(
                &["XD.decodeString", "XD.element", "XD.string"],
                r#"XD.decodeString (XD.map (\s -> "[" ++ s ++ "]") (XD.element "b" XD.string)) "<a><b> x </b></a>""#,
                Some("[ x ]"),
            ),
            rs(
                &["XD.int", "XD.map"],
                r#"XD.decodeString (XD.map String.fromInt XD.int) "<a> 7 </a>""#,
                Some("7"),
            ),
            rs(
                &["XD.float"],
                r#"XD.decodeString (XD.map String.fromFloat XD.float) "<a>2.5</a>""#,
                Some("2.5"),
            ),
            rs(
                &["XD.bool"],
                r#"XD.decodeString (XD.map (\b -> if b then "T" else "F") XD.bool) "<a>1</a>""#,
                Some("T"),
            ),
            rs(
                &["XD.attribute"],
                r#"XD.decodeString (XD.attribute "k") "<a k='v'/>""#,
                Some("v"),
            ),
            rs(
                &["XD.optionalAttribute"],
                r#"XD.decodeString (XD.map (Maybe.withDefault "N") (XD.optionalAttribute "k")) "<a/>""#,
                Some("N"),
            ),
            rs(
                &["XD.optionalElement"],
                r#"XD.decodeString (XD.map (Maybe.withDefault "N") (XD.optionalElement "b" XD.string)) "<a><b>x</b></a>""#,
                Some("x"),
            ),
            rs(
                &["XD.list"],
                r#"XD.decodeString (XD.map (String.join ",") (XD.list "b" XD.string)) "<a><b>1</b><c/><b>2</b></a>""#,
                Some("1,2"),
            ),
            rs(
                &["XD.children", "XD.localName"],
                r#"XD.decodeString (XD.map (String.join ",") (XD.children XD.localName)) "<a>t<b/><c/></a>""#,
                Some("b,c"),
            ),
            rs(
                &["XD.at"],
                r#"XD.decodeString (XD.at [ "b", "c" ] XD.string) "<a><b><c>z</c></b></a>""#,
                Some("z"),
            ),
            rs(
                &["XD.namespaceUri", "XD.inNamespace"],
                r#"XD.decodeString (XD.inNamespace "urn:x" XD.namespaceUri) "<a xmlns='urn:x'/>""#,
                Some("urn:x"),
            ),
            rs(
                &["XD.node"],
                r#"XD.decodeString (XD.map Xml.name XD.node) "<a/>""#,
                Some("a"),
            ),
            rs(
                &["XD.decodeNode"],
                r#"Xml.parse "<q/>" |> Result.andThen (XD.decodeNode XD.localName)"#,
                Some("q"),
            ),
            rs(
                &["XD.map2", "XD.map3"],
                r#"XD.decodeString (XD.map3 (\a b c -> a ++ b ++ c) (XD.attribute "x") (XD.map2 (\b c -> b ++ c) (XD.attribute "y") (XD.attribute "z")) XD.string) "<a x='1' y='2' z='3'>4</a>""#,
                Some("1234"),
            ),
            rs(
                &["XD.map4", "XD.map5"],
                r#"XD.decodeString (XD.map5 (\a b c d e -> a ++ b ++ c ++ d ++ e) XD.localName XD.localName (XD.map4 (\a b c d -> a ++ b ++ c ++ d) XD.localName XD.localName XD.localName XD.localName) XD.localName XD.localName) "<a/>""#,
                Some("aaaaaaaa"),
            ),
            rs(
                &["XD.andThen", "XD.succeed"],
                r#"XD.decodeString (XD.andThen (\n -> XD.succeed (n ++ "!")) XD.localName) "<a/>""#,
                Some("a!"),
            ),
            rs(
                &["XD.oneOf", "XD.fail"],
                r#"XD.decodeString (XD.oneOf [ XD.fail "no", XD.attribute "k" ]) "<a k='y'/>""#,
                Some("y"),
            ),
            s(
                &["XE.encode", "XE.element", "XE.text", "XE.attribute"],
                r#"XE.encode 0 (XE.element "a" [ XE.attribute "k" "v" ] [ XE.text "x" ])"#,
                r#"<a k="v">x</a>"#,
            ),
            s(
                &["XE.cdata"],
                r#"XE.encode 0 (XE.element "a" [] [ XE.cdata "<b>" ])"#,
                "<a><![CDATA[<b>]]></a>",
            ),
            s(
                &["XE.xmlns", "XE.xmlnsPrefix"],
                r#"XE.encode 0 (XE.element "a" [ XE.xmlns "urn:a", XE.xmlnsPrefix "p" "urn:p" ] [])"#,
                r#"<a xmlns="urn:a" xmlns:p="urn:p"/>"#,
            ),
            s(
                &["XE.document"],
                r#"String.replace "\n" ";" (XE.document 0 (XE.element "a" [] []))"#,
                r#"<?xml version="1.0" encoding="UTF-8"?>;<a/>"#,
            ),
            rs(
                &["XE.encodeStrict"],
                r#"XE.encodeStrict 0 (XE.element "a" [] [])"#,
                Some("<a/>"),
            ),
        ],
        "empty" => vec![
            rs(
                &["Xml.parse"],
                r#"Result.map Xml.name (Xml.parse "")"#,
                None,
            ),
            rs(
                &["Xml.text"],
                r#"Result.map Xml.text (Xml.parse "<a/>")"#,
                Some(""),
            ),
            rs(
                &["XD.list"],
                r#"XD.decodeString (XD.map (String.join ",") (XD.list "b" XD.string)) "<a/>""#,
                Some(""),
            ),
            s(
                &["XE.encode", "XE.element"],
                r#"XE.encode 0 (XE.element "a" [] [])"#,
                "<a/>",
            ),
            s(
                &["XE.text"],
                r#"XE.encode 0 (XE.element "a" [] [ XE.text "" ])"#,
                "<a></a>",
            ),
        ],
        // The limits and the line-end and escape rules.
        "boundary" => vec![
            rs(
                &["Xml.parse"],
                r#"Result.map Xml.name (Xml.parse (String.repeat 300 "<a>" ++ String.repeat 300 "</a>"))"#,
                None,
            ),
            rs(
                &["Xml.parse"],
                r#"Result.map Xml.name (Xml.parse (String.repeat 256 "<a>" ++ String.repeat 256 "</a>"))"#,
                Some("a"),
            ),
            rs(
                &["Xml.parseWith"],
                r#"Result.map Xml.name (Xml.parseWith Xml.Strict { maxBytes = 100, maxDepth = 4, maxNodes = 2, maxAttributes = 1 } "<a><b/><c/></a>")"#,
                None,
            ),
            s(
                &["XE.encode", "XE.attribute"],
                r#"XE.encode 0 (XE.element "a" [ XE.attribute "k" "\"<&>" ] [ XE.text "<&>" ])"#,
                r#"<a k="&quot;&lt;&amp;&gt;">&lt;&amp;&gt;</a>"#,
            ),
            s(
                &["XE.cdata"],
                r#"XE.encode 0 (XE.element "a" [] [ XE.cdata "]]>" ])"#,
                "<a><![CDATA[]]]]><![CDATA[>]]></a>",
            ),
        ],
        "unicode" => vec![
            rs(
                &["Xml.text"],
                r#"Result.map Xml.text (Xml.parse "<a>世界é</a>")"#,
                Some("世界é"),
            ),
            rs(
                &["Xml.name"],
                r#"Result.map Xml.name (Xml.parse "<é/>")"#,
                Some("é"),
            ),
            s(
                &["XE.encode"],
                r#"XE.encode 0 (XE.element "é" [] [ XE.text "世" ])"#,
                "<é>世</é>",
            ),
        ],
        "failure" => vec![
            rs(
                &["Xml.parse"],
                r#"Result.map Xml.name (Xml.parse "<!DOCTYPE a><a/>")"#,
                None,
            ),
            rs(
                &["Xml.parse"],
                r#"Result.map Xml.name (Xml.parse "<a><b></a>")"#,
                None,
            ),
            rs(
                &["XD.element"],
                r#"XD.decodeString (XD.element "b" XD.string) "<a/>""#,
                None,
            ),
            rs(
                &["XD.int"],
                r#"XD.decodeString (XD.map String.fromInt XD.int) "<a>x</a>""#,
                None,
            ),
            rs(
                &["XD.inNamespace"],
                r#"XD.decodeString (XD.inNamespace "urn:y" XD.localName) "<a xmlns='urn:x'/>""#,
                None,
            ),
            rs(
                &["XE.encodeStrict"],
                r#"XE.encodeStrict 0 (XE.element "a b" [] [])"#,
                None,
            ),
            s(
                &["XE.encode"],
                r#"XE.encode 0 (XE.element "a b" [] [])"#,
                "<a_b/>",
            ),
        ],
        _ => vec![],
    }
}

// --- Std.Zip (v0.29.0) -----------------------------------------------------
//
// An archive is written and read back in the same expression, so a check
// asserts what the reader returns for what the writer was given. `entries`
// renders a read as `path=bytes` pairs.

fn zip_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            rs(
                &["Zip.write", "Zip.read"],
                r#"Result.map entries (Zip.write [ { path = "a.txt", bytes = "hi" }, { path = "d/b.txt", bytes = "yo" } ] |> Result.andThen Zip.read)"#,
                Some("a.txt=hi,d/b.txt=yo"),
            ),
            rs(
                &["Zip.list"],
                r#"Result.map (\is -> String.join "," (List.map (\i -> i.path ++ ":" ++ String.fromInt i.size) is)) (Zip.write [ { path = "a", bytes = "abc" } ] |> Result.andThen Zip.list)"#,
                Some("a:3"),
            ),
            rs(
                &["Zip.readEntry", "Zip.defaultLimits"],
                r#"Result.map (Maybe.withDefault "N") (Zip.write [ { path = "a", bytes = "1" }, { path = "b", bytes = "2" } ] |> Result.andThen (Zip.readEntry Zip.defaultLimits "b"))"#,
                Some("2"),
            ),
            rs(
                &["Zip.readWith"],
                r#"Result.map entries (Zip.write [ { path = "a", bytes = "x" } ] |> Result.andThen (Zip.readWith Zip.defaultLimits))"#,
                Some("a=x"),
            ),
            rs(
                &["Zip.writeWith"],
                r#"Result.map entries (Zip.writeWith Zip.Store [ { path = "a", bytes = "x" } ] |> Result.andThen Zip.read)"#,
                Some("a=x"),
            ),
        ],
        "empty" => vec![
            rs(
                &["Zip.write", "Zip.read"],
                r#"Result.map entries (Zip.write [] |> Result.andThen Zip.read)"#,
                Some(""),
            ),
            rs(
                &["Zip.write", "Zip.read"],
                r#"Result.map entries (Zip.write [ { path = "e", bytes = "" } ] |> Result.andThen Zip.read)"#,
                Some("e="),
            ),
        ],
        "boundary" => vec![
            rs(
                &["Zip.readEntry"],
                r#"Result.map (Maybe.withDefault "N") (Zip.write [ { path = "a", bytes = "1" } ] |> Result.andThen (Zip.readEntry Zip.defaultLimits "z"))"#,
                Some("N"),
            ),
            rs(
                &["Zip.readWith"],
                r#"Result.map entries (Zip.write [ { path = "a", bytes = "12345" } ] |> Result.andThen (Zip.readWith { maxEntries = 1, maxEntryBytes = 4, maxTotalBytes = 100, maxRatio = 100 }))"#,
                None,
            ),
            rs(
                &["Zip.readWith"],
                r#"Result.map entries (Zip.write [ { path = "a", bytes = "1234" } ] |> Result.andThen (Zip.readWith { maxEntries = 1, maxEntryBytes = 4, maxTotalBytes = 100, maxRatio = 100 }))"#,
                Some("a=1234"),
            ),
            bo(
                &["Zip.write"],
                r#"Zip.write [ { path = "a", bytes = "x" } ] == Zip.write [ { path = "a", bytes = "x" } ]"#,
                true,
            ),
        ],
        "unicode" => vec![rs(
            &["Zip.write", "Zip.read"],
            r#"Result.map entries (Zip.write [ { path = "世界.txt", bytes = "é" } ] |> Result.andThen Zip.read)"#,
            Some("世界.txt=é"),
        )],
        "failure" => vec![
            rs(
                &["Zip.read"],
                r#"Result.map entries (Zip.read "not a zip")"#,
                None,
            ),
            rs(
                &["Zip.write"],
                r#"Result.map (\_ -> "ok") (Zip.write [ { path = "../x", bytes = "x" } ])"#,
                None,
            ),
            rs(
                &["Zip.write"],
                r#"Result.map (\_ -> "ok") (Zip.write [ { path = "a", bytes = "1" }, { path = "./a", bytes = "2" } ])"#,
                None,
            ),
            rs(
                &["Zip.list"],
                r#"Result.map (\_ -> "ok") (Zip.list "")"#,
                None,
            ),
        ],
        _ => vec![],
    }
}

// --- Std.Office.Xlsx / Std.Office.Docx (v0.29.0) ----------------------------
//
// Every member returns a value, so each is asserted by reading back what the
// writer was given (`rows1` and `docText` in the surface helpers). The failure
// edge asserts the refusals the modules promise (bytes that are not a file, a
// bad sheet name, an unsafe link).

fn office_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            rs(
                &[
                    "Xlsx.write",
                    "Xlsx.read",
                    "Xlsx.sheet",
                    "Xlsx.text",
                    "Xlsx.number",
                    "Xlsx.bool",
                ],
                r#"rows1 [ [ Xlsx.text "a", Xlsx.number 1.5, Xlsx.bool True ], [ Xlsx.bool False ] ]"#,
                Some("a,1.5,T;F"),
            ),
            rs(&["Xlsx.int"], r#"rows1 [ [ Xlsx.int 7 ] ]"#, Some("7")),
            rs(
                &["Xlsx.date"],
                r#"rows1 [ [ Xlsx.date { year = 2026, month = 10, day = 29, hour = 13, minute = 5, second = 0, millisecond = 0 } ] ]"#,
                Some("2026-10-29 13:5"),
            ),
            rs(
                &["Xlsx.formula", "Xlsx.failure", "Xlsx.empty"],
                r##"rows1 [ [ Xlsx.formula "=1+1", Xlsx.empty, Xlsx.failure "#N/A" ] ]"##,
                Some("=1+1,_,#N/A"),
            ),
            rs(
                &[
                    "Xlsx.bold",
                    "Xlsx.italic",
                    "Xlsx.fontSize",
                    "Xlsx.fill",
                    "Xlsx.numberFormat",
                    "Xlsx.wrap",
                ],
                r#"rows1 [ [ Xlsx.wrap (Xlsx.numberFormat "0.00" (Xlsx.fill 1 2 3 (Xlsx.fontSize 14 (Xlsx.italic (Xlsx.bold (Xlsx.number 1.5)))))) ] ]"#,
                Some("1.5"),
            ),
            rs(
                &["Xlsx.fromCell"],
                r#"rows1 [ List.map Xlsx.fromCell [ Xlsx.Text "t", Xlsx.Boolean False, Xlsx.Formula "A1" (Xlsx.Number 2.5) ] ]"#,
                Some("t,F,=A1"),
            ),
            rs(
                &["Xlsx.sheetNames"],
                r#"Result.map (\ns -> String.join "," (List.map .name ns)) (Xlsx.write [ Xlsx.sheet "A" [], Xlsx.sheet "B" [] ] |> Result.andThen Xlsx.sheetNames)"#,
                Some("A,B"),
            ),
            rs(
                &["Xlsx.readWith", "Xlsx.defaultLimits"],
                r#"Result.map (\b -> String.fromInt (List.length b.sheets)) (Xlsx.write [ Xlsx.sheet "A" [] ] |> Result.andThen (Xlsx.readWith Xlsx.defaultLimits))"#,
                Some("1"),
            ),
            rs(
                &["Docx.write", "Docx.read", "Docx.run", "Docx.toText"],
                r#"docText [ Docx.Heading 1 [ Docx.run "T" ], Docx.Paragraph [ Docx.run "p" ], Docx.ListItem Docx.Numbered 0 [ Docx.run "n" ] ]"#,
                Some("T/p/1. n"),
            ),
            rs(
                &["Docx.readWith", "Docx.defaultLimits"],
                r#"Docx.write [ Docx.Paragraph [ Docx.run "x" ] ] |> Result.andThen (Docx.readWith Docx.defaultLimits) |> Result.map Docx.toText"#,
                Some("x"),
            ),
        ],
        "empty" => vec![
            rs(&["Xlsx.write", "Xlsx.read"], r#"rows1 []"#, Some("")),
            rs(
                &["Xlsx.write"],
                r#"Result.map (\_ -> "ok") (Xlsx.write [])"#,
                None,
            ),
            rs(&["Docx.write", "Docx.read"], r#"docText []"#, Some("")),
            s(&["Docx.toText"], r#"Docx.toText []"#, ""),
        ],
        "boundary" => vec![
            rs(
                &["Xlsx.readWith"],
                r#"Result.map (\_ -> "ok") (Xlsx.write [ Xlsx.sheet "A" [ [ Xlsx.int 1 ], [ Xlsx.int 2 ] ] ] |> Result.andThen (Xlsx.readWith { zip = Xlsx.defaultLimits.zip, maxSheets = 1, maxRows = 1, maxCells = 10, maxColumns = 10 }))"#,
                None,
            ),
            rs(
                &["Xlsx.readWith"],
                r#"Result.map (\_ -> "ok") (Xlsx.write [ Xlsx.sheet "A" [ [ Xlsx.int 1 ], [ Xlsx.int 2 ] ] ] |> Result.andThen (Xlsx.readWith { zip = Xlsx.defaultLimits.zip, maxSheets = 1, maxRows = 2, maxCells = 2, maxColumns = 1 }))"#,
                Some("ok"),
            ),
            rs(
                &["Xlsx.date"],
                r#"rows1 [ [ Xlsx.date { year = 1900, month = 2, day = 29, hour = 0, minute = 0, second = 0, millisecond = 0 } ] ]"#,
                Some("1900-2-29 0:0"),
            ),
            rs(
                &["Docx.readWith"],
                r#"Docx.write [ Docx.Paragraph [ Docx.run "a" ], Docx.Paragraph [ Docx.run "b" ] ] |> Result.andThen (Docx.readWith { zip = Docx.defaultLimits.zip, maxBlocks = 1, maxDepth = 64 }) |> Result.map Docx.toText"#,
                None,
            ),
            bo(
                &["Xlsx.write"],
                r#"Xlsx.write [ Xlsx.sheet "A" [ [ Xlsx.text "x" ] ] ] == Xlsx.write [ Xlsx.sheet "A" [ [ Xlsx.text "x" ] ] ]"#,
                true,
            ),
        ],
        "unicode" => vec![
            rs(
                &["Xlsx.text", "Xlsx.write", "Xlsx.read"],
                r#"rows1 [ [ Xlsx.text "漢字 😀", Xlsx.text "é" ] ]"#,
                Some("漢字 😀,é"),
            ),
            rs(
                &["Xlsx.sheetNames"],
                r#"Result.map (\ns -> String.join "," (List.map .name ns)) (Xlsx.write [ Xlsx.sheet "Données" [] ] |> Result.andThen Xlsx.sheetNames)"#,
                Some("Données"),
            ),
            rs(
                &["Docx.write", "Docx.read"],
                r#"docText [ Docx.Paragraph [ Docx.run "ünï 世界" ] ]"#,
                Some("ünï 世界"),
            ),
        ],
        "failure" => vec![
            rs(
                &["Xlsx.read"],
                r#"Result.map (\_ -> "ok") (Xlsx.read "not a zip")"#,
                None,
            ),
            rs(
                &["Xlsx.write"],
                r#"Result.map (\_ -> "ok") (Xlsx.write [ Xlsx.sheet "a/b" [] ])"#,
                None,
            ),
            rs(
                &["Docx.read"],
                r#"Result.map (\_ -> "ok") (Docx.read "not a zip")"#,
                None,
            ),
            rs(
                &["Docx.write"],
                r#"Result.map (\_ -> "ok") (Docx.write [ Docx.Paragraph [ { text = "x", bold = False, italic = False, link = Just "javascript:x" } ] ])"#,
                None,
            ),
        ],
        _ => vec![],
    }
}

// --- Sky.Core.String -------------------------------------------------------
//
// Rune-vs-byte is the load-bearing distinction here and it is why the `unicode`
// edge exists at all: `String.length` promises code points. A byte-counting
// regression passes every ASCII case in the `nominal` battery and fails only
// here.

fn string_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(&["String.toUpper"], "String.toUpper \"ab\"", "AB"),
            s(&["String.toLower"], "String.toLower \"AB\"", "ab"),
            s(&["String.reverse"], "String.reverse \"abc\"", "cba"),
            i(&["String.length"], "String.length \"abc\"", 3),
            s(&["String.append"], "String.append \"a\" \"b\"", "ab"),
            s(&["String.concat"], "String.concat [ \"a\", \"b\" ]", "ab"),
            s(
                &["String.join"],
                "String.join \"-\" [ \"a\", \"b\" ]",
                "a-b",
            ),
            ls(&["String.split"], "String.split \",\" \"a,b\"", "a,b"),
            s(
                &["String.replace"],
                "String.replace \"a\" \"b\" \"aa\"",
                "bb",
            ),
            s(&["String.slice"], "String.slice 1 3 \"abcde\"", "bc"),
            s(&["String.trim"], "String.trim \"  a  \"", "a"),
            s(&["String.trimStart"], "String.trimStart \"  a\"", "a"),
            s(&["String.trimEnd"], "String.trimEnd \"a  \"", "a"),
            s(&["String.repeat"], "String.repeat 3 \"a\"", "aaa"),
            s(&["String.padLeft"], "String.padLeft 3 '0' \"7\"", "007"),
            s(&["String.padRight"], "String.padRight 3 '.' \"a\"", "a.."),
            s(&["String.dropLeft"], "String.dropLeft 1 \"abc\"", "bc"),
            s(&["String.dropRight"], "String.dropRight 1 \"abc\"", "ab"),
            s(&["String.fromInt"], "String.fromInt 42", "42"),
            s(&["String.fromChar"], "String.fromChar 'a'", "a"),
            s(
                &["String.fromList"],
                "String.fromList (String.toList \"ab\")",
                "ab",
            ),
            ln(&["String.toList"], "String.toList \"abc\"", 3),
            ln(&["String.words"], "String.words \"a b c\"", 3),
            ln(&["String.lines"], "String.lines \"a\\nb\"", 2),
            mi(&["String.toInt"], "String.toInt \"42\"", Some(42)),
            bo(&["String.isEmpty"], "String.isEmpty \"a\"", false),
            bo(&["String.contains"], "String.contains \"b\" \"abc\"", true),
            bo(
                &["String.startsWith"],
                "String.startsWith \"a\" \"abc\"",
                true,
            ),
            bo(&["String.endsWith"], "String.endsWith \"c\" \"abc\"", true),
            // The haystack-first pipeline companions. Their docstrings state
            // the exact equivalence, so the expected value is the promise.
            bo(
                &["String.containsIn"],
                "String.containsIn \"hello world\" \"world\"",
                true,
            ),
            bo(
                &["String.startsWithIn"],
                "String.startsWithIn \"/api/users\" \"/api\"",
                true,
            ),
            bo(
                &["String.endsWithIn"],
                "String.endsWithIn \"image.png\" \".png\"",
                true,
            ),
            bo(
                &["String.equalFold"],
                "String.equalFold \"AB\" \"ab\"",
                true,
            ),
            s(&["String.casefold"], "String.casefold \"AB\"", "ab"),
            bo(&["String.isEmail"], "String.isEmail \"a@b.com\"", true),
            bo(
                &["String.isUrl"],
                "String.isUrl \"https://example.com\"",
                true,
            ),
            f(&["String.fromFloat"], "1.5", "1.5"),
            f(
                &["String.toFloat"],
                "Maybe.withDefault 0.0 (String.toFloat \"1.5\")",
                "1.5",
            ),
        ],
        // Elm's answers on the empty string, which Sky's surface copies.
        "empty" => vec![
            i(&["String.length"], "String.length \"\"", 0),
            bo(&["String.isEmpty"], "String.isEmpty \"\"", true),
            s(&["String.reverse"], "String.reverse \"\"", ""),
            s(&["String.toUpper"], "String.toUpper \"\"", ""),
            s(&["String.trim"], "String.trim \"\"", ""),
            s(&["String.concat"], "String.concat []", ""),
            s(&["String.join"], "String.join \",\" []", ""),
            s(&["String.repeat"], "String.repeat 0 \"a\"", ""),
            s(&["String.slice"], "String.slice 0 0 \"abc\"", ""),
            // `String.split sep ""` is one empty piece, not zero pieces.
            ln(&["String.split"], "String.split \",\" \"\"", 1),
            // `String.words ""` is `[]`; `String.lines ""` is `[\"\"]`. The two
            // differ, and that difference is exactly the kind of thing an
            // ASCII-happy-path suite never notices.
            ln(&["String.words"], "String.words \"\"", 0),
            ln(&["String.lines"], "String.lines \"\"", 1),
            ln(&["String.toList"], "String.toList \"\"", 0),
            s(&["String.fromList"], "String.fromList []", ""),
            // The empty substring is contained in, and prefixes, everything.
            bo(&["String.contains"], "String.contains \"\" \"abc\"", true),
            bo(
                &["String.startsWith"],
                "String.startsWith \"\" \"abc\"",
                true,
            ),
            bo(&["String.endsWith"], "String.endsWith \"\" \"abc\"", true),
        ],
        // Negative and oversized counts. `dropLeft`/`dropRight` are the two
        // functions in this module that WRITE their edge contract down, so
        // these two assertions are the module's own promise quoted back.
        "boundary" => vec![
            s(&["String.dropLeft"], "String.dropLeft 99 \"abc\"", ""),
            s(&["String.dropLeft"], "String.dropLeft -1 \"abc\"", "abc"),
            s(&["String.dropRight"], "String.dropRight 99 \"abc\"", ""),
            s(&["String.dropRight"], "String.dropRight -1 \"abc\"", "abc"),
            s(&["String.repeat"], "String.repeat -1 \"a\"", ""),
            // padLeft/padRight never truncate.
            s(&["String.padLeft"], "String.padLeft 2 '0' \"abc\"", "abc"),
            s(&["String.padRight"], "String.padRight 2 '0' \"abc\"", "abc"),
            // slice: the end index clamps to the length; start past end is "".
            s(&["String.slice"], "String.slice 0 99 \"abc\"", "abc"),
            s(&["String.slice"], "String.slice 2 1 \"abc\"", ""),
            s(&["String.slice"], "String.slice 0 0 \"abc\"", ""),
            // Int is 64-bit: a value past the 32-bit boundary round-trips.
            mi(
                &["String.toInt"],
                "String.toInt \"2147483648\"",
                Some(2147483648),
            ),
            s(&["String.fromInt"], "String.fromInt -7", "-7"),
        ],
        // `String` is a sequence of CODE POINTS. Every assertion here is a
        // byte-vs-rune trap.
        "unicode" => vec![
            i(&["String.length"], "String.length \"世界\"", 2),
            i(&["String.length"], "String.length \"🎉\"", 1),
            s(&["String.toUpper"], "String.toUpper \"é\"", "É"),
            s(&["String.toLower"], "String.toLower \"É\"", "é"),
            s(&["String.reverse"], "String.reverse \"abé\"", "éba"),
            s(&["String.slice"], "String.slice 0 1 \"世界\"", "世"),
            ln(&["String.toList"], "String.toList \"世界\"", 2),
            s(&["String.fromChar"], "String.fromChar '世'", "世"),
            bo(
                &["String.contains"],
                "String.contains \"界\" \"世界\"",
                true,
            ),
            bo(&["String.equalFold"], "String.equalFold \"É\" \"é\"", true),
            s(&["String.padLeft"], "String.padLeft 3 'x' \"世\"", "xx世"),
        ],
        // The failure branch of everything that has one, plus the two
        // validators whose whole job is to say no.
        "failure" => vec![
            mi(&["String.toInt"], "String.toInt \"abc\"", None),
            mi(&["String.toInt"], "String.toInt \"\"", None),
            mi(&["String.toInt"], "String.toInt \"1.5\"", None),
            f(
                &["String.toFloat"],
                "Maybe.withDefault -1.0 (String.toFloat \"abc\")",
                "-1",
            ),
            bo(
                &["String.isEmail"],
                "String.isEmail \"not-an-email\"",
                false,
            ),
            bo(&["String.isEmail"], "String.isEmail \"\"", false),
            // A `javascript:` URL must not validate — this one is a security
            // boundary, not a nicety.
            bo(
                &["String.isUrl"],
                "String.isUrl \"javascript:alert(1)\"",
                false,
            ),
            bo(&["String.isUrl"], "String.isUrl \"/relative/path\"", false),
            bo(&["String.isUrl"], "String.isUrl \"\"", false),
        ],
        _ => vec![],
    }
}

// --- Sky.Core.List ---------------------------------------------------------

fn list_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            i(&["List.length"], "List.length [ 1, 2, 3 ]", 3),
            li(&["List.reverse"], "List.reverse [ 1, 2, 3 ]", "3,2,1"),
            li(&["List.take"], "List.take 2 [ 1, 2, 3 ]", "1,2"),
            li(&["List.drop"], "List.drop 1 [ 1, 2, 3 ]", "2,3"),
            li(&["List.append"], "List.append [ 1 ] [ 2 ]", "1,2"),
            li(&["List.concat"], "List.concat [ [ 1 ], [ 2, 3 ] ]", "1,2,3"),
            li(&["List.range"], "List.range 1 3", "1,2,3"),
            li(&["List.map"], "List.map (\\x -> x * 2) [ 1, 2 ]", "2,4"),
            li(&["List.filter"], "List.filter (\\x -> x > 1) [ 1, 2, 3 ]", "2,3"),
            li(&["List.cons"], "List.cons 0 [ 1 ]", "0,1"),
            li(&["List.concatMap"], "List.concatMap (\\x -> [ x, x ]) [ 1 ]", "1,1"),
            // `indexedMap` passes INDEX first, element second.
            li(&["List.indexedMap"], "List.indexedMap (\\ix x -> ix + x) [ 10, 20 ]", "10,21"),
            // `foldl`/`foldr` both call `fn element acc`. `foldr` on
            // subtraction distinguishes the two directions: 1-(2-(3-0)) = 2.
            i(&["List.foldl"], "List.foldl (\\x acc -> x + acc) 0 [ 1, 2, 3 ]", 6),
            i(&["List.foldr"], "List.foldr (\\x acc -> x - acc) 0 [ 1, 2, 3 ]", 2),
            bo(&["List.member"], "List.member 2 [ 1, 2 ]", true),
            bo(&["List.any"], "List.any (\\x -> x > 2) [ 1, 3 ]", true),
            bo(&["List.all"], "List.all (\\x -> x > 0) [ 1, 3 ]", true),
            bo(&["List.isEmpty"], "List.isEmpty [ 1 ]", false),
            mi(&["List.find"], "List.find (\\x -> x > 1) [ 1, 2, 3 ]", Some(2)),
            mi(&["List.head"], "List.head [ 7, 8 ]", Some(7)),
            ln(&["List.zip"], "List.zip [ 1, 2 ] [ 3, 4 ]", 2),
            // ---- the ORDERING surface -------------------------------------
            //
            // `List.sort` / `List.sortBy` / `List.sortWith` had ZERO cases in
            // this battery, in any edge class, at any element type — and no
            // `.sky` signature either, so nothing anywhere asserted an order.
            // `List.sort [ 10, 9, 2 ]` returned `10, 2, 9`: it compared
            // `fmt.Sprintf("%v", …)`, i.e. it sorted the RENDERING rather than
            // the value. `List String` was correct, which is exactly why it
            // survived — the rendering of a string IS the string, the same
            // reason every `String`-keyed `Dict` assertion passed through #174.
            //
            // So the element type is an axis of BEHAVIOUR for the ordering ops,
            // and the multi-digit set below is what tells lexical from ordinal.
            li(&["Kernel.List.sort"], "List.sort [ 10, 9, 2 ]", "2,9,10"),
            ls(&["Kernel.List.sort"], "List.sort [ \"b\", \"a\", \"c\" ]", "a,b,c"),
            li(&["Kernel.List.sortBy"], "List.sortBy identity [ 10, 9, 2 ]", "2,9,10"),
            // A projection to a DIFFERENT type than the element: sort strings
            // by their length, which is the shape `sortBy` exists for.
            ls(
                &["Kernel.List.sortBy"],
                "List.sortBy String.length [ \"ccc\", \"a\", \"bb\" ]",
                "a,bb,ccc",
            ),
            // `sortWith` takes the caller's comparator, so it was always
            // correct — it is here so the fix is pinned as not having changed
            // the one ordering entry point that never used the rendering.
            // Since v0.35.0 the comparator returns an `Order`.
            li(
                &["List.sortWith"],
                "List.sortWith (\\a b -> compare b a) [ 2, 10, 9 ]",
                "10,9,2",
            ),
        ],
        "empty" => vec![
            i(&["List.length"], "List.length emptyInts", 0),
            bo(&["List.isEmpty"], "List.isEmpty emptyInts", true),
            ln(&["List.reverse"], "List.reverse emptyInts", 0),
            ln(&["List.take"], "List.take 2 emptyInts", 0),
            ln(&["List.drop"], "List.drop 2 emptyInts", 0),
            ln(&["List.map"], "List.map (\\x -> x) emptyInts", 0),
            ln(&["List.filter"], "List.filter (\\_ -> True) emptyInts", 0),
            ln(&["List.concat"], "List.concat [ emptyInts ]", 0),
            i(&["List.foldl"], "List.foldl (\\x acc -> x + acc) 0 emptyInts", 0),
            i(&["List.foldr"], "List.foldr (\\x acc -> x + acc) 0 emptyInts", 0),
            // The identity/unit answers: `any` on nothing is False, `all` on
            // nothing is True. Getting this pair backwards is a classic.
            bo(&["List.any"], "List.any (\\_ -> True) emptyInts", false),
            bo(&["List.all"], "List.all (\\_ -> False) emptyInts", true),
            bo(&["List.member"], "List.member 1 emptyInts", false),
            ln(&["List.zip"], "List.zip emptyInts [ 1 ]", 0),
        ],
        "boundary" => vec![
            // Elm clamps both directions rather than erroring.
            ln(&["List.take"], "List.take 0 [ 1, 2 ]", 0),
            li(&["List.take"], "List.take 99 [ 1, 2 ]", "1,2"),
            ln(&["List.take"], "List.take -1 [ 1, 2 ]", 0),
            li(&["List.drop"], "List.drop 0 [ 1, 2 ]", "1,2"),
            ln(&["List.drop"], "List.drop 99 [ 1, 2 ]", 0),
            li(&["List.drop"], "List.drop -1 [ 1, 2 ]", "1,2"),
            // `range` is inclusive and empty when lo > hi.
            li(&["List.range"], "List.range 3 3", "3"),
            ln(&["List.range"], "List.range 3 1", 0),
            // `zip` truncates to the shorter side.
            ln(&["List.zip"], "List.zip [ 1, 2, 3 ] [ 4 ]", 1),
            // A single-element list: `tail` is `Just []`, not `Nothing`.
            ln(&["List.tail"], "Maybe.withDefault [ 9, 9 ] (List.tail [ 1 ])", 0),
            li(&["List.take"], "List.take 1 [ 5 ]", "5"),
            // ---- the ordering surface, at its boundaries -------------------
            //
            // Negatives are where the rendered compare is at its worst: "-1"
            // sorts BEFORE "-20", so `[ -1, -20, 3 ]` came back unchanged and
            // looked plausible.
            li(&["Kernel.List.sort"], "List.sort [ -1, -20, 3 ]", "-20,-1,3"),
            // Floats: "10.5" < "2.5" lexically.
            s(
                &["Kernel.List.sort"],
                "String.join \",\" (List.map String.fromFloat (List.sort [ 10.5, 9.5, 2.5 ]))",
                "2.5,9.5,10.5",
            ),
            // Elm orders LISTS of comparables lexicographically, shorter-is-less
            // on a common prefix. The dispatch already implemented this; the
            // sort path did not reach it.
            s(
                &["Kernel.List.sort"],
                "String.join \"/\" (List.map (\\xs -> String.join \",\" (List.map String.fromInt xs)) (List.sort [ [ 2 ], [ 10 ], [ 1, 0 ] ]))",
                "1,0/2/10",
            ),
            // Duplicates: an ordering that is not a consistent total order lets
            // `sort` return anything at all, so a repeated element is a real
            // boundary rather than a filler case.
            li(&["Kernel.List.sort"], "List.sort [ 2, 1, 2, 1 ]", "1,1,2,2"),
            ln(&["Kernel.List.sort"], "List.sort emptyInts", 0),
            li(&["Kernel.List.sort"], "List.sort [ 7 ]", "7"),
        ],
        "unicode" => vec![
            i(&["List.length"], "List.length (String.toList \"世界🎉\")", 3),
            s(
                &["List.reverse", "List.map"],
                "String.join \"\" (List.reverse (List.map String.fromChar (String.toList \"世界\")))",
                "界世",
            ),
            ls(&["List.filter"], "List.filter (\\x -> x /= \"b\") [ \"é\", \"b\" ]", "é"),
            // A `Char` is a Go `rune`, and the rendered form of a rune is its
            // DECIMAL CODE POINT — so the rendered order had nothing to do with
            // the code-point order: 'a'(97), 'é'(233), '界'(30028) sorted as
            // "233" < "30028" < "97", i.e. é, 界, a. This is the sharpest cell
            // of the element-type × operation crossing for `List`.
            s(
                &["Kernel.List.sort"],
                "String.fromList (List.sort [ '界', 'é', 'a' ])",
                "aé界",
            ),
            s(
                &["Kernel.List.sortBy"],
                "String.fromList (List.sortBy identity [ '界', 'é', 'a' ])",
                "aé界",
            ),
        ],
        "failure" => vec![
            mi(&["List.head"], "List.head emptyInts", None),
            mi(&["List.find"], "List.find (\\x -> x > 9) [ 1, 2 ]", None),
            // `tail []` is Nothing; `tail [x]` is `Just []`.
            bo(
                &["List.tail"],
                "case List.tail emptyInts of\n            Just _ ->\n                False\n\n            Nothing ->\n                True",
                true,
            ),
        ],
        _ => vec![],
    }
}

// --- Sky.Core.Dict ---------------------------------------------------------
//
// Ordering: `Dict` in the Elm family is an ORDERED map — `toList` / `keys` /
// `values` / `foldl` walk keys ascending. The `Sky.Core.Dict` docstrings say
// "(unsorted)", which contradicts both Elm and the module's own `Dict Int`
// key-fidelity promise. This battery asserts the ORDERED contract, because that
// is the contract the surface inherits; the stale docstrings are fixed in the
// same commit.

fn dict_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            i(&["Dict.size"], "Dict.size (Dict.fromList [ ( \"a\", 1 ), ( \"b\", 2 ) ])", 2),
            mi(&["Dict.get"], "Dict.get \"a\" (Dict.fromList [ ( \"a\", 1 ) ])", Some(1)),
            bo(&["Dict.member"], "Dict.member \"a\" (Dict.fromList [ ( \"a\", 1 ) ])", true),
            mi(
                &["Dict.insert"],
                "Dict.get \"k\" (Dict.insert \"k\" 9 Dict.empty)",
                Some(9),
            ),
            i(
                &["Dict.remove"],
                "Dict.size (Dict.remove \"a\" (Dict.fromList [ ( \"a\", 1 ), ( \"b\", 2 ) ]))",
                1,
            ),
            ls(
                &["Dict.keys"],
                "Dict.keys (Dict.fromList [ ( \"b\", 2 ), ( \"a\", 1 ) ])",
                "a,b",
            ),
            li(
                &["Dict.values"],
                "Dict.values (Dict.fromList [ ( \"b\", 2 ), ( \"a\", 1 ) ])",
                "1,2",
            ),
            ln(&["Dict.toList"], "Dict.toList (Dict.fromList [ ( \"a\", 1 ) ])", 1),
            // `map` gets (key, value) and rebuilds the values only.
            mi(
                &["Dict.map"],
                "Dict.get \"a\" (Dict.map (\\_ v -> v + 1) (Dict.fromList [ ( \"a\", 1 ) ]))",
                Some(2),
            ),
            // `foldl` gets (key, value, acc) and walks ascending.
            i(
                &["Dict.foldl"],
                "Dict.foldl (\\_ v acc -> v + acc) 0 (Dict.fromList [ ( \"a\", 1 ), ( \"b\", 2 ) ])",
                3,
            ),
            bo(&["Dict.isEmpty"], "Dict.isEmpty (Dict.fromList [ ( \"a\", 1 ) ])", false),
        ],
        "empty" => vec![
            i(&["Dict.size", "Dict.empty"], "Dict.size Dict.empty", 0),
            bo(&["Dict.isEmpty"], "Dict.isEmpty emptyDict", true),
            ln(&["Dict.keys"], "Dict.keys emptyDict", 0),
            ln(&["Dict.values"], "Dict.values emptyDict", 0),
            ln(&["Dict.toList"], "Dict.toList emptyDict", 0),
            i(&["Dict.foldl"], "Dict.foldl (\\_ v acc -> v + acc) 0 emptyDict", 0),
            bo(&["Dict.member"], "Dict.member \"a\" emptyDict", false),
            // `remove` on an absent key is a no-op, not an error.
            i(&["Dict.remove"], "Dict.size (Dict.remove \"a\" emptyDict)", 0),
        ],
        "boundary" => vec![
            // `fromList`: later pairs overwrite earlier ones.
            mi(
                &["Dict.fromList"],
                "Dict.get \"a\" (Dict.fromList [ ( \"a\", 1 ), ( \"a\", 2 ) ])",
                Some(2),
            ),
            i(&["Dict.fromList"], "Dict.size (Dict.fromList [ ( \"a\", 1 ), ( \"a\", 2 ) ])", 1),
            // `insert` replaces.
            mi(
                &["Dict.insert"],
                "Dict.get \"a\" (Dict.insert \"a\" 2 (Dict.fromList [ ( \"a\", 1 ) ]))",
                Some(2),
            ),
            // `union` is LEFT-biased.
            mi(
                &["Dict.union"],
                "Dict.get \"a\" (Dict.union (Dict.fromList [ ( \"a\", 1 ) ]) (Dict.fromList [ ( \"a\", 2 ) ]))",
                Some(1),
            ),
            i(
                &["Dict.union"],
                "Dict.size (Dict.union (Dict.fromList [ ( \"a\", 1 ) ]) (Dict.fromList [ ( \"b\", 2 ) ]))",
                2,
            ),
            // A single-entry dict.
            i(&["Dict.size"], "Dict.size (Dict.insert \"k\" 1 Dict.empty)", 1),
            // `Dict Int` keys are ordered NUMERICALLY, not by their stringified
            // form — "10" sorts before "2" lexically and must not here. This is
            // the module's own documented key-fidelity promise.
            li(
                &["Dict.keys"],
                "Dict.keys (Dict.fromList [ ( 10, 0 ), ( 2, 0 ) ])",
                "2,10",
            ),
        ],
        "unicode" => vec![
            mi(
                &["Dict.get"],
                "Dict.get \"世\" (Dict.fromList [ ( \"世\", 1 ) ])",
                Some(1),
            ),
            ls(
                &["Dict.keys"],
                "Dict.keys (Dict.fromList [ ( \"é\", 1 ) ])",
                "é",
            ),
        ],
        "failure" => vec![
            mi(&["Dict.get"], "Dict.get \"missing\" (Dict.fromList [ ( \"a\", 1 ) ])", None),
            mi(&["Dict.get"], "Dict.get \"a\" emptyDict", None),
        ],
        _ => vec![],
    }
}

// --- Sky.Core.Set ----------------------------------------------------------

fn set_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            i(&["Set.size"], "Set.size (Set.fromList [ 1, 2 ])", 2),
            bo(&["Set.member"], "Set.member 1 (Set.fromList [ 1 ])", true),
            i(
                &["Set.insert"],
                "Set.size (Set.insert 3 (Set.fromList [ 1 ]))",
                2,
            ),
            i(
                &["Set.remove"],
                "Set.size (Set.remove 1 (Set.fromList [ 1, 2 ]))",
                1,
            ),
            li(&["Set.toList"], "Set.toList (Set.fromList [ 2, 1 ])", "1,2"),
            li(
                &["Set.union"],
                "Set.toList (Set.union (Set.fromList [ 1 ]) (Set.fromList [ 2 ]))",
                "1,2",
            ),
            li(
                &["Set.intersect"],
                "Set.toList (Set.intersect (Set.fromList [ 1, 2 ]) (Set.fromList [ 2, 3 ]))",
                "2",
            ),
            li(
                &["Set.diff"],
                "Set.toList (Set.diff (Set.fromList [ 1, 2 ]) (Set.fromList [ 2 ]))",
                "1",
            ),
        ],
        "empty" => vec![
            i(&["Set.size", "Set.empty"], "Set.size emptySet", 0),
            i(&["Set.empty"], "Set.size (Set.insert 1 Set.empty)", 1),
            ln(&["Set.toList"], "Set.toList emptySet", 0),
            bo(&["Set.member"], "Set.member 1 emptySet", false),
            i(&["Set.remove"], "Set.size (Set.remove 1 emptySet)", 0),
            i(
                &["Set.union"],
                "Set.size (Set.union emptySet (Set.fromList [ 1 ]))",
                1,
            ),
            i(
                &["Set.intersect"],
                "Set.size (Set.intersect emptySet (Set.fromList [ 1 ]))",
                0,
            ),
            i(
                &["Set.diff"],
                "Set.size (Set.diff emptySet (Set.fromList [ 1 ]))",
                0,
            ),
        ],
        "boundary" => vec![
            // `fromList` de-duplicates; `insert` of a present element is a
            // no-op. A set that grew on a duplicate would pass every nominal
            // case.
            i(&["Set.fromList"], "Set.size (Set.fromList [ 1, 1, 1 ])", 1),
            i(
                &["Set.insert"],
                "Set.size (Set.insert 1 (Set.fromList [ 1 ]))",
                1,
            ),
            i(
                &["Set.remove"],
                "Set.size (Set.remove 9 (Set.fromList [ 1 ]))",
                1,
            ),
            // Self-operations: A ∩ A = A, A \ A = ∅, A ∪ A = A.
            i(
                &["Set.intersect"],
                "Set.size (Set.intersect (Set.fromList [ 1, 2 ]) (Set.fromList [ 1, 2 ]))",
                2,
            ),
            i(
                &["Set.diff"],
                "Set.size (Set.diff (Set.fromList [ 1, 2 ]) (Set.fromList [ 1, 2 ]))",
                0,
            ),
            i(
                &["Set.union"],
                "Set.size (Set.union (Set.fromList [ 1 ]) (Set.fromList [ 1 ]))",
                1,
            ),
        ],
        "unicode" => vec![
            bo(
                &["Set.member"],
                "Set.member \"世\" (Set.fromList [ \"世\" ])",
                true,
            ),
            i(
                &["Set.fromList"],
                "Set.size (Set.fromList [ \"é\", \"é\" ])",
                1,
            ),
        ],
        "failure" => vec![bo(
            &["Set.member"],
            "Set.member 9 (Set.fromList [ 1, 2 ])",
            false,
        )],
        _ => vec![],
    }
}

// --- Sky.Core.Array --------------------------------------------------------
//
// Elm's `Array`, item for item. Every expectation follows from Elm's
// definitions: `get` / `set` out of range give `Nothing` / the array
// unchanged, `slice` takes a negative index from the end, `foldr` walks from
// the last element. The boundary cases cross the trie's 32 (tail) and 1,024
// (second level) sizes, where a persistent vector's index arithmetic changes.

fn array_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            i(&["Array.length", "Array.fromList"], "Array.length (Array.fromList [ 1, 2, 3 ])", 3),
            mi(&["Array.get"], "Array.get 1 (Array.fromList [ 10, 20, 30 ])", Some(20)),
            li(
                &["Array.set", "Array.toList"],
                "Array.toList (Array.set 1 9 (Array.fromList [ 1, 2, 3 ]))",
                "1,9,3",
            ),
            li(&["Array.push"], "Array.toList (Array.push 4 (Array.fromList [ 1, 2, 3 ]))", "1,2,3,4"),
            li(
                &["Array.append"],
                "Array.toList (Array.append (Array.fromList [ 1, 2 ]) (Array.fromList [ 3 ]))",
                "1,2,3",
            ),
            li(
                &["Array.slice"],
                "Array.toList (Array.slice 1 3 (Array.fromList [ 0, 1, 2, 3, 4 ]))",
                "1,2",
            ),
            li(&["Array.map"], "Array.toList (Array.map (\\x -> x * 2) (Array.fromList [ 1, 2 ]))", "2,4"),
            li(
                &["Array.indexedMap"],
                "Array.toList (Array.indexedMap (\\ix x -> ix + x) (Array.fromList [ 10, 20 ]))",
                "10,21",
            ),
            i(&["Array.foldl"], "Array.foldl (\\x acc -> acc * 10 + x) 0 (Array.fromList [ 1, 2, 3 ])", 123),
            i(&["Array.foldr"], "Array.foldr (\\x acc -> acc * 10 + x) 0 (Array.fromList [ 1, 2, 3 ])", 321),
            li(
                &["Array.filter"],
                "Array.toList (Array.filter (\\x -> modBy 2 x == 0) (Array.fromList [ 1, 2, 3, 4 ]))",
                "2,4",
            ),
            li(&["Array.initialize"], "Array.toList (Array.initialize 4 (\\ix -> ix * ix))", "0,1,4,9"),
            li(&["Array.repeat"], "Array.toList (Array.repeat 3 7)", "7,7,7"),
            bo(&["Array.isEmpty"], "Array.isEmpty (Array.fromList [ 1 ])", false),
            // Index times value, summed: 0*5 + 1*6 + 2*7.
            i(
                &["Array.toIndexedList"],
                "List.foldl (\\( ix, x ) acc -> acc + ix * x) 0 (Array.toIndexedList (Array.fromList [ 5, 6, 7 ]))",
                20,
            ),
        ],
        "empty" => vec![
            i(&["Array.length", "Array.empty"], "Array.length emptyArray", 0),
            bo(&["Array.isEmpty"], "Array.isEmpty emptyArray", true),
            mi(&["Array.get"], "Array.get 0 emptyArray", None),
            ln(&["Array.toList"], "Array.toList emptyArray", 0),
            ln(&["Array.toIndexedList"], "Array.toIndexedList emptyArray", 0),
            i(&["Array.push"], "Array.length (Array.push 1 emptyArray)", 1),
            i(&["Array.foldl"], "Array.foldl (\\x acc -> acc + x) 0 emptyArray", 0),
            i(&["Array.foldr"], "Array.foldr (\\x acc -> acc + x) 0 emptyArray", 0),
            ln(&["Array.filter"], "Array.toList (Array.filter (\\x -> x > 0) emptyArray)", 0),
            ln(&["Array.map"], "Array.toList (Array.map (\\x -> x + 1) emptyArray)", 0),
            i(&["Array.initialize"], "Array.length (Array.initialize 0 (\\ix -> ix))", 0),
            i(&["Array.repeat"], "Array.length (Array.repeat 0 5)", 0),
            ln(&["Array.slice"], "Array.toList (Array.slice 0 3 emptyArray)", 0),
            i(&["Array.append"], "Array.length (Array.append emptyArray emptyArray)", 0),
        ],
        "boundary" => vec![
            mi(&["Array.get"], "Array.get 3 (Array.fromList [ 1, 2, 3 ])", None),
            mi(&["Array.get"], "Array.get -1 (Array.fromList [ 1, 2, 3 ])", None),
            li(&["Array.set"], "Array.toList (Array.set 5 9 (Array.fromList [ 1, 2 ]))", "1,2"),
            // A negative index counts from the end (Elm).
            li(
                &["Array.slice"],
                "Array.toList (Array.slice 1 -1 (Array.fromList [ 0, 1, 2, 3 ]))",
                "1,2",
            ),
            // The tail fills at 32: the 33rd element starts a new leaf.
            i(
                &["Array.push", "Array.initialize"],
                "Array.length (Array.push 0 (Array.initialize 32 (\\ix -> ix)))",
                33,
            ),
            mi(
                &["Array.get", "Array.push"],
                "Array.get 32 (Array.push 99 (Array.initialize 32 (\\ix -> ix)))",
                Some(99),
            ),
            // Past 1,024 elements the trie has a second level.
            mi(
                &["Array.get", "Array.initialize"],
                "Array.get 1000 (Array.initialize 1100 (\\ix -> ix * 2))",
                Some(2000),
            ),
            mi(
                &["Array.set", "Array.get"],
                "Array.get 1050 (Array.set 1050 7 (Array.initialize 1100 (\\ix -> ix)))",
                Some(7),
            ),
            i(
                &["Array.append"],
                "Array.length (Array.append (Array.initialize 40 (\\ix -> ix)) (Array.initialize 40 (\\ix -> ix)))",
                80,
            ),
            i(
                &["Array.foldl", "Array.repeat"],
                "Array.foldl (\\x acc -> acc + x) 0 (Array.repeat 2000 1)",
                2000,
            ),
        ],
        "unicode" => vec![
            ms(&["Array.get"], "Array.get 0 (Array.fromList [ \"世界\" ])", Some("世界")),
            ls(
                &["Array.push", "Array.toList"],
                "Array.toList (Array.push \"é\" (Array.fromList [ \"a\" ]))",
                "a,é",
            ),
        ],
        "failure" => vec![
            mi(&["Array.get"], "Array.get 10 emptyArray", None),
            li(&["Array.set"], "Array.toList (Array.set -1 9 (Array.fromList [ 1 ]))", "1"),
        ],
        _ => vec![],
    }
}

// --- Sky.Core.Maybe --------------------------------------------------------

// --- Sky.Core.Tuple --------------------------------------------------------
//
// Elm's `Tuple` module, item for item: `pair` builds, `first` / `second`
// project, `mapFirst` / `mapSecond` change ONE side and must leave the other
// untouched (the half a swapped implementation gets wrong), `mapBoth` applies
// each function to its own side. Every expectation follows from those
// definitions (Elm semantics, source 2 above).

fn tuple_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            i(&["Tuple.first"], "Tuple.first ( 1, \"a\" )", 1),
            s(&["Tuple.second"], "Tuple.second ( 1, \"a\" )", "a"),
            i(&["Tuple.pair"], "Tuple.first (Tuple.pair 3 4)", 3),
            i(&["Tuple.pair"], "Tuple.second (Tuple.pair 3 4)", 4),
            i(
                &["Tuple.mapFirst"],
                "Tuple.first (Tuple.mapFirst (\\x -> x + 1) ( 1, 2 ))",
                2,
            ),
            i(
                &["Tuple.mapFirst"],
                "Tuple.second (Tuple.mapFirst (\\x -> x + 1) ( 1, 2 ))",
                2,
            ),
            i(
                &["Tuple.mapSecond"],
                "Tuple.second (Tuple.mapSecond (\\x -> x * 10) ( 1, 2 ))",
                20,
            ),
            i(
                &["Tuple.mapSecond"],
                "Tuple.first (Tuple.mapSecond (\\x -> x * 10) ( 1, 2 ))",
                1,
            ),
            s(
                &["Tuple.mapBoth"],
                "Tuple.first (Tuple.mapBoth String.fromInt String.toUpper ( 7, \"b\" ))",
                "7",
            ),
            s(
                &["Tuple.mapBoth"],
                "Tuple.second (Tuple.mapBoth String.fromInt String.toUpper ( 7, \"b\" ))",
                "B",
            ),
        ],
        // A change of type on one side: `mapFirst` may turn an Int into a
        // String while the other side keeps its own type.
        "boundary" => vec![s(
            &["Tuple.mapFirst"],
            "Tuple.first (Tuple.mapFirst String.fromInt ( 0, True ))",
            "0",
        )],
        _ => vec![],
    }
}

fn maybe_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            i(&["Maybe.withDefault"], "Maybe.withDefault 0 (Just 5)", 5),
            mi(&["Maybe.map"], "Maybe.map (\\x -> x + 1) (Just 1)", Some(2)),
            mi(&["Maybe.andThen"], "Maybe.andThen (\\x -> Just (x * 2)) (Just 3)", Some(6)),
            mi(&["Maybe.map2"], "Maybe.map2 (\\a b -> a + b) (Just 1) (Just 2)", Some(3)),
            mi(
                &["Maybe.map3"],
                "Maybe.map3 (\\a b c -> a + b + c) (Just 1) (Just 2) (Just 3)",
                Some(6),
            ),
            mi(
                &["Maybe.map4"],
                "Maybe.map4 (\\a b c d -> a + b + c + d) (Just 1) (Just 2) (Just 3) (Just 4)",
                Some(10),
            ),
            mi(
                &["Maybe.map5"],
                "Maybe.map5 (\\a b c d e -> a + b + c + d + e) (Just 1) (Just 2) (Just 3) (Just 4) (Just 5)",
                Some(15),
            ),
            // `andMap` takes the VALUE first and the wrapped function second.
            mi(&["Maybe.andMap"], "Maybe.andMap (Just 3) (Just (\\x -> x + 1))", Some(4)),
            bo(&["Maybe.isJust"], "Maybe.isJust (Just 1)", true),
            bo(&["Maybe.isNothing"], "Maybe.isNothing (Just 1)", false),
            ln(&["Maybe.combine"], "Maybe.withDefault [] (Maybe.combine [ Just 1, Just 2 ])", 2),
            // `combine` preserves the ORIGINAL order — the implementation
            // accumulates reversed and flips once, so an off-by-one flip is
            // exactly what this catches.
            li(
                &["Maybe.combine"],
                "Maybe.withDefault [] (Maybe.combine [ Just 1, Just 2, Just 3 ])",
                "1,2,3",
            ),
        ],
        // `combine []` is `Just []`, NOT `Nothing`. The unit of the fold.
        "empty" => vec![
            bo(
                &["Maybe.combine"],
                "Maybe.isJust (Maybe.combine emptyMaybes)",
                true,
            ),
            ln(
                &["Maybe.combine"],
                "Maybe.withDefault [ 9 ] (Maybe.combine emptyMaybes)",
                0,
            ),
        ],
        "failure" => vec![
            i(&["Maybe.withDefault"], "Maybe.withDefault 7 nothingInt", 7),
            mi(&["Maybe.map"], "Maybe.map (\\x -> x + 1) nothingInt", None),
            mi(&["Maybe.andThen"], "Maybe.andThen (\\x -> Just x) nothingInt", None),
            // Any Nothing short-circuits the whole mapN.
            mi(&["Maybe.map2"], "Maybe.map2 (\\a b -> a + b) (Just 1) nothingInt", None),
            mi(&["Maybe.map2"], "Maybe.map2 (\\a b -> a + b) nothingInt (Just 1)", None),
            mi(&["Maybe.andMap"], "Maybe.andMap nothingInt (Just (\\x -> x + 1))", None),
            bo(&["Maybe.isJust"], "Maybe.isJust nothingInt", false),
            bo(&["Maybe.isNothing"], "Maybe.isNothing nothingInt", true),
            // One Nothing anywhere collapses `combine`.
            bo(
                &["Maybe.combine"],
                "Maybe.isNothing (Maybe.combine [ Just 1, nothingInt, Just 3 ])",
                true,
            ),
            // An `andThen` that itself returns Nothing.
            mi(&["Maybe.andThen"], "Maybe.andThen (\\_ -> nothingInt) (Just 1)", None),
        ],
        _ => vec![],
    }
}

// --- Sky.Core.Result -------------------------------------------------------

fn result_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            i(&["Result.withDefault"], "Result.withDefault 0 (okInt 5)", 5),
            ri(&["Result.map"], "Result.map (\\x -> x + 1) (okInt 1)", Some(2)),
            ri(&["Result.andThen"], "Result.andThen (\\x -> okInt (x * 2)) (okInt 3)", Some(6)),
            // `mapError` leaves an Ok untouched.
            ri(&["Result.mapError"], "Result.mapError (\\e -> e) (okInt 4)", Some(4)),
            ri(&["Result.map2"], "Result.map2 (\\a b -> a + b) (okInt 1) (okInt 2)", Some(3)),
            ri(
                &["Result.map3"],
                "Result.map3 (\\a b c -> a + b + c) (okInt 1) (okInt 2) (okInt 3)",
                Some(6),
            ),
            ri(
                &["Result.map4"],
                "Result.map4 (\\a b c d -> a + b + c + d) (okInt 1) (okInt 2) (okInt 3) (okInt 4)",
                Some(10),
            ),
            ri(
                &["Result.map5"],
                "Result.map5 (\\a b c d e -> a + b + c + d + e) (okInt 1) (okInt 2) (okInt 3) (okInt 4) (okInt 5)",
                Some(15),
            ),
            ri(&["Result.andMap"], "Result.andMap (okInt 3) (okFn (\\x -> x + 1))", Some(4)),
            li(
                &["Result.combine"],
                "Result.withDefault [] (Result.combine [ okInt 1, okInt 2, okInt 3 ])",
                "1,2,3",
            ),
        ],
        // `combine []` is `Ok []`.
        "empty" => vec![ln(
            &["Result.combine"],
            "Result.withDefault [ 9 ] (Result.combine emptyResults)",
            0,
        )],
        "failure" => vec![
            i(&["Result.withDefault"], "Result.withDefault 7 errInt", 7),
            ri(&["Result.map"], "Result.map (\\x -> x + 1) errInt", None),
            ri(&["Result.andThen"], "Result.andThen (\\x -> okInt x) errInt", None),
            ri(&["Result.map2"], "Result.map2 (\\a b -> a + b) (okInt 1) errInt", None),
            ri(&["Result.map2"], "Result.map2 (\\a b -> a + b) errInt (okInt 1)", None),
            ri(&["Result.andMap"], "Result.andMap errInt (okFn (\\x -> x + 1))", None),
            ri(&["Result.combine"], "Result.combine [ okInt 1, errInt ] |> Result.map List.length", None),
            // `mapError` rewrites the error and keeps it an Err.
            s(
                &["Result.mapError"],
                "case Result.mapError (\\_ -> Error.io \"rewritten\") errInt of\n        Ok _ ->\n            \"unexpected-ok\"\n\n        Err e ->\n            Error.toString e",
                "IO: rewritten",
            ),
            // An `andThen` that itself fails.
            ri(&["Result.andThen"], "Result.andThen (\\_ -> errInt) (okInt 1)", None),
        ],
        _ => vec![],
    }
}

// --- Sky.Core.Char ---------------------------------------------------------

fn char_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            bo(&["Char.isAlpha"], "Char.isAlpha 'a'", true),
            bo(&["Char.isDigit"], "Char.isDigit '7'", true),
            bo(&["Char.isLower"], "Char.isLower 'a'", true),
            bo(&["Char.isUpper"], "Char.isUpper 'A'", true),
            // NOTE the Elm divergence the module documents: these return a
            // one-rune STRING, not a Char.
            s(&["Char.toUpper"], "Char.toUpper 'a'", "A"),
            s(&["Char.toLower"], "Char.toLower 'A'", "a"),
            i(&["Char.toCode"], "Char.toCode 'A'", 65),
            s(
                &["Char.fromCode"],
                "String.fromChar (Char.fromCode 65)",
                "A",
            ),
            // The round-trip the docstring promises.
            i(
                &["Char.toCode", "Char.fromCode"],
                "Char.toCode (Char.fromCode 122)",
                122,
            ),
        ],
        "boundary" => vec![
            i(&["Char.toCode"], "Char.toCode '0'", 48),
            i(&["Char.toCode"], "Char.toCode 'z'", 122),
            bo(&["Char.isAlpha"], "Char.isAlpha '7'", false),
            bo(&["Char.isDigit"], "Char.isDigit 'a'", false),
            bo(&["Char.isUpper"], "Char.isUpper 'a'", false),
            bo(&["Char.isLower"], "Char.isLower 'A'", false),
        ],
        "unicode" => vec![
            // U+4E16 = 19990 decimal. A byte-indexing regression cannot produce
            // this number.
            i(&["Char.toCode"], "Char.toCode '世'", 19990),
            s(
                &["Char.fromCode"],
                "String.fromChar (Char.fromCode 19990)",
                "世",
            ),
            s(&["Char.toUpper"], "Char.toUpper 'é'", "É"),
            bo(&["Char.isAlpha"], "Char.isAlpha 'é'", true),
            bo(&["Char.isDigit"], "Char.isDigit '世'", false),
        ],
        // The module's own promise: an out-of-range code point yields U+FFFD.
        "failure" => vec![
            s(
                &["Char.fromCode"],
                "String.fromChar (Char.fromCode -1)",
                "\u{fffd}",
            ),
            s(
                &["Char.fromCode"],
                "String.fromChar (Char.fromCode 1114112)",
                "\u{fffd}",
            ),
        ],
        _ => vec![],
    }
}

// --- Sky.Core.Encoding -----------------------------------------------------
//
// Every expectation here comes from RFC 4648 (base64) or from plain hex, both
// of which are computable by hand and were.

fn encoding_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(
                &["Encoding.base64Encode"],
                "Encoding.base64Encode \"Hello\"",
                "SGVsbG8=",
            ),
            s(
                &["Encoding.base64Encode"],
                "Encoding.base64Encode \"a\"",
                "YQ==",
            ),
            s(
                &["Encoding.base64Encode"],
                "Encoding.base64Encode \"ab\"",
                "YWI=",
            ),
            s(
                &["Encoding.base64Encode"],
                "Encoding.base64Encode \"abc\"",
                "YWJj",
            ),
            rs(
                &["Encoding.base64Decode"],
                "Encoding.base64Decode \"SGVsbG8=\"",
                Some("Hello"),
            ),
            s(&["Encoding.hexEncode"], "Encoding.hexEncode \"ab\"", "6162"),
            rs(
                &["Encoding.hexDecode"],
                "Encoding.hexDecode \"6162\"",
                Some("ab"),
            ),
            // Round-trips are independent of the escaping convention, so they
            // hold whatever `urlEncode` chooses for a space.
            rs(
                &["Encoding.urlEncode", "Encoding.urlDecode"],
                "Encoding.urlDecode (Encoding.urlEncode \"a b/c?d=e&f\")",
                Some("a b/c?d=e&f"),
            ),
            bo(
                &["Encoding.urlEncode"],
                "String.contains \"%2F\" (Encoding.urlEncode \"a/b\")",
                true,
            ),
        ],
        "empty" => vec![
            s(&["Encoding.base64Encode"], "Encoding.base64Encode \"\"", ""),
            rs(
                &["Encoding.base64Decode"],
                "Encoding.base64Decode \"\"",
                Some(""),
            ),
            s(&["Encoding.hexEncode"], "Encoding.hexEncode \"\"", ""),
            rs(&["Encoding.hexDecode"], "Encoding.hexDecode \"\"", Some("")),
            s(&["Encoding.urlEncode"], "Encoding.urlEncode \"\"", ""),
        ],
        "unicode" => vec![
            // UTF-8 of 世 is E4 B8 96; base64 of those three bytes is "5LiW".
            s(
                &["Encoding.base64Encode"],
                "Encoding.base64Encode \"世\"",
                "5LiW",
            ),
            s(
                &["Encoding.hexEncode"],
                "Encoding.hexEncode \"世\"",
                "e4b896",
            ),
            rs(
                &["Encoding.base64Decode"],
                "Encoding.base64Decode \"5LiW\"",
                Some("世"),
            ),
            rs(
                &["Encoding.hexDecode"],
                "Encoding.hexDecode \"e4b896\"",
                Some("世"),
            ),
            // hex is BYTE-wise: three bytes, six hex digits — while
            // `String.length "世"` is 1. The two must not agree.
            i(
                &["Encoding.hexEncode"],
                "String.length (Encoding.hexEncode \"世\")",
                6,
            ),
        ],
        "failure" => vec![
            // Odd-length hex cannot be a whole number of bytes.
            rs(&["Encoding.hexDecode"], "Encoding.hexDecode \"abc\"", None),
            rs(&["Encoding.hexDecode"], "Encoding.hexDecode \"zz\"", None),
            rs(
                &["Encoding.base64Decode"],
                "Encoding.base64Decode \"!!!!\"",
                None,
            ),
        ],
        _ => vec![],
    }
}

// --- Sky.Core.Crypto -------------------------------------------------------
//
// The published digests. These are the strongest class-V assertions in the
// whole corpus: they are fixed by FIPS 180-4 / RFC 1321 and no Sky artefact was
// consulted to obtain them.

fn crypto_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(
                &["Crypto.sha256"],
                "Crypto.sha256 \"abc\"",
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ),
            s(
                &["Crypto.sha1"],
                "Crypto.sha1 \"abc\"",
                "a9993e364706816aba3e25717850c26c9cd0d89d",
            ),
            s(&["Crypto.md5"], "Crypto.md5 \"abc\"", "900150983cd24fb0d6963f7d28e17f72"),
            // Digest widths are fixed by the algorithm.
            i(&["Crypto.sha256"], "String.length (Crypto.sha256 \"x\")", 64),
            i(&["Crypto.sha512"], "String.length (Crypto.sha512 \"x\")", 128),
            i(&["Crypto.sha1"], "String.length (Crypto.sha1 \"x\")", 40),
            i(&["Crypto.md5"], "String.length (Crypto.md5 \"x\")", 32),
            i(&["Crypto.hmacSha256"], "String.length (Crypto.hmacSha256 \"k\" \"m\")", 64),
            i(&["Crypto.hmacSha512"], "String.length (Crypto.hmacSha512 \"k\" \"m\")", 128),
            // A MAC must depend on the KEY as well as the message.
            bo(
                &["Crypto.hmacSha256"],
                "Crypto.hmacSha256 \"k1\" \"m\" /= Crypto.hmacSha256 \"k2\" \"m\"",
                true,
            ),
            bo(&["Crypto.constantTimeEqual"], "Crypto.constantTimeEqual \"abc\" \"abc\"", true),
            // AEAD round-trip. The ciphertext itself is unpredictable (a fresh
            // nonce per call, as documented), so the round-trip IS the
            // assertion — and it is a real one: a broken tag check or a wrong
            // key derivation breaks it.
            rs(
                &["Crypto.aesGcmEncrypt", "Crypto.aesGcmDecrypt", "Crypto.aesKeyFromPassword"],
                "Result.andThen (\\ct -> Crypto.aesGcmDecrypt aesKey ct) (Task.run (Crypto.aesGcmEncrypt aesKey \"secret-payload\"))",
                Some("secret-payload"),
            ),
            rs(
                &["Crypto.xchachaSeal", "Crypto.xchachaOpen"],
                "Result.andThen (\\ct -> Crypto.xchachaOpen aesKey ct) (Task.run (Crypto.xchachaSeal aesKey \"secret-payload\"))",
                Some("secret-payload"),
            ),
            rs(
                &["Crypto.xchachaSealWith", "Crypto.xchachaOpenWith"],
                "Result.andThen (\\ct -> Crypto.xchachaOpenWith aesKey \"ad\" ct) (Task.run (Crypto.xchachaSealWith aesKey \"ad\" \"secret-payload\"))",
                Some("secret-payload"),
            ),
            rs(
                &["Crypto.chacha20Encrypt", "Crypto.chacha20Decrypt", "Crypto.chachaKeyFromPassword"],
                "Result.andThen (\\ct -> Crypto.chacha20Decrypt chachaKey ct) (Task.run (Crypto.chacha20Encrypt chachaKey \"secret-payload\"))",
                Some("secret-payload"),
            ),
        ],
        // The empty-input digests, all four published.
        "empty" => vec![
            s(
                &["Crypto.sha256"],
                "Crypto.sha256 \"\"",
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ),
            s(
                &["Crypto.sha1"],
                "Crypto.sha1 \"\"",
                "da39a3ee5e6b4b0d3255bfef95601890afd80709",
            ),
            s(&["Crypto.md5"], "Crypto.md5 \"\"", "d41d8cd98f00b204e9800998ecf8427e"),
            i(&["Crypto.sha512"], "String.length (Crypto.sha512 \"\")", 128),
            bo(&["Crypto.constantTimeEqual"], "Crypto.constantTimeEqual \"\" \"\"", true),
        ],
        "unicode" => vec![
            // SHA-256 hashes BYTES, so the digest of "世" is the digest of its
            // three UTF-8 bytes. Only the width is asserted independently, plus
            // the property that different code points hash differently.
            i(&["Crypto.sha256"], "String.length (Crypto.sha256 \"世界\")", 64),
            bo(
                &["Crypto.sha256"],
                "Crypto.sha256 \"世\" /= Crypto.sha256 \"界\"",
                true,
            ),
        ],
        "failure" => vec![
            bo(&["Crypto.constantTimeEqual"], "Crypto.constantTimeEqual \"a\" \"b\"", false),
            // Differing lengths are not equal.
            bo(&["Crypto.constantTimeEqual"], "Crypto.constantTimeEqual \"a\" \"ab\"", false),
            // A tampered ciphertext must NEVER decrypt to garbage — it must
            // fail the tag check. This is the whole point of an AEAD.
            rs(
                &["Crypto.aesGcmDecrypt"],
                "Crypto.aesGcmDecrypt aesKey \"not-a-valid-ciphertext\"",
                None,
            ),
            rs(
                &["Crypto.chacha20Decrypt"],
                "Crypto.chacha20Decrypt chachaKey \"not-a-valid-ciphertext\"",
                None,
            ),
            rs(
                &["Crypto.xchachaOpen"],
                "Crypto.xchachaOpen aesKey \"not-a-valid-ciphertext\"",
                None,
            ),
            // Sealed with associated data, opened with different data: refused.
            rs(
                &["Crypto.xchachaOpenWith"],
                "Result.andThen (\\ct -> Crypto.xchachaOpenWith aesKey \"other\" ct) (Task.run (Crypto.xchachaSealWith aesKey \"ad\" \"x\"))",
                None,
            ),
            // An unparseable PEM is an Err, not a panic.
            rs(
                &["Crypto.rsaSha256Sign"],
                "Crypto.rsaSha256Sign \"not-a-pem\" \"msg\"",
                None,
            ),
            bo(
                &["Crypto.rsaSha256Verify"],
                "Crypto.rsaSha256Verify \"not-a-pem\" \"msg\" \"sig\"",
                false,
            ),
        ],
        _ => vec![],
    }
}

// --- Std.Crypto.Sign / Kx / Kdf / Noise / Cpace, Std.Qr (v0.27.0) ------------
//
// Every expected byte string below is a PUBLISHED constant, not an
// observation: RFC 8032 §7.1 TEST 1 (Ed25519), RFC 7748 §6.1 (X25519 Alice and
// Bob) and its low-order points, RFC 5869 A.1 / A.3 (HKDF-SHA256), and the QR
// symbol sizes of ISO/IEC 18004 (version v is 4v + 17 modules; byte-mode
// capacity 2953 bytes at L and 1273 at H for version 40). Key generation and
// the protocol modules (Noise, CPace) draw randomness, so for them the case
// asserts the PROPERTY the protocol promises — both sides agree, a wrong input
// disagrees, a reused state is refused — through `Task.run`, not a byte string.

fn sign_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(
                &["Sign.secretKeyFromBytes", "Sign.publicKey", "Sign.publicKeyToBytes"],
                "pubHex key1",
                "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
            ),
            s(
                &["Sign.sign"],
                "sigHex key1 \"\"",
                "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
            ),
            s(&["Sign.verify"], "verifies key1 \"invoice 42\"", "T"),
            s(
                &["Sign.secretKeyToBytes"],
                "keyOr key1 (\\k -> Bytes.toHex (Secret.reveal (Sign.secretKeyToBytes k)))",
                "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
            ),
            s(
                &["Sign.secretKeyToBase64", "Sign.secretKeyFromBase64"],
                "pubHex (Result.andThen (\\k -> Sign.secretKeyFromBase64 (Sign.secretKeyToBase64 k)) key1)",
                "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
            ),
            s(
                &["Sign.publicKeyToBase64", "Sign.publicKeyFromBase64"],
                "keyOr key1 (\\k -> Sign.publicKeyToBase64 (Sign.publicKey k) |> Sign.publicKeyFromBase64 |> Result.map (\\p -> Bytes.toHex (Sign.publicKeyToBytes p)) |> Result.withDefault \"E\")",
                "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
            ),
            s(&["Sign.generate"], "verifies (Task.run Sign.generate) \"m\"", "T"),
        ],
        "unicode" => vec![
            s(&["Sign.sign", "Sign.verify"], "verifies key1 \"世界🎉\"", "T"),
            s(
                &["Sign.sign"],
                "keyOr key1 (\\k -> String.fromInt (Bytes.length (Sign.sign k \"世界\")))",
                "64",
            ),
        ],
        "failure" => vec![
            rs(
                &["Sign.secretKeyFromBytes"],
                "Sign.secretKeyFromBytes (Secret.unsafeFromString \"short\") |> Result.map (\\_ -> \"ok\")",
                None,
            ),
            rs(
                &["Sign.secretKeyFromBase64"],
                "Sign.secretKeyFromBase64 (Secret.unsafeFromString \"!!\") |> Result.map (\\_ -> \"ok\")",
                None,
            ),
            rs(
                &["Sign.publicKeyFromBytes"],
                "Sign.publicKeyFromBytes \"short\" |> Result.map (\\_ -> \"ok\")",
                None,
            ),
            rs(
                &["Sign.publicKeyFromBase64"],
                "Sign.publicKeyFromBase64 \"!!\" |> Result.map (\\_ -> \"ok\")",
                None,
            ),
            // A signature of another message, and a truncated signature.
            s(
                &["Sign.verify"],
                "keyOr key1 (\\k -> tf (Sign.verify (Sign.publicKey k) \"b\" (Sign.sign k \"a\")))",
                "F",
            ),
            s(
                &["Sign.verify"],
                "keyOr key1 (\\k -> tf (Sign.verify (Sign.publicKey k) \"a\" \"short\"))",
                "F",
            ),
        ],
        _ => vec![],
    }
}

fn kx_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(
                &["Kx.secretKeyFromBytes", "Kx.publicKey", "Kx.publicKeyToBytes"],
                "kxPubHex alice",
                "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a",
            ),
            s(
                &["Kx.sharedSecret"],
                "shared alice bob",
                "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742",
            ),
            s(
                &["Kx.sharedSecret"],
                "shared bob alice",
                "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742",
            ),
            s(
                &["Kx.secretKeyToBase64", "Kx.secretKeyFromBase64"],
                "kxPubHex (Result.andThen (\\k -> Kx.secretKeyFromBase64 (Kx.secretKeyToBase64 k)) alice)",
                "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a",
            ),
            s(
                &["Kx.secretKeyToBytes"],
                "kxOr alice (\\k -> Bytes.toHex (Secret.reveal (Kx.secretKeyToBytes k)))",
                "77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a",
            ),
            s(
                &["Kx.publicKeyToBase64", "Kx.publicKeyFromBase64"],
                "kxOr alice (\\k -> Kx.publicKeyToBase64 (Kx.publicKey k) |> Kx.publicKeyFromBase64 |> Result.map (\\p -> Bytes.toHex (Kx.publicKeyToBytes p)) |> Result.withDefault \"E\")",
                "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a",
            ),
            s(&["Kx.generate"], "kxGenerated", "T"),
        ],
        // RFC 7748 §6.1: the all-zero output a low-order peer key forces must be
        // refused, never used as key material.
        "failure" => vec![
            s(
                &["Kx.sharedSecret"],
                "withPeer \"0000000000000000000000000000000000000000000000000000000000000000\"",
                "E",
            ),
            s(
                &["Kx.sharedSecret"],
                "withPeer \"e0eb7a7c3b41b8ae1656e3faf19fc46ada098deb9c32b1fd866205165f49b800\"",
                "E",
            ),
            s(
                &["Kx.sharedSecret"],
                "withPeer \"edffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f\"",
                "E",
            ),
            rs(
                &["Kx.publicKeyFromBytes"],
                "Kx.publicKeyFromBytes \"short\" |> Result.map (\\_ -> \"ok\")",
                None,
            ),
            rs(
                &["Kx.secretKeyFromBytes"],
                "Kx.secretKeyFromBytes (Secret.unsafeFromString \"short\") |> Result.map (\\_ -> \"ok\")",
                None,
            ),
            rs(
                &["Kx.publicKeyFromBase64"],
                "Kx.publicKeyFromBase64 \"!!\" |> Result.map (\\_ -> \"ok\")",
                None,
            ),
        ],
        _ => vec![],
    }
}

// X-Wing (draft-connolly-cfrg-xwing-kem-11, vector 1 of its appendix, also
// runtime-go/rt/testdata/xwing). Every byte string is the draft's; the public
// key is asserted by its SHA-256 (it is 1216 bytes).
fn hybrid_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(
                &["Hybrid.secretKeyFromBytes", "Hybrid.publicKey", "Hybrid.publicKeyToBytes"],
                "hyOr vecKey (\\k -> Crypto.sha256 (Hybrid.publicKeyToBytes (Hybrid.publicKey k)))",
                "2e816deebcd76c5c80d0cd2d174478871658e8e2ff42bc9d4a6e486372e856bb",
            ),
            s(
                &["Hybrid.decapsulate"],
                "hyOr vecKey (\\k -> sharedHex (Hybrid.decapsulate k (hexOf vecCt)))",
                "d2df0522128f09dd8e2c92b1e905c793d8f57a54c3da25861f10bf4ca613e384",
            ),
            s(
                &["Hybrid.secretKeyToBytes"],
                "hyOr vecKey (\\k -> Bytes.toHex (Secret.reveal (Hybrid.secretKeyToBytes k)))",
                "7f9c2ba4e88f827d616045507605853ed73b8093f6efbc88eb1a6eacfa66ef26",
            ),
            s(
                &["Hybrid.publicKeyToBase64", "Hybrid.publicKeyFromBase64"],
                "hyOr vecKey (\\k -> Hybrid.publicKeyToBase64 (Hybrid.publicKey k) |> Hybrid.publicKeyFromBase64 |> Result.map (\\p -> Crypto.sha256 (Hybrid.publicKeyToBytes p)) |> Result.withDefault \"E\")",
                "2e816deebcd76c5c80d0cd2d174478871658e8e2ff42bc9d4a6e486372e856bb",
            ),
            s(&["Hybrid.keypair", "Hybrid.encapsulate"], "hyRoundTrip", "T"),
        ],
        // Refusals, and implicit rejection: a changed ciphertext decapsulates
        // to a different secret, never an Err.
        "failure" => vec![
            rs(
                &["Hybrid.publicKeyFromBytes"],
                "Hybrid.publicKeyFromBytes \"short\" |> Result.map (\\_ -> \"ok\")",
                None,
            ),
            rs(
                &["Hybrid.publicKeyFromBase64"],
                "Hybrid.publicKeyFromBase64 \"!!\" |> Result.map (\\_ -> \"ok\")",
                None,
            ),
            rs(
                &["Hybrid.secretKeyFromBytes"],
                "Hybrid.secretKeyFromBytes (Secret.unsafeFromString \"short\") |> Result.map (\\_ -> \"ok\")",
                None,
            ),
            s(
                &["Hybrid.decapsulate"],
                "hyOr vecKey (\\k -> sharedHex (Hybrid.decapsulate k (hexOf vecSeed)))",
                "E",
            ),
            s(
                &["Hybrid.decapsulate"],
                "hyOr vecKey (\\k -> tf (sharedHex (Hybrid.decapsulate k (hexOf (\"00\" ++ String.dropLeft 2 vecCt))) /= sharedHex (Hybrid.decapsulate k (hexOf vecCt))))",
                "T",
            ),
            s(&["Hybrid.encapsulate"], "hyLowOrder", "E"),
        ],
        _ => vec![],
    }
}

fn kdf_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(
                &["Kdf.extract"],
                "Bytes.toHex (Secret.reveal (Kdf.extract (hexOf \"000102030405060708090a0b0c\") ikm1))",
                "077709362c2e32df0ddc3f0dc47bba6390b6c73bb50f9c3122ec844ad7c2b3e5",
            ),
            rs(
                &["Kdf.expand"],
                "Kdf.expand (Kdf.extract (hexOf \"000102030405060708090a0b0c\") ikm1) (hexOf \"f0f1f2f3f4f5f6f7f8f9\") 42 |> Result.map revealHex",
                Some("3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865"),
            ),
            rs(
                &["Kdf.derive"],
                "Kdf.derive (hexOf \"000102030405060708090a0b0c\") (hexOf \"f0f1f2f3f4f5f6f7f8f9\") 42 ikm1 |> Result.map revealHex",
                Some("3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865"),
            ),
        ],
        // RFC 5869 A.3: zero-length salt and info.
        "empty" => vec![rs(
            &["Kdf.derive"],
            "Kdf.derive \"\" \"\" 42 ikm1 |> Result.map revealHex",
            Some("8da4e775a563c18f715f802a063c5a31b8a11f5c5ee1879ec3454e5f3c738d2d9d201395faa4b61a96c8"),
        )],
        // 255 × HashLen is the most HKDF-Expand can produce (RFC 5869 §2.3).
        "boundary" => vec![
            ri(
                &["Kdf.derive"],
                "Kdf.derive \"\" \"\" 8160 ikm1 |> Result.map (\\k -> Bytes.length (Secret.reveal k))",
                Some(8160),
            ),
            ri(
                &["Kdf.derive"],
                "Kdf.derive \"\" \"\" 1 ikm1 |> Result.map (\\k -> Bytes.length (Secret.reveal k))",
                Some(1),
            ),
        ],
        "failure" => vec![
            rs(
                &["Kdf.derive"],
                "Kdf.derive \"\" \"\" 8161 ikm1 |> Result.map revealHex",
                None,
            ),
            rs(&["Kdf.derive"], "Kdf.derive \"\" \"\" 0 ikm1 |> Result.map revealHex", None),
            // A pseudorandom key shorter than HashLen is not the output of extract.
            rs(
                &["Kdf.expand"],
                "Kdf.expand (Secret.unsafeFromString \"short\") \"\" 32 |> Result.map revealHex",
                None,
            ),
        ],
        _ => vec![],
    }
}

fn noise_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(
                &[
                    "Noise.initiator",
                    "Noise.responder",
                    "Noise.writeMessage",
                    "Noise.readMessage",
                    "Noise.transport",
                    "Noise.encrypt",
                    "Noise.decrypt",
                ],
                "noiseRun \"v1\" \"v1\"",
                "hello/welcome/ping/pong",
            ),
            s(
                &[
                    "Noise.peer",
                    "Noise.isComplete",
                    "Noise.transportPeer",
                    "Noise.handshakeHash",
                ],
                "noiseFacts",
                "T",
            ),
        ],
        "failure" => vec![
            // A different prologue on each side must fail the handshake.
            s(&["Noise.readMessage"], "noiseRun \"v1\" \"v2\"", "E"),
            // A used transport value would reuse a nonce: refused. Rekey on a
            // fresh value is accepted.
            s(
                &["Noise.encrypt", "Noise.rekeySend", "Noise.rekeyReceive"],
                "noiseStale",
                "T",
            ),
        ],
        _ => vec![],
    }
}

fn cpace_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(
                &["Cpace.start", "Cpace.respond", "Cpace.finish"],
                "cpaceAgree \"482916\" \"482916\"",
                "T",
            ),
            s(&["Cpace.messageData"], "cpaceAd", "phone"),
        ],
        "failure" => vec![
            // A wrong password is not an error: the keys simply differ.
            s(
                &["Cpace.start", "Cpace.respond", "Cpace.finish"],
                "cpaceAgree \"482916\" \"482917\"",
                "F",
            ),
            rs(
                &["Cpace.messageData"],
                "Cpace.messageData \"not a message\"",
                None,
            ),
        ],
        _ => vec![],
    }
}

fn qr_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            ri(
                &["Qr.encode", "Qr.size"],
                "Qr.encode Qr.Medium \"HELLO WORLD\" |> Result.map Qr.size",
                Some(21),
            ),
            // 30 bytes: version 4 (33 modules) at H, version 2 (25) at L.
            ri(
                &["Qr.encode"],
                "Qr.encode Qr.High (String.repeat 30 \"a\") |> Result.map Qr.size",
                Some(33),
            ),
            ri(
                &["Qr.encode"],
                "Qr.encode Qr.Low (String.repeat 30 \"a\") |> Result.map Qr.size",
                Some(25),
            ),
            // The top-left finder pattern: dark corner, light ring, dark centre.
            s(&["Qr.isDark"], "qrFinder", "T"),
            ri(
                &["Qr.rows"],
                "Qr.encode Qr.Quartile \"x\" |> Result.map (\\c -> List.length (Qr.rows c))",
                Some(21),
            ),
            s(
                &["Qr.toSvg"],
                "Qr.encode Qr.Medium \"HELLO WORLD\" |> Result.map (\\c -> String.left 4 (Qr.toSvg 4 c)) |> Result.withDefault \"E\"",
                "<svg",
            ),
            ri(
                &["Qr.toTerminal"],
                "Qr.encode Qr.Medium \"HELLO WORLD\" |> Result.map (\\c -> List.length (List.filter (\\l -> l /= \"\") (String.lines (Qr.toTerminal c))))",
                Some(13),
            ),
        ],
        "empty" => vec![ri(
            &["Qr.encode"],
            "Qr.encode Qr.High \"\" |> Result.map Qr.size",
            Some(21),
        )],
        "boundary" => vec![
            ri(
                &["Qr.encode"],
                "Qr.encode Qr.Low (String.repeat 2953 \"z\") |> Result.map Qr.size",
                Some(177),
            ),
            ri(
                &["Qr.encode"],
                "Qr.encode Qr.High (String.repeat 1273 \"z\") |> Result.map Qr.size",
                Some(177),
            ),
        ],
        // Byte mode counts UTF-8 BYTES: "héllo ✓" is 10 bytes, one version-1
        // symbol at L.
        "unicode" => vec![ri(
            &["Qr.encode"],
            "Qr.encode Qr.Low \"héllo ✓\" |> Result.map Qr.size",
            Some(21),
        )],
        "failure" => vec![
            ri(
                &["Qr.encode"],
                "Qr.encode Qr.Low (String.repeat 2954 \"z\") |> Result.map Qr.size",
                None,
            ),
            ri(
                &["Qr.encode"],
                "Qr.encode Qr.High (String.repeat 1274 \"z\") |> Result.map Qr.size",
                None,
            ),
            s(
                &["Qr.isDark"],
                "Qr.encode Qr.Low \"x\" |> Result.map (\\c -> tf (Qr.isDark -1 0 c)) |> Result.withDefault \"E\"",
                "F",
            ),
        ],
        _ => vec![],
    }
}

// --- Sky.Core.Process (streaming) / Std.Watch (v0.27.0) ----------------------
//
// Every expected value is what a POSIX tool prints or what the module's
// documented contract promises: `echo` writes its argument, `cat` echoes its
// stdin, `stty size` under a PTY prints "rows cols", SIGTERM is signal 15, a
// 4096-byte ring over 180,000 bytes of output keeps the last 4096. The watch
// cases assert the coalescing rules the module states (a burst is one
// `Created`; created-then-removed is not reported; a rename is one `Renamed`).

fn process_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(
                &["Process.command", "Process.withArgs", "Process.spawn", "Process.readFrom"],
                "procOut Stdout (Process.command \"echo\" |> Process.withArgs [ \"hello\" ])",
                "hello",
            ),
            s(
                &["Process.readFrom"],
                "procOut Stderr (sh \"echo out; echo err 1>&2\")",
                "err",
            ),
            s(
                &["Process.write", "Process.closeStdin"],
                "procCat",
                "ping",
            ),
            s(&["Process.wait"], "procStatus (sh \"exit 3\")", "C3"),
            s(&["Process.kill"], "procKilled", "S15"),
            s(
                &["Process.withEnv"],
                "procOut Stdout (sh \"echo $CORPUS_V\" |> Process.withEnv [ ( \"CORPUS_V\", \"v1\" ) ])",
                "v1",
            ),
            s(
                &["Process.withCwd"],
                "procOut Stdout (sh \"pwd\" |> Process.withCwd \"/\")",
                "/",
            ),
            s(
                &["Process.withPty"],
                "procOut Stdout (sh \"stty size\" |> Process.withPty { cols = 80, rows = 24 })",
                "24 80",
            ),
        ],
        "boundary" => vec![
            // A reader that fell behind the ring is told so, and resumes at
            // the oldest byte the ring kept.
            s(
                &["Process.withBufferSize", "Process.readWithin"],
                "procDropped",
                "T:175904:180000",
            ),
            // An empty environment plus one variable: only that variable.
            s(
                &["Process.withClearEnv"],
                "procOut Stdout (Process.command \"/usr/bin/env\" |> Process.withClearEnv |> Process.withEnv [ ( \"ONLY\", \"1\" ) ])",
                "ONLY=1",
            ),
        ],
        "failure" => vec![
            s(
                &["Process.spawn"],
                "procStatus (Process.command \"/definitely/not/a/program\")",
                "E",
            ),
            s(&["Process.resize"], "procResizeNoPty", "E"),
            s(&["Process.close"], "procReadAfterClose", "E"),
        ],
        _ => vec![],
    }
}

// --- Std.Ui.Canvas ---------------------------------------------------------
//
// `svg shapes` renders a 10 × 5 scene labelled "S" (`fixtures`). A check is a
// `String.contains` on the markup, so each one pins one shape's attributes.
fn canvas_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            bo(
                &["Canvas.toSvg", "Canvas.rect", "Canvas.fill"],
                "svg [ Canvas.rect { x = 1.0, y = 2.0, width = 3.0, height = 4.0 } [ Canvas.fill (Ui.rgb 255 0 0) ] ] == sceneRoot ++ \"<rect fill=\\\"rgba(255, 0, 0, 1)\\\" height=\\\"4\\\" width=\\\"3\\\" x=\\\"1\\\" y=\\\"2\\\"></rect></svg>\"",
                true,
            ),
            bo(
                &["Canvas.path", "Canvas.PathCommand"],
                "String.contains \"d=\\\"M 0 0 L 10 0 Q 1 2 3 4 C 1 2 3 4 5 6 A 5 5 0 0 1 20 20 Z\\\"\" (svg [ Canvas.path [ MoveTo 0.0 0.0, LineTo 10.0 0.0, QuadTo 1.0 2.0 3.0 4.0, CubicTo 1.0 2.0 3.0 4.0 5.0 6.0, ArcTo 5.0 5.0 0.0 False True 20.0 20.0, Close ] [] ])",
                true,
            ),
            bo(
                &["Canvas.group", "Canvas.translate", "Canvas.rotate", "Canvas.scale"],
                "String.contains \"transform=\\\"translate(1 2) rotate(45) scale(2 3)\\\"\" (svg [ Canvas.group [ Canvas.translate 1.0 2.0, Canvas.rotate 45.0, Canvas.scale 2.0 3.0 ] [] ])",
                true,
            ),
            bo(
                &["Canvas.line"],
                "String.contains \"<line stroke=\\\"currentColor\\\" x1=\\\"0\\\" x2=\\\"4\\\" y1=\\\"0\\\" y2=\\\"3\\\"></line>\" (svg [ Canvas.line { x = 0.0, y = 0.0 } { x = 4.0, y = 3.0 } [] ])",
                true,
            ),
            bo(
                &["Canvas.circle", "Canvas.noFill", "Canvas.stroke", "Canvas.strokeWidth", "Canvas.opacity"],
                "String.contains \"<circle cx=\\\"5\\\" cy=\\\"6\\\" fill=\\\"none\\\" opacity=\\\"0.5\\\" r=\\\"7\\\" stroke=\\\"rgba(0, 0, 255, 1)\\\" stroke-width=\\\"2.5\\\"></circle>\" (svg [ Canvas.circle { x = 5.0, y = 6.0, radius = 7.0 } [ Canvas.noFill, Canvas.stroke (Ui.rgb 0 0 255), Canvas.strokeWidth 2.5, Canvas.opacity 0.5 ] ])",
                true,
            ),
            bo(
                &["Canvas.text", "Canvas.fontSize", "Canvas.anchorMiddle"],
                "String.contains \"<text font-size=\\\"12\\\" text-anchor=\\\"middle\\\" x=\\\"5\\\" y=\\\"4\\\">hi</text>\" (svg [ Canvas.text { x = 5.0, y = 4.0 } \"hi\" [ Canvas.fontSize 12, Canvas.anchorMiddle ] ])",
                true,
            ),
            bo(
                &["Canvas.polyline", "Canvas.polygon", "Canvas.ellipse"],
                "String.contains \"<polyline fill=\\\"none\\\" points=\\\"0,0 1,2\\\" stroke=\\\"currentColor\\\"></polyline><polygon points=\\\"3,4 5,6 7,8\\\"></polygon><ellipse cx=\\\"1\\\" cy=\\\"2\\\" rx=\\\"3\\\" ry=\\\"4\\\"></ellipse>\" (svg [ Canvas.polyline [ { x = 0.0, y = 0.0 }, { x = 1.0, y = 2.0 } ] [], Canvas.polygon [ { x = 3.0, y = 4.0 }, { x = 5.0, y = 6.0 }, { x = 7.0, y = 8.0 } ] [], Canvas.ellipse { x = 1.0, y = 2.0, rx = 3.0, ry = 4.0 } [] ])",
                true,
            ),
            bo(
                &["Canvas.onPointerMove"],
                "sceneEvents (Canvas.toSvg sceneCfg [ Canvas.onPointerMove (\\p -> p.x) ] [])",
                true,
            ),
        ],
        "empty" => vec![bo(
            &["Canvas.toSvg"],
            "svg [] == sceneRoot ++ \"</svg>\"",
            true,
        )],
        "boundary" => vec![
            bo(
                &["Canvas.rect"],
                "String.contains \"height=\\\"0\\\" width=\\\"0\\\" x=\\\"-1.5\\\" y=\\\"-2\\\"\" (svg [ Canvas.rect { x = -1.5, y = -2.0, width = 0.0, height = 0.0 } [] ])",
                true,
            ),
            bo(
                &["Canvas.toSvg"],
                "String.contains \"aria-label=\\\"a &amp; b\\\"\" (Html.render (Canvas.toSvg { width = 1, height = 1, label = \"a & b\" } [] []))",
                true,
            ),
        ],
        "unicode" => vec![bo(
            &["Canvas.text", "Canvas.toSvg"],
            "String.contains \">日本</text>\" (Html.render (Canvas.toSvg { width = 1, height = 1, label = \"café\" } [] [ Canvas.text { x = 0.0, y = 0.0 } \"日本\" [] ])) && String.contains \"aria-label=\\\"café\\\"\" (Html.render (Canvas.toSvg { width = 1, height = 1, label = \"café\" } [] []))",
            true,
        )],
        _ => vec![],
    }
}

// --- Std.Ui.Terminal -------------------------------------------------------
//
// The pure surface: the element `Terminal.view` renders (the built-in
// "sky-terminal" island with the terminal's id and its label in the props)
// and a fresh terminal's state. The frames the widget draws come from the
// runtime's screen emulator (an effect, `Process.screen`) and are asserted by
// the Go tests `term_screen_test.go` / `island_terminal_test.go`.
fn terminal_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            bo(
                &["Terminal.view", "Terminal.init"],
                "String.contains \"data-sky-island=\\\"sky-terminal\\\"\" (termHtml \"shell\") && String.contains \"data-sky-island-id=\\\"shell\\\"\" (termHtml \"shell\")",
                true,
            ),
            s(
                &["Terminal.init", "Terminal.process", "Terminal.exitStatus"],
                "termFresh",
                "N/N",
            ),
        ],
        "empty" => vec![bo(
            &["Terminal.view"],
            "String.contains \"data-sky-island=\\\"sky-terminal\\\"\" (termHtml \"\")",
            true,
        )],
        "boundary" => vec![bo(
            &["Terminal.view"],
            "String.contains \"skyisland-resize\" (termHtml \"t\") && String.contains \"skyisland-input\" (termHtml \"t\") && String.contains \"skyisland-ready\" (termHtml \"t\")",
            true,
        )],
        "unicode" => vec![bo(
            &["Terminal.view"],
            "String.contains \"Terminal 日本\" (termHtml \"日本\")",
            true,
        )],
        "failure" => vec![s(
            &["Terminal.exitStatus"],
            "termFresh",
            "N/N",
        )],
        _ => vec![],
    }
}

fn watch_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(
                &[
                    "Watch.watch",
                    "Watch.defaultOptions",
                    "Watch.withDebounce",
                    "Watch.next",
                    "Watch.close",
                ],
                "watchFirst Watch.defaultOptions writeBurst",
                "C:f.txt",
            ),
            s(&["Watch.watch"], "watchRename", "R:a.txt>b.txt"),
            s(
                &["Watch.withIgnore"],
                "watchFirst (Watch.defaultOptions |> Watch.withIgnore [ \"*.swp\" ]) writeIgnored",
                "C:real.txt",
            ),
            s(
                &["Watch.withRecursive"],
                "watchFirst (Watch.defaultOptions |> Watch.withRecursive True) writeNested",
                "C:sub,C:deep.txt",
            ),
        ],
        "failure" => vec![
            s(&["Watch.watch"], "watchMissing", "E"),
            s(&["Watch.close", "Watch.next"], "watchAfterClose", "E"),
        ],
        _ => vec![],
    }
}

// --- Std.Sync --------------------------------------------------------------
//
// Shared state for concurrent Tasks. Each helper runs its Tasks with
// `Task.run` and renders the outcome as a String, `E` for any Err.
fn sync_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(
                &["Sync.newRef", "Sync.update", "Sync.get"],
                "syncCounter",
                "100",
            ),
            s(
                &["Sync.compareAndSwap", "Sync.newRef"],
                "syncCas",
                "F:1,T:9",
            ),
            s(
                &["Sync.newMutex", "Sync.withLock", "Sync.set"],
                "syncLocked",
                "50",
            ),
            s(
                &[
                    "Sync.newQueue",
                    "Sync.push",
                    "Sync.pop",
                    "Sync.close",
                    "Sync.size",
                ],
                "syncFifo",
                "3;1,2,3,-",
            ),
        ],
        "failure" => vec![
            s(&["Sync.popWithin"], "syncTimeout", "E"),
            s(&["Sync.push", "Sync.close"], "syncPushClosed", "E"),
            s(&["Sync.newQueue"], "syncZeroCapacity", "E"),
        ],
        _ => vec![],
    }
}

// --- Sky.Core.Task deadlines -----------------------------------------------
//
// `Task.timeout` and `Task.remaining`. Each helper runs its Task with
// `Task.run` and renders the outcome as a String: the value, or
// `<domain>/<code>` of the error's domain failure.
fn deadline_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(&["Task.timeout"], "deadlineInTime", "fast"),
            s(
                &["Task.remaining", "Task.timeout"],
                "deadlineRemainingInside",
                "T",
            ),
            s(&["Task.remaining"], "deadlineRemainingOutside", "N"),
        ],
        "failure" => vec![
            s(&["Task.timeout"], "deadlineMissed", "task/DeadlineExceeded"),
            s(&["Task.timeout"], "deadlineNested", "task/DeadlineExceeded"),
            s(&["Task.timeout"], "deadlineErrPassesThrough", "none/none"),
        ],
        _ => vec![],
    }
}

// --- Std.Breaker -----------------------------------------------------------
//
// Each helper builds a breaker, runs its calls with `Task.run` and renders
// the outcome as a String (`E` for an Err the helper does not expect).
fn breaker_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(
                &["Breaker.new", "Breaker.call", "Breaker.defaults"],
                "breakerRuns",
                "7",
            ),
            s(&["Breaker.name", "Breaker.new"], "breakerName", "payments"),
            s(&["Breaker.state", "Breaker.new"], "breakerFresh", "Closed"),
            s(
                &["Breaker.reset", "Breaker.state", "Breaker.call"],
                "breakerReset",
                "Open,Closed",
            ),
        ],
        "failure" => vec![
            s(
                &["Breaker.call", "Breaker.state"],
                "breakerOpens",
                "Closed,Open",
            ),
            s(
                &["Breaker.isOpenRefusal", "Breaker.call"],
                "breakerRefuses",
                "breaker/Open,T,not run",
            ),
            s(
                &["Breaker.callCounting", "Breaker.state"],
                "breakerNotCounted",
                "Closed",
            ),
            s(&["Breaker.new"], "breakerBadSettings", "E"),
        ],
        _ => vec![],
    }
}

// --- Std.Audit (#410) -------------------------------------------------------
fn audit_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(
                &["Audit.event", "Audit.withSource", "Audit.withRequestId"],
                "auditFields",
                "ada;invoice.void;invoice:42;203.0.113.9;r1;",
            ),
            s(&["Audit.withDetail"], "auditDetail", "reason=dup,reason=late"),
        ],
        "empty" => vec![s(&["Audit.event"], "auditEmpty", ";;;0")],
        "failure" => vec![
            bo(
                &["Audit.isBackpressure"],
                "Audit.isBackpressure (Error.fromDomain Error.Unavailable \"full\" (Error.failure \"audit\" \"Backpressure\"))",
                true,
            ),
            bo(
                &["Audit.isBackpressure"],
                "Audit.isBackpressure (Error.fromDomain Error.Unavailable \"down\" (Error.failure \"audit\" \"SinkFailed\"))",
                false,
            ),
            bo(
                &["Audit.isBackpressure"],
                "Audit.isBackpressure (Error.unavailable \"full\")",
                false,
            ),
        ],
        _ => vec![],
    }
}

// --- Std.Auth.Totp (#411) ---------------------------------------------------
//
// RFC 6238 Appendix B (8 digits, 30 s, the three seeds) and RFC 4226
// Appendix D (counter 0, 6 digits, the 20-byte seed).
fn totp_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            rs(
                &["Totp.code"],
                "Totp.code Totp.Sha1 8 30 (Secret.fromString \"12345678901234567890\") 1111111109",
                Some("07081804"),
            ),
            rs(
                &["Totp.code"],
                "Totp.code Totp.Sha256 8 30 (Secret.fromString \"12345678901234567890123456789012\") 1234567890",
                Some("91819424"),
            ),
            rs(
                &["Totp.code"],
                "Totp.code Totp.Sha512 8 30 (Secret.fromString \"1234567890123456789012345678901234567890123456789012345678901234\") 2000000000",
                Some("38618901"),
            ),
        ],
        "boundary" => vec![
            rs(
                &["Totp.code"],
                "Totp.code Totp.Sha1 6 30 (Secret.fromString \"12345678901234567890\") 0",
                Some("755224"),
            ),
            rs(
                &["Totp.code"],
                "Totp.code Totp.Sha1 8 30 (Secret.fromString \"12345678901234567890\") 59",
                Some("94287082"),
            ),
        ],
        "empty" => vec![rs(
            &["Totp.code"],
            "Totp.code Totp.Sha1 6 30 (Secret.fromString \"\") 59",
            None,
        )],
        "failure" => vec![
            rs(
                &["Totp.code"],
                "Totp.code Totp.Sha1 9 30 (Secret.fromString \"12345678901234567890\") 59",
                None,
            ),
            rs(
                &["Totp.code"],
                "Totp.code Totp.Sha1 6 0 (Secret.fromString \"12345678901234567890\") 59",
                None,
            ),
        ],
        _ => vec![],
    }
}

// --- Std.Auth.Passkey (#411) ------------------------------------------------
fn passkey_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(
                &["Passkey.relyingParty"],
                "passkeyRp",
                "app.example.com;Acme;https://app.example.com",
            ),
            s(
                &["Passkey.scriptUrl", "Passkey.islandName"],
                "Passkey.scriptUrl ++ \" \" ++ Passkey.islandName",
                "/_sky/passkey.js sky-passkey",
            ),
            rs(
                &["Passkey.answerDecoder"],
                "Decode.decodeString Passkey.answerDecoder \"{\\\"challenge\\\":\\\"c1\\\",\\\"ok\\\":true,\\\"response\\\":\\\"r\\\"}\" |> Result.map (\\a -> a.challenge ++ \",\" ++ a.response ++ \",\" ++ a.error) |> Result.mapError (\\_ -> Error.invalidInput \"x\")",
                Some("c1,r,"),
            ),
        ],
        "failure" => vec![rs(
            &["Passkey.answerDecoder"],
            "Decode.decodeString Passkey.answerDecoder \"{\\\"challenge\\\":\\\"c1\\\"}\" |> Result.map .challenge |> Result.mapError (\\_ -> Error.invalidInput \"x\")",
            None,
        )],
        _ => vec![],
    }
}

// --- Std.I18n ---------------------------------------------------------------
//
// A program with no [i18n] section: its default and only locale is en, and it
// carries the CLDR data of root and English. Plural rules are present for
// every language, so Arabic plural categories are assertable; Chinese
// formatting is the documented LocaleNotCompiled refusal.
fn i18n_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(
                &["I18n.locale", "I18n.tag"],
                "I18n.locale \"zh-hant-hk\" |> Result.map I18n.tag |> orE",
                "zh-Hant-HK",
            ),
            s(
                &["I18n.plural", "I18n.ordinal"],
                "i18nPlurals",
                "Zero,One,Two,Few,Many,Other;One,Two,Few,Other",
            ),
            s(
                &["Format.money", "Format.int", "Format.list"],
                "i18nFormats",
                "£1,234.50;-1,234,567;a, b, and c",
            ),
            s(
                &["I18n.overrides", "I18n.tWith", "I18n.int"],
                "i18nOverride",
                "1 item;2 items",
            ),
        ],
        "failure" => vec![
            s(
                &["I18n.locale"],
                "I18n.locale \"en--GB\" |> Result.map I18n.tag |> codeOf",
                "i18n/InvalidLocale",
            ),
            s(
                &["Format.int"],
                "Format.int (loc \"zh-Hans\") 1 |> codeOf",
                "i18n/LocaleNotCompiled",
            ),
            s(
                &["I18n.overrides"],
                "i18nBadOverride",
                "i18n/InvalidMessage",
            ),
            s(
                &["I18n.t"],
                "I18n.t (loc \"en\") \"no.such.key\" []",
                "⟦no.such.key⟧",
            ),
        ],
        _ => vec![],
    }
}

// --- Std.Ai.Local ---------------------------------------------------------
//
// `hf:<org>/<repo>/<file>#sha256=<hex>` and `file:<path>#sha256=<hex>` are the
// documented reference syntax (docs/ai/local.md), shared with the
// `SKY_AI_<SLOT>_MODEL` variable. An unpinned reference is refused before any
// fetch (`aiParseModelRef`), which is what the failure edge asserts.
fn ailocal_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(
                &["Local.reference", "Local.huggingFace"],
                "Local.reference (Local.huggingFace { repo = \"org/repo\", file = \"m.gguf\", sha256 = \"ab12\" })",
                "hf:org/repo/m.gguf#sha256=ab12",
            ),
            s(
                &["Local.reference", "Local.file"],
                "Local.reference (Local.file { path = \"/m/x.gguf\", sha256 = \"cd34\" })",
                "file:/m/x.gguf#sha256=cd34",
            ),
            s(
                &["Local.devModel", "Local.reference"],
                "String.right 64 (Local.reference Local.devModel)",
                "7671c0c304e6ce5a7fc577bcb12aba01e2c155cc2efd29b2213c95b18edaf6ed",
            ),
            s(
                &["Local.fromReference", "Local.reference"],
                "Local.reference (Local.fromReference \"file:/a#sha256=00\")",
                "file:/a#sha256=00",
            ),
            s(
                &[
                    "Local.model",
                    "Local.withContext",
                    "Local.withParallel",
                    "Local.withIdleUnload",
                    "Local.settings",
                ],
                "aiSpecShape",
                "4096,3,0,F",
            ),
            s(&["Local.withEmbeddings", "Local.settings"], "aiSpecEmbeddings", "T"),
        ],
        "failure" => vec![
            s(&["Local.fit", "Local.fromReference"], "aiUnpinnedFit", "E"),
            s(&["Local.fetch", "Local.fromReference"], "aiUnpinnedFetch", "E"),
        ],
        _ => vec![],
    }
}

// --- Std.Ai.Failure -------------------------------------------------------
//
// The table in docs/ai/local.md: each failure's code, ErrorKind and retry
// flag, and the round trip `fromError (toError f) == Just f` that every
// runtime failure also takes (the runtime builds the same `Domain` value).
fn aifailure_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(
                &["Failure.code", "Failure.toError", "Failure.fromError"],
                "Maybe.withDefault \"none\" (Maybe.map Failure.code (Failure.fromError (Failure.toError (Overloaded { retryAfterMs = Just 1500, status = Just 429 }))))",
                "Overloaded",
            ),
            bo(
                &["Failure.fromError", "Failure.toError"],
                "Failure.fromError (Failure.toError (ModelTooLarge { needBytes = 9, availableBytes = 4 })) == Just (ModelTooLarge { needBytes = 9, availableBytes = 4 })",
                true,
            ),
            bo(
                &["Failure.fromError", "Failure.toError"],
                "Failure.fromError (Failure.toError (BudgetExceeded { budget = Money.fromMinor Money.USD 4000, estimate = Money.fromMinor Money.USD 5250 })) == Just (BudgetExceeded { budget = Money.fromMinor Money.USD 4000, estimate = Money.fromMinor Money.USD 5250 })",
                true,
            ),
            s(
                &["Failure.kind"],
                "Error.kindLabel (Failure.kind (TimedOut { afterMs = Nothing }))",
                "Timeout",
            ),
            s(
                &["Failure.kind"],
                "Error.kindLabel (Failure.kind (BudgetExceeded { budget = Money.fromMinor Money.USD 1, estimate = Money.fromMinor Money.USD 2 }))",
                "PermissionDenied",
            ),
            s(
                &["Failure.kind"],
                "Error.kindLabel (Failure.kind (RemoteRejected { status = 403 }))",
                "PermissionDenied",
            ),
            bo(&["Failure.retryable"], "Failure.retryable (Unreachable { target = \"https://h:1\" })", true),
            bo(&["Failure.retryable"], "Failure.retryable (RemoteRejected { status = 502 })", true),
        ],
        "failure" => vec![
            // An engine crash is Unavailable and still not retryable: the
            // domain flag wins over the kind.
            bo(
                &["Failure.retryable", "Failure.toError"],
                "Failure.retryable (EngineCrashed { exitCode = Just 134, logTail = \"\" }) || Error.isRetryable (Failure.toError (EngineCrashed { exitCode = Just 134, logTail = \"\" }))",
                false,
            ),
            bo(
                &["Failure.fromError"],
                "Failure.fromError (Error.unavailable \"plain\") == Nothing",
                true,
            ),
            bo(
                &["Failure.fromError"],
                "Failure.fromError (Error.fromDomain Error.Conflict \"x\" (Error.failure \"db\" \"Deadlock\")) == Nothing",
                true,
            ),
            bo(
                &["Failure.fromError"],
                "Failure.fromError (Error.fromDomain Error.Unavailable \"x\" (Error.failure \"ai\" \"FromTheFuture\")) == Nothing",
                true,
            ),
        ],
        _ => vec![],
    }
}

// --- Std.Ai.Eval ----------------------------------------------------------
//
// One three-case suite (Exact "yes", Contains "y", Matches "^n") against a
// table provider: the good table passes all three, the bad one none. The
// comparison's McNemar p-value for three discordant pairs to none is
// 2 x 0.5^3 = 0.25 (reported x 1000).
fn aieval_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(
                &["Eval.suite", "Eval.run"],
                "aiEvalCounts aiEvalGood",
                "3/0/0",
            ),
            s(
                &[
                    "Eval.check",
                    "Eval.thresholds",
                    "Eval.withMinPassRate",
                    "Eval.passedSuite",
                ],
                "aiEvalGate",
                "corpus",
            ),
            s(&["Eval.compare"], "aiEvalCompare", "3,0,250"),
            s(&["Eval.toJunit"], "aiEvalJunit", "T"),
        ],
        "failure" => vec![
            s(&["Eval.check"], "aiEvalGateFail", "ai/F"),
            s(&["Eval.run"], "aiEvalCounts aiEvalPartial", "2/1/1"),
        ],
        _ => vec![],
    }
}

// --- Std.Ai.Store ---------------------------------------------------------
//
// The signature is the AWS documentation's "GET Object" example (bucket
// examplebucket, key test.txt, a Range header, 24 May 2013, us-east-1, the
// documented example keys); its value is the documented one.
fn aistore_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            bo(&["Store.signV4"], "aiStoreSignature == \"f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41\"", true),
            s(&["Store.fromUrl", "Store.location"], "aiStoreLocation", "gs://models/reg"),
        ],
        "failure" => vec![s(&["Store.fromUrl"], "aiStoreRefused", "ai/F")],
        _ => vec![],
    }
}

// --- Std.Ai.Dataset.Scrub --------------------------------------------------
//
// Each rule replaces what it names with its documented placeholder and leaves
// a look-alike that fails its check (Luhn, mod 97) alone; the report counts by
// rule name; a user pattern that does not compile is an error.
fn aiscrub_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(
                &["Scrub.scrubText", "Scrub.defaults"],
                "Tuple.first (Scrub.scrubText Scrub.defaults \"mail ada@example.com, card 4111 1111 1111 1111, iban GB82 WEST 1234 5698 7654 32\")",
                "mail [EMAIL], card [CARD], iban [IBAN]",
            ),
            i(
                &["Scrub.scrubText", "Scrub.total", "Scrub.phone"],
                "Scrub.total (Tuple.second (Scrub.scrubText [ Scrub.phone ] \"+44 20 7946 0958 or (415) 555-0132\"))",
                2,
            ),
            bo(&["Scrub.isCardNumber"], "Scrub.isCardNumber \"378282246310005\"", true),
            bo(&["Scrub.isIban"], "Scrub.isIban \"DE89 3704 0044 0532 0130 00\"", true),
            s(
                &["Scrub.scrubRows", "Scrub.forString", "Scrub.dropIf", "Scrub.email"],
                "aiScrubDrop",
                "[EMAIL];internal=1,email=1",
            ),
        ],
        "failure" => vec![
            s(
                &["Scrub.scrubText", "Scrub.cardNumber"],
                "Tuple.first (Scrub.scrubText [ Scrub.cardNumber ] \"order 4111 1111 1111 1112\")",
                "order 4111 1111 1111 1112",
            ),
            bo(&["Scrub.isIban"], "Scrub.isIban \"GB83WEST12345698765432\"", false),
            s(&["Scrub.pattern"], "aiScrubBadPattern", "InvalidInput"),
            i(
                &["Scrub.scrubText", "Scrub.total"],
                "Scrub.total (Tuple.second (Scrub.scrubText Scrub.defaults \"on 2024-01-01 at 12:30 pi is 3.14159265\"))",
                0,
            ),
        ],
        _ => vec![],
    }
}

// --- Std.Ai.Registry ------------------------------------------------------
fn airegistry_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![s(
            &["Registry.label", "Registry.servedName"],
            "aiRegistryNames",
            "support-lora@v3 support-lora-v3",
        )],
        _ => vec![],
    }
}

// --- Std.Ai.Dataset ---------------------------------------------------------
//
// Splits are a pure, documented function of seed and key; dedupe and take
// run in order; canonical JSONL sorts keys; a chat that breaks the limits is
// a typed DatasetInvalid.
fn aidataset_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(
                &["Dataset.splitOf", "Dataset.defaultSplit"],
                "aiSplitLetters Dataset.defaultSplit",
                "TTTTTXXTTTTXTTTTTTTT",
            ),
            s(
                &["Dataset.splitOf"],
                "aiSplitLetters { train = 1, eval = 1, test = 1, seed = 5 }",
                "EEXTXXTTXTETTTXXXTTX",
            ),
            i(
                &["Dataset.fromList", "Dataset.dedupeBy", "Dataset.upTo", "Dataset.countRows"],
                "Result.withDefault -1 (Task.run (Dataset.countRows (Dataset.fromList [ \"a\", \"b\", \"a\", \"c\", \"d\" ] |> Dataset.dedupeBy identity |> Dataset.upTo 3)))",
                3,
            ),
            s(
                &["Dataset.toJsonl", "Dataset.instructionCodec"],
                "String.trim (Result.withDefault \"E\" (Dataset.toJsonl Dataset.instructionCodec [ { prompt = \"p\", completion = \"c\" } ]))",
                "{\"completion\":\"c\",\"prompt\":\"p\"}",
            ),
            s(&["Dataset.inspect", "Dataset.limits"], "aiInspect", "T/2/0"),
        ],
        "failure" => vec![
            s(&["Dataset.validate", "Dataset.limits"], "aiValidateBad", "DatasetInvalid/InvalidInput"),
            s(&["Dataset.countRows", "Dataset.fromJsonLines"], "aiMissingFile", "DatasetInvalid"),
        ],
        _ => vec![],
    }
}

// --- Std.Ai.Pipeline -------------------------------------------------------
//
// A pipeline's members are its declared names; a suite on a `suiteWith`
// provider that answers "yes" for the default candidate passes and is
// recorded as `default`; an unknown task is the typed InvalidSetting and a
// verb without its argument is a usage error.
fn aipipeline_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(
                &[
                    "Pipeline.pipeline",
                    "Pipeline.withSuite",
                    "Pipeline.withTask",
                    "Pipeline.members",
                ],
                "aiPipeMembers",
                "corpus/corpus/noop",
            ),
            s(
                &[
                    "Pipeline.evaluate",
                    "Pipeline.suiteWith",
                    "Pipeline.evalRequest",
                ],
                "aiPipeVerdict",
                "passed/default",
            ),
        ],
        "failure" => vec![
            s(&["Pipeline.runTask"], "aiPipeUnknown", "InvalidSetting"),
            s(&["Pipeline.commandLineWith"], "aiPipeUsage", "U"),
        ],
        _ => vec![],
    }
}

// --- Std.Ai.Dataset.Synthetic -----------------------------------------------
//
// A plan is pure (call i has seed `seed + i`, the default call limit is three
// times the calls the target needs); a run against a table teacher keeps,
// drops and stops by the documented rules.
fn aisynthetic_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(
                &[
                    "Synthetic.plan",
                    "Synthetic.generator",
                    "Synthetic.withSeed",
                    "Synthetic.withTarget",
                    "Synthetic.withPerCall",
                ],
                "aiPlanSeeds",
                "9:10,11,12",
            ),
            s(
                &[
                    "Synthetic.run",
                    "Synthetic.withTeacher",
                    "Synthetic.withFilter",
                ],
                "aiSynthRun 4",
                "4/4/3/target",
            ),
            s(&["Synthetic.parseRows"], "aiParse", "1/0;0/1"),
        ],
        "failure" => vec![
            s(
                &["Synthetic.run", "Synthetic.withMaxCalls"],
                "aiSynthProse",
                "0/2/calls",
            ),
            s(&["Synthetic.run"], "aiSynthDown", "Unavailable"),
        ],
        _ => vec![],
    }
}

// --- Std.Ai.Train ---------------------------------------------------------
fn aitrain_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(&["Train.decodeEvent"], "aiTrainStep", "7/12"),
            s(
                &["Train.foldProgress", "Train.emptyProgress", "Train.statusText"],
                "aiTrainFold",
                "converting 4 1 2",
            ),
            s(
                &["Train.backendName"],
                "String.join \",\" (List.map Train.backendName [ Train.Mlx, Train.Unsloth, Train.Fake, Train.Vertex ])",
                "mlx,unsloth,fake,vertex",
            ),
            // `sky-` and the first 20 hex digits of SHA-256("x").
            s(&["Train.runKey"], "Train.runKey \"x\"", "sky-2d711642b726b0440162"),
        ],
        "failure" => vec![s(&["Train.decodeEvent"], "aiTrainRefused", "ToolchainFailed")],
        _ => vec![],
    }
}

// --- Std.Ai.Serve ---------------------------------------------------------
fn aiserve_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(&["Serve.vllmArgs", "Serve.withMaxAdapters"], "aiServeLora", "--enable-lora --max-loras 3"),
            s(
                &["Serve.baseIdOf", "Serve.tier", "Serve.devBase"],
                "Serve.baseIdOf (Serve.tier Serve.Vllm Serve.devBase)",
                "Qwen/Qwen2.5-0.5B-Instruct@7ae557604adf67be50417f59c2c2f167def9a775",
            ),
            s(
                &["Serve.serviceName", "Serve.cloudRun"],
                "Serve.serviceName (Serve.cloudRun { project = \"p\", region = \"us-central1\", service = \"t\" })",
                "projects/p/locations/us-central1/services/t",
            ),
        ],
        _ => vec![],
    }
}

// --- Std.Ai.Cloud.Google ----------------------------------------------------
fn aigooglecloud_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(
                &["Google.accelerator"],
                "aiGoogleAccelerators",
                "NVIDIA_L4 1,NVIDIA_L4 2, 0",
            ),
            s(&["Google.validLabel"], "aiGoogleLabels", "TFFF"),
        ],
        "failure" => vec![s(
            &["Google.refused"],
            "aiGoogleRefusals",
            "QuotaExceeded CapacityUnavailable RemoteRejected",
        )],
        _ => vec![],
    }
}

// --- Std.Ai.Device ---------------------------------------------------------
//
// The device decision: on the device when it holds the files, a download
// first when it does not, the server for an operator's ServerOnly, and a typed
// StorageDenied for DeviceOnly without room.
fn aidevice_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(
                &["Device.decide", "Device.backendText"],
                "aiDeviceWhere aiDeviceCaps",
                "device:webgpu",
            ),
            s(
                &["Device.decide"],
                "aiDeviceWhere { aiDeviceCaps | ready = [] }",
                "download:webgpu:420",
            ),
            s(
                &["Device.decodeOffer", "Device.placementText"],
                "aiDeviceOfferPlacement",
                "auto",
            ),
        ],
        "failure" => vec![s(&["Device.decide"], "aiDeviceRefusal", "StorageDenied")],
        _ => vec![],
    }
}

// --- Sky.Core.Secret -------------------------------------------------------
//
// The wrap/reveal boundary is a pure, deterministic value crossing:
// `reveal (fromString s) == s`. It is a real assertion end-to-end — it drives
// the `Secret_fromString` + `Secret_reveal` FFI kernels through codegen and
// proves the opaque wrapper is byte-transparent through the ONE greppable exit.
// A String LITERAL to `fromString` is a compile error (the no-committed-secret
// lint), so the corpus uses `unsafeFromString` — the lint-exempt test twin.
fn secret_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(
                &["Secret.reveal", "Secret.unsafeFromString"],
                "Secret.reveal (Secret.unsafeFromString \"hunter2\")",
                "hunter2",
            ),
            s(
                &["Secret.reveal", "Secret.unsafeFromString"],
                "Secret.reveal (Secret.unsafeFromString \"p@ss w0rd with spaces\")",
                "p@ss w0rd with spaces",
            ),
        ],
        // The empty secret still round-trips — the wrapper adds no framing, so
        // the revealed string is length-0 (asserted as an Int so the expectation
        // is non-empty, not the vacuous "" a raw reveal would produce).
        "empty" => vec![i(
            &["Secret.reveal", "Secret.unsafeFromString"],
            "String.length (Secret.reveal (Secret.unsafeFromString \"\"))",
            0,
        )],
        _ => vec![],
    }
}

// --- Sky.Core.Http.Origin --------------------------------------------------

fn origin_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(
                &["Origin.toString", "Origin.fromString"],
                "Origin.toString (Origin.fromString \"HTTPS://A.Example:443/\")",
                "https://a.example",
            ),
            s(
                &["Origin.fromString"],
                "(Http.atOrigin (Origin.fromString \"http://127.0.0.1:8095\") [ \"v1\", \"a/b c\" ]).url",
                "http://127.0.0.1:8095/v1/a%2Fb%20c",
            ),
        ],
        // The default port is dropped and a path-free origin with no segment
        // is the origin and "/".
        "empty" => vec![s(
            &["Origin.fromString"],
            "(Http.atOrigin (Origin.fromString \"https://a.example\") []).url",
            "https://a.example/",
        )],
        _ => vec![],
    }
}

// --- Sky.Core.Math ---------------------------------------------------------

fn math_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            i(&["Math.abs"], "Math.abs 5", 5),
            i(&["Math.min"], "Math.min 1 2", 1),
            i(&["Math.max"], "Math.max 1 2", 2),
            f(&["Math.sqrt"], "Math.sqrt 4.0", "2"),
            f(&["Math.pow"], "Math.pow 2.0 3.0", "8"),
            f(&["Math.hypot"], "Math.hypot 3.0 4.0", "5"),
            f(&["Math.cbrt"], "Math.cbrt 8.0", "2"),
            i(&["Math.floor"], "Math.floor 3.7", 3),
            i(&["Math.ceil"], "Math.ceil 3.2", 4),
            i(&["Math.trunc"], "Math.trunc 3.7", 3),
            i(&["Math.round"], "Math.round 3.4", 3),
            i(&["Math.log10"], "Math.floor (Math.log10 100.0)", 2),
            i(&["Math.log2"], "Math.round (Math.log2 8.0)", 3),
            i(&["Math.exp"], "Math.floor (Math.exp 1.0)", 2),
            i(&["Math.log"], "Math.round (Math.log Math.e)", 1),
            i(&["Math.pi"], "Math.floor Math.pi", 3),
            i(&["Math.e"], "Math.floor Math.e", 2),
            i(&["Math.phi"], "Math.floor Math.phi", 1),
            i(&["Math.sqrt2"], "Math.floor Math.sqrt2", 1),
            f(&["Math.mod"], "Math.mod 5.0 3.0", "2"),
            f(&["Math.remainder"], "Math.remainder 5.0 3.0", "-1"),
            i(&["Math.sin"], "Math.round (Math.sin 0.0)", 0),
            i(&["Math.cos"], "Math.round (Math.cos 0.0)", 1),
            i(&["Math.tan"], "Math.round (Math.tan 0.0)", 0),
            i(&["Math.atan2"], "Math.round (Math.atan2 0.0 1.0)", 0),
            i(&["Math.asin"], "Math.round (Math.asin 0.0)", 0),
            i(&["Math.acos"], "Math.round (Math.acos 1.0)", 0),
            i(&["Math.atan"], "Math.round (Math.atan 0.0)", 0),
            i(&["Math.sinh"], "Math.round (Math.sinh 0.0)", 0),
            i(&["Math.cosh"], "Math.round (Math.cosh 0.0)", 1),
            i(&["Math.tanh"], "Math.round (Math.tanh 0.0)", 0),
            i(&["Math.asinh"], "Math.round (Math.asinh 0.0)", 0),
            i(&["Math.acosh"], "Math.round (Math.acosh 1.0)", 0),
            i(&["Math.atanh"], "Math.round (Math.atanh 0.0)", 0),
            i(&["Math.exp2"], "Math.round (Math.exp2 3.0)", 8),
            bo(&["Math.isNaN"], "Math.isNaN 1.0", false),
            i(&["Math.wrapAdd"], "Math.wrapAdd 2 3", 5),
            i(&["Math.wrapSub"], "Math.wrapSub 2 3", -1),
            i(&["Math.wrapMul"], "Math.wrapMul -4 5", -20),
            i(&["Math.wrapNegate"], "Math.wrapNegate 7", -7),
        ],
        "boundary" => vec![
            // v0.33.0: Int arithmetic is checked, and the wrap* functions are
            // the explicit two's-complement wrap-around. Expectations are the
            // 64-bit two's-complement results, stated by the arithmetic.
            i(
                &["Math.wrapAdd"],
                "Math.wrapAdd 9223372036854775807 1",
                i64::MIN,
            ),
            i(
                &["Math.wrapSub"],
                "Math.wrapSub (-9223372036854775807 - 1) 1",
                i64::MAX,
            ),
            i(&["Math.wrapMul"], "Math.wrapMul 9223372036854775807 2", -2),
            i(
                &["Math.wrapMul"],
                "Math.wrapMul 1099511628211 -3750763034362895579",
                1099511628211_i64.wrapping_mul(-3750763034362895579),
            ),
            i(
                &["Math.wrapNegate"],
                "Math.wrapNegate (-9223372036854775807 - 1)",
                i64::MIN,
            ),
            // The checked operations just inside the range.
            i(&["Math.abs"], "Math.abs -9223372036854775807", i64::MAX),
            i(
                &["Math.floor"],
                "Math.floor -9223372036854775808.0",
                i64::MIN,
            ),
            i(&["Math.abs"], "Math.abs 0", 0),
            i(&["Math.abs"], "Math.abs -5", 5),
            // Rounding DIRECTION at the half and on negatives — Elm's `round`
            // is half away from zero, and floor/ceil/trunc must disagree on
            // negatives or one of them is wrong.
            i(&["Math.round"], "Math.round 2.5", 3),
            i(&["Math.round"], "Math.round -2.5", -3),
            i(&["Math.floor"], "Math.floor -3.2", -4),
            i(&["Math.ceil"], "Math.ceil -3.7", -3),
            i(&["Math.trunc"], "Math.trunc -3.7", -3),
            i(&["Math.floor"], "Math.floor 3.0", 3),
            i(&["Math.ceil"], "Math.ceil 3.0", 3),
            i(&["Math.min"], "Math.min -1 1", -1),
            i(&["Math.max"], "Math.max -1 1", 1),
            f(&["Math.sqrt"], "Math.sqrt 0.0", "0"),
            f(&["Math.pow"], "Math.pow 2.0 0.0", "1"),
        ],
        // `nan == nan` is False by IEEE 754, which is precisely why `isNaN`
        // exists — the module says so.
        "failure" => vec![
            bo(&["Math.isNaN", "Math.nan"], "Math.isNaN Math.nan", true),
            bo(&["Math.nan"], "Math.nan == Math.nan", false),
            bo(&["Math.inf"], "Math.inf > 0.0", true),
            bo(&["Math.isNaN", "Math.inf"], "Math.isNaN Math.inf", false),
        ],
        _ => vec![],
    }
}

// --- Sky.Core.Basics -------------------------------------------------------

fn basics_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            i(&["Basics.identity"], "identity 5", 5),
            i(&["Basics.always"], "always 1 2", 1),
            bo(&["Basics.not"], "not True", false),
            bo(&["Basics.not"], "not False", true),
            i(&["Basics.fst"], "fst ( 1, 2 )", 1),
            i(&["Basics.snd"], "snd ( 1, 2 )", 2),
            i(&["Basics.clamp"], "clamp 1 3 2", 2),
            s(&["Kernel.Basics.toString"], "toString 42", "42"),
            // `compare` and `negate` are kernel `Basics` members too, and until
            // now Family S asserted NEITHER — they were named in the ledger's
            // gap list as "asserted but uncountable", which was true of
            // `toString`/`modBy` and not of these two. Since v0.35.0 `compare`
            // is Sky source in `Sky.Core.Basics` and returns Elm's `Order`.
            s(&["Basics.compare"], "toString (compare 1 2)", "LT"),
            s(&["Basics.compare"], "toString (compare 2 2)", "EQ"),
            s(&["Basics.compare"], "toString (compare 3 2)", "GT"),
            i(&["Kernel.Basics.negate"], "negate 5", -5),
        ],
        "boundary" => vec![
            // `clamp lo hi x` — low arg first.
            i(&["Basics.clamp"], "clamp 1 3 5", 3),
            i(&["Basics.clamp"], "clamp 1 3 0", 1),
            i(&["Basics.clamp"], "clamp 1 3 1", 1),
            i(&["Basics.clamp"], "clamp 1 3 3", 3),
            // Elm's `modBy` is FLOORED and divisor-first: `modBy 3 -1 == 2`,
            // not `-1`. Truncated `%` would give `-1` and pass every positive
            // case above.
            i(&["Kernel.Basics.modBy"], "modBy 3 7", 1),
            i(&["Kernel.Basics.modBy"], "modBy 3 -1", 2),
            i(&["Kernel.Basics.modBy"], "modBy 3 0", 0),
            s(&["Kernel.Basics.toString"], "toString -7", "-7"),
            // `negate 0` must not render `-0`, and `compare` on the equal
            // boundary must be exactly 0 rather than merely "not less".
            i(&["Kernel.Basics.negate"], "negate 0", 0),
            i(&["Kernel.Basics.negate"], "negate -5", 5),
            s(&["Basics.compare"], "toString (compare -20 -1)", "LT"),
        ],
        _ => vec![],
    }
}

// --- Sky.Core.ToString -----------------------------------------------------

fn tostring_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(&["ToString.fromInt"], "ToString.fromInt 42", "42"),
            s(&["ToString.fromFloat"], "ToString.fromFloat 3.14", "3.14"),
            // The module deliberately gives capitalised `True`/`False`.
            s(&["ToString.fromBool"], "ToString.fromBool True", "True"),
            s(&["ToString.fromBool"], "ToString.fromBool False", "False"),
            // The Unix epoch is 00:00:00 UTC by definition of the epoch.
            s(&["ToString.fromTime"], "ToString.fromTime 0", "00:00:00"),
        ],
        "boundary" => vec![
            s(&["ToString.fromInt"], "ToString.fromInt 0", "0"),
            s(&["ToString.fromInt"], "ToString.fromInt -7", "-7"),
            // A whole float renders without a fractional part, and without
            // exponent form.
            s(&["ToString.fromFloat"], "ToString.fromFloat 1.0", "1"),
            s(&["ToString.fromFloat"], "ToString.fromFloat -0.5", "-0.5"),
            s(&["ToString.fromFloat"], "ToString.fromFloat 0.0", "0"),
        ],
        _ => vec![],
    }
}

// --- Sky.Core.Path ---------------------------------------------------------

fn path_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(&["Path.base"], "Path.base \"/a/b.txt\"", "b.txt"),
            s(&["Path.dir"], "Path.dir \"/a/b.txt\"", "/a"),
            // `ext` keeps the leading dot.
            s(&["Path.ext"], "Path.ext \"/a/b.txt\"", ".txt"),
            bo(&["Path.isAbsolute"], "Path.isAbsolute \"/a\"", true),
            bo(&["Path.isAbsolute"], "Path.isAbsolute \"a/b\"", false),
        ],
        "boundary" => vec![
            s(&["Path.base"], "Path.base \"/\"", "/"),
            s(&["Path.dir"], "Path.dir \"/\"", "/"),
            // A bare name has no directory: "." by the POSIX convention.
            s(&["Path.dir"], "Path.dir \"foo\"", "."),
            s(&["Path.ext"], "Path.ext \"noext\"", ""),
            s(&["Path.ext"], "Path.ext \"a.tar.gz\"", ".gz"),
            s(&["Path.base"], "Path.base \"a/b/\"", "b"),
        ],
        "empty" => vec![
            s(&["Path.base"], "Path.base \"\"", "."),
            s(&["Path.dir"], "Path.dir \"\"", "."),
            s(&["Path.ext"], "Path.ext \"\"", ""),
            bo(&["Path.isAbsolute"], "Path.isAbsolute \"\"", false),
        ],
        "unicode" => vec![
            s(&["Path.base"], "Path.base \"/a/世界.txt\"", "世界.txt"),
            s(&["Path.ext"], "Path.ext \"/a/файл.тхт\"", ".тхт"),
        ],
        _ => vec![],
    }
}

// --- Sky.Core.Error --------------------------------------------------------
//
// `Sky.Core.Error` is 100 % pure Sky, so its `.sky` source IS the
// specification. These assertions test that the compiler compiles that
// specification faithfully — the "compiles clean, behaves wrong" target.

fn error_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(
                &["Error.io", "Error.toString"],
                "Error.toString (Error.io \"boom\")",
                "IO: boom",
            ),
            s(
                &["Error.network", "Error.toString"],
                "Error.toString (Error.network \"down\")",
                "Network: down",
            ),
            // `kindLabel Ffi` is "FFI", not "Ffi" — an initialism the label
            // table uppercases and the constructor name does not.
            s(
                &["Error.ffi", "Error.toString"],
                "Error.toString (Error.ffi \"x\")",
                "FFI: x",
            ),
            s(
                &["Error.decode", "Error.toString"],
                "Error.toString (Error.decode \"d\")",
                "Decode: d",
            ),
            s(
                &["Error.invalidInput", "Error.toString"],
                "Error.toString (Error.invalidInput \"i\")",
                "InvalidInput: i",
            ),
            s(
                &["Error.conflict", "Error.toString"],
                "Error.toString (Error.conflict \"c\")",
                "Conflict: c",
            ),
            s(
                &["Error.unavailable", "Error.toString"],
                "Error.toString (Error.unavailable \"u\")",
                "Unavailable: u",
            ),
            s(
                &["Error.unexpected", "Error.toString"],
                "Error.toString (Error.unexpected \"e\")",
                "Unexpected: e",
            ),
            s(&["Error.kindLabel"], "Error.kindLabel Io", "IO"),
            s(&["Error.kindLabel"], "Error.kindLabel Ffi", "FFI"),
            s(&["Error.kindLabel"], "Error.kindLabel NotFound", "NotFound"),
            // `withMessage` replaces the message and KEEPS the kind.
            s(
                &["Error.withMessage"],
                "Error.toString (Error.withMessage \"new\" (Error.io \"old\"))",
                "IO: new",
            ),
            s(&["Error.mkInfo"], "(Error.mkInfo \"m\").message", "m"),
        ],
        // The three arity-0 error VALUES, which are values and not functions —
        // and whose default messages the module fixes.
        "boundary" => vec![
            s(
                &["Error.timeout"],
                "Error.toString Error.timeout",
                "Timeout: operation timed out",
            ),
            s(
                &["Error.notFound"],
                "Error.toString Error.notFound",
                "NotFound: not found",
            ),
            s(
                &["Error.permissionDenied"],
                "Error.toString Error.permissionDenied",
                "PermissionDenied: permission denied",
            ),
            // An EMPTY message still gets the `"<Kind>: "` prefix — the
            // separator is not conditional on there being something after it.
            //
            // The `++ "."` is load-bearing: the runner compares
            // `stdout.trim()`, so a case whose last item ends in a space can
            // never match its own expectation. Discovered by this battery's
            // first full run, which went red on `"IO: "` vs `"IO:"` — the
            // compiler was right and the assertion was unstateable. Anchoring
            // the trailing space with a visible character makes it stateable
            // wherever the item lands in the join order.
            s(
                &["Error.io"],
                "Error.toString (Error.io \"\") ++ \".\"",
                "IO: .",
            ),
        ],
        "failure" => vec![
            // The retryable partition, both sides. A transient kind that stops
            // being retryable silently disables every caller's retry loop.
            bo(
                &["Error.isRetryable"],
                "Error.isRetryable Error.timeout",
                true,
            ),
            bo(
                &["Error.isRetryable"],
                "Error.isRetryable (Error.network \"x\")",
                true,
            ),
            bo(
                &["Error.isRetryable"],
                "Error.isRetryable (Error.unavailable \"x\")",
                true,
            ),
            bo(
                &["Error.isRetryable"],
                "Error.isRetryable (Error.io \"x\")",
                false,
            ),
            bo(
                &["Error.isRetryable"],
                "Error.isRetryable Error.notFound",
                false,
            ),
            bo(
                &["Error.isRetryable"],
                "Error.isRetryable (Error.invalidInput \"x\")",
                false,
            ),
            // `withDetails` attaches details without disturbing the message.
            s(
                &["Error.withDetails"],
                "Error.toString (Error.withDetails (HttpStatus 404) (Error.network \"n\"))",
                "Network: n",
            ),
            // v0.28.0 domain failures (`Domain DomainFailure`). The domain's
            // retryable flag wins over the kind in both directions: a crashed
            // engine is `Unavailable` and must not be retried blindly, and a
            // deadlock is a `Conflict` that a retry resolves.
            bo(
                &["Error.isRetryable", "Error.fromDomain", "Error.failure"],
                "Error.isRetryable (Error.fromDomain Unavailable \"x\" (Error.failure \"ai\" \"EngineCrashed\"))",
                false,
            ),
            bo(
                &["Error.isRetryable", "Error.withRetryable"],
                "Error.isRetryable (Error.fromDomain Conflict \"x\" (Error.failure \"db\" \"Deadlock\" |> Error.withRetryable True))",
                true,
            ),
            s(
                &["Error.domain", "Error.fromDomain"],
                "Maybe.withDefault \"none\" (Error.domain (Error.fromDomain Conflict \"x\" (Error.failure \"db\" \"Deadlock\")))",
                "db",
            ),
            s(
                &["Error.domain"],
                "Maybe.withDefault \"none\" (Error.domain (Error.io \"x\"))",
                "none",
            ),
            i(
                &["Error.retryAfter", "Error.withRetryAfter"],
                "Maybe.withDefault -1 (Error.retryAfter (Error.fromDomain Unavailable \"x\" (Error.failure \"ai\" \"Overloaded\" |> Error.withRetryAfter 1500)))",
                1500,
            ),
            i(
                &["Error.retryAfter"],
                "Maybe.withDefault -1 (Error.retryAfter (Error.unavailable \"x\"))",
                -1,
            ),
            s(
                &["Error.failureOf", "Error.failureCode", "Error.failureDomain"],
                "Maybe.withDefault \"none\" (Maybe.map (\\f -> Error.failureDomain f ++ \"/\" ++ Error.failureCode f) (Error.failureOf (Error.fromDomain Conflict \"x\" (Error.failure \"db\" \"Deadlock\"))))",
                "db/Deadlock",
            ),
            s(
                &["Error.withAttr", "Error.failureAttr", "Error.failureAttrs"],
                "Maybe.withDefault \"none\" (Error.failureAttr \"a\" (Error.failure \"d\" \"c\" |> Error.withAttr \"a\" \"1\" |> Error.withAttr \"a\" \"2\")) ++ String.fromInt (List.length (Error.failureAttrs (Error.failure \"d\" \"c\" |> Error.withAttr \"a\" \"1\" |> Error.withAttr \"a\" \"2\")))",
                "21",
            ),
            bo(
                &["Error.failureRetryable", "Error.failureRetryAfter"],
                "not (Error.failureRetryable (Error.failure \"d\" \"c\")) && Error.failureRetryAfter (Error.failure \"d\" \"c\") == Nothing",
                true,
            ),
            // A domain failure leaves the human rendering unchanged.
            s(
                &["Error.toString", "Error.fromDomain"],
                "Error.toString (Error.fromDomain Conflict \"deadlock\" (Error.failure \"db\" \"Deadlock\"))",
                "Conflict: deadlock",
            ),
        ],
        "unicode" => vec![s(
            &["Error.toString"],
            "Error.toString (Error.io \"世界 failed\")",
            "IO: 世界 failed",
        )],
        _ => vec![],
    }
}

// --- Std.Decimal -----------------------------------------------------------

fn decimal_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(
                &["Decimal.fromInt", "Decimal.toString"],
                "Dec.toString (Dec.fromInt 5)",
                "5",
            ),
            s(
                &["Decimal.add"],
                "Dec.toString (Dec.add (Dec.fromInt 1) (Dec.fromInt 2))",
                "3",
            ),
            s(
                &["Decimal.sub"],
                "Dec.toString (Dec.sub (Dec.fromInt 3) (Dec.fromInt 1))",
                "2",
            ),
            s(
                &["Decimal.mul"],
                "Dec.toString (Dec.mul (Dec.fromInt 3) (Dec.fromInt 4))",
                "12",
            ),
            rs(
                &["Decimal.div"],
                "Result.map Dec.toString (Dec.div (Dec.fromInt 6) (Dec.fromInt 3))",
                Some("2"),
            ),
            s(
                &["Decimal.neg"],
                "Dec.toString (Dec.neg (Dec.fromInt 5))",
                "-5",
            ),
            s(
                &["Decimal.abs"],
                "Dec.toString (Dec.abs (Dec.fromInt -5))",
                "5",
            ),
            // `toStringFixed` KEEPS trailing zeros; `toString` drops them.
            s(
                &["Decimal.toStringFixed"],
                "Dec.toStringFixed 2 (Dec.fromInt 3)",
                "3.00",
            ),
            s(
                &["Decimal.fromMinor"],
                "Dec.toString (Dec.fromMinor 2 12345)",
                "123.45",
            ),
            i(
                &["Decimal.toMinor"],
                "Dec.toMinor 2 (Dec.fromMinor 2 314)",
                314,
            ),
            i(&["Decimal.toInt"], "Dec.toInt (Dec.fromMinor 2 350)", 3),
            s(
                &["Decimal.compare"],
                "toString (Dec.compare (Dec.fromInt 1) (Dec.fromInt 2))",
                "LT",
            ),
            s(
                &["Decimal.compare"],
                "toString (Dec.compare (Dec.fromInt 2) (Dec.fromInt 2))",
                "EQ",
            ),
            s(
                &["Decimal.compare"],
                "toString (Dec.compare (Dec.fromInt 3) (Dec.fromInt 2))",
                "GT",
            ),
            bo(
                &["Decimal.eq"],
                "Dec.eq (Dec.fromInt 2) (Dec.fromInt 2)",
                true,
            ),
            bo(
                &["Decimal.lt"],
                "Dec.lt (Dec.fromInt 1) (Dec.fromInt 2)",
                true,
            ),
            bo(
                &["Decimal.gt"],
                "Dec.gt (Dec.fromInt 3) (Dec.fromInt 2)",
                true,
            ),
            bo(
                &["Decimal.gte"],
                "Dec.gte (Dec.fromInt 2) (Dec.fromInt 2)",
                true,
            ),
            bo(
                &["Decimal.lte"],
                "Dec.lte (Dec.fromInt 2) (Dec.fromInt 2)",
                true,
            ),
            bo(
                &["Decimal.neq"],
                "Dec.neq (Dec.fromInt 1) (Dec.fromInt 2)",
                true,
            ),
            s(
                &["Decimal.min"],
                "Dec.toString (Dec.min (Dec.fromInt 1) (Dec.fromInt 2))",
                "1",
            ),
            s(
                &["Decimal.max"],
                "Dec.toString (Dec.max (Dec.fromInt 1) (Dec.fromInt 2))",
                "2",
            ),
            rs(
                &["Decimal.fromString"],
                "Result.map Dec.toString (Dec.fromString \"1.25\")",
                Some("1.25"),
            ),
            s(
                &["Decimal.sum"],
                "Dec.toString (Dec.sum [ Dec.fromInt 1, Dec.fromInt 2 ])",
                "3",
            ),
            s(
                &["Decimal.percentOf"],
                "Dec.toString (Dec.percentOf (Dec.fromInt 20) (Dec.fromInt 100))",
                "20",
            ),
            s(
                &["Decimal.addPercent"],
                "Dec.toString (Dec.addPercent (Dec.fromInt 10) (Dec.fromInt 100))",
                "110",
            ),
            s(
                &["Decimal.subPercent"],
                "Dec.toString (Dec.subPercent (Dec.fromInt 10) (Dec.fromInt 100))",
                "90",
            ),
            s(
                &["Decimal.fromFloat"],
                "Dec.toString (Dec.fromFloat 1.5)",
                "1.5",
            ),
            f(&["Decimal.toFloat"], "Dec.toFloat (Dec.fromInt 2)", "2"),
            s(&["Decimal.zero"], "Dec.toString Dec.zero", "0"),
            s(&["Decimal.one"], "Dec.toString Dec.one", "1"),
            s(
                &["Decimal.oneHundred"],
                "Dec.toString Dec.oneHundred",
                "100",
            ),
            s(
                &["Decimal.formatWith"],
                "Dec.formatWith \",\" \".\" 2 (Dec.fromMinor 2 123456789)",
                "1,234,567.89",
            ),
        ],
        // `sum []` is the additive identity.
        "empty" => vec![
            s(
                &["Decimal.sum"],
                "Dec.toString (Dec.sum emptyDecimals)",
                "0",
            ),
            bo(&["Decimal.isZero"], "Dec.isZero Dec.zero", true),
        ],
        // The two rounding modes MUST differ at the exact half. `round` is
        // banker's (half to EVEN); `roundHalfUp` is half away from zero. A
        // money system that gets this wrong loses a cent per transaction.
        "boundary" => vec![
            s(
                &["Decimal.round"],
                "Dec.toString (Dec.round 0 (Dec.fromMinor 1 25))",
                "2",
            ),
            s(
                &["Decimal.round"],
                "Dec.toString (Dec.round 0 (Dec.fromMinor 1 35))",
                "4",
            ),
            s(
                &["Decimal.roundHalfUp"],
                "Dec.toString (Dec.roundHalfUp 0 (Dec.fromMinor 1 25))",
                "3",
            ),
            s(
                &["Decimal.roundHalfUp"],
                "Dec.toString (Dec.roundHalfUp 0 (Dec.fromMinor 1 35))",
                "4",
            ),
            s(
                &["Decimal.truncate"],
                "Dec.toString (Dec.truncate 0 (Dec.fromMinor 1 19))",
                "1",
            ),
            s(
                &["Decimal.floor"],
                "Dec.toString (Dec.floor (Dec.fromMinor 1 19))",
                "1",
            ),
            s(
                &["Decimal.ceil"],
                "Dec.toString (Dec.ceil (Dec.fromMinor 1 11))",
                "2",
            ),
            s(
                &["Decimal.floor"],
                "Dec.toString (Dec.floor (Dec.fromMinor 1 -19))",
                "-2",
            ),
            s(
                &["Decimal.ceil"],
                "Dec.toString (Dec.ceil (Dec.fromMinor 1 -19))",
                "-1",
            ),
            // Scale-insensitive equality: 2.50 == 2.5.
            bo(
                &["Decimal.eq"],
                "Dec.eq (Dec.fromMinor 2 250) (Dec.fromMinor 1 25)",
                true,
            ),
            bo(&["Decimal.isPositive"], "Dec.isPositive Dec.zero", false),
            bo(&["Decimal.isNegative"], "Dec.isNegative Dec.zero", false),
            bo(
                &["Decimal.isNegative"],
                "Dec.isNegative (Dec.fromInt -1)",
                true,
            ),
        ],
        "failure" => vec![
            rs(
                &["Decimal.fromString"],
                "Result.map Dec.toString (Dec.fromString \"abc\")",
                None,
            ),
            rs(
                &["Decimal.fromString"],
                "Result.map Dec.toString (Dec.fromString \"\")",
                None,
            ),
            // Division by zero is an Err, never a panic and never an infinity.
            rs(
                &["Decimal.div"],
                "Result.map Dec.toString (Dec.div Dec.one Dec.zero)",
                None,
            ),
            rs(
                &["Decimal.mod"],
                "Result.map Dec.toString (Dec.mod Dec.one Dec.zero)",
                None,
            ),
        ],
        _ => vec![],
    }
}

// --- Std.Money -------------------------------------------------------------

fn money_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(&["Money.format", "Money.fromMinor"], "Money.format (Money.fromMinor USD 1234)", "$12.34"),
            s(&["Money.formatWithCode"], "Money.formatWithCode (Money.fromMinor USD 1234)", "12.34 USD"),
            s(&["Money.format"], "Money.format (Money.fromMajor USD 5)", "$5.00"),
            i(&["Money.toMinor"], "Money.toMinor (Money.fromMinor USD 1234)", 1234),
            rs(&["Money.add"], "Result.map Money.format (Money.add (Money.fromMinor USD 100) (Money.fromMinor USD 250))", Some("$3.50")),
            rs(&["Money.sub"], "Result.map Money.format (Money.sub (Money.fromMinor USD 500) (Money.fromMinor USD 250))", Some("$2.50")),
            s(&["Money.neg"], "Money.format (Money.neg (Money.fromMinor USD 100))", "-$1.00"),
            s(&["Money.abs"], "Money.format (Money.abs (Money.fromMinor USD -100))", "$1.00"),
            s(&["Money.currencyCode"], "Money.currencyCode USD", "USD"),
            s(&["Money.symbol"], "Money.symbol USD", "$"),
            i(&["Money.minorUnits"], "Money.minorUnits USD", 2),
            bo(&["Money.eq"], "Money.eq (Money.fromMinor USD 100) (Money.fromMinor USD 100)", true),
            bo(&["Money.lt"], "Money.lt (Money.fromMinor USD 100) (Money.fromMinor USD 200) == Ok True", true),
            bo(&["Money.isPositive"], "Money.isPositive (Money.fromMinor USD 1)", true),
            bo(&["Money.currencyFromCode"], "Money.currencyFromCode \"usd\" == Just USD", true),
            s(&["Money.currencyFromCode"], "Maybe.withDefault \"none\" (Maybe.map Money.currencyCode (Money.currencyFromCode \"eur\"))", "EUR"),
            s(&["Money.zero"], "Money.format (Money.zero USD)", "$0.00"),
            rs(&["Money.sum"], "Result.map Money.format (Money.sum USD [ Money.fromMinor USD 100, Money.fromMinor USD 200 ])", Some("$3.00")),
            // Allocation must be LOSSLESS: the residue lands at the front and
            // the parts sum back to the whole.
            ls(
                &["Money.allocate"],
                "List.map Money.format (Money.allocate 3 (Money.fromMinor USD 10000))",
                "$33.34,$33.33,$33.33",
            ),
            i(
                &["Money.allocate"],
                "List.foldl (\\m acc -> Money.toMinor m + acc) 0 (Money.allocate 3 (Money.fromMinor USD 10000))",
                10000,
            ),
            s(&["Money.fromMajor"], "Money.format (Money.fromMajor USD 7)", "$7.00"),
            s(&["Money.currency"], "Money.currencyCode (Money.currency (Money.fromMinor EUR 1))", "EUR"),
            s(&["Money.amount"], "Dec.toString (Money.amount (Money.fromMinor USD 250))", "2.5"),
            s(&["Money.zero"], "Money.format (Money.zero (Money.currency (Money.fromMinor EUR 500)))", "€0.00"),
            s(&["Money.mul"], "Money.format (Money.mul (Dec.fromInt 3) (Money.fromMinor USD 100))", "$3.00"),
            s(&["Money.percentOf"], "Money.format (Money.percentOf (Dec.fromInt 20) (Money.fromMinor USD 10000))", "$20.00"),
            s(&["Money.addPercent"], "Money.format (Money.addPercent (Dec.fromInt 10) (Money.fromMinor USD 10000))", "$110.00"),
            s(&["Money.subPercent"], "Money.format (Money.subPercent (Dec.fromInt 10) (Money.fromMinor USD 10000))", "$90.00"),
            s(&["Money.currencyName"], "Money.currencyName (CurrencyRaw \"ZZZ\")", "ZZZ"),
            s(&["Money.compare"], "toString (Result.withDefault GT (Money.compare (Money.fromMinor USD 100) (Money.fromMinor USD 200)))", "LT"),
            s(&["Money.compare"], "toString (Result.withDefault GT (Money.compare (Money.fromMinor USD 200) (Money.fromMinor USD 200)))", "EQ"),
            bo(&["Money.neq"], "Money.neq (Money.fromMinor USD 100) (Money.fromMinor USD 200)", true),
            bo(&["Money.gt"], "Money.gt (Money.fromMinor USD 200) (Money.fromMinor USD 100) == Ok True", true),
            bo(&["Money.gte"], "Money.gte (Money.fromMinor USD 200) (Money.fromMinor USD 200) == Ok True", true),
            bo(&["Money.lte"], "Money.lte (Money.fromMinor USD 200) (Money.fromMinor USD 200) == Ok True", true),
            bo(&["Money.isNegative"], "Money.isNegative (Money.fromMinor USD -1)", true),
            // Exchange rates are an explicit `Rates` value (v0.29.2): the
            // inverse of a given rate is read from the same table, and a
            // pair with no rate is an Err.
            bo(&["Money.rate", "Money.rates"], "Maybe.map Dec.toString (Money.rate USD USD (Money.rates [])) == Just \"1\"", true),
            bo(
                &["Money.rate", "Money.rates"],
                "Maybe.map Dec.toString (Money.rate EUR USD (Money.rates [ ( USD, EUR, Dec.fromInt 2 ) ])) == Just \"0.5\"",
                true,
            ),
            rs(
                &["Money.convert", "Money.rates"],
                "Result.map Money.format (Money.convert (Money.rates [ ( USD, EUR, Dec.fromInt 2 ) ]) EUR (Money.fromMinor USD 100))",
                Some("€2.00"),
            ),
            rs(
                &["Money.convert"],
                "Result.map Money.format (Money.convert (Money.rates []) EUR (Money.fromMinor USD 100))",
                None,
            ),
        ],
        // Zero-decimal and three-decimal currencies. A hard-coded 2 breaks both.
        "boundary" => vec![
            i(&["Money.minorUnits"], "Money.minorUnits JPY", 0),
            i(&["Money.minorUnits"], "Money.minorUnits BHD", 3),
            i(&["Money.minorUnits"], "Money.minorUnits BTC", 8),
            s(&["Money.format"], "Money.format (Money.fromMinor JPY 1234)", "¥1234"),
            s(&["Money.formatWithCode"], "Money.formatWithCode (Money.fromMinor JPY 1234)", "1234 JPY"),
            s(&["Money.format"], "Money.format (Money.zero JPY)", "¥0"),
            // Allocation of an amount that does not divide evenly, and of a
            // negative total.
            i(
                &["Money.allocate"],
                "List.foldl (\\m acc -> Money.toMinor m + acc) 0 (Money.allocate 7 (Money.fromMinor USD 100))",
                100,
            ),
            i(
                &["Money.allocate"],
                "List.foldl (\\m acc -> Money.toMinor m + acc) 0 (Money.allocate 3 (Money.fromMinor USD -100))",
                -100,
            ),
            ln(&["Money.allocate"], "Money.allocate 1 (Money.fromMinor USD 100)", 1),
            bo(&["Money.isZero"], "Money.isZero (Money.zero USD)", true),
            bo(&["Money.isPositive"], "Money.isPositive (Money.zero USD)", false),
        ],
        "empty" => vec![
            rs(&["Money.sum"], "Result.map Money.format (Money.sum USD emptyMoneys)", Some("$0.00")),
        ],
        "failure" => vec![
            rs(&["Money.fromString"], "Result.map Money.format (Money.fromString USD \"abc\")", None),
            bo(&["Money.currencyFromCode"], "Money.currencyFromCode \"ZZZ\" == Just (CurrencyRaw \"ZZZ\")", true),
            bo(&["Money.currencyFromCode"], "Money.currencyFromCode \" ZZ\" == Nothing", true),
            // An unknown code still formats rather than crashing, and its
            // symbol falls back to the code.
            s(&["Money.symbol"], "Money.symbol (CurrencyRaw \"ZZZ\")", "ZZZ"),
            i(&["Money.minorUnits"], "Money.minorUnits (CurrencyRaw \"ZZZ\")", 2),
            // Two currencies have no sum and no order. `Money.add` used to
            // return the left operand in silence; since v0.29.2 every
            // combining operation is a Result, an Err for two currencies.
            rs(
                &["Money.add"],
                "Result.map Money.format (Money.add (Money.fromMinor USD 100) (Money.fromMinor EUR 100))",
                None,
            ),
            rs(
                &["Money.sum"],
                "Result.map Money.format (Money.sum USD [ Money.fromMinor EUR 100 ])",
                None,
            ),
            bo(&["Money.lt"], "Money.lt (Money.fromMinor USD 100) (Money.fromMinor EUR 200) == Ok True", false),
            bo(
                &["Money.eq"],
                "Money.eq (Money.fromMinor USD 100) (Money.fromMinor EUR 100)",
                false,
            ),
        ],
        _ => vec![],
    }
}

// --- Std.Csv ---------------------------------------------------------------
//
// Newlines are rendered as `;` so the whole battery stays one comparable line.

fn csv_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(
                &["Csv.encode"],
                "String.replace \"\\n\" \";\" (Csv.encode { header = [ \"a\", \"b\" ], rows = [ [ \"1\", \"2\" ] ] })",
                "a,b;1,2;",
            ),
            ln(
                &["Csv.parse"],
                "Result.withDefault [] (Result.map .header (Csv.parse \"a,b\\n1,2\"))",
                2,
            ),
            ln(
                &["Csv.parse"],
                "Result.withDefault [] (Result.map .rows (Csv.parse \"a,b\\n1,2\"))",
                1,
            ),
            s(&["Csv.defaultCsv"], "Csv.encode Csv.defaultCsv", ""),
            ls(
                &["Csv.withHeader"],
                "(Csv.withHeader [ \"x\" ] Csv.defaultCsv).header",
                "x",
            ),
            ln(
                &["Csv.withRows"],
                "(Csv.withRows [ [ \"1\" ] ] Csv.defaultCsv).rows",
                1,
            ),
            s(
                &["Csv.encodeWithDelimiter"],
                "String.replace \"\\n\" \";\" (Csv.encodeWithDelimiter \";\" { header = [ \"a\", \"b\" ], rows = [] })",
                "a;b;",
            ),
            ln(
                &["Csv.parseWithDelimiter"],
                "Result.withDefault [] (Result.map .header (Csv.parseWithDelimiter \"\\t\" \"a\\tb\"))",
                2,
            ),
        ],
        // An empty document parses to an empty document, and encodes back to
        // the empty string — not to a stray newline.
        "empty" => vec![
            ln(&["Csv.parse"], "Result.withDefault [ \"x\" ] (Result.map .header (Csv.parse \"\"))", 0),
            ln(&["Csv.parse"], "Result.withDefault [ [ \"x\" ] ] (Result.map .rows (Csv.parse \"\"))", 0),
            s(&["Csv.encode"], "Csv.encode { header = [], rows = [] }", ""),
        ],
        // RFC 4180 quoting: a cell containing the delimiter, a quote, or a
        // newline must come back out intact.
        "boundary" => vec![
            s(
                &["Csv.encode"],
                "String.replace \"\\n\" \";\" (Csv.encode { header = [], rows = [ [ \"a,b\" ] ] })",
                "\"a,b\";",
            ),
            s(
                &["Csv.encode"],
                "String.replace \"\\n\" \";\" (Csv.encode { header = [], rows = [ [ \"say \\\"hi\\\"\" ] ] })",
                "\"say \"\"hi\"\"\";",
            ),
            // Round-trip through parse: a quoted cell holding the delimiter is
            // ONE cell, not two.
            ln(
                &["Csv.parse", "Csv.encode"],
                "Result.withDefault [] (Result.map .header (Csv.parse (Csv.encode { header = [ \"a,b\" ], rows = [] })))",
                1,
            ),
            // Header-only input: no rows.
            ln(&["Csv.parse"], "Result.withDefault [ [ \"x\" ] ] (Result.map .rows (Csv.parse \"a,b\"))", 0),
            // An empty cell survives.
            ln(&["Csv.parse"], "Result.withDefault [] (Result.map .header (Csv.parse \"a,,b\"))", 3),
        ],
        "unicode" => vec![
            ls(
                &["Csv.parse"],
                "Result.withDefault [] (Result.map .header (Csv.parse \"世界,é\"))",
                "世界,é",
            ),
            s(
                &["Csv.encode"],
                "String.replace \"\\n\" \";\" (Csv.encode { header = [ \"世\" ], rows = [] })",
                "世;",
            ),
        ],
        "failure" => vec![
            // A bare quote inside an unquoted field is malformed.
            rs(
                &["Csv.parse"],
                "Result.map (\\c -> String.join \",\" c.header) (Csv.parse \"a,\\\"b\\\"c\")",
                None,
            ),
        ],
        _ => vec![],
    }
}

// --- Sky.Core.Regex --------------------------------------------------------

fn regex_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            bo(&["Regex.contains", "Regex.fromString"], "Regex.contains (Regex.fromString \"^a\" |> Result.withDefault Regex.never) \"abc\"", true),
            bo(&["Regex.match"], "Regex.match (Regex.fromString \"c$\" |> Result.withDefault Regex.never) \"abc\"", true),
            ms(&["Regex.find"], "Regex.find (Regex.fromString \"b+\" |> Result.withDefault Regex.never) \"abbbc\"", Some("bbb")),
            ln(&["Regex.findAll"], "Regex.findAll (Regex.fromString \"a\" |> Result.withDefault Regex.never) \"aba\"", 2),
            ls(
                &["Regex.findAll"],
                "Regex.findAll (Regex.fromString \"[0-9]+\" |> Result.withDefault Regex.never) \"a1b22c\"",
                "1,22",
            ),
            s(
                &["Regex.replace"],
                "Regex.replace (Regex.fromString \"a\" |> Result.withDefault Regex.never) \"X\" \"aba\"",
                "XbX",
            ),
            // `$1` group expansion in the replacement.
            s(
                &["Regex.replace"],
                "Regex.replace (Regex.fromString \"(a)(b)\" |> Result.withDefault Regex.never) \"$2$1\" \"ab\"",
                "ba",
            ),
            ls(&["Regex.split"], "Regex.split (Regex.fromString \",\" |> Result.withDefault Regex.never) \"a,b,c\"", "a,b,c"),
            ln(&["Regex.split"], "Regex.split (Regex.fromString \"[,;]\" |> Result.withDefault Regex.never) \"a,b;c\"", 3),
            // `find` returns the WHOLE match span, never a capture group.
            ms(
                &["Regex.find"],
                "Regex.find (Regex.fromString \"(foo)(bar)\" |> Result.withDefault Regex.never) \"xxfoobaryy\"",
                Some("foobar"),
            ),
        ],
        "empty" => vec![
            ln(&["Regex.findAll"], "Regex.findAll (Regex.fromString \"a\" |> Result.withDefault Regex.never) \"\"", 0),
            ms(&["Regex.find"], "Regex.find (Regex.fromString \"a\" |> Result.withDefault Regex.never) \"\"", None),
            bo(&["Regex.contains"], "Regex.contains (Regex.fromString \"a\" |> Result.withDefault Regex.never) \"\"", false),
            // Splitting an empty string yields one empty piece.
            ln(&["Regex.split"], "Regex.split (Regex.fromString \",\" |> Result.withDefault Regex.never) \"\"", 1),
            s(&["Regex.replace"], "Regex.replace (Regex.fromString \"a\" |> Result.withDefault Regex.never) \"X\" \"\"", ""),
        ],
        "boundary" => vec![
            // A match at the very start / end produces an empty leading /
            // trailing element.
            ln(&["Regex.split"], "Regex.split (Regex.fromString \",\" |> Result.withDefault Regex.never) \",a\"", 2),
            ln(&["Regex.split"], "Regex.split (Regex.fromString \",\" |> Result.withDefault Regex.never) \"a,\"", 2),
            // No match leaves the subject whole.
            ln(&["Regex.split"], "Regex.split (Regex.fromString \"z\" |> Result.withDefault Regex.never) \"abc\"", 1),
            s(
                &["Regex.replace"],
                "Regex.replace (Regex.fromString \"z\" |> Result.withDefault Regex.never) \"X\" \"abc\"",
                "abc",
            ),
            ls(&["Regex.findAll"], "Regex.findAll (Regex.fromString \"a*\" |> Result.withDefault Regex.never) \"b\"", ","),
        ],
        "unicode" => vec![
            bo(&["Regex.contains"], "Regex.contains (Regex.fromString \"世\" |> Result.withDefault Regex.never) \"世界\"", true),
            ms(
                &["Regex.find"],
                "Regex.find (Regex.fromString \"[世界]+\" |> Result.withDefault Regex.never) \"a世界b\"",
                Some("世界"),
            ),
            s(
                &["Regex.replace"],
                "Regex.replace (Regex.fromString \"世\" |> Result.withDefault Regex.never) \"X\" \"世界\"",
                "X界",
            ),
        ],
        "failure" => vec![
            bo(&["Regex.contains"], "Regex.contains (Regex.fromString \"z\" |> Result.withDefault Regex.never) \"abc\"", false),
            ms(&["Regex.find"], "Regex.find (Regex.fromString \"z\" |> Result.withDefault Regex.never) \"abc\"", None),
            ln(&["Regex.findAll"], "Regex.findAll (Regex.fromString \"z\" |> Result.withDefault Regex.never) \"abc\"", 0),
            // v0.29.0: a pattern that does not compile is an `Err` (built at
            // run time here, so the compile-time check `[E2014]` does not see
            // it), and `Regex.never` matches nothing.
            rs(
                &["Regex.fromString"],
                "Result.map (\\_ -> \"ok\") (Regex.fromString (String.fromList [ '(' ]))",
                None,
            ),
            bo(&["Regex.never"], "Regex.contains Regex.never \"abc\"", false),
        ],
        _ => vec![],
    }
}

// --- Sky.Core.Json.Encode / .Decode ----------------------------------------

fn json_battery(edge: &str) -> Vec<Check> {
    match edge {
        "nominal" => vec![
            s(&["JsonEncode.int", "JsonEncode.encode"], "Encode.encode 0 (Encode.int 1)", "1"),
            s(&["JsonEncode.string"], "Encode.encode 0 (Encode.string \"a\")", "\"a\""),
            s(&["JsonEncode.bool"], "Encode.encode 0 (Encode.bool True)", "true"),
            s(&["JsonEncode.null"], "Encode.encode 0 Encode.null", "null"),
            s(
                &["JsonEncode.list"],
                "Encode.encode 0 (Encode.list Encode.int [ 1, 2 ])",
                "[1,2]",
            ),
            // Object key order is INSERTION order, not alphabetical.
            s(
                &["JsonEncode.object"],
                "Encode.encode 0 (Encode.object [ ( \"b\", Encode.int 2 ), ( \"a\", Encode.int 1 ) ])",
                "{\"b\":2,\"a\":1}",
            ),
            ri(&["JsonDecode.int", "JsonDecode.decodeString"], "Decode.decodeString Decode.int \"42\"", Some(42)),
            rs(&["JsonDecode.string"], "Decode.decodeString Decode.string \"\\\"hi\\\"\"", Some("hi")),
            ri(
                &["JsonDecode.field"],
                "Decode.decodeString (Decode.field \"a\" Decode.int) \"{\\\"a\\\":1}\"",
                Some(1),
            ),
            ri(
                &["JsonDecode.at"],
                "Decode.decodeString (Decode.at [ \"a\", \"b\" ] Decode.int) \"{\\\"a\\\":{\\\"b\\\":2}}\"",
                Some(2),
            ),
            ri(
                &["JsonDecode.index"],
                "Decode.decodeString (Decode.index 1 Decode.int) \"[7,8]\"",
                Some(8),
            ),
            ri(&["JsonDecode.map"], "Decode.decodeString (Decode.map (\\x -> x + 1) Decode.int) \"1\"", Some(2)),
            ri(&["JsonDecode.succeed"], "Decode.decodeString (Decode.succeed 9) \"null\"", Some(9)),
            ri(
                &["JsonDecode.andThen"],
                "Decode.decodeString (Decode.andThen (\\x -> Decode.succeed (x * 2)) Decode.int) \"3\"",
                Some(6),
            ),
            ri(
                &["JsonDecode.oneOf"],
                "Decode.decodeString (Decode.oneOf [ Decode.int, Decode.succeed 0 ]) \"\\\"x\\\"\"",
                Some(0),
            ),
            ri(
                &["JsonDecode.map2"],
                "Decode.decodeString (Decode.map2 (\\a b -> a + b) (Decode.field \"a\" Decode.int) (Decode.field \"b\" Decode.int)) \"{\\\"a\\\":1,\\\"b\\\":2}\"",
                Some(3),
            ),
            ln(
                &["JsonDecode.list"],
                "Result.withDefault [] (Decode.decodeString (Decode.list Decode.int) \"[1,2,3]\")",
                3,
            ),
            bo(&["JsonDecode.bool"], "Result.withDefault False (Decode.decodeString Decode.bool \"true\")", true),
            f(&["JsonDecode.float"], "Result.withDefault 0.0 (Decode.decodeString Decode.float \"1.5\")", "1.5"),
            ri(
                &["JsonDecode.map3"],
                "Decode.decodeString (Decode.map3 (\\a b c -> a + b + c) (Decode.index 0 Decode.int) (Decode.index 1 Decode.int) (Decode.index 2 Decode.int)) \"[1,2,3]\"",
                Some(6),
            ),
            ri(
                &["JsonDecode.map4"],
                "Decode.decodeString (Decode.map4 (\\a b c d -> a + b + c + d) (Decode.index 0 Decode.int) (Decode.index 1 Decode.int) (Decode.index 2 Decode.int) (Decode.index 3 Decode.int)) \"[1,2,3,4]\"",
                Some(10),
            ),
        ],
        // The empty object and the empty list must be `{}` / `[]`, NOT `null`.
        // A nil-slice regression produces `null` and every non-empty case still
        // passes.
        "empty" => vec![
            s(&["JsonEncode.object"], "Encode.encode 0 (Encode.object [])", "{}"),
            s(&["JsonEncode.list"], "Encode.encode 0 (Encode.list Encode.int emptyInts)", "[]"),
            s(&["JsonEncode.string"], "Encode.encode 0 (Encode.string \"\")", "\"\""),
            ln(
                &["JsonDecode.list"],
                "Result.withDefault [ 9 ] (Decode.decodeString (Decode.list Decode.int) \"[]\")",
                0,
            ),
        ],
        "boundary" => vec![
            // `indent = 0` is compact — no spaces, no newlines.
            s(
                &["JsonEncode.encode"],
                "Encode.encode 0 (Encode.object [ ( \"a\", Encode.list Encode.int [ 1 ] ) ])",
                "{\"a\":[1]}",
            ),
            // An indent > 0 must actually indent.
            bo(
                &["JsonEncode.encode"],
                "String.contains \"\\n\" (Encode.encode 2 (Encode.object [ ( \"a\", Encode.int 1 ) ]))",
                true,
            ),
            s(&["JsonEncode.int"], "Encode.encode 0 (Encode.int -7)", "-7"),
            // A whole float still encodes as a JSON number.
            s(&["JsonEncode.float"], "Encode.encode 0 (Encode.float 1.5)", "1.5"),
            // `int` accepts an integral-valued number in any JSON spelling but
            // REJECTS a fractional one.
            ri(&["JsonDecode.int"], "Decode.decodeString Decode.int \"3.0\"", Some(3)),
            // Escaping: a quote and a backslash must survive a round-trip.
            s(&["JsonEncode.string"], "Encode.encode 0 (Encode.string \"a\\\"b\")", "\"a\\\"b\""),
            // `at []` applies the inner decoder to the root.
            ri(&["JsonDecode.at"], "Decode.decodeString (Decode.at [] Decode.int) \"5\"", Some(5)),
        ],
        "unicode" => vec![
            s(&["JsonEncode.string"], "Encode.encode 0 (Encode.string \"世\")", "\"世\""),
            rs(
                &["JsonDecode.string"],
                "Decode.decodeString Decode.string (Encode.encode 0 (Encode.string \"世界🎉\"))",
                Some("世界🎉"),
            ),
        ],
        "failure" => vec![
            ri(&["JsonDecode.int"], "Decode.decodeString Decode.int \"\\\"x\\\"\"", None),
            ri(&["JsonDecode.int"], "Decode.decodeString Decode.int \"1.5\"", None),
            rs(&["JsonDecode.string"], "Decode.decodeString Decode.string \"1\"", None),
            // Invalid JSON text.
            ri(&["JsonDecode.decodeString"], "Decode.decodeString Decode.int \"{\"", None),
            // A missing field is an Err — there is no implicit `maybe`.
            ri(
                &["JsonDecode.field"],
                "Decode.decodeString (Decode.field \"nope\" Decode.int) \"{\\\"a\\\":1}\"",
                None,
            ),
            // An out-of-range index is an Err, never a panic.
            ri(&["JsonDecode.index"], "Decode.decodeString (Decode.index 5 Decode.int) \"[1]\"", None),
            ri(&["JsonDecode.index"], "Decode.decodeString (Decode.index -1 Decode.int) \"[1]\"", None),
            // `fail` always fails; `oneOf []` has nothing that can match.
            ri(&["JsonDecode.fail"], "Decode.decodeString (Decode.fail \"nope\") \"1\"", None),
            ri(&["JsonDecode.oneOf"], "Decode.decodeString (Decode.oneOf emptyIntDecoders) \"1\"", None),
        ],
        _ => vec![],
    }
}

// ---------------------------------------------------------------------------
// Per-surface fixtures
// ---------------------------------------------------------------------------

/// Top-level bindings a surface's battery refers to.
///
/// These exist because an empty literal has no type to infer from. `[]` alone
/// is ambiguous; `emptyInts : List Int` is not — and writing the annotation
/// once, here, keeps the battery entries readable.
fn fixtures(slug: &str) -> &'static str {
    match slug {
        "list" => "emptyInts : List Int\nemptyInts =\n    []\n",
        "dict" => "emptyDict : Dict String Int\nemptyDict =\n    Dict.empty\n",
        "set" => "emptySet : Set Int\nemptySet =\n    Set.empty\n",
        "array" => "emptyArray : Array Int\nemptyArray =\n    Array.empty\n",
        "maybe" => {
            "nothingInt : Maybe Int\nnothingInt =\n    Nothing\n\n\n\
             emptyMaybes : List (Maybe Int)\nemptyMaybes =\n    []\n"
        }
        "result" => {
            "okInt : Int -> Result Error Int\nokInt n =\n    Ok n\n\n\n\
             okFn : (Int -> Int) -> Result Error (Int -> Int)\nokFn fn =\n    Ok fn\n\n\n\
             errInt : Result Error Int\nerrInt =\n    Err (Error.io \"boom\")\n\n\n\
             emptyResults : List (Result Error Int)\nemptyResults =\n    []\n"
        }
        "crypto" => {
            // The AEAD keys are `Sky.Core.Secret` since the Secret migration; the
            // password arg is a Secret too (a literal to `fromString` is a compile
            // error, so the corpus uses the lint-exempt `unsafeFromString`).
            "aesKey : Secret\naesKey =\n    Crypto.aesKeyFromPassword (Secret.unsafeFromString \"pw\") \"salt-1234567890\"\n\n\n\
             chachaKey : Secret\nchachaKey =\n    Crypto.chachaKeyFromPassword (Secret.unsafeFromString \"pw\") \"salt-1234567890\"\n"
        }
        "decimal" => "emptyDecimals : List Decimal\nemptyDecimals =\n    []\n",
        "money" => "emptyMoneys : List Money\nemptyMoneys =\n    []\n",
        "json" => {
            "emptyInts : List Int\nemptyInts =\n    []\n\n\n\
             emptyIntDecoders : List (Decoder Int)\nemptyIntDecoders =\n    []\n"
        }
        // `tok` is the fixed token every `Jwt.decode` item verifies against, and
        // `signed` is "encode these claims with the same key, or die" — the
        // decode assertions are about DECODE, so an encode failure must not be
        // laundered into a decode `Err` that would pass a `None` expectation.
        "jwt" => {
            "tok : String\ntok =\n    signed (Jwt.subject \"u1\" Jwt.claims |> Jwt.expiresAt 2000000000)\n\n\n\
             signed : Jwt.Claims -> String\nsigned c =\n    rok (Jwt.encode (Jwt.hs256 (Secret.unsafeFromString \"sky-corpus-hs256-key-32-bytes-ok\")) c)\n\n\n\
             rok : Result Error String -> String\nrok r =\n    case r of\n\
             \x20       Ok v ->\n            v\n\n        Err _ ->\n            \"ENCODE-FAILED\"\n"
        }
        "codec" => {
            "type alias P =\n    { name : String, priceMinor : Int }\n\n\n\
             type Colour\n    = Red\n    | Blue\n\n\n\
             blank : P\nblank =\n    { name = \"\", priceMinor = 0 }\n\n\n\
             emptyInts : List Int\nemptyInts =\n    []\n\n\n\
             pcodec : Codec P\npcodec =\n    Codec.buildObject\n        (Codec.object P\n\
             \x20           |> Codec.field \"name\" .name Codec.string\n\
             \x20           |> Codec.field \"priceMinor\" .priceMinor Codec.int\n        )\n\n\n\
             colourCodec : Codec Colour\ncolourCodec =\n    Codec.enum [ ( Red, \"red\" ), ( Blue, \"blue\" ) ]\n\n\n\
             colourName : Colour -> String\ncolourName c =\n    case c of\n\
             \x20       Red ->\n            \"red\"\n\n        Blue ->\n            \"blue\"\n\n\n\
             recordCols : Shape -> List ( String, ColType )\nrecordCols sh =\n    case sh of\n\
             \x20       SRecord cols ->\n            cols\n\n        _ ->\n            []\n\n\n\
             scalarTag : Shape -> String\nscalarTag sh =\n    case sh of\n\
             \x20       SScalar CInt ->\n            \"int\"\n\n        SScalar _ ->\n            \"other\"\n\n\
             \x20       _ ->\n            \"not-scalar\"\n"
        }
        // The Element fold. `mdRaw` is the module's security promise expressed
        // as a number: `Ui.Raw` is the only constructor that can carry
        // unescaped HTML, so "never emits raw HTML" IS "this count is zero".
        "markdown" => {
            "mdText : String -> String\nmdText src =\n    uiText (Markdown.render src)\n\n\n\
             mdInline : String -> String\nmdInline src =\n    uiText (Markdown.renderInline src)\n\n\n\
             mdRaw : String -> Int\nmdRaw src =\n    uiRaw (Markdown.render src)\n\n\n\
             mdHtml : String -> String\nmdHtml src =\n    Html.render (Ui.layout [] (Markdown.render src))\n\n\n\
             hasBlank : String -> Bool\nhasBlank src =\n    String.contains \"href=\\\"about:blank\\\"\" (mdHtml src)\n\n\n\
             hasBlankSrc : String -> Bool\nhasBlankSrc src =\n    String.contains \"src=\\\"about:blank\\\"\" (mdHtml src)\n\n\n\
             hasScript : String -> Bool\nhasScript src =\n    String.contains \"javascript:\" (mdHtml src)\n\n\n\
             uiText : Element msg -> String\nuiText el =\n    case el of\n\
             \x20       Empty ->\n            \"\"\n\n        Text t ->\n            t\n\n\
             \x20       Node _ _ kids ->\n            String.concat (List.map uiText kids)\n\n\
             \x20       TaggedNode _ _ _ kids ->\n            String.concat (List.map uiText kids)\n\n\
             \x20       Raw _ ->\n            \"<RAW>\"\n\n\n\
             uiRaw : Element msg -> Int\nuiRaw el =\n    case el of\n\
             \x20       Empty ->\n            0\n\n        Text _ ->\n            0\n\n\
             \x20       Node _ _ kids ->\n            List.foldl (\\k acc -> acc + uiRaw k) 0 kids\n\n\
             \x20       TaggedNode _ _ _ kids ->\n            List.foldl (\\k acc -> acc + uiRaw k) 0 kids\n\n\
             \x20       Raw _ ->\n            1\n"
        }
        // `Task.run` is the bridge from `Task Error String` to a value.
        // `runOf` renders the length for inputs too large to spell as an
        // expectation, so the identity is still asserted without pasting 1000
        // characters into a table.
        "compression" => {
            "runOf : Task Error String -> String\nrunOf tk =\n    case Task.run tk of\n\
             \x20       Ok v ->\n            if String.length v > 64 then\n\
             \x20               String.fromInt (String.length v)\n\n            else\n                v\n\n\
             \x20       Err _ ->\n            \"E\"\n\n\n\
             headOf : Task Error String -> String\nheadOf tk =\n    case Task.run tk of\n\
             \x20       Ok v ->\n            Bytes.toHex (Bytes.slice 0 3 v)\n\n\
             \x20       Err _ ->\n            \"E\"\n"
        }
        // A real 6x4 PNG (base64), decoded into `src6x4_`. `dimsRes` renders an
        // image's dimensions as "WxH"; `dimsOf` runs a resize Task and renders
        // the result's dimensions — so a resize/thumbnail is asserted by the
        // exact output size, deterministically. `framesOf` renders Image.frames
        // (v0.29.0).
        "image" => {
            "src6x4_ : String\nsrc6x4_ =\n    case Encoding.base64Decode \"iVBORw0KGgoAAAANSUhEUgAAAAYAAAAECAIAAAAiZtkUAAAAHUlEQVR4nGJhYEjRYGBARiwMNgxogDghQAAAAP//bKgB8VO8ExcAAAAASUVORK5CYII=\" of\n\
             \x20       Ok b ->\n            b\n\n        Err _ ->\n            \"\"\n\n\n\
             dimsRes : String -> String\ndimsRes b =\n    case Task.run (Image.dimensions b) of\n\
             \x20       Ok d ->\n            String.fromInt d.width ++ \"x\" ++ String.fromInt d.height\n\n\
             \x20       Err _ ->\n            \"E\"\n\n\n\
             dimsOf : Task Error String -> String\ndimsOf tk =\n    case Task.run tk of\n\
             \x20       Ok v ->\n            dimsRes v\n\n        Err _ ->\n            \"E\"\n\n\n\
             framesOf : String -> String\nframesOf b =\n    case Task.run (Image.frames b) of\n\
             \x20       Ok n ->\n            String.fromInt n\n\n        Err _ ->\n            \"E\"\n"
        }
        // v0.29.0 Std.Image.Canvas. `base` is a white 6x4 canvas; `diffOf`
        // counts the pixels two drawings differ in (Canvas.pixelDiff over
        // their PNGs), so a shape is asserted by what it covers; `codeOf`
        // renders a refusal's domain code.
        "imagecanvas" => {
            r#"base : Canvas.Canvas
base =
    Canvas.blank 6 4 (Canvas.rgba 255 255 255 255)


black : Canvas.Rgba
black =
    Canvas.rgba 0 0 0 255


pngOf : Canvas.Canvas -> String
pngOf c =
    Result.withDefault "" (Task.run (Canvas.encode Image.Png c))


dimsOf : Task Error String -> String
dimsOf tk =
    case Task.run (tk |> Task.andThen Image.dimensions) of
        Ok d ->
            String.fromInt d.width ++ "x" ++ String.fromInt d.height

        Err _ ->
            "E"


diffOf : Canvas.Canvas -> Canvas.Canvas -> String
diffOf a b =
    case Task.run (Canvas.pixelDiff 0 (pngOf a) (pngOf b)) of
        Ok n ->
            String.fromInt n

        Err _ ->
            "E"


codeOf : Task Error String -> String
codeOf tk =
    case Task.run tk of
        Ok _ ->
            "ok"

        Err e ->
            case Error.failureOf e of
                Just f ->
                    Error.failureCode f

                Nothing ->
                    "E"


measured : String
measured =
    let
        m =
            Canvas.measure Canvas.defaultFont 20.0 "Sky"
    in
    if m.height == m.ascent + m.descent && m.width > 10 then
        "T"

    else
        "F"
"#
        }
        // Ed25519 against RFC 8032 §7.1 TEST 1. `keyOr` keeps a failed key
        // import visible as "E" instead of hiding it behind a default key.
        "sign" => {
            r#"hexOf : String -> String
hexOf h =
    Maybe.withDefault "" (Bytes.fromHex h)


tf : Bool -> String
tf b =
    if b then
        "T"

    else
        "F"


key1 : Result Error Sign.SecretKey
key1 =
    Sign.secretKeyFromBytes (Secret.unsafeFromString (hexOf "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60"))


keyOr : Result Error Sign.SecretKey -> (Sign.SecretKey -> String) -> String
keyOr r f =
    case r of
        Ok k ->
            f k

        Err _ ->
            "E"


pubHex : Result Error Sign.SecretKey -> String
pubHex r =
    keyOr r (\k -> Bytes.toHex (Sign.publicKeyToBytes (Sign.publicKey k)))


sigHex : Result Error Sign.SecretKey -> String -> String
sigHex r m =
    keyOr r (\k -> Bytes.toHex (Sign.sign k m))


verifies : Result Error Sign.SecretKey -> String -> String
verifies r m =
    keyOr r (\k -> tf (Sign.verify (Sign.publicKey k) m (Sign.sign k m)))
"#
        }
        // X25519 against RFC 7748 §6.1 (Alice and Bob).
        "kx" => {
            r#"hexOf : String -> String
hexOf h =
    Maybe.withDefault "" (Bytes.fromHex h)


tf : Bool -> String
tf b =
    if b then
        "T"

    else
        "F"


alice : Result Error Kx.SecretKey
alice =
    Kx.secretKeyFromBytes (Secret.unsafeFromString (hexOf "77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a"))


bob : Result Error Kx.SecretKey
bob =
    Kx.secretKeyFromBytes (Secret.unsafeFromString (hexOf "5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb"))


kxOr : Result Error Kx.SecretKey -> (Kx.SecretKey -> String) -> String
kxOr r f =
    case r of
        Ok k ->
            f k

        Err _ ->
            "E"


kxPubHex : Result Error Kx.SecretKey -> String
kxPubHex r =
    kxOr r (\k -> Bytes.toHex (Kx.publicKeyToBytes (Kx.publicKey k)))


sharedWith : Kx.SecretKey -> Kx.PublicKey -> String
sharedWith k p =
    case Kx.sharedSecret k p of
        Ok s ->
            Bytes.toHex (Secret.reveal s)

        Err _ ->
            "E"


shared : Result Error Kx.SecretKey -> Result Error Kx.SecretKey -> String
shared mine theirs =
    case theirs of
        Ok t ->
            kxOr mine (\m -> sharedWith m (Kx.publicKey t))

        Err _ ->
            "E"


withPeer : String -> String
withPeer h =
    case Kx.publicKeyFromBytes (hexOf h) of
        Ok p ->
            kxOr alice (\a -> sharedWith a p)

        Err _ ->
            "SETUP"


kxGenerated : String
kxGenerated =
    case Task.run (Kx.generate |> Task.andThen (\a -> Task.map (\b -> ( a, b )) Kx.generate)) of
        Ok ( a, b ) ->
            tf (sharedWith a (Kx.publicKey b) == sharedWith b (Kx.publicKey a) && sharedWith a (Kx.publicKey b) /= "E")

        Err _ ->
            "E"
"#
        }
        // X-Wing against draft-connolly-cfrg-xwing-kem-11 vector 1.
        "hybrid" => {
            r#"hexOf : String -> String
hexOf h =
    Maybe.withDefault "" (Bytes.fromHex h)


tf : Bool -> String
tf b =
    if b then
        "T"

    else
        "F"


vecSeed : String
vecSeed =
    "7f9c2ba4e88f827d616045507605853ed73b8093f6efbc88eb1a6eacfa66ef26"


vecCt : String
vecCt =
    "b83aa828d4d62b9a83ceffe1d3d3bb1ef31264643c070c5798927e41fb07914a273f8f96e7826cd5375a283d7da885304c5de0516a0f0654243dc5b97f8bfeb831f68251219aabdd723bc6512041acbaef8af44265524942b902e68ffd23221cda70b1b55d776a92d1143ea3a0c475f63ee6890157c7116dae3f62bf72f60acd2bb8cc31ce2ba0de364f52b8ed38c79d719715963a5dd3842d8e8b43ab704e4759b5327bf027c63c8fa857c4908d5a8a7b88ac7f2be394d93c3706ddd4e698cc6ce370101f4d0213254238b4a2e8821b6e414a1cf20f6c1244b699046f5a01caa0a1a55516300b40d2048c77cc73afba79afeea9d2c0118bdf2adb8870dc328c5516cc45b1a2058141039e2c90a110a9e16b318dfb53bd49a126d6b73f215787517b8917cc01cabd107d06859854ee8b4f9861c226d3764c87339ab16c3667d2f49384e55456dd40414b70a6af841585f4c90c68725d57704ee8ee7ce6e2f9be582dbee985e038ffc346ebfb4e22158b6c84374a9ab4a44e1f91de5aac5197f89bc5e5442f51f9a5937b102ba3beaebf6e1c58380a4a5fedce4a4e5026f88f528f59ffd2db41752b3a3d90efabe463899b7d40870c530c8841e8712b733668ed033adbfafb2d49d37a44d4064e5863eb0af0a08d47b3cc888373bc05f7a33b841bc2587c57eb69554e8a3767b7506917b6b70498727f16eac1a36ec8d8cfaf751549f2277db277e8a55a9a5106b23a0206b4721fa9b3048552c5bd5b594d6e247f38c18c591aea7f56249c72ce7b117afcc3a8621582f9cf71787e183dee09367976e98409ad9217a497df888042384d7707a6b78f5f7fb8409e3b535175373461b776002d799cbad62860be70573ecbe13b246e0da7e93a52168e0fb6a9756b895ef7f0147a0dc81bfa644b088a9228160c0f9acf1379a2941cd28c06ebc80e44e17aa2f8177010afd78a97ce0868d1629ebb294c5151812c583daeb88685220f4da9118112e07041fcc24d5564a99fdbde28869fe0722387d7a9a4d16e1cc8555917e09944aa5ebaaaec2cf62693afad42a3f518fce67d273cc6c9fb5472b380e8573ec7de06a3ba2fd5f931d725b493026cb0acbd3fe62d00e4c790d965d7a03a3c0b4222ba8c2a9a16e2ac658f572ae0e746eafc4feba023576f08942278a041fb82a70a595d5bacbf297ce2029898a71e5c3b0d1c6228b485b1ade509b35fbca7eca97b2132e7cb6bc465375146b7dceac969308ac0c2ac89e7863eb8943015b24314cafb9c7c0e85fe543d56658c213632599efabfc1ec49dd8c88547bb2cc40c9d38cbd3099b4547840560531d0188cd1e9c23a0ebee0a03d5577d66b1d2bcb4baaf21cc7fef1e03806ca96299df0dfbc56e1b2b43e4fc20c37f834c4af62127e7dae86c3c25a2f696ac8b589dec71d595bfbe94b5ed4bc07d800b330796fda89edb77be0294136139354eb8cd37591578f9c600dd9be8ec6219fdd507adf3397ed4d68707b8d13b24ce4cd8fb22851bfe9d632407f31ed6f7cb1600de56f17576740ce2a32fc5145030145cfb97e63e0e41d354274a079d3e6fb2e15"


vecKey : Result Error Hybrid.SecretKey
vecKey =
    Hybrid.secretKeyFromBytes (Secret.unsafeFromString (hexOf vecSeed))


hyOr : Result Error Hybrid.SecretKey -> (Hybrid.SecretKey -> String) -> String
hyOr r f =
    case r of
        Ok k ->
            f k

        Err _ ->
            "E"


sharedHex : Result Error Secret -> String
sharedHex r =
    case r of
        Ok s ->
            Bytes.toHex (Secret.reveal s)

        Err _ ->
            "E"


hyRoundTrip : String
hyRoundTrip =
    case Task.run (Hybrid.keypair () |> Task.andThen (\pair -> Task.map (\sent -> ( pair, sent )) (Hybrid.encapsulate pair.publicKey))) of
        Ok ( pair, sent ) ->
            tf (sharedHex (Hybrid.decapsulate pair.secretKey sent.ciphertext) == Bytes.toHex (Secret.reveal sent.shared) && Bytes.length sent.ciphertext == 1120)

        Err _ ->
            "E"


hyLowOrder : String
hyLowOrder =
    case vecKey of
        Ok k ->
            case Hybrid.publicKeyFromBytes (hexOf (String.left 2368 (Bytes.toHex (Hybrid.publicKeyToBytes (Hybrid.publicKey k))) ++ String.repeat 64 "0")) of
                Ok bad ->
                    case Task.run (Hybrid.encapsulate bad) of
                        Ok _ ->
                            "ok"

                        Err _ ->
                            "E"

                Err _ ->
                    "SETUP"

        Err _ ->
            "SETUP"
"#
        }
        // HKDF-SHA256 against RFC 5869 A.1 / A.3.
        "kdf" => {
            r#"hexOf : String -> String
hexOf h =
    Maybe.withDefault "" (Bytes.fromHex h)


ikm1 : Secret
ikm1 =
    Secret.unsafeFromString (hexOf "0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b")


revealHex : Secret -> String
revealHex k =
    Bytes.toHex (Secret.reveal k)
"#
        }
        // A full IK handshake with fresh keys, then one transport message each
        // way. Every step continues from the value the previous step returned;
        // `noiseStale` proves an OLD value is refused.
        "noise" => {
            r#"tf : Bool -> String
tf b =
    if b then
        "T"

    else
        "F"


type alias Pair =
    { i : Noise.Handshake, r : Noise.Handshake, iPub : Kx.PublicKey }


type alias Done =
    { it : Noise.Transport, rt : Noise.Transport, said : String, peerOk : Bool }


noisePair : String -> String -> Result Error Pair
noisePair pi pr =
    Task.run
        (Kx.generate
            |> Task.andThen
                (\iKey ->
                    Kx.generate
                        |> Task.andThen
                            (\rKey ->
                                Noise.initiator iKey (Kx.publicKey rKey) pi
                                    |> Task.andThen (\i -> Noise.responder rKey pr |> Task.map (\r -> { i = i, r = r, iPub = Kx.publicKey iKey }))
                            )
                )
        )


samePeer : Kx.PublicKey -> Noise.Handshake -> Bool
samePeer want hs =
    case Noise.peer hs of
        Just p ->
            Kx.publicKeyToBytes p == Kx.publicKeyToBytes want

        Nothing ->
            False


finishBoth : Pair -> Noise.Handshake -> Noise.Handshake -> String -> String -> Result Error Done
finishBoth pair i2 r2 p0 p1 =
    Result.map2
        (\it rt -> { it = it, rt = rt, said = p0 ++ "/" ++ p1, peerOk = samePeer pair.iPub r2 && Noise.isComplete i2 && Noise.isComplete r2 })
        (Noise.transport i2)
        (Noise.transport r2)


secondMessage : Pair -> Noise.Handshake -> Noise.Handshake -> String -> Result Error Done
secondMessage pair i1 r1 p0 =
    Noise.writeMessage "welcome" r1
        |> Result.andThen (\( r2, m1 ) -> Noise.readMessage m1 i1 |> Result.andThen (\( i2, p1 ) -> finishBoth pair i2 r2 p0 p1))


handshake : Pair -> Result Error Done
handshake pair =
    Noise.writeMessage "hello" pair.i
        |> Result.andThen (\( i1, m0 ) -> Noise.readMessage m0 pair.r |> Result.andThen (\( r1, p0 ) -> secondMessage pair i1 r1 p0))


pingPong : Done -> Result Error String
pingPong d =
    Noise.encrypt "ping" d.it
        |> Result.andThen (\( _, c1 ) -> Noise.decrypt c1 d.rt)
        |> Result.andThen (\( rt2, p2 ) -> Noise.encrypt "pong" rt2 |> Result.map (\( _, c2 ) -> ( p2, c2 )))
        |> Result.andThen (\( p2, c2 ) -> Noise.decrypt c2 d.it |> Result.map (\( _, p3 ) -> d.said ++ "/" ++ p2 ++ "/" ++ p3))


noiseRun : String -> String -> String
noiseRun pi pr =
    noisePair pi pr
        |> Result.andThen handshake
        |> Result.andThen pingPong
        |> Result.withDefault "E"


noiseFacts : String
noiseFacts =
    noisePair "" ""
        |> Result.andThen handshake
        |> Result.map (\d -> tf (d.peerOk && Noise.handshakeHash d.it == Noise.handshakeHash d.rt && Kx.publicKeyToBytes (Noise.transportPeer d.it) /= Kx.publicKeyToBytes (Noise.transportPeer d.rt)))
        |> Result.withDefault "E"


staleCheck : Done -> String
staleCheck d =
    case Noise.encrypt "one" d.it of
        Ok ( it2, _ ) ->
            case ( Noise.encrypt "two" d.it, Noise.rekeySend it2, Noise.rekeyReceive d.rt ) of
                ( Err _, Ok _, Ok _ ) ->
                    "T"

                _ ->
                    "F"

        Err _ ->
            "E"


noiseStale : String
noiseStale =
    noisePair "" ""
        |> Result.andThen handshake
        |> Result.map staleCheck
        |> Result.withDefault "E"
"#
        }
        // Two CPace parties over one exchange. `cpaceAgree` compares the two
        // derived keys; a wrong password must make them differ.
        "cpace" => {
            r#"tf : Bool -> String
tf b =
    if b then
        "T"

    else
        "F"


keysOf : Secret -> Secret -> Result Error ( String, String )
keysOf pwA pwB =
    Task.run (Cpace.start pwA "pairing" "sid-1" "phone")
        |> Result.andThen
            (\( pending, msgA ) ->
                Task.run (Cpace.respond pwB "pairing" "sid-1" "laptop" msgA)
                    |> Result.andThen (\( kb, msgB ) -> Cpace.finish pending msgB |> Result.map (\ka -> ( Secret.reveal ka, Secret.reveal kb )))
            )


cpaceAgree : String -> String -> String
cpaceAgree a b =
    keysOf (Secret.unsafeFromString a) (Secret.unsafeFromString b)
        |> Result.map (\( x, y ) -> tf (x == y && String.length x > 0))
        |> Result.withDefault "E"


cpaceAd : String
cpaceAd =
    Task.run (Cpace.start (Secret.unsafeFromString "1") "" "" "phone")
        |> Result.andThen (\( _, msg ) -> Cpace.messageData msg)
        |> Result.withDefault "E"
"#
        }
        "process" => {
            r#"sh : String -> Process.Command
sh script =
    Process.command "/bin/sh" |> Process.withArgs [ "-c", script ]


procRead : Process.Process -> Stream -> Int -> String -> Task Error String
procRead p stream offset acc =
    Process.readFrom p stream offset
        |> Task.andThen
            (\c ->
                if c.eof then
                    Task.succeed (acc ++ c.data)

                else
                    procRead p stream c.next (acc ++ c.data)
            )


orE : Result Error String -> String
orE r =
    case r of
        Ok v ->
            v

        Err _ ->
            "E"


procOut : Stream -> Process.Command -> String
procOut stream cmd =
    Process.spawn cmd
        |> Task.andThen (\p -> procRead p stream 0 "")
        |> Task.run
        |> Result.map String.trim
        |> orE


procStatus : Process.Command -> String
procStatus cmd =
    case Task.run (Process.spawn cmd |> Task.andThen Process.wait) of
        Ok (ExitCode c) ->
            "C" ++ String.fromInt c

        Ok (Signalled n) ->
            "S" ++ String.fromInt n

        Err _ ->
            "E"


procKilled : String
procKilled =
    case
        Task.run
            (Process.spawn (Process.command "sleep" |> Process.withArgs [ "30" ])
                |> Task.andThen (\p -> Process.kill p Terminate |> Task.andThen (\_ -> Process.wait p))
            )
    of
        Ok (Signalled n) ->
            "S" ++ String.fromInt n

        Ok (ExitCode c) ->
            "C" ++ String.fromInt c

        Err _ ->
            "E"


procCat : String
procCat =
    Process.spawn (Process.command "cat")
        |> Task.andThen
            (\p ->
                Process.write p "ping"
                    |> Task.andThen (\_ -> Process.closeStdin p)
                    |> Task.andThen (\_ -> procRead p Stdout 0 "")
            )
        |> Task.run
        |> orE


procDropped : String
procDropped =
    Process.spawn
        (sh "awk 'BEGIN{for(i=0;i<30000;i++) printf \"%05d\\n\", i}'"
            |> Process.withBufferSize 4096
        )
        |> Task.andThen
            (\p ->
                Process.wait p
                    |> Task.andThen (\_ -> procRead p Stdout 0 "")
                    |> Task.andThen (\_ -> Process.readWithin 1000 p Stdout 0)
            )
        |> Task.run
        |> Result.map
            (\c ->
                (if c.dropped then
                    "T"

                 else
                    "F"
                )
                    ++ ":"
                    ++ String.fromInt c.from
                    ++ ":"
                    ++ String.fromInt c.next
            )
        |> orE


procResizeNoPty : String
procResizeNoPty =
    Process.spawn (Process.command "cat")
        |> Task.andThen
            (\p ->
                Process.resize p { cols = 10, rows = 10 }
                    |> Task.onError (\e -> Process.close p |> Task.andThen (\_ -> Task.fail e))
            )
        |> Task.run
        |> Result.map (\_ -> "ok")
        |> orE


procReadAfterClose : String
procReadAfterClose =
    Process.spawn (Process.command "true")
        |> Task.andThen (\p -> Process.close p |> Task.andThen (\_ -> Process.readFrom p Stdout 0))
        |> Task.run
        |> Result.map (\c -> c.data)
        |> orE"#
        }
        "sync" => {
            r#"orE : Result Error String -> String
orE r =
    case r of
        Ok v ->
            v

        Err _ ->
            "E"


syncCounter : String
syncCounter =
    Sync.newRef 0
        |> Task.andThen
            (\ref ->
                List.range 1 100
                    |> List.map (\_ -> Sync.update (\n -> n + 1) ref)
                    |> Task.parallel
                    |> Task.andThen (\_ -> Sync.get ref)
            )
        |> Task.run
        |> Result.map String.fromInt
        |> orE


casStep : Int -> Sync.Ref Int -> Task Error String
casStep expected ref =
    Sync.compareAndSwap expected 9 ref
        |> Task.andThen
            (\swapped ->
                Sync.get ref
                    |> Task.map
                        (\v ->
                            (if swapped then
                                "T:"

                             else
                                "F:"
                            )
                                ++ String.fromInt v
                        )
            )


syncCas : String
syncCas =
    Sync.newRef 1
        |> Task.andThen
            (\ref ->
                casStep 5 ref
                    |> Task.andThen (\a -> casStep 1 ref |> Task.map (\b -> a ++ "," ++ b))
            )
        |> Task.run
        |> orE


syncLocked : String
syncLocked =
    Sync.newMutex ()
        |> Task.andThen
            (\lock ->
                Sync.newRef 0
                    |> Task.andThen
                        (\ref ->
                            List.range 1 50
                                |> List.map
                                    (\_ ->
                                        Sync.withLock lock
                                            (Sync.get ref |> Task.andThen (\v -> Sync.set (v + 1) ref))
                                    )
                                |> Task.parallel
                                |> Task.andThen (\_ -> Sync.get ref)
                        )
            )
        |> Task.run
        |> Result.map String.fromInt
        |> orE


popAll : Sync.Queue Int -> List String -> Task Error (List String)
popAll q acc =
    Sync.pop q
        |> Task.andThen
            (\m ->
                case m of
                    Just n ->
                        popAll q (acc ++ [ String.fromInt n ])

                    Nothing ->
                        Task.succeed (acc ++ [ "-" ])
            )


syncFifo : String
syncFifo =
    Sync.newQueue 3
        |> Task.andThen
            (\q ->
                Task.sequence [ Sync.push 1 q, Sync.push 2 q, Sync.push 3 q ]
                    |> Task.andThen (\_ -> Sync.size q)
                    |> Task.andThen
                        (\n ->
                            Sync.close q
                                |> Task.andThen (\_ -> popAll q [])
                                |> Task.map (\xs -> String.fromInt n ++ ";" ++ String.join "," xs)
                        )
            )
        |> Task.run
        |> orE


syncTimeout : String
syncTimeout =
    Sync.newQueue 1
        |> Task.andThen (\q -> Sync.popWithin 10 q)
        |> Task.run
        |> Result.map (\m -> Maybe.withDefault "none" (Maybe.map String.fromInt m))
        |> orE


syncPushClosed : String
syncPushClosed =
    Sync.newQueue 1
        |> Task.andThen (\q -> Sync.close q |> Task.andThen (\_ -> Sync.push 1 q))
        |> Task.run
        |> Result.map (\_ -> "pushed")
        |> orE


syncZeroCapacity : String
syncZeroCapacity =
    Sync.newQueue 0
        |> Task.andThen (\q -> Sync.size q)
        |> Task.run
        |> Result.map String.fromInt
        |> orE
"#
        }
        "deadline" => {
            r#"failureName : Result Error String -> String
failureName r =
    case r of
        Ok v ->
            v

        Err e ->
            Maybe.withDefault "none" (Error.domain e)
                ++ "/"
                ++ (Error.failureOf e
                        |> Maybe.map Error.failureCode
                        |> Maybe.withDefault "none"
                   )


slowly : Int -> String -> Task Error String
slowly ms v =
    Time.sleep ms |> Task.map (\_ -> v)


deadlineInTime : String
deadlineInTime =
    Task.succeed "fast"
        |> Task.timeout 2000
        |> Task.run
        |> failureName


deadlineMissed : String
deadlineMissed =
    slowly 3000 "late"
        |> Task.timeout 20
        |> Task.run
        |> failureName


deadlineNested : String
deadlineNested =
    slowly 3000 "late"
        |> Task.timeout 10000
        |> Task.timeout 20
        |> Task.run
        |> failureName


deadlineErrPassesThrough : String
deadlineErrPassesThrough =
    Task.fail (Error.io "disk")
        |> Task.timeout 2000
        |> Task.run
        |> failureName


showLeft : Int -> Maybe Int -> String
showLeft limit m =
    case m of
        Just n ->
            if n > 0 && n <= limit then
                "T"

            else
                "F"

        Nothing ->
            "N"


deadlineRemainingInside : String
deadlineRemainingInside =
    Task.remaining
        |> Task.map (showLeft 2000)
        |> Task.timeout 2000
        |> Task.run
        |> failureName


deadlineRemainingOutside : String
deadlineRemainingOutside =
    Task.remaining
        |> Task.map (showLeft 2000)
        |> Task.run
        |> failureName
"#
        }
        "i18n" => {
            r#"orE : Result Error String -> String
orE r =
    case r of
        Ok v ->
            v

        Err _ ->
            "E"


codeOf : Result Error String -> String
codeOf r =
    case r of
        Ok v ->
            "ok:" ++ v

        Err e ->
            case Error.failureOf e of
                Just f ->
                    Error.failureDomain f ++ "/" ++ Error.failureCode f

                Nothing ->
                    "no domain"


loc : String -> I18n.Locale
loc s =
    I18n.locale s |> Result.withDefault I18n.defaultLocale


catName : I18n.PluralCategory -> String
catName c =
    case c of
        I18n.Zero ->
            "Zero"

        I18n.One ->
            "One"

        I18n.Two ->
            "Two"

        I18n.Few ->
            "Few"

        I18n.Many ->
            "Many"

        I18n.Other ->
            "Other"


i18nPlurals : String
i18nPlurals =
    String.join "," (List.map (\n -> catName (I18n.plural (loc "ar") n)) [ 0, 1, 2, 3, 11, 100 ])
        ++ ";"
        ++ String.join "," (List.map (\n -> catName (I18n.ordinal (loc "en") n)) [ 1, 2, 3, 4 ])


i18nFormats : String
i18nFormats =
    String.join ";"
        [ Format.money (loc "en") (Money.fromMinor Money.GBP 123450) |> orE
        , Format.int (loc "en") -1234567 |> orE
        , Format.list (loc "en") Format.And [ "a", "b", "c" ] |> orE
        ]


i18nOverride : String
i18nOverride =
    I18n.overrides [ { locale = loc "en", key = "n", message = ".input {$count :number}\n.match $count\none {{{count} item}}\n* {{{count} items}}" } ]
        |> Result.map (\ov -> String.join ";" (List.map (\n -> I18n.tWith ov (loc "en") "n" [ ( "count", I18n.int n ) ]) [ 1, 2 ]))
        |> orE


i18nBadOverride : String
i18nBadOverride =
    I18n.overrides [ { locale = loc "en", key = "k", message = "Hello {name" } ]
        |> Result.map (\_ -> "")
        |> codeOf
"#
        }
        "breaker" => {
            r#"orE : Result Error String -> String
orE r =
    case r of
        Ok v ->
            v

        Err _ ->
            "E"


stateName : State -> String
stateName st =
    case st of
        Closed ->
            "Closed"

        Open _ ->
            "Open"

        HalfOpen ->
            "HalfOpen"


tight : Breaker.Settings
tight =
    { failures = 2, windowMs = 60000, openForMs = 60000, halfOpenProbes = 1 }


down : Task Error Int
down =
    Task.fail (Error.unavailable "down")


swallow : Task Error Int -> Task Error ()
swallow t =
    t |> Task.map (\_ -> ()) |> Task.onError (\_ -> Task.succeed ())


withBreaker : Breaker.Settings -> (Breaker -> Task Error String) -> String
withBreaker settings body =
    Breaker.new "payments" settings
        |> Task.andThen body
        |> Task.run
        |> orE


breakerRuns : String
breakerRuns =
    withBreaker Breaker.defaults (\b -> Breaker.call b (Task.succeed 7) |> Task.map String.fromInt)


breakerName : String
breakerName =
    withBreaker Breaker.defaults (\b -> Task.succeed (Breaker.name b))


breakerFresh : String
breakerFresh =
    withBreaker Breaker.defaults (\b -> Breaker.state b |> Task.map stateName)


breakerReset : String
breakerReset =
    withBreaker tight
        (\b ->
            Task.sequence [ swallow (Breaker.call b down), swallow (Breaker.call b down) ]
                |> Task.andThen (\_ -> Breaker.state b)
                |> Task.andThen
                    (\before ->
                        Breaker.reset b
                            |> Task.andThen (\_ -> Breaker.state b)
                            |> Task.map (\after -> stateName before ++ "," ++ stateName after)
                    )
        )


breakerOpens : String
breakerOpens =
    withBreaker tight
        (\b ->
            swallow (Breaker.call b down)
                |> Task.andThen (\_ -> Breaker.state b)
                |> Task.andThen
                    (\one ->
                        swallow (Breaker.call b down)
                            |> Task.andThen (\_ -> Breaker.state b)
                            |> Task.map (\two -> stateName one ++ "," ++ stateName two)
                    )
        )


refusalText : Error -> String
refusalText e =
    Maybe.withDefault "none" (Error.domain e)
        ++ "/"
        ++ (Error.failureOf e |> Maybe.map Error.failureCode |> Maybe.withDefault "none")
        ++ ","
        ++ (if Breaker.isOpenRefusal e then
                "T"

            else
                "F"
           )


breakerRefuses : String
breakerRefuses =
    withBreaker tight
        (\b ->
            Task.sequence [ swallow (Breaker.call b down), swallow (Breaker.call b down) ]
                |> Task.andThen (\_ -> Breaker.call b (Task.succeed 1))
                |> Task.map (\_ -> "ran")
                |> Task.onError (\e -> Task.succeed (refusalText e ++ ",not run"))
        )


breakerNotCounted : String
breakerNotCounted =
    withBreaker tight
        (\b ->
            List.repeat 5 (swallow (Breaker.callCounting (\_ -> False) b down))
                |> Task.sequence
                |> Task.andThen (\_ -> Breaker.state b)
                |> Task.map stateName
        )


breakerBadSettings : String
breakerBadSettings =
    Breaker.new "payments" { tight | failures = 0 }
        |> Task.map Breaker.name
        |> Task.run
        |> orE
"#
        }
        "watch" => {
            r#"baseName : String -> String
baseName path =
    String.split "/" path |> List.reverse |> List.head |> Maybe.withDefault path


changeName : Change -> String
changeName c =
    case c of
        Created p ->
            "C:" ++ baseName p

        Modified p ->
            "M:" ++ baseName p

        Removed p ->
            "D:" ++ baseName p

        Renamed a b ->
            "R:" ++ baseName a ++ ">" ++ baseName b

        Overflow ->
            "O"


orE : Result Error String -> String
orE r =
    case r of
        Ok v ->
            v

        Err _ ->
            "E"


watchFirst : Watch.Options -> (String -> Task Error ()) -> String
watchFirst opts act =
    File.tempDir "sky-corpus-watch"
        |> Task.andThen
            (\dir ->
                Watch.watch [ dir ] (opts |> Watch.withDebounce 30)
                    |> Task.andThen
                        (\w ->
                            act dir
                                |> Task.andThen (\_ -> Watch.next w)
                                |> Task.andThen (\cs -> Watch.close w |> Task.map (\_ -> cs))
                        )
            )
        |> Task.run
        |> Result.map (\cs -> String.join "," (List.map changeName cs))
        |> orE


writeBurst : String -> Task Error ()
writeBurst dir =
    File.writeFile (dir ++ "/f.txt") "1"
        |> Task.andThen (\_ -> File.writeFile (dir ++ "/f.txt") "22")
        |> Task.andThen (\_ -> File.writeFile (dir ++ "/gone.txt") "x")
        |> Task.andThen (\_ -> File.remove (dir ++ "/gone.txt"))


writeIgnored : String -> Task Error ()
writeIgnored dir =
    File.writeFile (dir ++ "/x.swp") "1"
        |> Task.andThen (\_ -> File.writeFile (dir ++ "/real.txt") "1")


writeNested : String -> Task Error ()
writeNested dir =
    File.mkdirAll (dir ++ "/sub")
        |> Task.andThen (\_ -> File.writeFile (dir ++ "/sub/deep.txt") "1")


watchRename : String
watchRename =
    File.tempDir "sky-corpus-watch"
        |> Task.andThen
            (\dir ->
                File.writeFile (dir ++ "/a.txt") "x"
                    |> Task.andThen (\_ -> Watch.watch [ dir ] (Watch.defaultOptions |> Watch.withDebounce 30))
                    |> Task.andThen
                        (\w ->
                            File.rename (dir ++ "/a.txt") (dir ++ "/b.txt")
                                |> Task.andThen (\_ -> Watch.next w)
                                |> Task.andThen (\cs -> Watch.close w |> Task.map (\_ -> cs))
                        )
            )
        |> Task.run
        |> Result.map (\cs -> String.join "," (List.map changeName cs))
        |> orE


watchMissing : String
watchMissing =
    Watch.watch [ "/definitely/not/here" ] Watch.defaultOptions
        |> Task.run
        |> Result.map (\_ -> "ok")
        |> orE


watchAfterClose : String
watchAfterClose =
    File.tempDir "sky-corpus-watch"
        |> Task.andThen (\dir -> Watch.watch [ dir ] Watch.defaultOptions)
        |> Task.andThen (\w -> Watch.close w |> Task.andThen (\_ -> Watch.next w))
        |> Task.run
        |> Result.map (\cs -> String.fromInt (List.length cs))
        |> orE"#
        }
        "canvas" => {
            r#"sceneCfg : { width : Int, height : Int, label : String }
sceneCfg =
    { width = 10, height = 5, label = "S" }


sceneRoot : String
sceneRoot =
    "<svg aria-label=\"S\" data-sky-scene=\"1\" height=\"5\" role=\"img\" style=\"display: block; max-width: 100%; height: auto;\" viewBox=\"0 0 10 5\" width=\"10\" xmlns=\"http://www.w3.org/2000/svg\"><title>S</title>"


svg : List (Canvas.Shape msg) -> String
svg shapes =
    Html.render (Canvas.toSvg sceneCfg [] shapes)


sceneEvents : Html.Html msg -> Bool
sceneEvents node =
    let
        out =
            Html.render node
    in
    String.contains "data-sky-scene-ev=\"pointermove\"" out
        && String.contains "touch-action: none;" out
"#
        }
        "terminal" => {
            r#"type TermMsg
    = TermMsg Terminal.Msg


termHtml : String -> String
termHtml id =
    Html.render (Ui.layout [] (Terminal.view TermMsg (Terminal.init id) []))


termFresh : String
termFresh =
    let
        t =
            Terminal.init "t"

        p =
            case Terminal.process t of
                Just _ ->
                    "P"

                Nothing ->
                    "N"

        e =
            case Terminal.exitStatus t of
                Just _ ->
                    "X"

                Nothing ->
                    "N"
    in
    p ++ "/" ++ e
"#
        }
        "aiscrub" => {
            r#"aiKind : Error.Error -> String
aiKind e =
    case e of
        Error.Error k _ ->
            Error.kindLabel k


aiScrubDrop : String
aiScrubDrop =
    let
        ( kept, report ) =
            Scrub.scrubRows (Scrub.forString [ Scrub.email ] |> Scrub.dropIf "internal" (String.startsWith "INTERNAL")) [ "INTERNAL x", "a@b.io" ]
    in
    String.join "," kept ++ ";" ++ String.join "," (List.map (\k -> k ++ "=" ++ String.fromInt (Scrub.countOf k report)) [ "internal", "email" ])


aiScrubBadPattern : String
aiScrubBadPattern =
    case Scrub.pattern "x" "([a-z" of
        Ok _ ->
            "compiled"

        Err e ->
            aiKind e
"#
        }
        "aidataset" => {
            r#"aiKind : Error.Error -> String
aiKind e =
    case e of
        Error.Error k _ ->
            Error.kindLabel k


aiSplitLetters : Dataset.SplitSpec -> String
aiSplitLetters spec =
    List.range 1 20
        |> List.map
            (\i ->
                case Dataset.splitOf spec ("k" ++ String.fromInt i) of
                    Dataset.Train ->
                        "T"

                    Dataset.Eval ->
                        "E"

                    Dataset.Test ->
                        "X"
            )
        |> String.concat


aiChat : List ( String, String ) -> Dataset.Chat
aiChat turns =
    { messages = List.map (\( r, c ) -> { role = r, content = c }) turns }


aiInspect : String
aiInspect =
    case Task.run (Dataset.inspect Dataset.limits (Dataset.fromList [ aiChat [ ( "user", "Hi" ), ( "assistant", "Hello" ) ], aiChat [ ( "user", "Bye" ), ( "assistant", "Goodbye" ) ] ])) of
        Ok r ->
            (if r.passed then "T" else "F") ++ "/" ++ String.fromInt r.rows ++ "/" ++ String.fromInt r.issueCount

        Err _ ->
            "E"


aiValidateBad : String
aiValidateBad =
    case Task.run (Dataset.validate Dataset.limits (Dataset.fromList [ aiChat [ ( "assistant", "first" ), ( "user", "" ) ] ])) of
        Ok _ ->
            "passed"

        Err e ->
            Maybe.withDefault "none" (Maybe.map Failure.code (Failure.fromError e)) ++ "/" ++ aiKind e


aiMissingFile : String
aiMissingFile =
    case Task.run (Dataset.countRows (Dataset.fromJsonLines "/no/such/dir/rows.jsonl")) of
        Ok _ ->
            "read"

        Err e ->
            Maybe.withDefault "none" (Maybe.map Failure.code (Failure.fromError e))
"#
        }
        "aipipeline" => {
            r#"aiPipeAnswer : String -> List Provider.Message -> Task Error Provider.ChatResponse
aiPipeAnswer adapter _ =
    Task.succeed
        { content =
            if String.contains "v2" adapter then
                "no"

            else
                "yes"
        , usage = { promptTokens = 1, completionTokens = 1, totalTokens = 2 }
        }


aiPipeSuite : Eval.Suite String
aiPipeSuite =
    Eval.suite "corpus"
        (\q -> [ Provider.user q ])
        [ { id = "a", input = "a", expect = Eval.Exact "yes", tags = [] } ]


aiPipe : Pipeline.Pipeline
aiPipe =
    Pipeline.pipeline "corpus"
        |> Pipeline.withDb (Db.open "sqlite" ":memory:")
        |> Pipeline.withSuite "corpus" (Pipeline.suiteWith (\a -> Provider.custom (aiPipeAnswer a)) aiPipeSuite)
        |> Pipeline.withTask "noop" (\_ -> Task.succeed ())


aiPipeMembers : String
aiPipeMembers =
    let
        m = Pipeline.members aiPipe
    in
    m.name ++ "/" ++ String.join "," m.suites ++ "/" ++ String.join "," m.tasks


aiPipeVerdict : String
aiPipeVerdict =
    case Task.run (Pipeline.evaluate aiPipe "corpus" Pipeline.evalRequest) of
        Ok o ->
            case o.verdict of
                Ok _ ->
                    "passed/" ++ o.candidate.candidate

                Err _ ->
                    "failed/" ++ o.candidate.candidate

        Err _ ->
            "E"


aiPipeUnknown : String
aiPipeUnknown =
    case Task.run (Pipeline.runTask aiPipe "nope" []) of
        Ok _ ->
            "ran"

        Err e ->
            Maybe.withDefault "?" (Maybe.map Failure.code (Failure.fromError e))


aiPipeUsage : String
aiPipeUsage =
    case Task.run (Pipeline.commandLineWith aiPipe [ "eval" ]) of
        Ok _ ->
            "ran"

        Err e ->
            if String.contains "usage: " (Error.toString e) then
                "U"

            else
                Error.toString e
"#
        }
        "aisynthetic" => {
            r#"aiKind : Error.Error -> String
aiKind e =
    case e of
        Error.Error k _ ->
            Error.kindLabel k


aiTable : List Provider.Message -> Task Error Provider.ChatResponse
aiTable messages =
    let
        n =
            List.length messages
    in
    Task.succeed
        { content = "[{\"prompt\":\"q" ++ String.fromInt (String.length (String.concat (List.map .content messages))) ++ "\",\"completion\":\"a long enough answer\"},{\"prompt\":\"short " ++ String.fromInt n ++ "\",\"completion\":\"no\"}]"
        , usage = { promptTokens = 1, completionTokens = 1, totalTokens = 2 }
        }


aiGen : Synthetic.Generator Dataset.Instruction
aiGen =
    Synthetic.generator "corpus" Dataset.instructionCodec
        |> Synthetic.withTopics [ "a", "bb", "ccc", "dddd" ]
        |> Synthetic.withPerCall 2
        |> Synthetic.withSeed 10
        |> Synthetic.withTarget 6


aiPlanSeeds : String
aiPlanSeeds =
    let
        planned =
            Synthetic.plan aiGen
    in
    String.fromInt (List.length planned) ++ ":" ++ String.join "," (List.map (\r -> String.fromInt r.seed) (List.take 3 planned))


aiSynthRun : Int -> String
aiSynthRun target =
    case Task.run (Synthetic.run (aiGen |> Synthetic.withTarget target |> Synthetic.withTeacher "table" (Provider.custom aiTable) |> Synthetic.withFilter "short" (\r -> String.length r.completion > 5))) of
        Ok g ->
            String.fromInt (List.length g.rows) ++ "/" ++ String.fromInt g.report.calls ++ "/" ++ String.fromInt (Dict.foldl (\_ v acc -> acc + v) 0 g.report.filtered) ++ "/" ++ (case g.report.stop of
                Synthetic.TargetReached -> "target"
                Synthetic.CallLimit -> "calls"
                Synthetic.BudgetReached -> "budget")

        Err _ ->
            "E"


aiSynthProse : String
aiSynthProse =
    case Task.run (Synthetic.run (aiGen |> Synthetic.withMaxCalls 2 |> Synthetic.withTeacher "prose" (Provider.custom (\_ -> Task.succeed { content = "no json", usage = { promptTokens = 1, completionTokens = 1, totalTokens = 2 } })))) of
        Ok g ->
            String.fromInt (List.length g.rows) ++ "/" ++ String.fromInt g.report.unparsed ++ "/" ++ (case g.report.stop of
                Synthetic.TargetReached -> "target"
                Synthetic.CallLimit -> "calls"
                Synthetic.BudgetReached -> "budget")

        Err _ ->
            "E"


aiSynthDown : String
aiSynthDown =
    case Task.run (Synthetic.run (aiGen |> Synthetic.withTeacher "down" (Provider.custom (\_ -> Task.fail (Error.unavailable "down"))))) of
        Ok _ ->
            "ok"

        Err e ->
            aiKind e


aiParse : String
aiParse =
    let
        count text =
            let
                ( rows, bad ) =
                    Synthetic.parseRows Dataset.instructionCodec text
            in
            String.fromInt (List.length rows) ++ "/" ++ String.fromInt bad
    in
    count "```json [{\"prompt\":\"a\",\"completion\":\"b\"}] ```" ++ ";" ++ count "no rows"
"#
        }
        "aieval" => {
            r#"aiEvalAnswer : List ( String, String ) -> List Provider.Message -> Task Error Provider.ChatResponse
aiEvalAnswer rows messages =
    case List.filter (\( q, _ ) -> List.any (\m -> m.content == q) messages) rows of
        ( _, a ) :: _ ->
            Task.succeed { content = a, usage = { promptTokens = 1, completionTokens = 1, totalTokens = 2 } }

        [] ->
            Task.fail (Error.unavailable "no answer")


aiEvalSuite : Eval.Suite String
aiEvalSuite =
    Eval.suite "corpus"
        (\q -> [ Provider.user q ])
        [ { id = "a", input = "a", expect = Exact "yes", tags = [] }
        , { id = "b", input = "b", expect = Contains "y", tags = [] }
        , { id = "c", input = "c", expect = Matches "^n", tags = [] }
        ]


aiEvalGood : List ( String, String )
aiEvalGood =
    [ ( "a", "yes" ), ( "b", "yes" ), ( "c", "no" ) ]


aiEvalBad : List ( String, String )
aiEvalBad =
    [ ( "a", "no" ), ( "b", "x" ), ( "c", "yes" ) ]


aiEvalPartial : List ( String, String )
aiEvalPartial =
    [ ( "a", "yes" ), ( "b", "yes" ) ]


aiEvalRun : List ( String, String ) -> Result Error Eval.Report
aiEvalRun rows =
    Task.run (Db.open "sqlite" ":memory:" |> Task.andThen (\db -> Eval.run db (Provider.custom (aiEvalAnswer rows)) aiEvalSuite))


aiEvalCounts : List ( String, String ) -> String
aiEvalCounts rows =
    case aiEvalRun rows of
        Ok r ->
            String.fromInt r.passed ++ "/" ++ String.fromInt r.failed ++ "/" ++ String.fromInt r.errors

        Err _ ->
            "E"


aiEvalGate : String
aiEvalGate =
    case aiEvalRun aiEvalGood of
        Ok r ->
            case Eval.check (Eval.thresholds |> Eval.withMinPassRate 1.0) r of
                Ok p ->
                    Eval.passedSuite p

                Err _ ->
                    "refused"

        Err _ ->
            "E"


aiEvalGateFail : String
aiEvalGateFail =
    case aiEvalRun aiEvalBad of
        Ok r ->
            case Eval.check (Eval.thresholds |> Eval.withMinPassRate 0.5) r of
                Ok _ ->
                    "passed"

                Err e ->
                    Maybe.withDefault "none" (Error.domain e) ++ "/" ++ (if Error.isRetryable e then "T" else "F")

        Err _ ->
            "E"


aiEvalCompare : String
aiEvalCompare =
    case ( aiEvalRun aiEvalGood, aiEvalRun aiEvalBad ) of
        ( Ok b, Ok c ) ->
            let
                cmp =
                    Eval.compare b c
            in
            String.fromInt cmp.regressions ++ "," ++ String.fromInt cmp.improvements ++ "," ++ String.fromInt (Math.round (cmp.mcnemarP * 1000.0))

        _ ->
            "E"


aiEvalJunit : String
aiEvalJunit =
    case aiEvalRun aiEvalBad of
        Ok r ->
            if String.contains "tests=\"3\" failures=\"3\" errors=\"0\"" (Eval.toJunit r) then
                "T"

            else
                "F"

        Err _ ->
            "E"
"#
        }
        "airegistry" => {
            r#"aiRegistryVersion : Registry.Version
aiRegistryVersion =
    { name = "support-lora"
    , number = 3
    , digest = ""
    , size = 0
    , format = "gguf"
    , method = "lora"
    , architecture = "qwen2"
    , base = ""
    , baseDigest = ""
    , dataset = ""
    , datasetDigest = ""
    , metadata = []
    , blocked = Nothing
    , onDevice = Nothing
    , createdAt = 0
    }


aiRegistryNames : String
aiRegistryNames =
    Registry.label aiRegistryVersion ++ " " ++ Registry.servedName aiRegistryVersion
"#
        }
        "aiserve" => {
            r#"aiServeLora : String
aiServeLora =
    Serve.vllmArgs "/h" (Serve.tier Serve.Vllm Serve.devBase |> Serve.withMaxAdapters 3)
        |> List.drop 4
        |> List.take 3
        |> String.join " "
"#
        }
        "aigooglecloud" => {
            r#"aiGoogleAccelerators : String
aiGoogleAccelerators =
    [ "g2-standard-4", "g2-standard-24", "n2-standard-4" ]
        |> List.map
               (\m ->
                   let
                       ( kind, n ) =
                           Google.accelerator m
                   in
                       kind ++ " " ++ String.fromInt n)
        |> String.join ","


aiGoogleLabels : String
aiGoogleLabels =
    [ "sky-run_1", "Upper", "", String.repeat 64 "a" ]
        |> List.map
               (\l ->
                   if Google.validLabel l then
                       "T"

                   else
                       "F")
        |> String.join ""


aiGoogleRefusals : String
aiGoogleRefusals =
    [ { status = 429, body = "{\"error\":{\"message\":\"Quota exceeded for aiplatform.googleapis.com/custom_model_training_nvidia_l4_gpus\"}}", request = "POST /v1/projects/p/locations/us-central1/customJobs" }
    , { status = 400, body = "{\"error\":{\"message\":\"The zone does not have enough resources available (ZONE_RESOURCE_POOL_EXHAUSTED)\"}}", request = "POST /v1/x" }
    , { status = 404, body = "{\"error\":{\"message\":\"not found\"}}", request = "GET /v1/x" }
    ]
        |> List.map
               (\r ->
                   Google.refused "L4" "us-central1" r
                       |> Failure.fromError
                       |> Maybe.map Failure.code
                       |> Maybe.withDefault "untyped")
        |> String.join " "
"#
        }
        "aitrain" => {
            r#"aiTrainStep : String
aiTrainStep =
    case Train.decodeEvent "{\"v\":1,\"type\":\"progress\",\"step\":7,\"total\":12,\"loss\":1.5}" of

        Ok (Just (Train.StepProgress p)) ->
            String.fromInt p.step ++ "/" ++ String.fromInt p.total

        _ ->
            "none"


aiTrainLines : List String
aiTrainLines =
    [ "{\"v\":1,\"type\":\"hello\",\"backend\":\"fake\",\"attempt\":0,\"resumeFrom\":0,\"totalSteps\":4}"
    , "{\"v\":1,\"type\":\"progress\",\"step\":3,\"total\":4,\"loss\":1.0}"
    , "{\"v\":1,\"type\":\"hello\",\"backend\":\"fake\",\"attempt\":1,\"resumeFrom\":2,\"totalSteps\":4}"
    , "{\"v\":1,\"type\":\"progress\",\"step\":4,\"total\":4,\"loss\":0.5}"
    , "{\"v\":1,\"type\":\"done\",\"step\":4,\"trainLoss\":0.5,\"valLoss\":0.6}"
    ]


aiTrainFold : String
aiTrainFold =
    let
        p =
            List.foldl
                (\l acc ->
                    case Train.decodeEvent l of

                        Ok (Just ev) ->
                            Train.foldProgress ev acc

                        _ ->
                            acc)
                (Train.emptyProgress "r")
                aiTrainLines
    in
        Train.statusText p.status ++ " " ++ String.fromInt p.step ++ " "
            ++ String.fromInt p.relaunches
            ++ " "
            ++ String.fromInt p.resumedFrom


aiTrainRefused : String
aiTrainRefused =
    case Train.decodeEvent "{\"v\":2,\"type\":\"progress\",\"step\":1}" of

        Err e ->
            Maybe.withDefault "none" (Maybe.map Failure.code (Failure.fromError e))

        Ok _ ->
            "accepted"
"#
        }
        "aidevice" => {
            r#"aiDeviceOffer : Device.Offer
aiDeviceOffer =
    { slot = "chat"
    , placement = Device.Auto
    , model = { label = "m.gguf", sha256 = "aa", bytes = 400, url = "/_sky/ai/blob/aa" }
    , adapter = Just { label = "a.gguf", sha256 = "bb", bytes = 20, url = "/_sky/ai/blob/bb" }
    , context = 2048
    , threads = 0
    , gpuLayers = -1
    , maxDownloadBytes = 1000
    , backends = [ Device.Native, Device.WebGpu, Device.WasmCpu ]
    , metered = False
    , server = True
    , here = False
    , refused = Nothing
    }


aiDeviceCaps : Device.Capabilities
aiDeviceCaps =
    { platform = "browser"
    , backends = [ { backend = Device.WebGpu, maxModelBytes = 1000, gpu = True }, { backend = Device.WasmCpu, maxModelBytes = 1000, gpu = False } ]
    , unsupported = []
    , storageAvailableBytes = 10000
    , metered = False
    , ready = [ "aa", "bb" ]
    , failed = []
    }


aiDeviceWhere : Device.Capabilities -> String
aiDeviceWhere caps =
    case Device.decide caps aiDeviceOffer 10 of

        Device.OnDevice b ->
            "device:" ++ Device.backendText b

        Device.NeedsDownload b n ->
            "download:" ++ Device.backendText b ++ ":" ++ String.fromInt n

        Device.OnServer _ ->
            "server"

        Device.Refused f ->
            Failure.code f


aiDeviceOfferPlacement : String
aiDeviceOfferPlacement =
    case Device.decodeOffer "{\"slot\":\"chat\",\"placement\":\"auto\",\"model\":{\"label\":\"m\",\"sha256\":\"aa\",\"bytes\":1,\"url\":\"/x\"},\"context\":2048,\"maxDownloadBytes\":10,\"backends\":[\"wasm-cpu\"],\"metered\":false,\"server\":true,\"here\":false}" of

        Ok o ->
            Device.placementText o.placement

        Err _ ->
            "unreadable"


aiDeviceRefusal : String
aiDeviceRefusal =
    case Device.decide { aiDeviceCaps | ready = [], storageAvailableBytes = 100 } { aiDeviceOffer | placement = Device.DeviceOnly, server = False } 10 of

        Device.Refused f ->
            Failure.code f

        _ ->
            "not refused"
"#
        }
        "aistore" => {
            r#"aiStoreSignature : String
aiStoreSignature =
    (Store.signV4
        { method = "GET"
        , host = "examplebucket.s3.amazonaws.com"
        , path = "/test.txt"
        , query = ""
        , headers =
            [ ( "Host", "examplebucket.s3.amazonaws.com" )
            , ( "Range", "bytes=0-9" )
            , ( "x-amz-content-sha256", Crypto.sha256 "" )
            , ( "x-amz-date", "20130524T000000Z" )
            ]
        , payloadHash = Crypto.sha256 ""
        , region = "us-east-1"
        , service = "s3"
        , amzDate = "20130524T000000Z"
        , accessKey = "AKIAIOSFODNN7EXAMPLE"
        , secretKey = Secret.fromString (String.join "" [ "wJalrXUtnFEMI/K7MDENG/", "bPxRfiCYEXAMPLEKEY" ])
        }
    ).signature


aiStoreLocation : String
aiStoreLocation =
    case Store.fromUrl "gs://models/reg/" of
        Ok st ->
            Store.location st

        Err _ ->
            "E"


aiStoreRefused : String
aiStoreRefused =
    case Store.fromUrl "ftp://models/reg" of
        Ok _ ->
            "accepted"

        Err e ->
            Maybe.withDefault "none" (Error.domain e) ++ "/" ++ (if Error.isRetryable e then "T" else "F")
"#
        }
        "ailocal" => {
            r#"aiSpecShape : String
aiSpecShape =
    let
        st =
            Local.model Local.devModel
                |> Local.withContext 4096
                |> Local.withParallel 3
                |> Local.withIdleUnload 0
                |> Local.settings

        num m =
            case m of
                Just n ->
                    String.fromInt n

                Nothing ->
                    "-"
    in
    num st.context ++ "," ++ num st.parallel ++ "," ++ num st.idleUnloadSeconds ++ "," ++ (if st.embeddings then "T" else "F")


aiSpecEmbeddings : String
aiSpecEmbeddings =
    if (Local.settings (Local.withEmbeddings (Local.model Local.devModel))).embeddings then
        "T"

    else
        "F"


aiUnpinnedFit : String
aiUnpinnedFit =
    case Task.run (Local.fit (Local.model (Local.fromReference "hf:org/repo/m.gguf"))) of
        Ok _ ->
            "ok"

        Err _ ->
            "E"


aiUnpinnedFetch : String
aiUnpinnedFetch =
    case Task.run (Local.fetch (Local.fromReference "file:/nowhere.gguf")) of
        Ok _ ->
            "ok"

        Err _ ->
            "E"
"#
        }
        "office" => {
            r#"cellStr : Xlsx.Cell -> String
cellStr c =
    case c of
        Xlsx.Empty ->
            "_"

        Xlsx.Text t ->
            t

        Xlsx.Number f ->
            String.fromFloat f

        Xlsx.Boolean b ->
            if b then
                "T"

            else
                "F"

        Xlsx.Date d ->
            String.fromInt d.year ++ "-" ++ String.fromInt d.month ++ "-" ++ String.fromInt d.day ++ " " ++ String.fromInt d.hour ++ ":" ++ String.fromInt d.minute

        Xlsx.Formula f _ ->
            "=" ++ f

        Xlsx.Failure e ->
            e


rows1 : List (List Xlsx.CellSpec) -> Result Error String
rows1 rows =
    Xlsx.write [ Xlsx.sheet "S" rows ]
        |> Result.andThen Xlsx.read
        |> Result.map (\b -> String.join ";" (List.map (\r -> String.join "," (List.map cellStr r)) (List.concatMap .rows b.sheets)))


docText : List Docx.Block -> Result Error String
docText blocks =
    Docx.write blocks
        |> Result.andThen Docx.read
        |> Result.map (\bs -> String.replace "\n" "/" (Docx.toText bs))
"#
        }
        "zip" => {
            "entries : List Zip.Entry -> String\nentries es =\n    String.join \",\" (List.map (\\e -> e.path ++ \"=\" ++ e.bytes) es)\n"
        }
        "qr" => {
            r#"tf : Bool -> String
tf b =
    if b then
        "T"

    else
        "F"


qrFinder : String
qrFinder =
    Qr.encode Qr.Medium "HELLO WORLD"
        |> Result.map (\c -> tf (Qr.isDark 0 0 c && Qr.isDark 6 6 c && not (Qr.isDark 1 1 c) && Qr.isDark 3 3 c))
        |> Result.withDefault "E"
"#
        }
        "audit" => {
            r#"auditFields : String
auditFields =
    let
        e =
            Audit.event "ada" "invoice.void" "invoice:42" Audit.Success
                |> Audit.withSource "203.0.113.9"
                |> Audit.withRequestId "r1"
    in
    String.join ";" [ e.actor, e.action, e.target, e.source, e.requestId, String.join "," (List.map (\( k, _ ) -> k) e.detail) ]


auditDetail : String
auditDetail =
    let
        e =
            Audit.event "ada" "x" "t" Audit.Denied
                |> Audit.withDetail "reason" "dup"
                |> Audit.withDetail "reason" "late"
    in
    String.join "," (List.map (\( k, v ) -> k ++ "=" ++ v) e.detail)


auditEmpty : String
auditEmpty =
    let
        e =
            Audit.event "" "" "" Audit.Failure
    in
    String.join ";" [ e.actor, e.source, e.requestId, String.fromInt (List.length e.detail) ]
"#
        }
        "passkey" => {
            r#"passkeyRp : String
passkeyRp =
    let
        rp =
            Passkey.relyingParty "app.example.com" "Acme" [ "https://app.example.com" ]
    in
    String.join ";" [ rp.id, rp.name, String.join "," rp.origins ]
"#
        }
        _ => "",
    }
}

/// Extra imports a surface's battery needs beyond its own module.
fn extra_imports(slug: &str) -> &'static [&'static str] {
    match slug {
        // The Money battery states amounts and FX rates as `Decimal`s.
        "money" => &["Std.Decimal as Dec"],
        // `Result.mapError` is asserted against `Error.toString`, and `errInt`
        // is built with `Error.io`.
        "result" => &["Sky.Core.Error as Error"],
        // The AEAD keys are `Sky.Core.Secret` since the Secret migration; the
        // battery builds them with `Secret.unsafeFromString`. Every encrypt /
        // seal is a `Task` since v0.27.0 (it draws a random nonce), bridged
        // with `Task.run`.
        "crypto" => &["Sky.Core.Secret as Secret", "Sky.Core.Task as Task"],
        // `Jwt.hs256` takes a `Secret` signing key (Secret migration); the
        // battery wraps the literal key with `Secret.unsafeFromString`.
        "jwt" => &["Sky.Core.Secret as Secret"],
        // `Result.map` lifts a projection over a decode result, so a failure
        // stays a failure instead of being papered over by a default.
        "codec" => &[
            "Sky.Core.Result as Result",
            "Sky.Core.Json.Encode as Encode",
        ],
        // `Std.Money` needs `Decimal` only through its own re-exports; the
        // battery uses the `Currency` constructors, which `Std.Money` exposes.
        _ => &[],
    }
}

// ---------------------------------------------------------------------------
// Assembling a Family-S case
// ---------------------------------------------------------------------------

/// How a surface is imported and what qualifier the battery uses.
///
/// `Std.Decimal` is imported `as Dec` and `Sky.Core.Json.Encode` `as Encode`
/// because their last segments (`Decimal`, `Encode`) either collide with the
/// TYPE name the module exports or are too generic to read. Both are real
/// import shapes a user writes, so exercising them here is not a compromise.
fn import_alias(module: &str) -> Option<&'static str> {
    match module {
        "Std.Decimal" => Some("Dec"),
        "Sky.Core.Json.Encode" => Some("Encode"),
        _ => None,
    }
}

/// The `exposing (...)` clause a surface's battery needs.
///
/// Qualified access (`Money.format`) comes free with a plain import, but a
/// **constructor** does not: `USD`, `HttpStatus`, `Io` are values of a union the
/// module exports, and they only enter scope through an explicit
/// `exposing (Type(..))`. Discovered by the first build sweep of this family,
/// which failed six cases with `Undefined name: USD` / `NotFound` /
/// `HttpStatus` — a real property of the language the batteries now respect.
fn import_exposing(module: &str) -> Option<&'static str> {
    match module {
        // `Currency(..)` for the 59 currency constructors; `Money(..)` so the
        // `List Money` fixture can name the type.
        "Std.Money" => Some("Money(..), Currency(..)"),
        // `ErrorKind(..)` for `kindLabel Io`; `ErrorDetails(..)` for
        // `withDetails (HttpStatus 404)`.
        "Sky.Core.Error" => Some("ErrorKind(..), ErrorDetails(..)"),
        // `Codec` so the fixture can name the type; `Shape(..)` / `ColType(..)`
        // so `Codec.shape`'s result can be taken apart at all.
        "Std.Codec" => Some("Codec, Shape(..), ColType(..)"),
        // `Element(..)` so the Markdown case can FOLD the tree rather than
        // asserting a rendered string — which is what makes the `Raw`-node
        // count (the security promise) statable.
        "Std.Ui" => Some("Element(..)"),
        // The batteries name streams, exit statuses, signals and changes by
        // their constructors.
        "Sky.Core.Process" => Some("Stream(..), ExitStatus(..), Signal(..)"),
        // The canvas battery builds paths from the command constructors.
        "Std.Ui.Canvas" => Some("PathCommand(..)"),
        "Std.Watch" => Some("Change(..)"),
        // The fixture names the `Array` type.
        "Sky.Core.Array" => Some("Array"),
        // The AI failure battery builds failures from their constructors.
        "Std.Ai.Failure" => Some("Failure(..)"),
        "Std.Ai.Eval" => Some("Expect(..)"),
        // The breaker battery matches on the state constructors.
        "Std.Breaker" => Some("Breaker, State(..)"),
        _ => None,
    }
}

fn import_line(module: &str) -> String {
    let alias = import_alias(module)
        .map(|a| format!(" as {a}"))
        .unwrap_or_default();
    let exposing = import_exposing(module)
        .map(|e| format!(" exposing ({e})"))
        .unwrap_or_default();
    format!("import {module}{alias}{exposing}\n")
}

/// Build the `stdlib_edge` case at `(surface, edge)`.
///
/// The battery becomes one `sN : String` top-level binding per item — rather
/// than a single deeply-nested expression — so a red case names the item that
/// went wrong in its diff position, and so no item's layout can disturb its
/// neighbour's.
pub fn stdlib_edge(a: &Assignment) -> (Body, String) {
    let slug = a.get(SURFACE);
    let edge = a.get(EDGE);
    let sf = surface(slug);
    let checks = battery(slug, edge);
    assert!(
        !checks.is_empty(),
        "stdlib_edge: surface {slug:?} has no battery at edge {edge:?}; the point \
         should have been filtered by axes::admissible, and a case with nothing \
         to assert is exactly the vacuity this corpus exists to prevent"
    );

    let mut imports = import_line(sf.module);
    for m in sf.also {
        // An `also` entry that already carries its own `as` alias is written
        // verbatim; a bare module path goes through `import_line` so any
        // `exposing (…)` clause it needs (`Std.Ui exposing (Element(..))`)
        // applies to it exactly as it does to the surface's own module.
        if m.contains(" as ") {
            imports.push_str(&format!("import {m}\n"));
        } else {
            imports.push_str(&import_line(m));
        }
    }
    for m in extra_imports(slug) {
        imports.push_str(&format!("import {m}\n"));
    }

    let mut decls = String::new();
    let fx = fixtures(slug);
    if !fx.is_empty() {
        decls.push_str(fx);
        decls.push_str("\n\n");
    }
    for (n, c) in checks.iter().enumerate() {
        decls.push_str(&format!("s{n} : String\ns{n} =\n    {}\n\n\n", c.body));
    }

    let items: Vec<String> = (0..checks.len()).map(|n| format!("s{n}")).collect();
    let check = format!(
        "String.join \"|\"\n        [ {}\n        ]",
        items.join("\n        , ")
    );

    let expected: Vec<&str> = checks.iter().map(|c| c.expect.as_str()).collect();
    (
        Body {
            imports,
            decls,
            check,
        },
        expected.join("|"),
    )
}

// ---------------------------------------------------------------------------
// stdlib_import — the import-shape stratum, against REAL stdlib modules
// ---------------------------------------------------------------------------

/// The value a shadowing local returns. Chosen here, before any compiler runs.
const SHADOWED: i64 = 99;

/// Build the `stdlib_import` case at `(import_shape, shadow)`.
///
/// v2 §3.1: *"a generated hostile module graph that collides against fictional
/// stdlib names cannot reproduce #164 or the fieldset collision, both of which
/// required real stdlib names in scope."* The existing `import_shape` stratum
/// collides two LOCAL names and `witness.rs` records that its `collision` axis
/// is therefore **inert**. This one collides against `Sky.Core.String.length`
/// and `Sky.Core.List.length` — two real stdlib modules that genuinely export
/// the same bare name — and against a local definition of that same name.
///
/// The three `shadow` values produce three DIFFERENT programs with three
/// different generator-predicted values, so this stratum witnesses its
/// axis-under-test by emit-shape and asserts class-V values at the same time.
/// What a `stdlib_import` point compiles to.
///
/// Most points are one module carrying a [`Body`]; the ambiguity point is a
/// module GRAPH and expects a rejection, so the two shapes are distinguished
/// here rather than by a sentinel value inside `Body`.
pub enum ImportCase {
    /// One module, built from `body`, expected to print `stdout`.
    Single { body: Body, stdout: String },
    /// A module graph, expected to be REJECTED.
    Graph {
        modules: Vec<(String, String)>,
        entry: String,
        expect: Expect,
    },
}

/// The accepted TWIN for a `stdlib_import` case that expects rejection.
///
/// Family R's `every_reject_row_declares_a_twin` covers this stratum too, and
/// the rule earns its reach: without a twin, "the compiler rejected it" is
/// satisfied just as well by a compiler that rejects every two-module graph.
///
/// The twin here is the ambiguity case with the ambiguity REMOVED — `Ambig.Beta`
/// stops exposing `label`, so exactly one binding is in scope and the program
/// must compile and print `ALPHA`. Everything else is byte-identical, so a twin
/// failure means the graph shape is broken, not that ambiguity was detected.
///
/// Returns `None` for the accepting cases, which need no twin: they ARE the
/// positive evidence.
pub fn import_twin(a: &Assignment) -> Option<Vec<(String, String)>> {
    if a.get(SHADOW) != "ambiguous_exposing_all" {
        return None;
    }
    Some(vec![
        (
            "Ambig.Alpha".to_string(),
            "module Ambig.Alpha exposing (..)\n\n\
             import Sky.Core.Prelude exposing (..)\n\n\n\
             label : String\nlabel =\n    \"ALPHA\"\n"
                .to_string(),
        ),
        (
            "Ambig.Beta".to_string(),
            // Exposes something ELSE, so `label` has exactly one binding.
            "module Ambig.Beta exposing (other)\n\n\
             import Sky.Core.Prelude exposing (..)\n\n\n\
             other : String\nother =\n    \"BETA\"\n"
                .to_string(),
        ),
        (
            "Main".to_string(),
            "module Main exposing (main)\n\n\
             import Sky.Core.Prelude exposing (..)\n\
             import Std.Log exposing (println)\n\
             import Ambig.Alpha exposing (..)\n\
             import Ambig.Beta exposing (..)\n\n\n\
             main =\n    println label\n"
                .to_string(),
        ),
    ])
}

pub fn stdlib_import(a: &Assignment) -> ImportCase {
    let shape = a.get(IMPORT_SHAPE);
    let shadow = a.get(SHADOW);

    // ---- the ambiguity point ---------------------------------------------
    //
    // Two modules, both `exposing (..)`, both exporting `label : String`. The
    // reference is unqualified, so it names both. The correct answer is a
    // diagnostic; what happens today is that the LAST import silently wins, so
    // the value the program computes is a function of import ORDER. See
    // `gen::blocked_reason` for the measurement and `corpus/repro/` for the
    // hand-written reproduction.
    if shadow == "ambiguous_exposing_all" {
        let module = |name: &str, value: &str| {
            (
                name.to_string(),
                format!(
                    "module {name} exposing (..)\n\n\
                     import Sky.Core.Prelude exposing (..)\n\n\n\
                     label : String\nlabel =\n    \"{value}\"\n"
                ),
            )
        };
        let main = "module Main exposing (main)\n\n\
                    import Sky.Core.Prelude exposing (..)\n\
                    import Std.Log exposing (println)\n\
                    import Ambig.Alpha exposing (..)\n\
                    import Ambig.Beta exposing (..)\n\n\n\
                    main =\n    println label\n";
        return ImportCase::Graph {
            modules: vec![
                module("Ambig.Alpha", "ALPHA"),
                module("Ambig.Beta", "BETA"),
                ("Main".to_string(), main.to_string()),
            ],
            entry: "Main".to_string(),
            // The runner's verdict is rejection-vs-acceptance; the code names
            // the diagnostic the ambiguity is now reported under.
            expect: Expect::Reject {
                code: "E1012".to_string(),
            },
        };
    }

    // How `Sky.Core.String` enters scope, and the qualifier (or bare name) the
    // case reads `length` through.
    let (import, read_len): (String, String) = match shape {
        "plain" => ("import Sky.Core.String\n".into(), "String.length".into()),
        "aliased" => (
            "import Sky.Core.String as Str\n".into(),
            "Str.length".into(),
        ),
        // #164's regression shape: the alias is NOT the module's last segment,
        // which is what broke a real app when a qualifier heuristic "fixed" the
        // original bug.
        "alias_not_last_segment" => (
            "import Sky.Core.String as Core\n".into(),
            "Core.length".into(),
        ),
        "exposing_list" => (
            "import Sky.Core.String exposing (length)\n".into(),
            "length".into(),
        ),
        "exposing_all" => (
            "import Sky.Core.String exposing (..)\n".into(),
            "length".into(),
        ),
        other => panic!("stdlib_import: unknown shape {other:?}"),
    };

    let mut imports = import;
    let mut decls = String::new();
    let mut items: Vec<(String, String)> = Vec::new();

    match shadow {
        "none" => {
            items.push((format!("String.fromInt ({read_len} \"abc\")"), "3".into()));
        }
        // A local top-level binding with the SAME bare name as the imported
        // symbol. The qualified read must still reach the module; the bare read
        // must reach the local. Only admissible where the import does not also
        // bind the bare name (see `axes::admissible`), because a local
        // definition competing with an explicitly-exposed import is a language
        // question this generator does not get to answer for itself.
        "local_shadow" => {
            decls.push_str(&format!(
                "length : String -> Int\nlength _ =\n    {SHADOWED}\n\n\n"
            ));
            items.push((format!("String.fromInt ({read_len} \"abc\")"), "3".into()));
            items.push((
                "String.fromInt (length \"abc\")".into(),
                SHADOWED.to_string(),
            ));
        }
        // Two REAL stdlib modules that both export `length`, both in scope
        // under the same import shape, both read through their own qualifier.
        // This is the stdlib-name-collision class, with real names.
        "cross_stdlib" => {
            imports.push_str(&match shape {
                "plain" => "import Sky.Core.List\n".to_string(),
                "aliased" => "import Sky.Core.List as Lst\n".to_string(),
                "alias_not_last_segment" => "import Sky.Core.List as Seq\n".to_string(),
                "exposing_list" => "import Sky.Core.List exposing (reverse)\n".to_string(),
                "exposing_all" => "import Sky.Core.List exposing (..)\n".to_string(),
                _ => unreachable!(),
            });
            let list_len = match shape {
                "aliased" => "Lst.length",
                "alias_not_last_segment" => "Seq.length",
                _ => "List.length",
            };
            // BOTH reads are QUALIFIED here, including under the `exposing`
            // shapes where `read_len` would otherwise be the bare name.
            //
            // That is not a convenience. With `Sky.Core.String exposing (..)`
            // and `Sky.Core.List exposing (..)` both in scope, the bare name
            // `length` is exported by both modules, so it is AMBIGUOUS and the
            // compiler now rejects it with `[E1012]` (doc 05 §6b). These cases
            // assert a VALUE, so they must not be written in a form the language
            // rejects; the ambiguity itself is asserted by the
            // `ambiguous_exposing_all` case above and by
            // `rust/crates/ty/tests/reject/corpus/ambiguous_unqualified_name.sky`.
            let string_len = match shape {
                "aliased" => "Str.length",
                "alias_not_last_segment" => "Core.length",
                _ => "String.length",
            };
            items.push((
                format!("String.fromInt ({string_len} \"abcd\")"),
                "4".into(),
            ));
            items.push((
                format!("String.fromInt ({list_len} [ 1, 2, 3 ])"),
                "3".into(),
            ));
        }
        other => panic!("stdlib_import: unknown shadow {other:?}"),
    }

    for (n, (expr, _)) in items.iter().enumerate() {
        decls.push_str(&format!("s{n} : String\ns{n} =\n    {expr}\n\n\n"));
    }
    let names: Vec<String> = (0..items.len()).map(|n| format!("s{n}")).collect();
    let check = format!(
        "String.join \"/\"\n        [ {}\n        ]",
        names.join("\n        , ")
    );
    let expected: Vec<&str> = items.iter().map(|(_, e)| e.as_str()).collect();

    ImportCase::Single {
        body: Body {
            imports,
            decls,
            check,
        },
        stdout: expected.join("/"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Read a stdlib module's `exposing (...)` list from source.
    ///
    /// Deliberately the SOURCE and not a hand-copied table: the coverage claim
    /// is only worth something if it drifts when the stdlib does, and a table
    /// checked in beside the batteries would not.
    fn exposing(root: &std::path::Path, module: &str) -> Option<Vec<String>> {
        let p = root
            .join("sky-stdlib")
            .join(module.replace('.', "/"))
            .with_extension("sky");
        let src = std::fs::read_to_string(p).ok()?;
        let head = src.split_once(&format!("module {module} exposing"))?.1;
        // `exposing (..)` re-exports everything; no list to check against.
        let body = head.split_once('(')?.1;
        let mut depth = 1i32;
        let mut list = String::new();
        for ch in body.chars() {
            match ch {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
            list.push(ch);
        }
        if list.trim() == ".." {
            return None;
        }
        Some(
            list.split(',')
                .map(|s| s.trim().trim_end_matches("(..)").trim().to_string())
                .filter(|s| !s.is_empty() && !s.starts_with("--"))
                .collect(),
        )
    }

    fn repo_root() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(3)
            .expect("repo root")
            .to_path_buf()
    }

    /// Every `covers` tag must name a symbol its module actually exposes.
    ///
    /// Without this a battery could claim coverage of `String.slugify` — a real
    /// kernel name that `Sky.Core.String` does not export — and the coverage
    /// report would count it. A coverage numerator that can name things the
    /// denominator does not contain is not a measurement.
    #[test]
    fn every_covers_tag_names_a_symbol_its_module_exposes() {
        let root = repo_root();
        let mut unknown = Vec::new();
        for (module, sym) in covered_symbols() {
            // `kernel:<Pseudo>` names a kernel pseudo-module, which has no
            // `.sky` source and therefore no `exposing` list to contradict.
            // Those tags are checked against `hir` instead — see
            // `every_kernel_covers_tag_is_advertised_by_hir`, which is exactly
            // as strong: a typo fails there.
            if module.starts_with("kernel:") {
                continue;
            }
            let Some(list) = exposing(&root, &module) else {
                // `exposing (..)` — every top-level declaration is public, so
                // there is no list to contradict.
                continue;
            };
            if !list.iter().any(|n| *n == sym) {
                unknown.push(format!("{module}.{sym}"));
            }
        }
        assert!(
            unknown.is_empty(),
            "these `covers` tags name symbols their module does not expose: {unknown:?}"
        );
    }

    /// Every `Kernel.<Pseudo>.<name>` tag must name a member `hir` actually
    /// advertises for that pseudo-module.
    ///
    /// This is the kernel half of the `covers`-tag contract, and it is the
    /// mechanism that makes those symbols COUNTABLE rather than merely
    /// asserted: a tag that named nothing would previously have been mapped to
    /// `Sky.Core.Prelude`, a module no inventory contains, and would have
    /// vanished from both the numerator and the denominator without a word.
    #[test]
    fn every_kernel_covers_tag_is_advertised_by_hir() {
        let inv = kernel_inventory();
        let mut unknown = Vec::new();
        for (module, sym) in covered_symbols() {
            let Some(pseudo) = module.strip_prefix("kernel:") else {
                continue;
            };
            match inv.get(pseudo) {
                Some(members) if members.contains(&sym) => {}
                _ => unknown.push(format!("{pseudo}.{sym}")),
            }
        }
        assert!(
            unknown.is_empty(),
            "these `Kernel.*` covers tags name members no kernel pseudo-module \
             advertises (hir::KERNEL_FUNCTIONS): {unknown:?}"
        );
    }

    /// Both halves of every [`ROUTED_ONLY_KERNEL_MEMBERS`] row are checked, so
    /// the row cannot rot into a lie in either direction: the member must still
    /// be ROUTED by the lowerer (or the assertion is aimed at nothing), and it
    /// must still be UNADVERTISED by `hir` (or the row is stale and the symbol
    /// belongs in the ordinary inventory).
    #[test]
    fn every_routed_only_member_is_really_routed_and_really_unadvertised() {
        for (pseudo, member) in ROUTED_ONLY_KERNEL_MEMBERS {
            assert!(
                lower::kernel::kernel_go_name_opt(pseudo, member).is_some(),
                "{pseudo}.{member} is declared routed-only but `lower::kernel` \
                 does not route it — the row names nothing"
            );
            let advertised = hir::kernel_functions(pseudo).map_or(false, |ms| ms.contains(member));
            assert!(
                !advertised,
                "{pseudo}.{member} IS advertised by hir::KERNEL_FUNCTIONS now — \
                 delete the ROUTED_ONLY_KERNEL_MEMBERS row; the drift it records \
                 has been closed"
            );
        }
    }

    /// The four symbols the ledger's gap list named — `toString`, `modBy`,
    /// `compare`, `negate` — are asserted AND countable. (`compare` is Sky
    /// source in `Sky.Core.Basics` since v0.35.0, so the kernel check covers
    /// the other three.)
    ///
    /// They were the worked example of a denominator that omits real symbols:
    /// asserted by Family S, tagged `Prelude.*`, mapped to a module that is in
    /// no inventory, and therefore invisible to every number the ledger prints.
    /// This test is what stops that regressing to invisible again.
    #[test]
    fn the_four_uncountable_basics_are_now_counted() {
        let covered = covered_symbols();
        for sym in ["toString", "modBy", "negate"] {
            assert!(
                covered.contains(&("kernel:Basics".to_string(), sym.to_string())),
                "`{sym}` is a kernel `Basics` member Family S asserts, but it is \
                 not attributed to the kernel namespace — so no denominator can \
                 see it"
            );
        }
        // And the inventory that divides them is non-empty and real.
        let inv = kernel_inventory();
        let basics = inv
            .get("Basics")
            .expect("hir advertises a `Basics` pseudo-module");
        for sym in ["toString", "modBy", "negate"] {
            assert!(
                basics.contains(sym),
                "hir no longer advertises Basics.{sym}"
            );
        }
    }

    /// The coverage claim is non-trivial: the batteries assert something about
    /// a substantial number of distinct public symbols. A regression that
    /// emptied the tables would otherwise leave every other test green — they
    /// all quantify over whatever the tables happen to contain.
    #[test]
    fn the_coverage_claim_is_not_empty() {
        let covered = covered_symbols();
        assert!(
            covered.len() >= 250,
            "Family S asserts against only {} distinct (module, symbol) pairs; \
             the tables have shrunk and the coverage claim with them",
            covered.len()
        );
        // …and it spans every surface, not just the big ones.
        for s in SURFACES {
            let owner = if s.slug == "json" {
                "Sky.Core.Json."
            } else {
                s.module
            };
            assert!(
                covered.iter().any(|(m, _)| m.starts_with(owner)),
                "surface {} contributes no covered symbol",
                s.slug
            );
        }
    }

    /// Every surface's module path must be a module that actually exists in
    /// `sky-stdlib/`. A battery aimed at a module that is not there would fail
    /// as a build error rather than as the coverage claim it is.
    #[test]
    fn every_surface_names_a_real_stdlib_module() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(3)
            .expect("repo root")
            .to_path_buf();
        for s in SURFACES {
            let p = root
                .join("sky-stdlib")
                .join(s.module.replace('.', "/"))
                .with_extension("sky");
            assert!(
                p.exists(),
                "surface {:?} names module {:?}, which is not at {}",
                s.slug,
                s.module,
                p.display()
            );
        }
    }

    /// Surface slugs are unique, and every slug is a value of the `surface`
    /// axis. A slug in one and not the other silently drops a whole module
    /// from the corpus.
    #[test]
    fn surface_slugs_match_the_axis_exactly() {
        let slugs: std::collections::BTreeSet<&str> = SURFACES.iter().map(|s| s.slug).collect();
        assert_eq!(slugs.len(), SURFACES.len(), "duplicate surface slug");
        let axis: std::collections::BTreeSet<&str> = SURFACE.values.iter().copied().collect();
        assert_eq!(
            slugs, axis,
            "the `surface` axis and the SURFACES table disagree"
        );
    }

    /// No battery item may contain the separator the case joins on, in either
    /// its expression or its expected value — a `|` inside a value would shift
    /// every later item's diff position and make a red case unreadable.
    #[test]
    fn no_expected_value_contains_the_join_separator() {
        for s in SURFACES {
            for e in EDGE.values {
                for c in battery(s.slug, e) {
                    assert!(
                        !c.expect.contains('|'),
                        "{}/{}: expected value {:?} contains the join separator",
                        s.slug,
                        e,
                        c.expect
                    );
                }
            }
        }
    }

    /// No expectation may start or end with whitespace.
    ///
    /// The runner compares `stdout.trim()`, so an item whose expected value has
    /// a leading or trailing space is UNSTATEABLE when it lands first or last
    /// in the join order — the case goes red with the compiler in the right and
    /// the assertion in the wrong. `Error.toString (Error.io "")` hit exactly
    /// this on the family's first full run. Anchor the space with a visible
    /// character (`++ "."`) rather than dropping the assertion.
    #[test]
    fn no_expected_value_has_leading_or_trailing_whitespace() {
        for s in SURFACES {
            for e in EDGE.values {
                for c in battery(s.slug, e) {
                    assert_eq!(
                        c.expect.trim(),
                        c.expect,
                        "{}/{}: expected value {:?} has leading/trailing whitespace, \
                         which `stdout.trim()` erases",
                        s.slug,
                        e,
                        c.expect
                    );
                }
            }
        }
    }

    /// Every admissible point has at least one assertion, and every
    /// inadmissible point has none. This is the anti-vacuity invariant: a case
    /// that asserts nothing would still build, still run, and still report
    /// GREEN.
    #[test]
    fn admissibility_agrees_with_the_batteries() {
        for s in SURFACES {
            for e in EDGE.values {
                let n = battery(s.slug, e).len();
                let a = Assignment::new().with(SURFACE, s.slug).with(EDGE, e);
                let adm = admissible("stdlib_edge", &a);
                assert_eq!(
                    adm,
                    n > 0,
                    "surface {} edge {e}: admissible = {adm} but battery has {n} item(s)",
                    s.slug
                );
            }
        }
    }

    /// Every surface must have a `nominal` battery — the neutral value the
    /// witness gate compares against. Without it the gate has no baseline to
    /// build and would report the case as un-witnessable rather than as
    /// mis-declared.
    #[test]
    fn every_surface_has_a_nominal_battery() {
        for s in SURFACES {
            assert!(
                !battery(s.slug, "nominal").is_empty(),
                "surface {} has no `nominal` battery to neutralise against",
                s.slug
            );
        }
    }

    /// The whole point, stated as a test: a Family-S case's expected output is
    /// the concatenation of per-item expectations the GENERATOR chose, and it
    /// is never empty.
    #[test]
    fn every_case_carries_a_generator_constructed_expectation() {
        for s in SURFACES {
            for e in EDGE.values {
                let a = Assignment::new().with(SURFACE, s.slug).with(EDGE, e);
                if !admissible("stdlib_edge", &a) {
                    continue;
                }
                let (body, expected) = stdlib_edge(&a);
                assert!(!expected.is_empty(), "{}/{e}: empty expectation", s.slug);
                assert!(
                    body.check.contains("String.join"),
                    "{}/{e}: check does not join its items",
                    s.slug
                );
                assert_eq!(
                    expected.split('|').count(),
                    battery(s.slug, e).len(),
                    "{}/{e}: expectation has a different item count than the battery",
                    s.slug
                );
            }
        }
    }

    /// The `stdlib_import` stratum's three `shadow` values must produce three
    /// DIFFERENT expected values at the same import shape. If they did not, the
    /// axis would be inert — which is the defect `witness.rs` records against
    /// the older `import_shape` stratum, and this stratum exists to not repeat.
    #[test]
    fn the_shadow_axis_is_not_inert() {
        for shape in IMPORT_SHAPE.values {
            let mut seen = std::collections::BTreeSet::new();
            for sh in SHADOW.values {
                let a = Assignment::new().with(IMPORT_SHAPE, shape).with(SHADOW, sh);
                if !admissible("stdlib_import", &a) {
                    continue;
                }
                let expected = match stdlib_import(&a) {
                    ImportCase::Single { stdout, .. } => stdout,
                    // The rejection point asserts a diagnostic, not a value;
                    // it is distinct from every value point by construction.
                    ImportCase::Graph { .. } => format!("<reject:{sh}>"),
                };
                assert!(
                    seen.insert(expected.clone()),
                    "shape {shape}: shadow value {sh} produces the same expectation \
                     {expected:?} as another — the axis is inert there"
                );
            }
        }
    }
}
