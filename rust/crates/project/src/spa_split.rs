//! `sky spa-split <entry.sky> --out <dir>` — the Sky.Spa **auto-split
//! generator** (doc `docs/skyspa/auto-split.md` §12/§14 B3). It reads ONE
//! Sky.Spa project whose effects sit inline in `update` and emits **two ordinary
//! Sky source projects** the *existing* compiler builds unchanged:
//!
//!   * **backend/** — the whole app as a normal native Sky server, copied
//!     verbatim, with `main` replaced by a `Sky.Http.Server` that exposes one
//!     generated `POST /_rpc/<Msg>` endpoint per SERVER branch and serves the
//!     wasm client's `dist/`. Each handler decodes the branch's read-set, reuses
//!     the app's own `init` + `update` to run the REAL effect server-side, and
//!     answers with the write-set. Because it reuses `update`, the effect body
//!     (here `saveN`, File I/O) is never rewritten.
//!   * **frontend/** — the same app built to wasm: pure branches run verbatim
//!     client-local (zero round-trip); each SERVER branch is rewritten to a
//!     `Spa.postJson … "/_rpc/<Msg>" … Applied<Msg>` RPC over the SHARED codecs,
//!     with a generated `Applied<Msg>` arm folding the write-set back in.
//!     Server-tainted top-level bindings (per the partition analysis) are
//!     **omitted** from the client source — the security spine of the split.
//!   * **shared/Shared.sky** — the one wire contract (`<Msg>Req` / `<Msg>Resp`
//!     + codecs), copied into BOTH projects' `src/`.
//!
//! Source-to-source only: this reuses `spa_partition`'s analysis (verdicts +
//! per-branch read/write sets + tainted bindings + typed Model fields) and the
//! syntax crate's CST for verbatim slicing. It never lowers, emits Go, or
//! touches the compiler IR / the runtime-narrowing floor.
//!
//! Scope handled fully: a single-entry-module app — pure + N effectful branches,
//! field-precise read/write sets, **Msg-arg-typed RPC inputs** (a `Toggle Int`
//! puts a typed `id : Int` into the request; the backend reconstructs
//! `update (Toggle p.id) m`; the frontend sends `{ id = id }`), **non-primitive
//! field codecs** (a `List Todo` field wires to the project's own
//! `todoListCodec`, which — with the `Todo` type + `todoCodec` it needs — is
//! COPIED into `Shared`; `List X` / `Maybe X` fall back to `Codec.list` /
//! `Codec.maybe`), and the **whole-model fallback** (a branch reading/writing
//! `model` opaquely carries every field, each wired through the same resolver).
//! Fail-closed rather than mis-handled: a field whose codec cannot be resolved
//! is an Err (never a placeholder that won't compile).
//!
//! **Multi-module apps (§17).** A project whose `src/` spans several modules is
//! split by classifying EACH sibling module by whether it contains a
//! server-tainted def (the partition analysis already tracks these across every
//! module):
//!   * a module with NO tainted def is **pure** → copied verbatim into BOTH the
//!     frontend and backend trees (`Shared` imports it for any wire type/codec it
//!     declares, rather than re-copying the def);
//!   * a module with ANY tainted def is routed to the **backend only** — the
//!     whole module (§17's simpler+sound rule), never emitted into the wasm
//!     frontend nor imported by it.
//! The security invariant holds: an effectful module can never reach the client.
//! If a frontend-retained def references a (pure) def that lives in a
//! backend-only module, the generator refuses with a clear Err rather than leak
//! the module — fail-closed, never mis-generate.

use crate::spa_partition::{self, BranchIo, ModelFieldTy, SpaPartitionReport};
use base::{DefId, ModuleId};
use hir::SkyDb;
use skydb::SkyDatabase;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use syntax::ast::{AstNode, SourceFile};
use syntax::SyntaxKind;
use ty::TyDb;

// ---------------------------------------------------------------------------
// Codec resolution — the non-primitive-field engine (§14 #2).
// ---------------------------------------------------------------------------

/// A top-level `Codec <T>` binding the INPUT project defines — e.g. the user's
/// `todoCodec : Codec Todo` / `todoListCodec : Codec (List Todo)`. The generator
/// resolves a non-primitive Req/Resp field's codec against these first (priority
/// (a)): it references the binding by name and COPIES its def (+ the type + any
/// helper codec it needs) into the generated `Shared` module.
struct CodecBinding {
    name: String,
    def: DefId,
    /// The module the codec binding lives in. Entry-module codecs are COPIED into
    /// `Shared`; pure-sibling-module codecs are referenced via an `import` of that
    /// module into `Shared` instead (the module is copied whole to both trees).
    module: ModuleId,
    coded_ty: ty::Ty,
    /// The declared coded type as the user wrote it (`List Todo`), sliced from
    /// the binding's type annotation — the surface used for the generated Req/
    /// Resp field type, because the solved `coded_ty` has type aliases EXPANDED
    /// (a `List Todo` field would otherwise render as `List { id : Int, … }`).
    /// `None` when the binding has no `Codec <T>` annotation: the resolver then
    /// names the solved type through the project's shapes
    /// ([`CodecResolver::type_surface`]), or refuses. (It used to render the
    /// solved type with `render_ty`, which writes a record as `any`; an
    /// unannotated `presetListCodec = Codec.list presetCodec` put `List any`
    /// into the generated wire records.)
    surface: Option<String>,
    /// How generated code names the binding: bare for an entry codec (copied
    /// into `Shared`), `SpaTy_<Mod>_.<name>` for a codec of any other module
    /// (`Shared` imports that module qualified; the qualifier is removed when
    /// `Shared` copies the codec instead, see [`strip_owned_qualifiers`]).
    reference: String,
}

/// A resolved field codec: the codec expression to emit + the surface type name
/// to give the generated record field.
struct ResolvedCodec {
    codec: String,
    surface: String,
}

/// One model field the STATELESS SIGNED SESSION carries. It is an identity field
/// whose resolved type is nominally `Session` / `Maybe Session` AND which some
/// server branch writes (so a trusted server-side value exists to sign). Under
/// `--target web:app` the backend signs its value into an httpOnly `sky_sid`
/// cookie on the establishing branch and VERIFIES that cookie on every RPC + SSR,
/// taking the value from the cookie — never from the forgeable wire model. No
/// server session store, so the backend stays stateless and scales, whilst the
/// end-user experience matches the Sky.Live target (which holds the session
/// server-side per `sky_sid`).
struct SessionProjField {
    /// The model field name (`session`).
    name: String,
    /// The `Std.Codec` expression that round-trips the field value. It is
    /// resolved through the SAME resolver the wire records use (an auto-derived
    /// or user codec), never a hand-rolled rt.Coerce, so the value round-trips
    /// soundly. Emitted into `Shared` as `spaSessionCodec<Field>_`.
    codec: String,
    /// The field's surface type (`Maybe Session`) for the codec's annotation.
    surface: String,
}

/// Uppercase the first character of `s` (`session` → `Session`). Used to build
/// the per-field binding names (`spaSessionCodecSession_`, `verifiedSession_`).
fn cap_first(s: &str) -> String {
    let mut cs = s.chars();
    match cs.next() {
        Some(c) => c.to_uppercase().collect::<String>() + cs.as_str(),
        None => String::new(),
    }
}

/// The `Shared`-exported codec binding name for one identity field.
fn session_codec_name(field: &str) -> String {
    format!("spaSessionCodec{}_", cap_first(field))
}

/// The backend verify-helper name for one identity field.
fn session_verify_name(field: &str) -> String {
    format!("verified{}_", cap_first(field))
}

/// A backend binding `<name> req_ = <model>` that rebuilds the visitor's
/// SIGNED-IN model from the request alone, exactly as an RPC handler composes
/// it: `init ()`, seeded by `withRequest` (`spaOnRequest_`) when the app has it,
/// with every session field replaced by its value from the verified `sky_sid`
/// cookie (never from a request body or query string). No valid cookie leaves
/// `init`'s value there: signed out. Used by the console gate and the
/// `GET /_sky/sub` topic authorisation, so the two cannot drift apart.
fn verified_model_decl(
    name: &str,
    comment: &str,
    has_on_request: bool,
    session_proj: &[SessionProjField],
) -> String {
    let seeded = if has_on_request {
        "\n        ( seeded, _ ) =\n            spaOnRequest_ req_ base\n"
    } else {
        ""
    };
    let from = if has_on_request { "seeded" } else { "base" };
    let model_expr = if session_proj.is_empty() {
        from.to_string()
    } else {
        let sets = session_proj
            .iter()
            .map(|p| {
                format!(
                    "{0} = {1} req_ base.{0}",
                    p.name,
                    session_verify_name(&p.name)
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!("{{ {from} | {sets} }}")
    };
    format!(
        "-- {comment}\n\
         {name} req_ =\n\
         \x20   let\n\
         \x20       ( base, _ ) =\n\
         \x20           init ()\n\
         {seeded}\
         \x20   in\n\
         \x20   {model_expr}\n\n\n"
    )
}

/// The `App.withSession "<field>"` of the synthesised entry (v0.33.0): the
/// model field that holds the signed-in session. The App→Spa synthesis carries
/// the builder into the `spaServerConfig_` boot task as written
/// (`… |> App.withSession "session"`). `Ok(None)` when the app does not call
/// it; an `Err` when its argument is not a string literal (the split must
/// know the field when it generates the backend).
fn declared_session_field(db: &SkyDatabase, entry: ModuleId) -> Result<Option<String>, String> {
    let file = db.module_parse(entry).tree();
    let Some(cfg) = file
        .decls()
        .find(|d| decl_name(d).as_deref() == Some("spaServerConfig_"))
    else {
        return Ok(None);
    };
    let text = cfg.syntax().text().to_string();
    let mut found: Option<String> = None;
    let mut from = 0;
    while let Some(off) = text[from..].find(".withSession") {
        let at = from + off + ".withSession".len();
        from = at;
        // `.withSessionLifetime` and the like are other builders.
        if text[at..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            continue;
        }
        // The synthesis parenthesises a one-line argument (`("session")`).
        let mut rest = text[at..].trim_start();
        while let Some(r) = rest.strip_prefix('(') {
            rest = r.trim_start();
        }
        let lit = rest
            .strip_prefix('"')
            .and_then(|r| r.split_once('"'))
            .map(|(name, _)| name.to_string())
            .filter(|n| {
                n.starts_with(|c: char| c.is_ascii_lowercase())
                    && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            });
        match lit {
            // The last call wins, as at run time.
            Some(n) => found = Some(n),
            None => {
                return Err(
                    "`App.withSession` needs the model field's name as a string literal \
                     (`App.withSession \"session\"`) in a client (Sky.Spa) build: the split \
                     reads it when it generates the backend"
                        .to_string(),
                )
            }
        }
    }
    Ok(found)
}

/// The declared type of the model: the alias `update`'s annotation names for
/// its model parameter (`update : Msg -> Model -> …`), else the first element
/// of `init`'s result (`init : … -> ( Model, Cmd Msg )`), resolved by the HIR
/// resolver to its declaration (`(module, alias name)`). `None` when neither is
/// annotated or the type is not a declared alias.
fn model_alias_decl(
    db: &SkyDatabase,
    update_module: ModuleId,
    upd_name: &str,
    entry: ModuleId,
) -> Option<(ModuleId, String)> {
    // The report may qualify the name (`Main.update`); the annotation is bare.
    let upd_name = upd_name.rsplit('.').next().unwrap_or(upd_name);
    // (module, annotated name, which `->` segment, from the end?)
    let tries: [(ModuleId, &str, usize, bool); 3] = [
        (update_module, upd_name, 1, false),
        (update_module, "init", 0, true),
        (entry, "init", 0, true),
    ];
    for (m, name, seg, from_end) in tries {
        let src = db.module_parse(m).syntax().text().to_string();
        let Some(anno) =
            db.module_parse(m).tree().decls().find(|d| {
                decl_kind(d) == DeclKind::TypeAnno && decl_name(d).as_deref() == Some(name)
            })
        else {
            continue;
        };
        let r = anno.syntax().text_range();
        let (a, b) = (usize::from(r.start()), usize::from(r.end()));
        let Some(colon) = src[a..b].find(':') else {
            continue;
        };
        let segs = top_level_arrow_segments(&src, a + colon + 1, b);
        let pick = if from_end {
            segs.len().checked_sub(1 + seg).and_then(|i| segs.get(i))
        } else {
            segs.get(seg)
        };
        let Some(&(sa, sb)) = pick else { continue };
        if let Some(found) = first_type_def_in(db, m, sa, sb).and_then(|d| alias_decl_of(db, d, 0))
        {
            return Some(found);
        }
    }
    None
}

/// The byte ranges of the top-level `->`-separated parts of `src[from..to]`.
fn top_level_arrow_segments(src: &str, from: usize, to: usize) -> Vec<(usize, usize)> {
    let b = src.as_bytes();
    let mut out = Vec::new();
    let (mut depth, mut start, mut i) = (0i32, from, from);
    while i < to {
        match b[i] {
            b'(' | b'{' | b'[' => depth += 1,
            b')' | b'}' | b']' => depth -= 1,
            b'-' if depth == 0 && b.get(i + 1) == Some(&b'>') => {
                out.push((start, i));
                start = i + 2;
                i += 2;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    out.push((start, to));
    out
}

/// The declaration of the first type name written in `src[a..b]` of module
/// `m`, by the resolver's type occurrences (never by bare name).
fn first_type_def_in(db: &SkyDatabase, m: ModuleId, a: usize, b: usize) -> Option<DefId> {
    db.resolve(m)
        .type_occs
        .iter()
        .filter(|o| (o.span.range.0 as usize) >= a && (o.span.range.1 as usize) <= b)
        .min_by_key(|o| o.span.range.0)
        .map(|o| o.con)
}

/// The record alias `def` names, following an alias of an alias
/// (`type alias Model = State.Model`).
fn alias_decl_of(db: &SkyDatabase, def: DefId, depth: usize) -> Option<(ModuleId, String)> {
    if depth > 8 {
        return None;
    }
    let loc = db.def_loc(def)?;
    if loc.module.index() == u32::MAX {
        return None;
    }
    let name = loc.name.as_str().to_string();
    let res = db.resolve(loc.module);
    if res.field_decls.iter().any(|f| f.alias.as_str() == name) {
        return Some((loc.module, name));
    }
    // An alias of another alias: the one type its body names.
    let file = db.module_parse(loc.module).tree();
    let d = file.decls().find(|d| {
        decl_kind(d) == DeclKind::Alias && decl_name(d).as_deref() == Some(name.as_str())
    })?;
    let r = d.syntax().text_range();
    let src = db.module_parse(loc.module).syntax().text().to_string();
    let (a, b) = (usize::from(r.start()), usize::from(r.end()));
    let eq = a + src[a..b].find('=')?;
    let next = first_type_def_in(db, loc.module, eq, b)?;
    alias_decl_of(db, next, depth + 1)
}

/// For each field of the record alias `(m, alias)`: its name and the
/// declaration of its head type, `Maybe` unwrapped (`session : Maybe Session`
/// gives the `Session` declaration), by the resolver's type occurrences. The
/// head is `None` for a field whose type is not one plain type name (`List
/// Session`, a record, a function, `Maybe (Dict …)`).
fn declared_field_heads(
    db: &SkyDatabase,
    m: ModuleId,
    alias: &str,
) -> Vec<(String, Option<DefId>)> {
    let src = db.module_parse(m).syntax().text().to_string();
    let res = db.resolve(m);
    let mut out = Vec::new();
    for f in res.field_decls.iter().filter(|f| f.alias.as_str() == alias) {
        let head = f.ty_span.and_then(|sp| {
            let (a, b) = (sp.range.0 as usize, sp.range.1 as usize);
            let text = src.get(a..b)?;
            // Skip one leading `Maybe`, then any `(`.
            let mut at = text.len() - text.trim_start().len();
            let after_maybe = text[at..].strip_prefix("Maybe");
            if let Some(rest) = after_maybe {
                if rest.starts_with(|c: char| c.is_whitespace() || c == '(') {
                    at = text.len() - rest.len();
                }
            }
            while text[at..].starts_with(|c: char| c.is_whitespace() || c == '(') {
                at += 1;
            }
            let start = a + at;
            let occ = res
                .type_occs
                .iter()
                .filter(|o| (o.span.range.0 as usize) >= start && (o.span.range.1 as usize) <= b)
                .min_by_key(|o| o.span.range.0)?;
            let (oa, ob) = (occ.span.range.0 as usize, occ.span.range.1 as usize);
            // Only a qualifier may sit before the name, and only closing
            // parentheses after it: one plain type name.
            let before = src.get(start..oa)?;
            let after = src.get(ob..b)?;
            let plain = before
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
                && after.chars().all(|c| c.is_whitespace() || c == ')');
            plain.then_some(occ.con)
        });
        out.push((f.field.as_str().to_string(), head));
    }
    out
}

/// The model fields that hold the signed-in session (v0.33.0), by declaration
/// identity, never by field set:
///
/// * `App.withSession "<field>"` names the field. Its type may be any type
///   (`user : Maybe User`). A field the model does not have fails the build.
/// * Without it, every field of the model alias whose declared type is
///   `Session` / `Maybe Session`, where `Session` is the declaration the
///   resolver binds (a project or dependency type of that name). A note names
///   the fields found and the builder that makes the choice explicit.
///
/// Before v0.33.0 the split matched a structural row back to an alias by its
/// field set, so a model field of another alias with the same fields
/// (`profile : Maybe Profile`, `type alias Profile = { name : String }` beside
/// `type alias Session = { name : String }`) could be signed as the session,
/// and the real session field could be missed.
fn session_field_names(
    db: &SkyDatabase,
    entry: ModuleId,
    update_module: ModuleId,
    upd_name: &str,
    report: &SpaPartitionReport,
    shapes: &ProjectShapes,
    notes: &mut Vec<String>,
) -> Result<Vec<String>, String> {
    let model_names: Vec<&str> = report
        .model_fields
        .iter()
        .map(|f| f.name.as_str())
        .collect();
    if let Some(field) = declared_session_field(db, entry)? {
        if !model_names.contains(&field.as_str()) {
            return Err(format!(
                "`App.withSession \"{field}\"` names a field the model does not have. \
                 The model's fields: {}",
                model_names.join(", ")
            ));
        }
        return Ok(vec![field]);
    }
    let Some((m, alias)) = model_alias_decl(db, update_module, upd_name, entry) else {
        let bare = upd_name.rsplit('.').next().unwrap_or(upd_name);
        // Fail closed: a field that looks like a session must not lose its
        // signature because the model's declaration cannot be found.
        if let Some(f) = report.model_fields.iter().find(|f| {
            f.ty.as_ref()
                .is_some_and(|t| is_session_identity_ty(t, shapes))
        }) {
            return Err(format!(
                "the model field `{}` looks like the signed-in session, but the split cannot \
                 find the model's declared type. Annotate `{bare}` \
                 (`{bare} : Msg -> Model -> ( Model, Cmd Msg )`), or name the field with \
                 `App.withSession \"{}\"`",
                f.name, f.name
            ));
        }
        return Ok(Vec::new());
    };
    let found: Vec<String> = declared_field_heads(db, m, &alias)
        .into_iter()
        .filter(|(name, head)| {
            model_names.contains(&name.as_str())
                && head.and_then(|d| db.def_loc(d)).is_some_and(|loc| {
                    loc.name.as_str() == "Session"
                        && loc.module.index() != u32::MAX
                        && !hir::is_reserved_sky_namespace(db.module_name(loc.module))
                })
        })
        .map(|(name, _)| name)
        .collect();
    if !found.is_empty() {
        notes.push(format!(
            "session: the model field(s) {} hold the signed-in session (declared type \
             `Session`). Name the field with `App.withSession \"{}\"` to make the choice explicit.",
            found
                .iter()
                .map(|f| format!("`{f}`"))
                .collect::<Vec<_>>()
                .join(", "),
            found[0]
        ));
    }
    Ok(found)
}

/// True when a model field's resolved type LOOKS like `Session` or
/// `Maybe Session`. Since v0.33.0 it does not choose the session fields
/// ([`session_field_names`] does, by declaration identity): it only makes the
/// split fail closed when the model's declaration cannot be found and a field
/// looks like a session. Mirrors
/// [`field_ty_codec`]'s nominal-tail match; a structural record row (the solver
/// expands a record alias to an un-named row) is recovered back to its nominal
/// name via the project shapes, so `session : Maybe Session` matches whether the
/// solver left `Session` nominal or expanded it.
fn is_session_identity_ty(t: &ty::Ty, shapes: &ProjectShapes) -> bool {
    let inner = match t {
        ty::Ty::App(name, args) if tail_seg(name.as_str()) == "Maybe" && args.len() == 1 => {
            &args[0]
        }
        _ => t,
    };
    match inner {
        ty::Ty::App(name, args) if args.is_empty() => tail_seg(name.as_str()) == "Session",
        ty::Ty::Record(fields, _) => shapes
            .record_for_row(fields, None)
            .map(|k| ProjectShapes::bare(&k) == "Session")
            .unwrap_or(false),
        _ => false,
    }
}

/// The default-value CLASS of one declared record field, precomputed from the
/// project's CST (§14 #2, option B). It drives the synthesised nominal blank
/// (`blank<N>_ : <N>`) that seeds an auto-derived `Codec.auto` codec: every kind
/// here has a sound zero-value; anything else is [`FieldKind::Unsupported`] and
/// forces the fallback error (option A — "declare a top-level `Codec <T>`").
///
/// A field whose type is an ALIAS (`type alias Count = Int`, through any number
/// of aliases and modules) is classified by the type the alias stands for
/// ([`classify_field_kind`]). v0.33.0: an alias of `Int` and a `Dict` field had
/// no class, so a follow-up Msg whose payload record held one had no codec.
#[derive(Clone)]
enum FieldKind {
    Str,
    Int,
    Float,
    Bool,
    /// `Char` → `' '`.
    Char,
    /// `()` → `()`.
    Unit,
    /// `List _` → `[]` (element type is coerced by the top-level annotation).
    ListLike,
    /// `Maybe _` → `Nothing`.
    MaybeLike,
    /// `Dict _ _` → `Dict.empty`.
    DictLike,
    /// `Set _` → `Set.empty` (v0.33.0: `Codec.auto` reads a Set back by its
    /// field's declared element type, `rt.SkySet[<elem>]`).
    SetLike,
    /// A tuple → a tuple of each element's default.
    Tuple(Vec<FieldKind>),
    /// A record with no project record name of its own (an anonymous inline
    /// record, or an alias of a record alias expanded to its row) → an inline
    /// `{ … }` literal of each field's default.
    Inline(Vec<(String, FieldKind)>),
    /// A nested project RECORD → recurse an inline `{ … }` blank. Carries
    /// the record's module-qualified key (`Main.Todo`).
    Record(String),
    /// A project data union / enum → its FIRST nullary constructor, else the
    /// first constructor whose arguments all have a default
    /// ([`ProjectShapes::union_payloads`]). Carries the union's
    /// module-qualified key.
    Union(String),
    /// Any shape with no synthesisable default (a function, `Result`,
    /// `Secret`, `Decimal`, a type parameter, an opaque type, …) or none
    /// `Codec.auto` can carry: an `Array` (the encodable check refuses it).
    /// Carries the surface rendering for the actionable error.
    Unsupported(String),
}

/// Structural facts about the project's own type declarations, read once from the
/// CST, that let the codec resolver AUTO-DERIVE a record codec (§14 #2, option B):
///   * recover a nominal record NAME from a structural `ty::Ty::Record` (the
///     solver expands a record alias to an un-named row) by matching its field
///     SET, and
///   * synthesise a sound nominal blank for `Codec.auto` from the record's
///     declared fields, recursing into nested records and defaulting a union
///     field to its first nullary constructor.
///
/// Every type is keyed by its MODULE-QUALIFIED name (`Main.Pending`,
/// `Geo.Shape.Point`), the identity the resolver (`ty::nominal`) gives a
/// declared alias or union, never by its bare name. v0.27.0: the shapes were
/// keyed by bare name and every lookup took a type's last segment, so a `Msg`
/// payload of the stdlib's `Cpace.Pending` (a device key, which never crosses
/// the wire) was derived a codec as the app's own `type alias Pending`.
///
/// The shapes cover the project's modules AND its Sky dependency packages
/// (`[dependencies]`, path or registry). A dependency type is EXTERNAL: both
/// generated projects carry the dependency, so `Shared` imports its module
/// under a generated alias ([`external_alias`]) and names it qualified, never
/// copying the declaration.
struct ProjectShapes {
    /// Qualified record key → its declared fields (source order) + default class.
    records: HashMap<String, Vec<(String, FieldKind)>>,
    /// Field-NAME set → every record key with exactly those field names (the
    /// project's own records only, when any of them has the set; else the
    /// dependency records). A set held by one record names it. A set held by
    /// several is resolved against a row's field TYPES by
    /// [`ProjectShapes::record_for_row`]: two aliases with the same field names
    /// but different field types are never one shape.
    record_by_fields: HashMap<BTreeSet<String>, Vec<String>>,
    /// Qualified record key → its declared field types (aliases expanded,
    /// parameters left as type variables). Used to tell apart two records with
    /// the same field names.
    record_field_tys: HashMap<String, Vec<(String, ty::Ty)>>,
    /// Bare constructor name → the record key each argument's declared type
    /// names (`DoPaste PasteForm` → `[Some("Main.PasteForm")]`), when that
    /// constructor name is declared once. A Msg argument whose row matches
    /// several same-shape aliases takes the alias the constructor names.
    ctor_arg_records: HashMap<String, Vec<Option<String>>>,
    /// Qualified union key → its constructors `(name, is_nullary)` in declared order.
    unions: HashMap<String, Vec<(String, bool)>>,
    /// Qualified union key → each constructor WITH arguments and the default
    /// class of each argument, in declared order. A union field's blank takes
    /// the first nullary constructor; a union with none takes the first of
    /// these whose arguments all have a default.
    union_payloads: HashMap<String, Vec<(String, Vec<FieldKind>)>>,
    /// Bare name → every record / union key declaring it. A BARE type name
    /// (declaring module unknown, see `ty::nominal`) resolves only when exactly
    /// one declaration carries it.
    by_bare: HashMap<String, Vec<String>>,
    /// The module names of the Sky dependency packages (external types).
    external_modules: HashSet<String>,
    /// The module names of the project's own modules.
    project_modules: HashSet<String>,
    /// The record aliases that take type parameters (`type alias Paged a = { … }`):
    /// qualified key → the parameter names and each field's type (aliases
    /// expanded, parameters left as type variables). A use names one
    /// instantiation (`Paged Item`), and the solved row of that use holds only
    /// the fields, so the resolver recovers the arguments by matching these
    /// field types against the row ([`CodecResolver::instantiation`]).
    generic_records: HashMap<String, GenericRecord>,
    /// The entry module's name. `Shared` declares the entry's wire types
    /// itself (it cannot import the entry), so they are named bare; every
    /// other project type is named through its module (see
    /// [`ProjectShapes::type_ref`]).
    entry_module: String,
}

/// A record alias with type parameters, as [`ProjectShapes::generic_records`]
/// holds it.
struct GenericRecord {
    params: Vec<String>,
    fields: Vec<(String, ty::Ty)>,
}

/// The import alias under which a generated module names a Sky DEPENDENCY
/// module's types (`Geo.Shape` → `SpaTy_Geo_Shape_`). Generated, so it never
/// collides with an alias the app wrote.
fn external_alias(module: &str) -> String {
    format!("SpaTy_{}_", module.replace('.', "_"))
}

impl ProjectShapes {
    /// The declaration key a type NAME refers to: a qualified name must be a
    /// declared key exactly (a same-named type of another module is a
    /// different type); a bare name must be unique among the declarations.
    fn key_of(&self, name: &str) -> Option<&str> {
        if name.contains('.') {
            if let Some((k, _)) = self.records.get_key_value(name) {
                return Some(k.as_str());
            }
            return self.unions.get_key_value(name).map(|(k, _)| k.as_str());
        }
        match self.by_bare.get(name) {
            Some(keys) if keys.len() == 1 => Some(keys[0].as_str()),
            _ => None,
        }
    }

    fn record_key(&self, name: &str) -> Option<String> {
        self.key_of(name)
            .filter(|k| self.records.contains_key(*k))
            .map(str::to_string)
    }

    /// Recover the record key of a structural row (the solver expands a record
    /// alias to an un-named row). The field NAMES pick the candidates. With one
    /// candidate it is the answer. With several, only the candidates whose
    /// declared field TYPES match the row remain: two aliases with the same
    /// names but different types are never one shape. If several remain and
    /// their field types are identical, they are one structural type: the
    /// alias `prefer` names wins (the alias the Msg constructor declares), else
    /// the first key in order. `None` when the row names no record or stays
    /// ambiguous.
    fn record_for_row(&self, row: &[(base::Name, ty::Ty)], prefer: Option<&str>) -> Option<String> {
        let set: BTreeSet<String> = row.iter().map(|(n, _)| n.as_str().to_string()).collect();
        let cands = self.record_by_fields.get(&set)?;
        if cands.len() == 1 {
            return Some(cands[0].clone());
        }
        let mut matching: Vec<&String> = cands
            .iter()
            .filter(|k| {
                self.record_field_tys.get(*k).is_some_and(|decl| {
                    decl.iter().all(|(n, d)| {
                        row.iter()
                            .find(|(rn, _)| rn.as_str() == n)
                            .is_some_and(|(_, a)| self.ty_matches(d, a, 0))
                    })
                })
            })
            .collect();
        matching.sort();
        if let Some(p) = prefer {
            if matching.iter().any(|k| k.as_str() == p) {
                return Some(p.to_string());
            }
        }
        let first = matching.first()?;
        if matching.len() == 1 {
            return Some((*first).clone());
        }
        let first_tys = self.record_field_tys.get(*first)?;
        let all_same = matching.iter().all(|k| {
            self.record_field_tys.get(*k).is_some_and(|tys| {
                tys.len() == first_tys.len()
                    && tys.iter().all(|(n, t)| {
                        first_tys
                            .iter()
                            .find(|(fnm, _)| fnm == n)
                            .is_some_and(|(_, ft)| ft == t)
                    })
            })
        });
        all_same.then(|| (*first).clone())
    }

    /// Whether a record's DECLARED field type `d` (aliases expanded, a type
    /// variable for a parameter) can be the solved type `a`. A variable on
    /// either side matches anything. Nominal names compare by their last
    /// segment, because the declaration and the solver may qualify a name
    /// differently.
    fn ty_matches(&self, d: &ty::Ty, a: &ty::Ty, depth: usize) -> bool {
        use ty::Ty;
        if depth > 32 {
            return false;
        }
        match (d, a) {
            (Ty::Var(_), _) | (_, Ty::Var(_)) | (Ty::Error, _) | (_, Ty::Error) => true,
            (Ty::App(n1, x1), Ty::App(n2, x2)) => {
                tail_seg(n1.as_str()) == tail_seg(n2.as_str())
                    && x1.len() == x2.len()
                    && x1
                        .iter()
                        .zip(x2)
                        .all(|(p, q)| self.ty_matches(p, q, depth + 1))
            }
            // A declared field that names a record alias the expansion left
            // nominal: compare that record's declared fields with the row.
            (Ty::App(n, args), Ty::Record(fs, _)) if args.is_empty() => self
                .record_key(n.as_str())
                .and_then(|k| self.record_field_tys.get(&k))
                .is_some_and(|decl| {
                    decl.len() == fs.len()
                        && decl.iter().all(|(dn, dt)| {
                            fs.iter()
                                .find(|(fnm, _)| fnm.as_str() == dn)
                                .is_some_and(|(_, ft)| self.ty_matches(dt, ft, depth + 1))
                        })
                }),
            (Ty::Record(f1, _), Ty::Record(f2, _)) => {
                f1.len() == f2.len()
                    && f1.iter().all(|(n, t)| {
                        f2.iter()
                            .find(|(m, _)| m == n)
                            .is_some_and(|(_, u)| self.ty_matches(t, u, depth + 1))
                    })
            }
            (Ty::Fun(a1, b1), Ty::Fun(a2, b2)) => {
                self.ty_matches(a1, a2, depth + 1) && self.ty_matches(b1, b2, depth + 1)
            }
            (Ty::Tuple(x1), Ty::Tuple(x2)) => {
                x1.len() == x2.len()
                    && x1
                        .iter()
                        .zip(x2)
                        .all(|(p, q)| self.ty_matches(p, q, depth + 1))
            }
            (Ty::Unit, Ty::Unit) => true,
            _ => false,
        }
    }

    /// Whether `a` and `b` are the same type, exactly as the free
    /// [`ty_matches`] decides it, except that a nominal project record
    /// (`Expense.Expense`, no arguments) also equals its expansion (a
    /// `Ty::Record` with the same field names and, recursively, the same
    /// field types). A generic record's declared fields hold type variables,
    /// which match only a variable, so it equals only an identical type.
    fn same_ty(&self, a: &ty::Ty, b: &ty::Ty) -> bool {
        base::ensure_stack(|| {
            use ty::Ty;
            match (a, b) {
                (Ty::App(n, x), Ty::Record(fs, _)) | (Ty::Record(fs, _), Ty::App(n, x))
                    if x.is_empty() =>
                {
                    self.record_key(n.as_str())
                        .and_then(|k| self.record_field_tys.get(&k))
                        .is_some_and(|decl| {
                            decl.len() == fs.len()
                                && decl.iter().all(|(dn, dt)| {
                                    fs.iter()
                                        .find(|(fnm, _)| fnm.as_str() == dn)
                                        .is_some_and(|(_, ft)| self.same_ty(dt, ft))
                                })
                        })
                }
                (Ty::App(n1, a1), Ty::App(n2, a2)) => {
                    ty::nominal::same(n1.as_str(), n2.as_str())
                        && a1.len() == a2.len()
                        && a1.iter().zip(a2).all(|(x, y)| self.same_ty(x, y))
                }
                (Ty::Tuple(x), Ty::Tuple(y)) => {
                    x.len() == y.len() && x.iter().zip(y).all(|(p, q)| self.same_ty(p, q))
                }
                (Ty::Record(f1, _), Ty::Record(f2, _)) => {
                    f1.len() == f2.len()
                        && f1.iter().zip(f2).all(|((n1, t1), (n2, t2))| {
                            n1.as_str() == n2.as_str() && self.same_ty(t1, t2)
                        })
                }
                (Ty::Var(_), Ty::Var(_)) | (Ty::Unit, Ty::Unit) => true,
                (Ty::Fun(a1, b1), Ty::Fun(a2, b2)) => self.same_ty(a1, a2) && self.same_ty(b1, b2),
                _ => false,
            }
        })
    }

    fn union_key(&self, name: &str) -> Option<String> {
        self.key_of(name)
            .filter(|k| self.unions.contains_key(*k))
            .map(str::to_string)
    }

    fn bare(key: &str) -> &str {
        tail_seg(key)
    }

    fn module_of(key: &str) -> &str {
        key.rsplit_once('.').map(|(m, _)| m).unwrap_or("")
    }

    fn is_external(&self, key: &str) -> bool {
        self.external_modules.contains(Self::module_of(key))
    }

    /// Whether `key` is declared in the entry module, whose wire types
    /// `Shared` declares itself.
    fn is_entry(&self, key: &str) -> bool {
        Self::module_of(key) == self.entry_module
    }

    /// How generated source names the type `key`: its bare name for an entry
    /// type (`Shared` declares it), `SpaTy_<Mod>_.<Name>` for a type of any
    /// other module, project or dependency. A generated module never names a
    /// user type bare, so two modules that export the same name (`P1.Refusal`,
    /// `P2.Refusal`) never collide in it. A module whose types `Shared` copies
    /// (it imports `Shared`, so `Shared` cannot import it) has the qualifier
    /// removed once the copy set is known ([`strip_owned_qualifiers`]).
    fn type_ref(&self, key: &str) -> String {
        if self.is_entry(key) {
            Self::bare(key).to_string()
        } else {
            format!(
                "{}.{}",
                external_alias(Self::module_of(key)),
                Self::bare(key)
            )
        }
    }

    /// How a message to the user names the type `key`: as its module writes
    /// it, bare for a project type, qualified for a dependency type.
    fn display(&self, key: &str) -> String {
        if self.is_external(key) {
            key.to_string()
        } else {
            Self::bare(key).to_string()
        }
    }

    /// An identifier fragment for the type `key` (the auto-derived codec and
    /// blank names): the bare name for a project type whose bare name no
    /// other declaration has, module-mangled for a dependency type or a
    /// project type that shares its bare name with another one.
    fn ident(&self, key: &str) -> String {
        let shared_name = !self.is_entry(key)
            && self
                .by_bare
                .get(Self::bare(key))
                .is_some_and(|keys| keys.len() > 1);
        if self.is_external(key) || shared_name {
            format!(
                "{}_{}",
                Self::module_of(key).replace('.', "_"),
                Self::bare(key)
            )
        } else {
            Self::bare(key).to_string()
        }
    }

    /// How generated source names constructor `ctor` of union `key` (the
    /// same rule as [`ProjectShapes::type_ref`]).
    fn ctor_ref(&self, key: &str, ctor: &str) -> String {
        if self.is_entry(key) {
            ctor.to_string()
        } else {
            format!("{}.{ctor}", external_alias(Self::module_of(key)))
        }
    }
}

/// Resolves the `Std.Codec` expression for a field type, accumulating which user
/// codec bindings must be copied into `Shared`. Priority (§14 #2):
///   (a) a project `Codec <T>` binding whose T matches   → reference + copy it
///   (b) `List X` / `Maybe X` with a resolvable inner    → `Codec.list <inner>`
///   (c) a JSON primitive                                → `Codec.int` / …
///   (d) otherwise                                       → a clear Err (never a
///       placeholder codec that will not compile).
struct CodecResolver<'a> {
    registry: &'a [CodecBinding],
    /// The project's record + union shapes — the raw material for auto-derive.
    shapes: &'a ProjectShapes,
    /// Names of user codec bindings referenced (→ copied into `Shared`).
    needed: BTreeSet<String>,
    /// The records the resolver AUTO-DERIVED a `Codec.auto` codec for, by
    /// identifier fragment ([`ProjectShapes::ident`]). Rendered into `Shared`
    /// as `blank<N>_ : <T>` + `auto<N>Codec_ = Codec.auto blank<N>_`; a
    /// project record's name is also fed into the type-copy seed so it
    /// reaches `Shared`.
    auto_records: BTreeMap<String, AutoRecord>,
    /// The records currently being blank-synthesised (qualified keys) — the
    /// recursion guard for a self-referential record (`{ next : Node }`),
    /// which has no finite blank.
    synth_stack: Vec<String>,
    /// The dependency modules whose types the generated `Shared` names
    /// (imported there under [`external_alias`]).
    external_modules: BTreeSet<String>,
    /// The app opted in to client-held crypto: a device key type is refused on
    /// every wire this resolver builds a codec for.
    device_keys: bool,
    /// The app's `Std.Session` state type (`App.withSessionState`, #374): it
    /// never gets a wire codec either. One never-on-wire set with the device
    /// keys ([`never_on_wire_in`]).
    session_state: Option<ty::Ty>,
    /// Each user union's constructor payloads, so a key held inside a union
    /// (`type KeyBox = KeyBox Noise.Handshake`) is found (B-2).
    unions: UnionPayloads,
    /// The project types a generated field type names that no wire field's
    /// solved type carries by name (the type of an unannotated codec
    /// binding, spelt by [`CodecResolver::type_surface`]): seeds for the copy
    /// into `Shared`.
    named_types: BTreeSet<String>,
    /// The record key the Msg constructor declares for the argument being
    /// resolved (`DoPaste PasteForm`). It picks between same-shape aliases
    /// ([`ProjectShapes::record_for_row`]); `None` outside a Msg argument.
    prefer: Option<String>,
}

/// One auto-derived record codec: the record's qualified key, how `Shared`
/// names the type, and the synthesised blank literal.
struct AutoRecord {
    key: String,
    type_ref: String,
    blank: String,
    /// The project types the type arguments of a parameterised record name
    /// (`Item` in `Paged Item`): `Shared` must declare them as well.
    arg_types: Vec<String>,
}

impl<'a> CodecResolver<'a> {
    fn new(registry: &'a [CodecBinding], shapes: &'a ProjectShapes) -> Self {
        CodecResolver {
            registry,
            shapes,
            needed: BTreeSet::new(),
            auto_records: BTreeMap::new(),
            synth_stack: Vec::new(),
            external_modules: BTreeSet::new(),
            device_keys: false,
            session_state: None,
            unions: UnionPayloads::new(),
            named_types: BTreeSet::new(),
            prefer: None,
        }
    }

    fn resolve(&mut self, t: &ty::Ty) -> Result<ResolvedCodec, String> {
        // The never-on-wire set: a device-held key (`withClientCrypto`) and the
        // session state (`withSessionState`) never get a wire codec, whatever
        // codec binding the project declares for them.
        if let Some(r) = never_on_wire_in(
            t,
            &self.unions,
            self.device_keys,
            self.session_state.as_ref(),
        ) {
            return Err(r.wire_error());
        }
        // (a) A project-defined `Codec <T>` binding for exactly this type. Use
        // the binding's DECLARED surface for the field type (aliases un-expanded).
        let registry: &'a [CodecBinding] = self.registry;
        for b in registry {
            // The solver expands a record alias in the binding's `Codec <T>`
            // (`codec : Codec Expense` types as `Codec { id : Int, … }`) but
            // can leave the wire field's type nominal (`Expense.Expense`), so
            // the exact structural match missed the project's own codec and
            // fell through to `Codec.auto`, which has no blank for a `Money`
            // field. `same_ty` also equates a nominal record with its
            // expansion, field by field and exactly.
            if ty_matches(t, &b.coded_ty) || self.shapes.same_ty(t, &b.coded_ty) {
                let surface = match &b.surface {
                    Some(s) => s.clone(),
                    None => {
                        let mut seeds = Vec::new();
                        let s = self.type_surface(&b.coded_ty, &mut seeds).ok_or_else(|| {
                            format!(
                                "the codec binding `{0}` has no type annotation, and the split cannot name its type in the generated wire module. Annotate it: `{0} : Codec <T>`.",
                                b.name
                            )
                        })?;
                        self.named_types.extend(seeds);
                        s
                    }
                };
                self.needed.insert(b.name.clone());
                return Ok(ResolvedCodec {
                    codec: b.reference.clone(),
                    surface,
                });
            }
        }
        // (a') Unit `()` — a follow-up Msg such as `Stashed (Result Error ())`
        // carries it. No payload: encode as `0`, decode any number back to `()`.
        if matches!(t, ty::Ty::Unit) {
            return Ok(ResolvedCodec {
                codec: "(SpaCodec_.map (\\_ -> ()) (\\_ -> 0) SpaCodec_.int)".to_string(),
                surface: "()".to_string(),
            });
        }
        // (b) List X / Maybe X built from the inner codec.
        if let ty::Ty::App(name, args) = t {
            let tail = tail_seg(name.as_str());
            if tail == "List" && args.len() == 1 {
                let inner = self.resolve(&args[0])?;
                return Ok(ResolvedCodec {
                    codec: format!("(SpaCodec_.list {})", inner.codec),
                    surface: format!("List {}", wrap_arg(&inner.surface)),
                });
            }
            if tail == "Maybe" && args.len() == 1 {
                let inner = self.resolve(&args[0])?;
                return Ok(ResolvedCodec {
                    codec: format!("(SpaCodec_.maybe {})", inner.codec),
                    surface: format!("Maybe {}", wrap_arg(&inner.surface)),
                });
            }
            // (b'') `Dict k v` from the key + value codecs (`Std.Codec.dict`,
            // a JSON array of `[k, v]` pairs). Before v0.27.0 a `Dict` model
            // field had no codec, and the hint asked for a `Codec Dict …`
            // binding the user could not write without the combinator.
            if tail == "Dict" && args.len() == 2 {
                let key = self.resolve(&args[0])?;
                let val = self.resolve(&args[1])?;
                return Ok(ResolvedCodec {
                    codec: format!("(SpaCodec_.dict {} {})", key.codec, val.codec),
                    surface: format!("Dict {} {}", wrap_arg(&key.surface), wrap_arg(&val.surface)),
                });
            }
            // (b') `Result e a` from the error + value codecs. `Std.Codec.result`
            // is a stdlib combinator (imported into Shared like `Codec.int`), so a
            // `Result Error String` message payload (the `Cmd.perform … Sent`
            // shape) crosses the wire with no hand-written app codec.
            if tail == "Result" && args.len() == 2 {
                let err = self.resolve(&args[0])?;
                let val = self.resolve(&args[1])?;
                return Ok(ResolvedCodec {
                    codec: format!("(SpaCodec_.result {} {})", err.codec, val.codec),
                    surface: format!(
                        "Result {} {}",
                        wrap_arg(&err.surface),
                        wrap_arg(&val.surface)
                    ),
                });
            }
            // (b'') The stdlib `Error` type — the canonical `Std.Codec.error`
            // codec, mapped so that every ENCODE passes the value through
            // `Error.redactForClient` (v0.33.0): a production backend sends an
            // internal error's kind and a reference id, never its text (the text
            // goes to the server log). The decode side is unchanged, and the
            // wasm client never redacts (it is never production). `Error` is a
            // globally auto-imported kernel type, so the generated field type
            // needs no import; the codec names `Std.Codec` and `Sky.Core.Error`
            // through the reserved aliases.
            if tail == "Error" && args.is_empty() {
                return Ok(ResolvedCodec {
                    codec: SPA_ERROR_WIRE_CODEC.to_string(),
                    surface: "Error".to_string(),
                });
            }
            // (c) JSON primitives.
            if args.is_empty() {
                let codec = match tail {
                    "Int" => Some("SpaCodec_.int"),
                    "String" => Some("SpaCodec_.string"),
                    "Bool" => Some("SpaCodec_.bool"),
                    "Float" => Some("SpaCodec_.float"),
                    _ => None,
                };
                if let Some(c) = codec {
                    return Ok(ResolvedCodec {
                        codec: c.to_string(),
                        surface: tail.to_string(),
                    });
                }
            }
            // (b'''') The stdlib `Sky.Core.Http.HttpResponse` record (`{ status,
            // body, headers }`), the result of every `Http` request. It is not
            // a project record, so the auto-derive below cannot see it; derive
            // its `Codec.auto` codec from the stdlib shape. A `Cmd.perform
            // (Http.get url) Got` whose `Got` arm runs in the client carries it.
            let stdlib_http_response =
                name.as_str() == "HttpResponse" || name.as_str().ends_with("Http.HttpResponse");
            if args.is_empty()
                && tail == "HttpResponse"
                && stdlib_http_response
                && self.shapes.key_of(name.as_str()).is_none()
            {
                return Ok(ResolvedCodec {
                    codec: "(SpaCodec_.auto { status = 0, body = \"\", headers = SpaDict_.empty })"
                        .to_string(),
                    surface: "{ status : Int, body : String, headers : Dict String String }"
                        .to_string(),
                });
            }
            // (b''') A NOMINAL that resolves to a project RECORD declaration
            // (`ty::Ty::App(name, [])` the solver left un-expanded) — auto-derive
            // a `Codec.auto` codec for it (§14 #2, option B).
            if args.is_empty() {
                if let Some(key) = self.shapes.record_key(name.as_str()) {
                    return self.auto_derive_record(key, None);
                }
            }
            // A bare data-carrying / enum UNION cannot cross the wire under
            // `Codec.auto`: `codecAutoDecodeVal` has NO rebuild path for a
            // top-level union (only the struct-FIELD path decodes an ADT), so
            // fail closed with the actionable "declare a Codec" instruction
            // (option A). A union nested INSIDE a record is fine — that path is
            // reached via the record blank, not here.
            if let Some(key) = self.shapes.union_key(name.as_str()) {
                let shapes: &'a ProjectShapes = self.shapes;
                let ctors = shapes.unions.get(&key);
                let enum_only = ctors.is_some_and(|ctors| {
                    !ctors.is_empty() && ctors.iter().all(|(_, nullary)| *nullary)
                });
                // An ENUM (every constructor nullary) has an exact wire form
                // the split can write itself: `Codec.enum` with each
                // constructor's own name as its tag. Both sides of the wire
                // use this generated codec, so the tag is never read by
                // anything else, and a tag the decoder does not know is the
                // codec's own `Err`, never a silent default. Before v0.33.0 a
                // Msg-arm field of an enum type (`model.category` read by a
                // server arm) was refused here, although the same enum inside
                // a record crossed the wire.
                if enum_only {
                    if shapes.is_external(&key) {
                        self.external_modules
                            .insert(ProjectShapes::module_of(&key).to_string());
                    }
                    let pairs: Vec<String> = ctors
                        .map(|cs| {
                            cs.iter()
                                .map(|(c, _)| format!("( {}, \"{c}\" )", shapes.ctor_ref(&key, c)))
                                .collect()
                        })
                        .unwrap_or_default();
                    return Ok(ResolvedCodec {
                        codec: format!("(SpaCodec_.enum [ {} ])", pairs.join(", ")),
                        surface: shapes.type_ref(&key),
                    });
                }
                return Err(bare_union_no_codec_msg(
                    &self.shapes.display(&key),
                    &render_ty(t),
                ));
            }
        }
        // (b''''') A TUPLE, as a JSON object keyed by position (`{"0": …,
        // "1": …}`), built from the element codecs with `Codec.object` /
        // `Codec.field` / `Codec.buildObject`. A tuple-typed Msg argument
        // (`Pair ( Int, String )`) then crosses the wire with no app codec.
        if let ty::Ty::Tuple(items) = t {
            if items.len() >= 2 {
                let mut elems = Vec::new();
                for it in items {
                    elems.push(self.resolve(it)?);
                }
                let n = elems.len();
                let names: Vec<String> = (0..n).map(|i| format!("spaT{i}_")).collect();
                let ctor = format!("(\\{} -> ( {} ))", names.join(" "), names.join(", "));
                let mut codec = format!("(SpaCodec_.object {ctor}");
                for (i, e) in elems.iter().enumerate() {
                    let pat: Vec<&str> = (0..n)
                        .map(|j| if j == i { names[i].as_str() } else { "_" })
                        .collect();
                    codec.push_str(&format!(
                        " |> SpaCodec_.field \"{i}\" (\\( {} ) -> {}) {}",
                        pat.join(", "),
                        names[i],
                        e.codec
                    ));
                }
                codec.push_str(" |> SpaCodec_.buildObject)");
                let surface: Vec<String> = elems.iter().map(|e| e.surface.clone()).collect();
                return Ok(ResolvedCodec {
                    codec,
                    surface: format!("( {} )", surface.join(", ")),
                });
            }
        }
        // (b'''') A STRUCTURAL record — the common case, because the solver
        // expands a record alias to an un-named `ty::Ty::Record` row. Recover the
        // nominal name by matching the field SET, then auto-derive `Codec.auto`.
        if let ty::Ty::Record(fields, _) = t {
            let set: BTreeSet<String> =
                fields.iter().map(|(n, _)| n.as_str().to_string()).collect();
            if let Some(key) = self.shapes.record_for_row(fields, self.prefer.as_deref()) {
                return self.auto_derive_record(key, Some(t));
            }
            // A record whose nominal name we cannot recover (an anonymous inline
            // record, or a field-name set shared by two named records whose field
            // types the row does not tell apart) — fail closed with the
            // actionable instruction rather than guess.
            let shown: Vec<String> = set.into_iter().collect();
            return Err(format!(
                "no codec for an anonymous record `{{ {} }}` — `Codec.auto` needs a named type. Give it a top-level `type alias` and a `Codec <T>` binding in the project (spa-split copies it into Shared).",
                shown.join(", ")
            ));
        }
        // (d) No codec — fail closed with an actionable message.
        Err(no_codec_msg(&render_ty(t)))
    }

    /// Record that record `key` (qualified) needs an auto-derived `Codec.auto`
    /// codec, and return the reference to emit (`auto<N>Codec_`) + how
    /// `Shared` names the type. The synthesised nominal blank (`blank<N>_ :
    /// <T>`) is built once and cached in [`CodecResolver::auto_records`]; a
    /// self-referential record is refused (fail closed) rather than looped.
    /// Two records with one bare name (`P1.Refusal`, `P2.Refusal`) get
    /// module-mangled codec names ([`ProjectShapes::ident`]); only two records
    /// whose mangled names still meet (`A_B.C` and `A.B_C`) are refused.
    ///
    /// A record alias with type parameters (`type alias Paged a = { … }`) is
    /// named with the arguments of this use (`Paged Item`), recovered from the
    /// solved row `row`; each instantiation gets its own blank and codec
    /// (`autoPaged_ItemCodec_`). Before v0.27.9 the split wrote the bare name
    /// (`Paged`), which left the parameter free in every generated annotation
    /// that named the type, and the backend failed to type-check.
    fn auto_derive_record(
        &mut self,
        key: String,
        row: Option<&ty::Ty>,
    ) -> Result<ResolvedCodec, String> {
        let shapes: &'a ProjectShapes = self.shapes;
        let (type_ref, ident, arg_types) = match shapes.generic_records.get(&key) {
            None => (shapes.type_ref(&key), shapes.ident(&key), Vec::new()),
            Some(generic) => {
                let (args, arg_types) = self.instantiation(&key, generic, row)?;
                let shown: Vec<String> = args.iter().map(|a| wrap_arg(a)).collect();
                let type_ref = format!("{} {}", shapes.type_ref(&key), shown.join(" "));
                let mut ident = shapes.ident(&key);
                for a in &args {
                    ident.push('_');
                    ident.extend(a.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_'));
                }
                (type_ref, ident, arg_types)
            }
        };
        match self.auto_records.get(&ident) {
            Some(existing) if existing.key == key && existing.type_ref != type_ref => {
                return Err(format!(
                    "two uses of the record `{}` cross the Sky.Spa wire as `{}` and `{}`, and the generated wire module would give both the same codec name. Declare a `Codec ({})` binding in the project for one of them. {}",
                    ProjectShapes::bare(&key),
                    existing.type_ref,
                    type_ref,
                    type_ref,
                    crate::migration_see(SPLIT_REFUSALS)
                ));
            }
            Some(existing) if existing.key != key => {
                return Err(format!(
                    "two record types `{}` and `{}` cross the Sky.Spa wire, and the generated wire module would give both the codec name `auto{}Codec_`. Rename one of them. {}",
                    existing.key,
                    key,
                    ident,
                    crate::migration_see(SPLIT_REFUSALS)
                ));
            }
            Some(_) => {}
            None => {
                let blank = self.synth_blank_literal(&key)?;
                if shapes.is_external(&key) {
                    self.external_modules
                        .insert(ProjectShapes::module_of(&key).to_string());
                }
                self.auto_records.insert(
                    ident.clone(),
                    AutoRecord {
                        key: key.clone(),
                        type_ref: type_ref.clone(),
                        blank,
                        arg_types,
                    },
                );
            }
        }
        Ok(ResolvedCodec {
            codec: format!("auto{ident}Codec_"),
            surface: type_ref,
        })
    }

    /// The type arguments of one use of the parameterised record `key`, as
    /// generated source spells them, recovered by matching the record's field
    /// types against the solved row of the use. Also returns the project types
    /// the arguments name. Fails closed when an argument cannot be recovered
    /// (a parameter no field mentions, or a row that is not concrete there).
    fn instantiation(
        &mut self,
        key: &str,
        generic: &GenericRecord,
        row: Option<&ty::Ty>,
    ) -> Result<(Vec<String>, Vec<String>), String> {
        let name = ProjectShapes::bare(key);
        let refuse = |why: &str| {
            format!(
                "the record `{name}` takes type parameters ({}), and the split cannot name this use of it: {why}. Declare a `Codec ({name} …)` binding for the exact type in the project (spa-split copies it into Shared). {}",
                generic.params.join(", "),
                crate::migration_see(SPLIT_REFUSALS)
            )
        };
        let Some(row @ ty::Ty::Record(..)) = row else {
            return Err(refuse(
                "the use has no field types to read the arguments from",
            ));
        };
        let mut bound: HashMap<String, ty::Ty> = HashMap::new();
        bind_type_params(
            &ty::Ty::Record(
                generic
                    .fields
                    .iter()
                    .map(|(n, t)| (base::Name::new(n), t.clone()))
                    .collect(),
                None,
            ),
            row,
            &generic.params,
            &mut bound,
        );
        let mut args = Vec::new();
        let mut arg_types = Vec::new();
        for p in &generic.params {
            let Some(t) = bound.get(p) else {
                return Err(refuse(&format!("no field shows what `{p}` is")));
            };
            let shown = self
                .type_surface(t, &mut arg_types)
                .ok_or_else(|| refuse(&format!("`{p}` is `{}` here", render_ty(t))))?;
            args.push(shown);
        }
        Ok((args, arg_types))
    }

    /// How generated source spells the solved type `t`, for a type argument:
    /// a project or dependency type by [`ProjectShapes::type_ref`] (a record
    /// recovered from its field set), a stdlib type by its tail name. Adds
    /// each project type it names to `seeds`. `None` for a type with no
    /// spelling (a type variable, a function, an anonymous record).
    fn type_surface(&mut self, t: &ty::Ty, seeds: &mut Vec<String>) -> Option<String> {
        // One level per level of the tree it walks: grow the stack on demand.
        base::ensure_stack(|| {
            let shapes: &'a ProjectShapes = self.shapes;
            let name_key = |this: &mut Self, key: &str, seeds: &mut Vec<String>| {
                if shapes.is_external(key) {
                    this.external_modules
                        .insert(ProjectShapes::module_of(key).to_string());
                } else {
                    seeds.push(ProjectShapes::bare(key).to_string());
                }
                shapes.type_ref(key)
            };
            match t {
                ty::Ty::App(n, args) => {
                    let head = match shapes.key_of(n.as_str()) {
                        Some(k) => name_key(self, k, seeds),
                        None => tail_seg(n.as_str()).to_string(),
                    };
                    let mut out = head;
                    for a in args {
                        out.push(' ');
                        out.push_str(&wrap_arg(&self.type_surface(a, seeds)?));
                    }
                    Some(out)
                }
                ty::Ty::Record(fields, _) => {
                    let key = shapes.record_for_row(fields, self.prefer.as_deref())?;
                    match shapes.generic_records.get(&key) {
                        None => Some(name_key(self, &key, seeds)),
                        Some(generic) => {
                            let (args, mut inner) =
                                self.instantiation(&key, generic, Some(t)).ok()?;
                            seeds.append(&mut inner);
                            let head = name_key(self, &key, seeds);
                            let shown: Vec<String> = args.iter().map(|a| wrap_arg(a)).collect();
                            Some(format!("{head} {}", shown.join(" ")))
                        }
                    }
                }
                ty::Ty::Tuple(xs) => {
                    let mut parts = Vec::new();
                    for x in xs {
                        parts.push(self.type_surface(x, seeds)?);
                    }
                    Some(format!("( {} )", parts.join(", ")))
                }
                ty::Ty::Unit => Some("()".to_string()),
                _ => None,
            }
        })
    }

    /// Synthesise the sound blank RECORD literal for a named record (qualified
    /// `key`) — `{ f1 = <default>, … }`. Recurses into nested records (an
    /// inline blank, its element types coerced by the enclosing top-level
    /// annotation) and defaults a union field to its first nullary
    /// constructor. Fails closed if any field has no synthesisable default, or
    /// on a self-referential record.
    fn synth_blank_literal(&mut self, key: &str) -> Result<String, String> {
        let name = ProjectShapes::bare(key).to_string();
        if self.synth_stack.iter().any(|n| n == key) || self.synth_stack.len() > 32 {
            return Err(format!(
                "no auto-derivable codec for the self-referential record `{name}` — `Codec.auto` needs a finite blank. Define a top-level `Codec {name}` binding in the project (spa-split copies it into Shared)."
            ));
        }
        // `self.shapes` is a `&'a ProjectShapes` that outlives this `&mut self`
        // call, so copying the reference out lets the recursive
        // `default_for_kind(&mut self, …)` run while we read the field list.
        let shapes: &'a ProjectShapes = self.shapes;
        let fields = shapes.records.get(key).ok_or_else(|| {
            format!("no codec for `{name}` — it is not a project record type; define a top-level `Codec {name}` binding in the project.")
        })?;
        if fields.is_empty() {
            return Ok("{}".to_string());
        }
        self.synth_stack.push(key.to_string());
        let mut parts: Vec<String> = Vec::with_capacity(fields.len());
        for (fname, kind) in fields {
            let default = self.default_for_kind(kind, &name, fname)?;
            parts.push(format!("{fname} = {default}"));
        }
        self.synth_stack.pop();
        Ok(render_record_literal(&parts))
    }

    /// The default expression for one field kind (`String` → `""`, a nested
    /// record → an inline blank, a `Dict` → `Dict.empty`, a union → its first
    /// nullary constructor, else its first constructor applied to the defaults
    /// of its arguments).
    fn default_for_kind(
        &mut self,
        kind: &FieldKind,
        owner: &str,
        field: &str,
    ) -> Result<String, String> {
        Ok(match kind {
            FieldKind::Str => "\"\"".to_string(),
            FieldKind::Int => "0".to_string(),
            FieldKind::Float => "0.0".to_string(),
            FieldKind::Bool => "False".to_string(),
            FieldKind::Char => "' '".to_string(),
            FieldKind::Unit => "()".to_string(),
            FieldKind::ListLike => "[]".to_string(),
            FieldKind::MaybeLike => "Nothing".to_string(),
            FieldKind::DictLike => "SpaDict_.empty".to_string(),
            FieldKind::SetLike => "SpaSet_.empty".to_string(),
            FieldKind::Tuple(items) => {
                let mut parts = Vec::with_capacity(items.len());
                for k in items {
                    parts.push(self.default_for_kind(k, owner, field)?);
                }
                format!("( {} )", parts.join(", "))
            }
            FieldKind::Inline(fields) => {
                if fields.is_empty() {
                    return Ok("{}".to_string());
                }
                let mut parts = Vec::with_capacity(fields.len());
                for (n, k) in fields {
                    parts.push(format!("{n} = {}", self.default_for_kind(k, owner, field)?));
                }
                render_record_literal(&parts)
            }
            FieldKind::Record(inner) => self.synth_blank_literal(inner)?,
            FieldKind::Union(u) => {
                let shapes: &'a ProjectShapes = self.shapes;
                if shapes.is_external(u) {
                    self.external_modules
                        .insert(ProjectShapes::module_of(u).to_string());
                }
                let nullary = shapes
                    .unions
                    .get(u)
                    .and_then(|cs| cs.iter().find(|(_, nullary)| *nullary))
                    .map(|(n, _)| n.clone());
                if let Some(c) = nullary {
                    return Ok(shapes.ctor_ref(u, &c));
                }
                // No nullary constructor: the first constructor whose
                // arguments all have a default. A union met again inside its
                // own default (`type T = T T`) has no finite one.
                let bare = ProjectShapes::bare(u).to_string();
                if !self.synth_stack.iter().any(|n| n == u) && self.synth_stack.len() <= 32 {
                    self.synth_stack.push(u.clone());
                    for (c, args) in shapes.union_payloads.get(u).into_iter().flatten() {
                        let mut parts = vec![shapes.ctor_ref(u, c)];
                        let mut ok = true;
                        for a in args {
                            match self.default_for_kind(a, owner, field) {
                                Ok(d) => parts.push(wrap_arg(&d)),
                                Err(_) => {
                                    ok = false;
                                    break;
                                }
                            }
                        }
                        if ok {
                            self.synth_stack.pop();
                            return Ok(format!("({})", parts.join(" ")));
                        }
                    }
                    self.synth_stack.pop();
                }
                return Err(format!(
                    "no auto-derivable blank for field `{field}` of `{owner}`: its type `{bare}` is a union with no nullary constructor and no constructor whose arguments all have a default value, so there is no default value. Define a top-level `Codec {owner}` binding in the project (spa-split copies it into Shared)."
                ));
            }
            FieldKind::Unsupported(surface) => {
                return Err(format!(
                    "no auto-derivable blank for field `{field}` of `{owner}`: its type `{surface}` has no synthesisable default that `Codec.auto` can write and read back (a function, a type parameter, an opaque type or an `Array`). Define a top-level `Codec {owner}` binding in the project (spa-split copies it into Shared)."
                ))
            }
        })
    }
}

/// The actionable error for a wire field type with no codec. The type in the
/// suggested binding is parenthesised when it is an application, so the hint
/// is Sky that parses (`Codec (Set String)`, not `Codec Set String`).
fn no_codec_msg(surface: &str) -> String {
    format!(
        "no codec for a field of type `{surface}` — define a top-level `Codec {}` binding in the project (spa-split copies it into Shared) or reduce the field to a record / `List` / `Maybe` / `Dict` / `Int` / `String` / `Bool` / `Float`",
        wrap_arg(surface)
    )
}

/// The actionable error for a bare top-level data-carrying union that
/// `Codec.auto` cannot decode across the wire. An enum (every constructor
/// nullary) never reaches it: the split writes its `Codec.enum` itself.
fn bare_union_no_codec_msg(name: &str, surface: &str) -> String {
    format!(
        "no codec for a field of type `{surface}` — `Codec.auto` cannot DECODE a bare data-carrying union across the Sky.Spa wire (only a record's FIELDS decode an ADT). Define a top-level `Codec {name}` binding in the project (spa-split copies it into Shared), or carry the value inside a record."
    )
}

/// Render a record literal from `field = value` parts, one field per line, in the
/// `{ … , … }` layout `sky fmt` produces.
fn render_record_literal(parts: &[String]) -> String {
    if parts.is_empty() {
        return "{}".to_string();
    }
    let mut out = String::new();
    for (i, p) in parts.iter().enumerate() {
        let lead = if i == 0 { "{ " } else { ", " };
        out.push_str(&format!("{lead}{p}\n            "));
    }
    // Trim the trailing indentation before the closing brace.
    let out = out.trim_end();
    format!("{out}\n            }}")
}

/// Parenthesise a type argument if it is an application (`List Todo` → wrap;
/// `Todo` → leave) so `List (List Todo)` renders correctly.
fn wrap_arg(surface: &str) -> String {
    if surface.contains(' ') {
        format!("({surface})")
    } else {
        surface.to_string()
    }
}

/// Surface rendering of a type for an error message / a generated field type
/// (`List Todo`, `Todo`, `Int`). Tail-normalises folded nominal names.
fn render_ty(t: &ty::Ty) -> String {
    match t {
        ty::Ty::App(name, args) => {
            let tail = tail_seg(name.as_str());
            if args.is_empty() {
                tail.to_string()
            } else {
                let inner: Vec<String> = args.iter().map(render_ty).collect();
                format!("{} {}", tail, inner.join(" "))
            }
        }
        ty::Ty::Var(n) => n.as_str().to_string(),
        ty::Ty::Unit => "()".to_string(),
        _ => "any".to_string(),
    }
}

/// The tail segment of a folded nominal name (`Sky.Core.List.List` → `List`).
fn tail_seg(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

/// Structural type equality, tolerant of type-variable renaming, with nominal
/// identity decided by `ty::nominal::same` (two names both resolved to a
/// module differ when the modules differ; a bare name is "module unknown") — enough to match a field's type against a
/// user `Codec <T>` binding's T (`List Todo` ≡ `List Todo`).
fn ty_matches(a: &ty::Ty, b: &ty::Ty) -> bool {
    // One level per level of the tree it walks: grow the stack on demand.
    base::ensure_stack(|| {
        use ty::Ty;
        match (a, b) {
            (Ty::App(n1, a1), Ty::App(n2, a2)) => {
                ty::nominal::same(n1.as_str(), n2.as_str())
                    && a1.len() == a2.len()
                    && a1.iter().zip(a2).all(|(x, y)| ty_matches(x, y))
            }
            (Ty::Tuple(x), Ty::Tuple(y)) => {
                x.len() == y.len() && x.iter().zip(y).all(|(p, q)| ty_matches(p, q))
            }
            (Ty::Record(f1, _), Ty::Record(f2, _)) => {
                f1.len() == f2.len()
                    && f1.iter().zip(f2).all(|((n1, t1), (n2, t2))| {
                        n1.as_str() == n2.as_str() && ty_matches(t1, t2)
                    })
            }
            (Ty::Var(_), Ty::Var(_)) => true,
            (Ty::Unit, Ty::Unit) => true,
            (Ty::Fun(a1, b1), Ty::Fun(a2, b2)) => ty_matches(a1, a2) && ty_matches(b1, b2),
            _ => false,
        }
    })
}

/// Collect the bare name of every PROJECT type declaration a type names —
/// used to discover which project declarations a wire field drags into
/// `Shared` (the type-copy seed). Identity is by module: a qualified name is
/// collected only when it names a project module's type, so a stdlib or
/// dependency type never seeds a copy of a same-named project type. A bare
/// name (declaring module unknown) is collected as written.
/// The MODULE-QUALIFIED keys of the project types `t` names (`Types.Plan`),
/// beside the bare names [`collect_ty_names`] gives. The type-copy seed is
/// bare (it is matched against each module's own declarations by name), so
/// without the owning module a wire type `Types.Plan` also seeded an
/// unrelated `type alias Plan` of another module, which the split then moved
/// into `Shared` and stripped from that module's client copy: a local alias
/// that shadows an `exposing (..)` name resolved to the import there.
fn collect_ty_keys(t: &ty::Ty, shapes: &ProjectShapes, out: &mut BTreeSet<String>) {
    base::ensure_stack(|| match t {
        ty::Ty::App(name, args) => {
            let n = name.as_str();
            match shapes.key_of(n) {
                Some(k) if !shapes.is_external(k) => {
                    out.insert(k.to_string());
                }
                Some(_) => {}
                None if n.contains('.')
                    && shapes.project_modules.contains(ProjectShapes::module_of(n)) =>
                {
                    out.insert(n.to_string());
                }
                None => {}
            }
            for a in args {
                collect_ty_keys(a, shapes, out);
            }
        }
        ty::Ty::Tuple(xs) => {
            for x in xs {
                collect_ty_keys(x, shapes, out);
            }
        }
        ty::Ty::Record(fields, _) => {
            for (_, ft) in fields {
                collect_ty_keys(ft, shapes, out);
            }
        }
        ty::Ty::Fun(a, b) => {
            collect_ty_keys(a, shapes, out);
            collect_ty_keys(b, shapes, out);
        }
        ty::Ty::Var(_) | ty::Ty::Unit | ty::Ty::Error => {}
    })
}

/// The type-copy seed as it applies to module `mname`: a bare name whose
/// owning modules are known (from [`collect_ty_keys`]) seeds only a module
/// that owns it; a name of unknown owner seeds every module, as before.
fn seed_for_module(
    seed_ty: &BTreeSet<String>,
    seed_keys: &BTreeSet<String>,
    mname: &str,
) -> BTreeSet<String> {
    seed_ty
        .iter()
        .filter(|n| {
            let mut owners = seed_keys
                .iter()
                .filter(|k| ProjectShapes::bare(k) == n.as_str())
                .map(|k| ProjectShapes::module_of(k))
                .peekable();
            owners.peek().is_none() || owners.any(|o| o == mname)
        })
        .cloned()
        .collect()
}

fn collect_ty_names(t: &ty::Ty, shapes: &ProjectShapes, out: &mut BTreeSet<String>) {
    // One level per level of the tree it walks: grow the stack on demand.
    base::ensure_stack(|| match t {
        ty::Ty::App(name, args) => {
            let n = name.as_str();
            match shapes.key_of(n) {
                Some(k) if !shapes.is_external(k) => {
                    out.insert(ProjectShapes::bare(k).to_string());
                }
                Some(_) => {}
                None if !n.contains('.') => {
                    out.insert(n.to_string());
                }
                None => {
                    if shapes.project_modules.contains(ProjectShapes::module_of(n)) {
                        out.insert(tail_seg(n).to_string());
                    }
                }
            }
            for a in args {
                collect_ty_names(a, shapes, out);
            }
        }
        ty::Ty::Tuple(xs) => {
            for x in xs {
                collect_ty_names(x, shapes, out);
            }
        }
        ty::Ty::Record(fields, _) => {
            for (_, ft) in fields {
                collect_ty_names(ft, shapes, out);
            }
        }
        ty::Ty::Fun(a, b) => {
            collect_ty_names(a, shapes, out);
            collect_ty_names(b, shapes, out);
        }
        ty::Ty::Var(_) | ty::Ty::Unit | ty::Ty::Error => {}
    })
}

/// What `generate` produced, for the CLI + the acceptance test.
pub struct SpaSplitReport {
    pub out_dir: String,
    /// Project-relative paths of every file written.
    pub files: Vec<String>,
    pub server_branches: Vec<String>,
    pub client_branches: Vec<String>,
    /// Server-tainted top-level bindings OMITTED from the frontend source.
    pub excluded: Vec<String>,
    pub notes: Vec<String>,
    /// Build-time WARNINGS the author must see (printed prominently by the CLI).
    /// Currently: a model field whose type `Codec.auto` cannot round-trip through
    /// the SSR model embed, caught at build time rather than as a runtime
    /// console.error + silent fall-back to `init`.
    pub warnings: Vec<String>,
    /// Each part of the app that needs the backend at run time, as a phrase
    /// that names it (`update arm \`Save\``, `App.api routes`, ...). Empty for an
    /// app whose client runs alone, which a native shell can carry inside the
    /// app (`App.withBundledClient`).
    pub server_needs: Vec<String>,
}

/// Modules the frontend must NOT import — physically server-only effect
/// families whose FFI cannot run in the wasm client. Keyed off the module
/// name's tail segment. (`Http`/`Time`/`Random`/`Uuid` are client-*capable*
/// and left importable; the split routes their effects to the server anyway.)
fn is_server_only_module(module_path: &str) -> bool {
    let tail = module_path.rsplit('.').next().unwrap_or(module_path);
    matches!(
        tail,
        "File"
            | "Db"
            | "System"
            | "Process"
            | "Io"
            | "Server"
            | "Auth"
            | "RateLimit"
            | "Middleware"
    )
}

/// Render `s` as a Sky string literal (`redis://h:6379` → `"redis://h:6379"`),
/// escaping the two characters that would otherwise break the literal. Used to
/// bake the `--broker` URL into the generated backend's `spaBroker` binding.
/// The server-tainted top-level defs of the report, by `DefId`.
fn tainted_def_ids(db: &SkyDatabase, report: &SpaPartitionReport) -> HashSet<DefId> {
    let mut want: HashMap<&str, HashSet<&str>> = HashMap::new();
    for t in &report.tainted {
        want.entry(t.module.as_str())
            .or_default()
            .insert(t.name.as_str());
    }
    let mut out = HashSet::new();
    for (mname, names) in want {
        let Some(mid) = db.module_by_name(mname) else {
            continue;
        };
        for td in &db.resolve(mid).top_defs {
            if names.contains(td.name.as_str()) {
                out.insert(td.def);
            }
        }
    }
    out
}

/// The names module `m` writes BARE that resolve to a server-tainted def: its
/// own tainted top-level defs, and a tainted def of another module that `m`
/// imports `exposing` it. Identity comes from the resolver (`ref_occs`), never
/// from a bare name shared across modules: before v0.27.0 the split excluded
/// every def whose bare name matched any tainted def, so a server-only
/// `Net.send` removed the entry's own pure `send` from the client. A qualified
/// reference (`Net.send`) is not a bare name; the module routing handles it.
fn tainted_in_scope(db: &SkyDatabase, tainted: &HashSet<DefId>, m: ModuleId) -> HashSet<String> {
    let resolved = db.resolve(m);
    let mut out: HashSet<String> = resolved
        .top_defs
        .iter()
        .filter(|td| tainted.contains(&td.def))
        .map(|td| td.name.as_str().to_string())
        .collect();
    let parse = db.module_parse(m);
    let text = parse.syntax().text().to_string();
    for occ in &resolved.ref_occs {
        let hir::Res::Def(d) = &occ.res else {
            continue;
        };
        if !tainted.contains(d) {
            continue;
        }
        let (a, b) = occ.span.range;
        if let Some(word) = text.get(a as usize..b as usize) {
            if !word.contains('.') && !word.is_empty() {
                out.insert(word.to_string());
            }
        }
    }
    out
}

fn sky_string_literal(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn lower_first(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_lowercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// The head constructor NAME of a branch label (`"SaveTagged tag"` → `"SaveTagged"`).
fn ctor_name(label: &str) -> &str {
    label.split_whitespace().next().unwrap_or(label)
}

fn slice<'a>(src: &'a str, node: &syntax::SyntaxNode) -> &'a str {
    let r = node.text_range();
    let a = u32::from(r.start()) as usize;
    let b = u32::from(r.end()) as usize;
    src.get(a..b).unwrap_or("")
}

/// The first `UpperIdent` token under a node (a pattern's head ctor, etc.).
fn first_upper(node: &syntax::SyntaxNode) -> Option<String> {
    node.descendants_with_tokens()
        .filter_map(|e| e.into_token())
        .find(|t| t.kind() == SyntaxKind::UpperIdent)
        .map(|t| t.text().to_string())
}

/// One SERVER branch's fully-resolved wire contract: the `<Msg>Req` (read-set
/// fields ∪ Msg args) and `<Msg>Resp` (write-set) records, EACH field carrying a
/// real, compilable `Std.Codec` combinator (never a placeholder).
struct Wire {
    name: String,
    req_fields: WireFields,
    resp_fields: WireFields,
    /// How many leading `req_fields` are the whole Model, carried as ONE
    /// [`WHOLE_MODEL_FIELD`] record that `Codec.inline` flattens into the
    /// request JSON (a whole-model request that also carries Msg args). Zero for
    /// every other request. See [`WireShapes`].
    req_embedded_model: usize,
    /// How many leading `resp_fields` are the whole Model, carried as ONE
    /// [`WHOLE_MODEL_FIELD`] record (see [`embeds_whole_model_response`]).
    /// Zero for every other response.
    resp_embedded_model: usize,
}

/// The fields of one wire record: the whole Model's fields, when the record
/// carries them, then the branch's own fields (#350 C7).
///
/// Every whole-model branch carries each Model field. Before C7 each such
/// branch kept its own resolved copy of the Model's field list (names,
/// codecs, surfaces), so the split held whole-model branches × Model fields
/// of them. The Model's resolved list is now built once per split
/// ([`ModelWireCache`]) and shared.
#[derive(Clone, Default)]
struct WireFields {
    /// The Model's resolved fields, first, when the record carries them.
    model: Option<std::sync::Arc<[ModelFieldTy]>>,
    /// The fields after them (the Msg args, `spaScroll_`, `spaFollow_`, or a
    /// branch's read or write set).
    own: Vec<ModelFieldTy>,
}

impl WireFields {
    fn own(own: Vec<ModelFieldTy>) -> Self {
        WireFields { model: None, own }
    }

    fn model_part(&self) -> &[ModelFieldTy] {
        self.model.as_deref().unwrap_or(&[])
    }

    fn len(&self) -> usize {
        self.model_part().len() + self.own.len()
    }

    fn iter(&self) -> impl Iterator<Item = &ModelFieldTy> {
        self.model_part().iter().chain(self.own.iter())
    }

    fn push(&mut self, f: ModelFieldTy) {
        self.own.push(f);
    }

    /// The first `k` fields and the rest. Borrowed when `k` is the Model
    /// prefix (every embedded-model record) or there is no Model prefix.
    fn split_at(
        &self,
        k: usize,
    ) -> (
        std::borrow::Cow<'_, [ModelFieldTy]>,
        std::borrow::Cow<'_, [ModelFieldTy]>,
    ) {
        use std::borrow::Cow;
        let m = self.model_part();
        if k == m.len() {
            return (Cow::Borrowed(m), Cow::Borrowed(&self.own));
        }
        if k == 0 {
            return (Cow::Borrowed(&[]), self.contiguous());
        }
        if m.is_empty() {
            let k = k.min(self.own.len());
            return (Cow::Borrowed(&self.own[..k]), Cow::Borrowed(&self.own[k..]));
        }
        let all: Vec<ModelFieldTy> = self.iter().cloned().collect();
        let k = k.min(all.len());
        (Cow::Owned(all[..k].to_vec()), Cow::Owned(all[k..].to_vec()))
    }

    /// All the fields as one slice: borrowed unless the record has both a
    /// Model prefix and fields of its own.
    fn contiguous(&self) -> std::borrow::Cow<'_, [ModelFieldTy]> {
        use std::borrow::Cow;
        match &self.model {
            None => Cow::Borrowed(&self.own),
            Some(m) if self.own.is_empty() => Cow::Borrowed(m),
            Some(_) => Cow::Owned(self.iter().cloned().collect()),
        }
    }
}

/// Every field of `wires`, a shared Model prefix once (#350 C7). For the
/// passes that only collect a set from the fields (type names, module
/// aliases): a whole-model wire adds nothing to them that the first one did
/// not, and walking the Model once per whole-model wire was wires × fields.
fn wire_fields_once(wires: &[Wire]) -> Vec<&ModelFieldTy> {
    let mut seen: Vec<*const ModelFieldTy> = Vec::new();
    let mut out = Vec::new();
    for w in wires {
        for fields in [&w.req_fields, &w.resp_fields] {
            if let Some(m) = &fields.model {
                let p = m.as_ptr();
                if !seen.contains(&p) {
                    seen.push(p);
                    out.extend(m.iter());
                }
            }
            out.extend(fields.own.iter());
        }
    }
    out
}

/// The Model's fields with their codecs resolved, built at the first branch
/// that carries the whole Model and shared by every later one (#350 C7).
#[derive(Default)]
struct ModelWireCache {
    resolved: Option<std::sync::Arc<[ModelFieldTy]>>,
}

/// The request field that carries the whole Model on a whole-model request with
/// Msg args. Its codec is `Codec.inline`, so the JSON stays flat: the Model
/// fields, in order, then the Msg args — byte for byte what a flat record of
/// all of them encodes. The Model fields are declared once (`SpaModelWire_`)
/// instead of once per branch.
pub(crate) const WHOLE_MODEL_FIELD: &str = "spaWholeModel_";

/// Whether a branch's request embeds the whole Model as [`WHOLE_MODEL_FIELD`]:
/// it reads the whole model AND binds Msg args. `build_wire` (the `Req` type),
/// `emit_build_req` (what the client sends) and `emit_reconstruct` (what the
/// server reads back) all decide with this one predicate, so they agree.
pub(crate) fn embeds_whole_model(io: &BranchIo, model_field_count: usize) -> bool {
    io.request_whole_model() && !io.msg_args.is_empty() && model_field_count > 0
}

/// Whether a branch's RESPONSE embeds the whole Model as [`WHOLE_MODEL_FIELD`]:
/// it writes the whole model AND the answer carries fields beyond it (the
/// returned-scroll `spaScroll_`, the follow-up `spaFollow_`), so the response
/// is not the Model itself. Its codec is `Codec.inline`, so the JSON is
/// unchanged: the Model fields, in order, then the extra fields.
///
/// Before v0.32.2 such a response was a flat record, and every handler built
/// it with one `field = m2.field` per Model field, and every client arm folded
/// it back with one `field = resp.field` per field. Generated source grew as
/// branches x Model fields: a large production app with 330 Model fields and
/// about 430 such branches generated 5 MB of these literals on each leg, and
/// the wasm client's `update` became one 6.5 MB Go function (issue #350).
///
/// `gen_shared` (the `Resp` type), the backend handler (the value it encodes)
/// and the client `Applied` arm (the fold) all decide with this predicate.
/// A client-result branch answers its task result, not the model, and a boxed
/// Model is already one field: neither embeds.
pub(crate) fn embeds_whole_model_response(
    io: &BranchIo,
    model_field_names: &[String],
    carries_extra_fields: bool,
    client_result: bool,
) -> bool {
    io.writes_whole_model
        && carries_extra_fields
        && !client_result
        && !model_field_names.is_empty()
        && model_field_names != [spa_partition::BOXED_MODEL_FIELD]
}

/// Look a Model field's typed entry up by name.
/// A model field's type that `Codec.auto` cannot faithfully round-trip through
/// the Sky.Spa SSR model embed, returning the surface type label to name in the
/// diagnostic (or `None` when the field round-trips).
///
/// The key types a `withClientCrypto` app keeps on the DEVICE, by resolved
/// qualified name (not a bare tail, so a user's own `SecretKey` or `Transport`
/// is not matched): the Std.Crypto secret keys and protocol states, and
/// `Sky.Core.Secret`.
const DEVICE_KEY_TYPES: &[&str] = &[
    "Std.Crypto.Kx.SecretKey",
    "Std.Crypto.Kx.Hybrid.SecretKey",
    "Std.Crypto.Sign.SecretKey",
    "Std.Crypto.Noise.Handshake",
    "Std.Crypto.Noise.Transport",
    "Std.Crypto.Cpace.Pending",
    "Sky.Core.Secret.Secret",
];

/// The constructor payload types of every union the program declares, keyed by
/// the union's type name as a resolved type carries it (module-qualified when
/// the world qualifies it, else bare). Read from the type world's constructor
/// schemes, so a payload that names another type is already resolved.
pub(crate) type UnionPayloads = HashMap<String, Vec<ty::Ty>>;

/// Build [`UnionPayloads`] from the db's type world.
fn union_payloads(db: &SkyDatabase) -> UnionPayloads {
    use ty::TyDb;
    let world = db.type_world();
    let mut out: UnionPayloads = HashMap::new();
    for (_, scheme) in world.ctors().iter() {
        let ty = scheme.to_ty();
        let mut t = &ty;
        let mut args: Vec<ty::Ty> = Vec::new();
        while let ty::Ty::Fun(a, b) = t {
            args.push((**a).clone());
            t = b;
        }
        if let ty::Ty::App(name, _) = t {
            out.entry(name.as_str().to_string())
                .or_default()
                .extend(args);
        }
    }
    out
}

/// The first device-held key type anywhere in `t` (inside `List` / `Maybe` /
/// `Result` / a tuple / a record / a function, or the constructor payloads of
/// a user union, B-2), as its qualified name. `unions` gives each union's
/// payload types; a union already on the walk is not entered again, so a
/// recursive type terminates.
fn device_key_in(t: &ty::Ty, unions: &UnionPayloads) -> Option<String> {
    match never_on_wire_in(t, unions, true, None)? {
        WireRefusal::DeviceKey(k) => Some(k),
        WireRefusal::SessionState(_) => None,
    }
}

/// A type in the never-on-wire set: what it is, and its name.
enum WireRefusal {
    /// A device-held key type (`withClientCrypto`).
    DeviceKey(String),
    /// The app's session state (`withSessionState`, #374).
    SessionState(String),
}

impl WireRefusal {
    fn wire_error(&self) -> String {
        match self {
            WireRefusal::DeviceKey(k) => device_key_wire_error(k),
            WireRefusal::SessionState(s) => format!(
                "`{s}` is the app's session state (`App.withSessionState`), and it never \
                 crosses between client and server. Read it in a server branch with \
                 `Session.get` and send only what the page needs"
            ),
        }
    }
}

/// The ONE never-on-wire set of the split: the first part of `t` that may
/// never cross between client and server, or `None`. `device_keys`: the
/// app's device key types (`withClientCrypto`); `session_state`: the app's
/// `Std.Session` state type (`withSessionState`). The walk goes through
/// records, tuples, functions, type arguments and the payloads of the
/// program's own unions (a key or the state inside `type Box = Box K` is
/// found too).
fn never_on_wire_in(
    t: &ty::Ty,
    unions: &UnionPayloads,
    device_keys: bool,
    session_state: Option<&ty::Ty>,
) -> Option<WireRefusal> {
    struct Walk<'a> {
        unions: &'a UnionPayloads,
        device_keys: bool,
        session_state: Option<&'a ty::Ty>,
    }
    impl Walk<'_> {
        fn go(&self, t: &ty::Ty, seen: &mut Vec<String>) -> Option<WireRefusal> {
            // One level per level of the tree it walks: grow the stack on demand.
            base::ensure_stack(|| {
                if let Some(s) = self.session_state {
                    if ty::session_state::is_state_type(t, s) {
                        return Some(WireRefusal::SessionState(t.render_pretty()));
                    }
                }
                match t {
                    ty::Ty::App(name, args) => {
                        let n = name.as_str();
                        if self.device_keys && DEVICE_KEY_TYPES.contains(&n) {
                            return Some(WireRefusal::DeviceKey(n.to_string()));
                        }
                        if let Some(k) = args.iter().find_map(|a| self.go(a, seen)) {
                            return Some(k);
                        }
                        if seen.iter().any(|s| s == n) {
                            return None;
                        }
                        let payloads = self.unions.get(n)?;
                        seen.push(n.to_string());
                        payloads.iter().find_map(|p| self.go(p, seen))
                    }
                    ty::Ty::Record(fields, _) => fields.iter().find_map(|(_, t)| self.go(t, seen)),
                    ty::Ty::Tuple(items) => items.iter().find_map(|t| self.go(t, seen)),
                    ty::Ty::Fun(a, b) => self.go(a, seen).or_else(|| self.go(b, seen)),
                    _ => None,
                }
            })
        }
    }
    if !device_keys && session_state.is_none() {
        return None;
    }
    Walk {
        unions,
        device_keys,
        session_state,
    }
    .go(t, &mut Vec::new())
}

/// Does a model field hold a `Secret` or a `Std.Crypto` secret key or
/// protocol state anywhere in its type (resolved type, else the surface
/// name)? Such a field is refused from the model of a client app (#374).
fn field_holds_secret(f: &ModelFieldTy) -> bool {
    fn secret_name(n: &str) -> bool {
        let tail = n.rsplit('.').next().unwrap_or(n);
        n == "Sky.Core.Secret.Secret"
            || (n == "Secret")
            || DEVICE_KEY_TYPES.contains(&n)
            || tail == "SecretKey"
            || ["Noise.Handshake", "Noise.Transport", "Cpace.Pending"]
                .iter()
                .any(|q| n == *q || n.ends_with(&format!(".{q}")))
    }
    fn walk(t: &ty::Ty) -> bool {
        base::ensure_stack(|| match t {
            ty::Ty::App(n, args) => secret_name(n.as_str()) || args.iter().any(walk),
            ty::Ty::Record(fs, _) => fs.iter().any(|(_, x)| walk(x)),
            ty::Ty::Tuple(xs) => xs.iter().any(walk),
            _ => false,
        })
    }
    match &f.ty {
        Some(t) => walk(t),
        None => f
            .ty_name
            .split(|c: char| !c.is_alphanumeric() && c != '.' && c != '_')
            .any(secret_name),
    }
}

/// The refusal for a device-held key on the client/server wire.
fn device_key_wire_error(key_ty: &str) -> String {
    format!(
        "`{key_ty}` is key material the device keeps (`withClientCrypto`), and it never \
         crosses between client and server. Send a value that is safe to share (a public \
         key, a ciphertext), or handle the key in a client arm"
    )
}

/// With `withClientCrypto`: the model fields that hold a device key. A field
/// typed `Maybe K` (K a device key type, at the top level) is DEVICE-ONLY: the
/// first-paint model and the saved model write it as `Nothing`, so neither the
/// page HTML nor localStorage carries the key, and it is `Nothing` after a
/// reload. Any other shape that holds a key is an `Err`: neither the first paint
/// nor the saved model could leave it out.
fn device_only_fields(
    model_fields: &[ModelFieldTy],
    unions: &UnionPayloads,
) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for f in model_fields {
        let Some(t) = f.ty.as_deref() else {
            continue;
        };
        let Some(key) = device_key_in(t, unions) else {
            continue;
        };
        let top_maybe_key = matches!(t, ty::Ty::App(n, args)
            if tail_seg(n.as_str()) == "Maybe"
                && args.len() == 1
                && matches!(&args[0], ty::Ty::App(k, _) if DEVICE_KEY_TYPES.contains(&k.as_str())));
        if top_maybe_key {
            out.push(f.name.clone());
        } else {
            return Err(format!(
                "sky.spa: model field `{}` has type `{}`, which holds `{key}`, key material the \
                 device keeps (`withClientCrypto`). The first-paint model and the saved model \
                 cannot carry it. Declare the field `Maybe {}` so the build leaves it out of \
                 both (it is `Nothing` after a reload). A key inside a union of your own is \
                 found too since v0.27.0: {}",
                f.name,
                f.ty_name,
                tail_seg(&key),
                crate::migration_see("client-crypto-keys-inside-unions")
            ));
        }
    }
    Ok(out)
}

/// The fields of the record alias `ty_name` (qualified or not) as the program
/// declares it, with each field type resolved in the declaring module. Empty
/// when no project module declares a record alias of that name.
fn declared_record_fields(
    db: &SkyDatabase,
    check_ids: &[ModuleId],
    ty_name: &str,
) -> Vec<(String, ty::Ty)> {
    use ty::TyDb;
    let tail = tail_seg(ty_name.trim());
    let world = db.type_world();
    for m in check_ids {
        for d in db.module_parse(*m).tree().decls() {
            if let syntax::ast::Decl::Alias(a) = d {
                if a.name().is_some_and(|n| n.text() == tail) {
                    let fields = world.record_alias_fields_resolved(db, *m, a.syntax());
                    if !fields.is_empty() {
                        return fields;
                    }
                }
            }
        }
    }
    Vec::new()
}

/// The model fields with a field's type taken from the declared alias when
/// the inferred one holds no device key but the declared one does. An app
/// whose `init` sets `hs = Nothing` and whose `update` never touches `hs`
/// infers `hs : Maybe a`; its `type alias Model` says `Maybe
/// Noise.Handshake`, and that is the type the client build gives the field.
///
/// A declared field the inferred model does not list at all (`update` only
/// updates other fields, so its row leaves `hs` out) is added with its
/// declared type.
fn with_declared_field_types(
    fields: &[ModelFieldTy],
    declared: &[(String, ty::Ty)],
    unions: &UnionPayloads,
) -> Vec<ModelFieldTy> {
    let mut out: Vec<ModelFieldTy> = fields
        .iter()
        .map(|f| {
            let mut f = f.clone();
            let inferred_key = f.ty.as_ref().and_then(|t| device_key_in(t, unions));
            if inferred_key.is_none() {
                if let Some((_, t)) = declared.iter().find(|(n, _)| *n == f.name) {
                    if device_key_in(t, unions).is_some() {
                        f.ty = Some(std::sync::Arc::new(t.clone()));
                        f.ty_name = render_ty(t);
                    }
                }
            }
            f
        })
        .collect();
    for (n, t) in declared {
        if !out.iter().any(|f| f.name == *n) {
            out.push(ModelFieldTy {
                name: n.clone(),
                ty_name: render_ty(t),
                codec: None,
                ty: Some(std::sync::Arc::new(t.clone())),
            });
        }
    }
    out
}

/// Runtime handles a Sky.Spa CLIENT holds in its model (a socket it opened
/// with `WebSocket.connect`). A top-level `Maybe` of one is client-only, like
/// a device key (see [`device_only_fields`]).
const CLIENT_HANDLE_TYPES: &[&str] = &["Sky.Core.WebSocket.WebSocket"];

/// `Maybe H`, with `H` one of [`CLIENT_HANDLE_TYPES`].
fn is_maybe_client_handle(t: &ty::Ty) -> bool {
    matches!(t, ty::Ty::App(n, args)
        if tail_seg(n.as_str()) == "Maybe"
            && args.len() == 1
            && matches!(&args[0], ty::Ty::App(h, _) if CLIENT_HANDLE_TYPES.contains(&h.as_str())))
}

/// The model JSON writer for a model that holds a device key
/// (`withClientCrypto`). `Codec.auto`'s `Encodable` bound refuses a key
/// ANYWHERE in the type, and the model type still names `Maybe
/// Noise.Handshake`; the generated code writes each such field `Nothing`
/// before it calls this, so no key is encoded. Every other field is checked
/// with the same `Encodable` rule by the split itself (a build error in this
/// mode, see `generate`). Same bytes as `Codec.toJson (Codec.auto m) m`
/// (`rt.Spa_modelToJson`); `Spa_*` is the kernel prefix a generated project
/// may bind.
const DEVICE_MODEL_TO_JSON: &str =
    "-- The model as JSON with its device-held keys already written `Nothing`.\n\
     spaModelToJson_ : m -> String\n\
     spaModelToJson_ =\n    \
     SpaFfi_.kernel \"Spa_modelToJson\"\n\n\n";

/// The decoder twin of [`DEVICE_MODEL_TO_JSON`]: `Codec.fromJson (Codec.auto
/// blank) s` (`rt.Spa_modelFromJson`). The caller clears the device-only
/// fields of the result, so no key can be planted from the page or storage.
const DEVICE_MODEL_FROM_JSON: &str =
    "-- The model from JSON; the caller clears its device-held keys.\n\
     spaModelFromJson_ : m -> String -> Result Error m\n\
     spaModelFromJson_ =\n    \
     SpaFfi_.kernel \"Spa_modelFromJson\"\n\n\n";

/// `{ <base> | f1 = Nothing, f2 = Nothing }` — the model with its device-only
/// fields cleared, or `base` unchanged when there are none.
fn clear_device_only(base: &str, device_only: &[String]) -> String {
    if device_only.is_empty() {
        return base.to_string();
    }
    let sets = device_only
        .iter()
        .map(|f| format!("{f} = Nothing"))
        .collect::<Vec<_>>()
        .join(", ");
    format!("{{ {base} | {sets} }}")
}

/// The SSR first paint embeds `Codec.toJson (Codec.auto model)` and the client
/// decodes it with the symmetric `Codec.fromJson (Codec.auto blank)`. Most
/// stdlib shapes round-trip: the runtime encoder/decoder (runtime-go
/// codec_auto.go) has arms for `List`, `Maybe`, `Dict`, `Set`, `Decimal`,
/// `Money`, and general data-carrying ADTs, each covered by codec_auto_test.go —
/// so they are deliberately NOT flagged (flagging a type that works would be a
/// false positive on a shipping app).
///
/// The type that provably CANNOT survive the round-trip is the opaque `Secret`:
/// `rt.Secret` carries an unexported field and a `MarshalJSON` that redacts
/// itself in every JSON path, so an embedded secret comes back as a redacted /
/// empty value — a silent SSR-embed vs client-decode divergence — and, worse, a
/// real secret must never be embedded in the first-paint HTML the client can
/// read. Detected on the resolved type's nominal tail (the same tail-segment
/// convention `field_ty_codec` uses), with a surface-name fallback.
fn codec_auto_unencodable(f: &ModelFieldTy, db: Option<&dyn ty::TyDb>) -> Option<(String, String)> {
    // The nominal tail, e.g. `Sky.Core.Set.Set` -> "Set". Same tail convention
    // `field_ty_codec` uses.
    fn tail(name: &str) -> &str {
        name.rsplit('.').next().unwrap_or(name)
    }
    // Find a provably un-round-trippable nominal ANYWHERE in the type — top
    // level or nested inside List / Maybe / Dict / Tuple / a record field. One
    // shape qualifies (Money / Decimal / Dict / Set / Maybe / List / Time.Posix
    // / data-carrying ADTs all round-trip, covered by codec_auto_test.go and
    // codec_auto_set_test.go — flagging one would be a false positive on a
    // shipping app):
    //   * "Secret" — rt.Secret redacts itself in every JSON path.
    // A `Set` was the second until v0.33.0: its Go slot is `any` and the
    // decode had no `Set` arm. The field's declared type now names the element
    // (`rt.SkySet[<elem>]`) and `Codec.auto` reads the Set back by it.
    // A Std.Crypto secret key or protocol state (v0.27.0): each redacts
    // itself in every JSON path, like `Secret`. `SecretKey` is matched on its
    // tail (Std.Crypto.Sign / Std.Crypto.Kx); the protocol states by their
    // module-qualified tail, so a user's own `Transport` is not flagged.
    // The SURFACE form (the fallback below reads the type as written:
    // `Sign.SecretKey`, `Noise.Transport`) is matched on its tail, which errs
    // toward flagging.
    fn is_crypto_secret(name: &str) -> bool {
        tail(name) == "SecretKey"
            || ["Noise.Handshake", "Noise.Transport", "Cpace.Pending"]
                .iter()
                .any(|q| name == *q || name.ends_with(&format!(".{q}")))
    }
    // A RESOLVED type names its declaring module (`Std.Crypto.Kx.SecretKey`),
    // so it is matched exactly: the app's own `Main.SecretKey` or
    // `Main.Secret` is not taken for the stdlib's. A bare resolved name
    // (declaring module unknown, `ty::nominal`) keeps the surface match.
    fn resolved_kind(name: &str) -> Option<&'static str> {
        if name.contains('.') {
            return match name {
                "Sky.Core.Secret.Secret" => Some("Secret"),
                n if DEVICE_KEY_TYPES.contains(&n) => Some("SecretKey"),
                _ => None,
            };
        }
        if is_crypto_secret(name) {
            Some("SecretKey")
        } else if name == "Secret" {
            Some("Secret")
        } else {
            None
        }
    }
    fn scan(t: &ty::Ty) -> Option<&'static str> {
        // One level per level of the tree it walks: grow the stack on demand.
        base::ensure_stack(|| match t {
            ty::Ty::App(name, args) => {
                if let Some(kind) = resolved_kind(name.as_str()) {
                    return Some(kind);
                }
                args.iter().find_map(scan)
            }
            ty::Ty::Record(fields, _) => fields.iter().find_map(|(_, t)| scan(t)),
            ty::Ty::Tuple(items) => items.iter().find_map(scan),
            ty::Ty::Fun(a, b) => scan(a).or_else(|| scan(b)),
            _ => None,
        })
    }
    let why = |kind: &str| -> String {
        if kind == "SecretKey" {
            return "a Std.Crypto secret key or protocol state (`SecretKey`, `Noise.Handshake`, `Noise.Transport`, `Cpace.Pending`) holds secret key material and redacts itself in every JSON path, so the first paint would embed a redacted value the client decodes wrong — and a secret key must never be embedded in client-readable HTML. Keep it server-side (out of the client model).".to_string();
        }
        "`Secret` redacts itself in every JSON path (rt.Secret.MarshalJSON), so the first paint would embed a redacted/empty value and the client would decode it back wrong — a silent SSR-embed vs client-decode divergence — and a secret must never be embedded in client-readable HTML. Keep the secret server-side (out of the client model), or model a non-secret handle the client can safely carry.".to_string()
    };
    // The shared `Encodable` rule (B-1): the checker and the split agree on
    // which types encode (a function, a `Secret`, a crypto key, a runtime
    // handle, ...).
    if let (Some(t), Some(db)) = (&f.ty, db) {
        if let Some(bad) = ty::encodable::check(t, db) {
            return Some((f.ty_name.clone(), bad.message()));
        }
    }
    if let Some(t) = &f.ty {
        if let Some(kind) = scan(t) {
            return Some((f.ty_name.clone(), why(kind)));
        }
    }
    // Resolved type unavailable — fall back to the surface rendering. Tokenise
    // it (a rendered application is `Set String`, `Maybe Secret`, `{ k : Secret }`)
    // and match any token's nominal tail, so a nested occurrence is still caught.
    if f.ty.is_none() {
        for tok in f
            .ty_name
            .split(|c: char| !c.is_alphanumeric() && c != '.' && c != '_')
        {
            if is_crypto_secret(tok) {
                return Some((f.ty_name.clone(), why("SecretKey")));
            }
            match tail(tok) {
                "Secret" => return Some((f.ty_name.clone(), why("Secret"))),
                _ => {}
            }
        }
    }
    None
}

fn lookup_field(model_fields: &[ModelFieldTy], name: &str) -> ModelFieldTy {
    model_fields
        .iter()
        .find(|f| f.name == name)
        .cloned()
        .unwrap_or(ModelFieldTy {
            name: name.to_string(),
            ty_name: "any".into(),
            codec: None,
            ty: None,
        })
}

/// Build one branch's resolved [`Wire`], resolving every field's codec through
/// `resolver` (which records the user codec bindings that must be copied into
/// `Shared`). Fails closed: a field whose codec cannot be resolved returns an
/// Err naming the field + type, so the generator refuses rather than emit a
/// `Shared` that will not compile.
/// PATTERN-2 (client-result perform) descriptor for one server root branch. The
/// root's RPC answers with the task RESULT (`result_ty`, a `Result Error T`); the
/// frontend dispatches `result_msg result` client-side.
#[derive(Clone)]
struct ClientResultInfo {
    /// The CLIENT result Msg the frontend dispatches with the whole result value.
    result_msg: String,
    /// The task's result type (`Result Error T`) — the RPC response payload,
    /// carried in the root's `<Root>Resp` record as a single `result : List
    /// (Result Error T)` field: one element when a server task ran, none when
    /// the branch's command was `Cmd.none`.
    result_ty: ty::Ty,
}

/// SPA-3: what the split needs to make a server branch's returned command RUN.
/// A follow-up branch's RPC runs every server `Cmd.perform` leaf of the command
/// its `update` returns (runtime `Spa_collectFollowUps`), encodes the resulting
/// follow-up Msgs (one `SpaFollow<Ctor>Req` wire record per constructor) into
/// the `spaFollow_` response field, and the client decodes them and dispatches
/// them through its own `update` (`Spa.followUps`). A `Std.Native` leaf runs in
/// the client when the RPC is sent (`Spa.rpcWith` residual).
pub(crate) struct FollowCtx {
    /// Follow-up branch → whether one of its perform leaves is a `Std.Native`
    /// client effect.
    branches: HashMap<String, bool>,
    /// Every follow-up Msg constructor the wire covers, with its arity.
    ctors: Vec<(String, usize)>,
    /// Constructors that MAY be a follow-up (a branch whose command could not
    /// be read) but have no wire codec, with their arity. The backend encoder
    /// drops one and logs a classified error (never silent; R1).
    outside_wire: Vec<(String, usize)>,
    /// How many constructors the Msg union has (a `_` arm is emitted only when
    /// the covered set is smaller — a redundant arm is rejected).
    all_ctors: usize,
    /// The Msg union's name and declaring module.
    msg_ty: String,
    msg_module: ModuleId,
    msg_module_name: String,
    /// The `Std.Native` import alias of each module that declares a follow-up
    /// arm (the residual extraction looks for `<alias>.` in a command leaf).
    native_alias: HashMap<ModuleId, String>,
    /// D6: per follow-up branch, the model fields its follow-ups write that the
    /// branch itself does not. A legacy request (no `X-Sky-Wire`) settles the
    /// follow-ups on the server (`spaLegacySettle_`), so its answer carries
    /// these too. A current client ignores them (it applies only the branch's
    /// own write-set, then runs the follow-ups itself).
    legacy_writes: HashMap<String, Vec<String>>,
}

impl FollowCtx {
    /// The qualifier for Msg constructor / type references emitted into module
    /// `here`: none when `here` declares the Msg union, else the dedicated
    /// `SpaMsgMod_` alias (see [`FollowCtx::import_for`]).
    fn q(&self, here: ModuleId) -> &'static str {
        if here == self.msg_module {
            ""
        } else {
            "SpaMsgMod_."
        }
    }
    /// The import line a module needs for qualifier `q` (none for a bare `q`).
    fn import_for_q(&self, q: &str) -> Option<String> {
        (!q.is_empty()).then(|| format!("import {} as SpaMsgMod_", self.msg_module_name))
    }
}

/// D6: what the follow-ups of server branch `branch` read and write when a
/// legacy request settles them on the server (`spaLegacySettle_`). The union
/// over the arms of every follow-up Msg, transitively through follow-ups that
/// have follow-ups of their own. A command that cannot be read stands for
/// every Msg, and an arm whose sets are unknown stands for the whole model.
#[derive(Default)]
struct LegacyFollowSets {
    reads_whole: bool,
    reads: BTreeSet<String>,
    writes_whole: bool,
    writes: BTreeSet<String>,
}

fn legacy_follow_sets(
    branch: &str,
    follow_up: &[spa_partition::FollowUpBranch],
    branches: &[spa_partition::BranchVerdict],
) -> LegacyFollowSets {
    let mut out = LegacyFollowSets::default();
    let every: Vec<String> = branches
        .iter()
        .map(|b| ctor_name(&b.msg).to_string())
        .collect();
    let next = |b: &str| -> Vec<String> {
        follow_up
            .iter()
            .filter(|f| f.branch == b)
            .flat_map(|f| f.ctors.clone().unwrap_or_else(|| every.clone()))
            .collect()
    };
    let mut seen: HashSet<String> = HashSet::new();
    let mut queue: Vec<String> = next(branch);
    while let Some(c) = queue.pop() {
        if !seen.insert(c.clone()) {
            continue;
        }
        for v in branches.iter().filter(|v| ctor_name(&v.msg) == c) {
            match v.io.as_ref().or(v.client_io.as_ref()) {
                Some(io) => {
                    out.reads_whole |= io.reads_whole_model;
                    out.reads.extend(io.read_fields.iter().cloned());
                    out.writes_whole |= io.writes_whole_model;
                    out.writes.extend(io.write_fields.iter().cloned());
                }
                None => {
                    out.reads_whole = true;
                    out.writes_whole = true;
                }
            }
        }
        queue.extend(next(&c));
    }
    out
}

/// Build the [`FollowCtx`] for the follow-up branches that are wire (`server`)
/// branches, adding their wires: `spaFollow_ : String` on each follow-up
/// branch's response, and one `SpaFollow<Ctor>Req` record per follow-up Msg
/// constructor (its arguments `a0`, `a1`, …). A constructor whose argument has
/// no codec FAILS the build, naming it — a follow-up is never silently dropped.
#[allow(clippy::too_many_arguments)]
fn build_follow_ctx(
    db: &SkyDatabase,
    check_ids: &[ModuleId],
    server: &[(String, BranchIo)],
    follow_up: &[spa_partition::FollowUpBranch],
    // The constructors that identify the `Msg` union (see `msg_marks`).
    msg_marks: &HashSet<String>,
    wires: &mut Vec<Wire>,
    resolver: &mut CodecResolver,
    // Server-internal Msgs have no client arm (pruned from the client `Msg`).
    // The partition never makes a KNOWN follow-up server-internal; a Msg that
    // only an unreadable command might return is kept off the wire (below).
    server_internal: &HashSet<String>,
    warnings: &mut Vec<String>,
    // D6: every branch verdict and the Model's fields, for the legacy answer's
    // merged write-set.
    verdicts: &[spa_partition::BranchVerdict],
    model_fields: &[ModelFieldTy],
) -> Result<Option<FollowCtx>, String> {
    let wire_names: HashSet<&str> = server.iter().map(|(n, _)| n.as_str()).collect();
    let fu: Vec<&spa_partition::FollowUpBranch> = follow_up
        .iter()
        .filter(|f| wire_names.contains(f.branch.as_str()))
        .collect();
    if fu.is_empty() {
        return Ok(None);
    }
    // The Msg union: the union whose variants include the follow-up branches.
    let mut want: HashSet<&str> = fu.iter().map(|f| f.branch.as_str()).collect();
    want.extend(msg_marks.iter().map(|m| m.as_str()));
    let mut found: Option<(ModuleId, syntax::ast::Decl)> = None;
    'mods: for m in check_ids {
        for d in db.module_parse(*m).tree().decls() {
            if matches!(decl_kind(&d), DeclKind::Union)
                && union_variant_names(&d)
                    .iter()
                    .any(|v| want.contains(v.as_str()))
            {
                found = Some((*m, d));
                break 'mods;
            }
        }
    }
    let (msg_module, msg_decl) = found.ok_or_else(|| {
        "sky.spa: cannot find the Msg union of the follow-up branches".to_string()
    })?;
    let msg_ty = decl_name(&msg_decl).unwrap_or_else(|| "Msg".to_string());
    let all_variants = union_variant_names(&msg_decl);
    // `known`: constructors a resolved perform leaf NAMES — each is a certain
    // follow-up, so one that cannot cross fails the build. A branch whose
    // command the analysis could not read stands in the WHOLE union; most of
    // those constructors are never its follow-up, so one without a wire codec
    // is left off the wire with a build warning, and the backend logs a
    // classified error if it ever does occur (R1).
    let mut known: BTreeSet<String> = BTreeSet::new();
    let mut unknown_branches: Vec<&str> = Vec::new();
    for f in &fu {
        match &f.ctors {
            Some(cs) => known.extend(cs.iter().cloned()),
            None => unknown_branches.push(f.branch.as_str()),
        }
    }
    let mut ctor_set: BTreeSet<String> = known.clone();
    if !unknown_branches.is_empty() {
        ctor_set.extend(all_variants.iter().cloned());
    }
    // A known follow-up is never server-internal: the partition withdraws such
    // a Msg from the prune (spa_partition::compute_server_chaining). Assert it:
    // a pruned Msg on the wire has no client arm to decode it.
    if let Some(c) = known.iter().find(|c| server_internal.contains(*c)) {
        return Err(format!(
            "sky.spa: internal error: follow-up Msg `{c}` of server branch(es) is also \
             server-internal (it would reach the client with no arm to run it)"
        ));
    }
    let branch_list = fu
        .iter()
        .map(|f| format!("`{}`", f.branch))
        .collect::<Vec<_>>()
        .join(", ");
    let mut ctors: Vec<(String, usize)> = Vec::new();
    let mut outside_wire: Vec<(String, usize)> = Vec::new();
    let mut outside_why: Vec<String> = Vec::new();
    'ctor: for c in &ctor_set {
        // A server-internal Msg that only an unreadable command might return has
        // no client arm: it stays off the wire, and the backend drops it with the
        // classified `SpaFollowUpOutsideWire` error if it ever occurs (R1).
        if server_internal.contains(c) {
            let n = union_variant_arg_types(db, msg_module, &msg_decl, c)
                .map(|a| a.len())
                .unwrap_or(0);
            outside_wire.push((c.clone(), n));
            outside_why.push(format!("`{c}` (it runs on the server inside a chain)"));
            continue 'ctor;
        }
        let args = union_variant_arg_types(db, msg_module, &msg_decl, c).ok_or_else(|| {
            format!("sky.spa: follow-up Msg `{c}` of server branch(es) {branch_list} is not a constructor of `{msg_ty}`")
        })?;
        let mut fields: Vec<ModelFieldTy> = Vec::new();
        for (i, t) in args.iter().enumerate() {
            let r = match resolver.resolve(t) {
                Ok(r) => r,
                Err(e) if !known.contains(c) => {
                    outside_wire.push((c.clone(), args.len()));
                    outside_why.push(format!("`{c}` (argument {}: {e})", i + 1));
                    continue 'ctor;
                }
                Err(e) => {
                    return Err(format!(
                        "sky.spa: server branch(es) {branch_list} return a command whose follow-up Msg `{c}` \
                         cannot cross to the client — argument {} has no wire codec: {e}. Give the argument a \
                         codec-able type (a record, a List, a Result Error, a primitive), or run the follow-up \
                         from a client arm.",
                        i + 1
                    ))
                }
            };
            fields.push(ModelFieldTy {
                name: format!("a{i}"),
                ty_name: r.surface,
                codec: Some(r.codec),
                ty: Some(std::sync::Arc::new(t.clone())),
            });
        }
        ctors.push((c.clone(), args.len()));
        wires.push(Wire {
            name: format!("SpaFollow{c}"),
            req_fields: WireFields::own(fields),
            resp_fields: WireFields::default(),
            req_embedded_model: 0,
            resp_embedded_model: 0,
        });
    }
    let mut legacy_writes: HashMap<String, Vec<String>> = HashMap::new();
    for w in wires.iter_mut() {
        if fu.iter().any(|f| f.branch == w.name) {
            // D6: the legacy answer carries the follow-ups' writes as well.
            let sets = legacy_follow_sets(&w.name, follow_up, verdicts);
            let extra: Vec<String> = model_fields
                .iter()
                .map(|f| f.name.clone())
                .filter(|n| sets.writes_whole || sets.writes.contains(n))
                .filter(|n| !w.resp_fields.iter().any(|f| &f.name == n))
                .collect();
            let mut carried: Vec<String> = Vec::new();
            for name in &extra {
                let mut f = lookup_field(model_fields, name);
                // A device key never crosses a wire (`App.withClientCrypto`):
                // the legacy answer leaves it out, as the current one does.
                if resolver.device_keys
                    && f.ty
                        .as_ref()
                        .and_then(|t| device_key_in(t, &resolver.unions))
                        .is_some()
                {
                    continue;
                }
                if f.codec.is_none() {
                    let Some(t) = f.ty.clone() else {
                        warnings.push(format!(
                            "server branch `{}`: model field `{name}`, which its follow-ups write, has no recoverable type, so a page from before v0.27.0 (no `X-Sky-Wire`) does not receive it in the answer",
                            w.name
                        ));
                        continue;
                    };
                    match resolver.resolve(&t) {
                        Ok(r) => {
                            f.codec = Some(r.codec);
                            f.ty_name = r.surface;
                        }
                        Err(e) => {
                            warnings.push(format!(
                                "server branch `{}`: model field `{name}`, which its follow-ups write, has no wire codec ({e}), so a page from before v0.27.0 (no `X-Sky-Wire`) does not receive it in the answer",
                                w.name
                            ));
                            continue;
                        }
                    }
                }
                w.resp_fields.push(f);
                carried.push(name.clone());
            }
            if !carried.is_empty() {
                legacy_writes.insert(w.name.clone(), carried);
            }
            w.resp_fields.push(ModelFieldTy {
                name: "spaFollow_".to_string(),
                ty_name: "String".to_string(),
                codec: Some("SpaCodec_.string".to_string()),
                ty: None,
            });
        }
    }
    let mut native_alias: HashMap<ModuleId, String> = HashMap::new();
    for m in check_ids {
        let parse = db.module_parse(*m);
        let msrc = parse.syntax().text().to_string();
        for i in collect_imports(&parse.tree(), &msrc) {
            if i.module_path == "Std.Native" {
                let alias = i
                    .text
                    .split_whitespace()
                    .skip_while(|w| *w != "as")
                    .nth(1)
                    .unwrap_or("Std.Native")
                    .to_string();
                native_alias.insert(*m, alias);
            }
        }
    }
    if !outside_wire.is_empty() {
        let unread = unknown_branches
            .iter()
            .map(|b| format!("`{b}`"))
            .collect::<Vec<_>>()
            .join(", ");
        warnings.push(format!(
            "the command of server branch(es) {unread} could not be read, so any `{msg_ty}` \
             may be its follow-up. These constructors have no wire codec and do not cross to the client: {}. \
             If the command produces one at run time, the backend drops it and logs the classified error \
             `SpaFollowUpOutsideWire`. Return the command directly (a `Cmd.perform … Ctor`, a `Cmd.batch` \
             over a list or a `List.map`) so the split reads its follow-ups exactly.",
            outside_why.join(", ")
        ));
    }
    Ok(Some(FollowCtx {
        branches: fu.iter().map(|f| (f.branch.clone(), f.native)).collect(),
        all_ctors: all_variants.len(),
        ctors,
        outside_wire,
        msg_ty,
        msg_module,
        msg_module_name: db.module_name(msg_module).to_string(),
        native_alias,
        legacy_writes,
    }))
}

/// The backend half of SPA-3: the kernel alias that runs a command's server
/// performs and returns the follow-up Msgs, plus the encoder that writes them
/// as the `spaFollow_` JSON (`[[tag, body], …]`, each body a `SpaFollow<Ctor>Req`
/// record). Emitted into the backend ENTRY; `q` qualifies Msg references.
fn render_follow_backend(fc: &FollowCtx, q: &str) -> String {
    let mut arms = String::new();
    for (c, n) in &fc.ctors {
        let binders: Vec<String> = (0..*n).map(|i| format!("a{i}_")).collect();
        let pat = if binders.is_empty() {
            format!("{q}{c}")
        } else {
            format!("{q}{c} {}", binders.join(" "))
        };
        let rec = if *n == 0 {
            "{}".to_string()
        } else {
            format!(
                "{{ {} }}",
                (0..*n)
                    .map(|i| format!("a{i} = a{i}_"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        arms.push_str(&format!(
            "        {pat} ->\n            [ \"{c}\", SpaCodec_.toJson spaFollow{c}ReqCodec {rec} ]\n\n"
        ));
    }
    // R1: a constructor that MAY be a follow-up (its branch's command could not
    // be read) but has no wire codec. If one occurs, the backend drops it and
    // logs the classified `SpaFollowUpOutsideWire` error (runtime-go
    // spa_followups_notjs.go); the rest of the response still applies.
    for (c, n) in &fc.outside_wire {
        let pat = if *n == 0 {
            format!("{q}{c}")
        } else {
            format!("{q}{c}{}", " _".repeat(*n))
        };
        arms.push_str(&format!(
            "        {pat} ->\n            spaFollowOutsideWire_ \"{c}\"\n\n"
        ));
    }
    // A constructor the analysis proved is never a follow-up: the arm is
    // unreachable. Should it ever run, the backend drops that one Msg with the
    // classified `SpaFollowUpOutsideWire` error and the rest of the response
    // (the branch's own write included) still applies. It never sends an
    // empty tag, which the client could not decode. Only when the covered set
    // is smaller than the union (else `_` is redundant), and always when no
    // constructor is covered: a `case` with no branch does not parse.
    let covered = fc.ctors.len() + fc.outside_wire.len();
    let has_wildcard = covered < fc.all_ctors || covered == 0;
    let wildcard = if has_wildcard {
        "        _ ->\n            spaFollowOutsideWire_ \"(a Msg the split proved is never a follow-up)\"\n\n"
    } else {
        ""
    };
    // An outside-wire follow-up encodes as `[]` and is skipped here.
    let (outside_kernel, cons_step) = if fc.outside_wire.is_empty() && !has_wildcard {
        (
            String::new(),
            "\x20           spaEncodeFollow_ m_ :: spaEncodeFollowList_ rest_\n".to_string(),
        )
    } else {
        (
            "spaFollowOutsideWire_ : String -> List String\n\
             spaFollowOutsideWire_ =\n\
             \x20   SpaFfi_.kernel \"Spa_followUpOutsideWire\"\n\n\n"
                .to_string(),
            "\x20           case spaEncodeFollow_ m_ of\n\
             \x20               [] ->\n\
             \x20                   spaEncodeFollowList_ rest_\n\n\
             \x20               item_ ->\n\
             \x20                   item_ :: spaEncodeFollowList_ rest_\n"
                .to_string(),
        )
    };
    format!(
        "-- SPA-3: a server branch's returned command RUNS. `spaFollowUps_` runs every\n\
         -- server perform leaf and returns the follow-up Msgs (runtime-go\n\
         -- spa_followups_notjs.go); the client dispatches them through `update`.\n\
         spaFollowUps_ : any -> List {q}{ty}\n\
         spaFollowUps_ =\n\
         \x20   SpaFfi_.kernel \"Spa_collectFollowUps\"\n\n\n\
         {outside_kernel}\
         spaEncodeFollows_ : List {q}{ty} -> String\n\
         spaEncodeFollows_ msgs_ =\n\
         \x20   SpaCodec_.toJson (SpaCodec_.list (SpaCodec_.list SpaCodec_.string)) (spaEncodeFollowList_ msgs_)\n\n\n\
         spaEncodeFollowList_ : List {q}{ty} -> List (List String)\n\
         spaEncodeFollowList_ msgs_ =\n\
         \x20   case msgs_ of\n\
         \x20       [] ->\n\
         \x20           []\n\n\
         \x20       m_ :: rest_ ->\n\
         {cons_step}\n\n\
         spaEncodeFollow_ : {q}{ty} -> List String\n\
         spaEncodeFollow_ m_ =\n\
         \x20   case m_ of\n\
         {arms}{wildcard}\n",
        ty = fc.msg_ty,
    )
}

/// The client half of SPA-3: decode `spaFollow_` back into typed Msgs. Emitted
/// after the regenerated `update` (in whichever module declares it); `q`
/// qualifies Msg references there.
///
/// The tag dispatch is ONE flat `case tag_ of "Ctor" -> …` with a string pattern
/// per constructor. It was an `if tag_ == "A" then … else if tag_ == "B" …`
/// chain, which nests one level per constructor: when a server branch's command
/// could not be read, every `Msg` constructor joins the chain, and a large `Msg`
/// passed the parser's nesting limit (`syntax::parser::MAX_DEPTH`). The frontend
/// then failed with hundreds of parse errors in generated code. A flat `case`
/// keeps the depth constant however many constructors there are.
fn render_follow_frontend(fc: &FollowCtx, q: &str) -> String {
    let mut chain = String::new();
    for (c, n) in fc.ctors.iter() {
        let build = if *n == 0 {
            format!("{q}{c}")
        } else {
            format!(
                "{q}{c} {}",
                (0..*n)
                    .map(|k| format!("r_.a{k}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            )
        };
        chain.push_str(&format!(
            "\x20               \"{c}\" ->\n\
             \x20                   case SpaCodec_.fromJson spaFollow{c}ReqCodec body_ of\n\
             \x20                       Ok r_ ->\n\
             \x20                           Ok ({build})\n\n\
             \x20                       Err e_ ->\n\
             \x20                           Err e_\n\n"
        ));
    }
    format!(
        "-- SPA-3: decode the follow-up Msgs a server branch's command produced on\n\
         -- the backend (`spaFollow_`), for `Spa.followUps` to dispatch in order.\n\
         spaDecodeFollows_ : String -> Result Error (List {q}{ty})\n\
         spaDecodeFollows_ json_ =\n\
         \x20   case SpaCodec_.fromJson (SpaCodec_.list (SpaCodec_.list SpaCodec_.string)) json_ of\n\
         \x20       Ok items_ ->\n\
         \x20           spaDecodeFollowList_ items_\n\n\
         \x20       Err e_ ->\n\
         \x20           Err e_\n\n\n\
         spaDecodeFollowList_ : List (List String) -> Result Error (List {q}{ty})\n\
         spaDecodeFollowList_ items_ =\n\
         \x20   case items_ of\n\
         \x20       [] ->\n\
         \x20           Ok []\n\n\
         \x20       item_ :: rest_ ->\n\
         \x20           case spaDecodeFollow_ item_ of\n\
         \x20               Ok m_ ->\n\
         \x20                   case spaDecodeFollowList_ rest_ of\n\
         \x20                       Ok ms_ ->\n\
         \x20                           Ok (m_ :: ms_)\n\n\
         \x20                       Err e_ ->\n\
         \x20                           Err e_\n\n\
         \x20               Err e_ ->\n\
         \x20                   Err e_\n\n\n\
         spaDecodeFollow_ : List String -> Result Error {q}{ty}\n\
         spaDecodeFollow_ item_ =\n\
         \x20   case item_ of\n\
         \x20       tag_ :: body_ :: [] ->\n\
         \x20           case tag_ of\n\
         {chain}\
         \x20               _ ->\n\
         \x20                   Err (SpaError_.unexpected (\"sky.spa: unknown follow-up Msg \" ++ tag_))\n\n\
         \x20       _ ->\n\
         \x20           Err (SpaError_.unexpected \"sky.spa: malformed follow-up\")\n\n\n",
        ty = fc.msg_ty,
    )
}

/// Every `.sky` file the split writes must parse. The split builds its output
/// from text, so a generator defect shows up as source the parser refuses, and
/// the frontend or backend build then reported it as hundreds of parse errors
/// in a file the author never wrote (the `spaDecodeFollow_` nesting defect).
/// This stops the split at the first such file, with one message that names
/// the file and says the defect is in the generator. The author's own modules
/// are copied into the trees too, and they parse already (the split runs on a
/// program that type-checks), so only generated text can trip this.
fn generated_source_parses(rel: &str, content: &str) -> Result<(), String> {
    let parse = syntax::parse(content, base::FileId(0));
    let errors: Vec<&diagnostics::Diagnostic> = parse
        .errors()
        .iter()
        .filter(|d| d.severity == diagnostics::Severity::Error)
        .collect();
    let Some(first) = errors.first() else {
        return Ok(());
    };
    let at = first
        .labels
        .first()
        .map(|l| {
            let off = (l.span.range.0 as usize).min(content.len());
            let before = &content[..off];
            let line = before.matches('\n').count() + 1;
            let col = off - before.rfind('\n').map_or(0, |i| i + 1) + 1;
            let text = content.lines().nth(line - 1).unwrap_or("").trim();
            format!("{line}:{col}, in `{text}`")
        })
        .unwrap_or_else(|| "?".to_string());
    Err(format!(
        "sky.spa: the split generated `{rel}`, which does not parse ({} error(s), the first at \
         {at}: {}). This is a defect in the split generator, not in your code. Please report it \
         with the `update` and `Msg` of your app.",
        errors.len(),
        first.message
    ))
}

/// The `|> SpaLib_.withHoldFree [ … ]` step of the client's `main`: every
/// entry of `table` (`all`), or its first entry only.
///
/// Each entry lists a group of holds and the inputs each of them allows
/// ([`spa_partition::HoldFreeTable::entries`], #350 C8), so the list grows
/// with holds plus inputs per distinct input set, not with holds × inputs.
/// `gen_frontend` writes the first entry only, and the frontend entry is
/// rewritten and parsed in that form by every text pass that follows (each
/// parses the whole module). The split puts the whole list back as it writes
/// the file ([`expand_hold_free`]), after the parse check (#350 C7). The parse
/// check holds for the full line: each entry is one string literal of
/// constructor names and a `|`, so a list of one such literal parses exactly
/// when a list of many does.
fn hold_free_line(table: &spa_partition::HoldFreeTable, all: bool) -> String {
    let mut line = String::from("            |> SpaLib_.withHoldFree [ ");
    let take = if all { usize::MAX } else { 1 };
    for (i, entry) in table.entries().iter().take(take).enumerate() {
        if i > 0 {
            line.push_str(", ");
        }
        line.push('"');
        line.push_str(entry);
        line.push('"');
    }
    line.push_str(" ]\n");
    line
}

/// `text` with its first-entry `Spa.withHoldFree` step ([`hold_free_line`])
/// replaced by the whole table: `Ok(None)` when `text` has no such step
/// (`gen_frontend` found no `main` to add it to), `Err` when it has two.
fn expand_hold_free(
    text: &str,
    table: &spa_partition::HoldFreeTable,
) -> Result<Option<String>, ()> {
    let short = hold_free_line(table, false);
    let Some(at) = text.find(&short) else {
        return Ok(None);
    };
    if text[at + short.len()..].contains(&short) {
        return Err(());
    }
    let full = hold_free_line(table, true);
    let mut out = String::with_capacity(text.len() - short.len() + full.len());
    out.push_str(&text[..at]);
    out.push_str(&full);
    out.push_str(&text[at + short.len()..]);
    Ok(Some(out))
}

/// Add `line` after the last import unless that exact line is already present.
fn ensure_import_line(src: &str, line: &str) -> String {
    if src.lines().any(|l| l.trim() == line) {
        return src.to_string();
    }
    let lines: Vec<&str> = src.lines().collect();
    let last = lines
        .iter()
        .rposition(|l| l.trim_start().starts_with("import "));
    let mut out = String::with_capacity(src.len() + line.len() + 1);
    match last {
        Some(li) => {
            for (i, l) in lines.iter().enumerate() {
                out.push_str(l);
                out.push('\n');
                if i == li {
                    out.push_str(line);
                    out.push('\n');
                }
            }
        }
        None => {
            out.push_str(line);
            out.push('\n');
            out.push_str(src);
        }
    }
    out
}

/// Flatten a (possibly multi-line) expression's source to one line, dropping
/// each line's `--` comment first (a comment must not swallow folded code).
fn flatten_expr_text(t: &str) -> String {
    t.lines()
        .map(|l| strip_line_comment(l.trim()).trim().to_string())
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// A `--` line-comment strip that ignores `--` inside a string literal.
fn strip_line_comment(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut in_str = false;
    let mut escaped = false;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if in_str {
            if escaped {
                escaped = false;
            } else if c == b'\\' {
                escaped = true;
            } else if c == b'"' {
                in_str = false;
            }
        } else if c == b'-' && i + 1 < bytes.len() && bytes[i + 1] == b'-' {
            return &s[..i];
        } else if c == b'"' {
            in_str = true;
        }
        i += 1;
    }
    s
}

/// SPA-3, the CLIENT residual of a server arm: the `Std.Native` leaves of the
/// command the arm returns (a client-only effect the backend cannot run). They
/// are sliced from the arm's `( model, cmd )` tuple and run by the client when
/// the RPC is sent, bound to the same model snapshot. FAIL-CLOSED: a leaf that
/// names a `let`-bound local of the arm, or a server-tainted binding, cannot be
/// moved to the client, so the build stops with a message naming it.
fn native_residual(
    arm: &syntax::SyntaxNode,
    src: &str,
    native_alias: &str,
    tainted: &HashSet<String>,
    branch: &str,
) -> Result<String, String> {
    let needle = format!("{native_alias}.");
    client_residual(
        arm,
        src,
        &|t: &str| t.contains(&needle),
        tainted,
        branch,
        &ResidualWords {
            what: "a Std.Native client effect",
            isolate: format!(
                "put the `Cmd.perform ({native_alias}.…)` directly in the branch's `Cmd.batch [ … ]`"
            ),
            runs: "The client runs a Std.Native effect itself",
            elsewhere: "run the effect from the result Msg's client arm",
        },
    )
}

/// The Std.Nav leaves of a server arm's command, for the client to run when
/// it sends the RPC (see [`ArmRoutes::nav_arms`]). A navigation the split
/// cannot isolate (built by a helper, say) is refused: the backend cannot move
/// the browser.
fn nav_residual(
    arm: &syntax::SyntaxNode,
    src: &str,
    names: &NavNames,
    tainted: &HashSet<String>,
    branch: &str,
) -> Result<String, String> {
    client_residual(
        arm,
        src,
        &|t: &str| names.names_nav(t),
        tainted,
        branch,
        &ResidualWords {
            what: "a navigation (`Std.Nav`)",
            isolate: "write the `Nav.pushUrl …` / `Nav.replaceUrl …` directly as the branch's command or in its `Cmd.batch [ … ]`, or navigate from the client arm of the branch's result Msg".to_string(),
            runs: "The client runs the navigation itself",
            elsewhere: "navigate from the result Msg's client arm",
        },
    )
}

/// The wording of a residual refusal.
struct ResidualWords {
    what: &'static str,
    isolate: String,
    runs: &'static str,
    elsewhere: &'static str,
}

/// The leaves of a server arm's `( model, cmd )` command that `is_client` picks
/// (the direct command, or the elements of its `Cmd.batch [ … ]`), as a
/// `Cmd.batch [ … ]` the client runs when it sends the RPC. Refused when no
/// leaf is picked, or a picked leaf uses a value only the server has (an
/// arm-local `let`, a server-tainted name).
fn client_residual(
    arm: &syntax::SyntaxNode,
    src: &str,
    is_client: &dyn Fn(&str) -> bool,
    tainted: &HashSet<String>,
    branch: &str,
    words: &ResidualWords,
) -> Result<String, String> {
    use syntax::ast::Expr as E;
    let what = words.what;
    let tuple = arm
        .descendants()
        .find(|n| n.kind() == SyntaxKind::TupleExpr)
        .ok_or_else(|| format!("sky.spa: server branch `{branch}` returns {what}, but its `( model, cmd )` result could not be read; return the tuple directly"))?;
    let elems: Vec<syntax::SyntaxNode> = tuple
        .children()
        .filter_map(E::cast)
        .map(|e| e.syntax().clone())
        .collect();
    let cmd = elems.get(1).ok_or_else(|| {
        format!("sky.spa: server branch `{branch}`: its result tuple has no command")
    })?;
    let mut leaves: Vec<syntax::SyntaxNode> = Vec::new();
    let head = cmd.children().filter_map(E::cast).next();
    let is_batch = cmd.kind() == SyntaxKind::CallExpr
        && head
            .as_ref()
            .map(|h| slice(src, h.syntax()).trim().ends_with("Cmd.batch"))
            .unwrap_or(false);
    if is_batch {
        if let Some(list) = cmd.descendants().find(|n| n.kind() == SyntaxKind::ListExpr) {
            leaves.extend(
                list.children()
                    .filter_map(E::cast)
                    .map(|e| e.syntax().clone()),
            );
        }
    } else {
        leaves.push(cmd.clone());
    }
    let picked: Vec<String> = leaves
        .iter()
        .map(|l| slice(src, l).to_string())
        .filter(|t| is_client(t))
        .collect();
    if picked.is_empty() {
        return Err(format!(
            "sky.spa: server branch `{branch}` returns {what} the split could not isolate; {}",
            words.isolate
        ));
    }
    // Names the client cannot see: the arm's own `let` bindings, server-tainted
    // bindings.
    let mut locals: HashSet<String> = HashSet::new();
    for le in arm
        .descendants()
        .filter(|n| n.kind() == SyntaxKind::LetExpr)
    {
        crate::cst_names::let_binder_names(&le, true, &mut locals);
    }
    for t in &picked {
        for n in locals.iter().chain(tainted.iter()) {
            if references_word(t, n) {
                return Err(format!(
                    "sky.spa: server branch `{branch}` returns the client effect `{}` that uses `{n}`, a value only the server has. {}, so it may use only the model and the Msg's arguments — move `{n}` into the model, or {}.",
                    flatten_expr_text(t),
                    words.runs,
                    words.elsewhere
                ));
            }
        }
    }
    Ok(format!(
        "SpaCmd_.batch [ {} ]",
        picked
            .iter()
            .map(|t| flatten_expr_text(t))
            .collect::<Vec<_>>()
            .join(", ")
    ))
}

/// The wire field name for a Msg argument in the generated RPC request.
///
/// A Msg arg whose source name collides with a Model field name — e.g.
/// `SetRegion region` where the Model ALSO has a `region` field — cannot share
/// the field in the request record: under `reads_whole_model` the Model field is
/// already present, so the arg is dropped (a duplicate) and the handler runs
/// `update (SetRegion p.region)` against the OLD model value (the field), never
/// the NEW arg the user chose. Rename the colliding arg's wire field with a
/// reserved `spaMsgArg_` prefix (no user Model field uses it) so BOTH ride the
/// request — the Model field for reconstruction, the arg for the constructor.
/// build_wire (the `Req` type), the frontend dispatch payload, and the backend
/// handler ctor MUST all call this with the same predicate, so they agree.
fn msg_arg_wire_name(arg: &str, collides_with_model_field: bool) -> String {
    if collides_with_model_field {
        format!("spaMsgArg_{arg}")
    } else {
        arg.to_string()
    }
}

// ---- shared wire emit (the soundness keystone) ---------------------------
//
// These four pure emitters produce the per-branch wire plumbing of the Sky.Spa
// split: the client builds a request (`emit_build_req`), the server reconstructs
// the `update` input model from it (`emit_reconstruct`), the server encodes the
// write-set into a response (`emit_write_set_encode`), and the client folds that
// response back into its model (`emit_apply_delta`). They form the round-trip
//
//     build_req (client out) → reconstruct (server in) → [update]
//                            → write_set_encode (server out) → apply_delta (client in)
//
// The real split emits from them today (`gen_backend` / `gen_frontend_update`).
// The differential split fuzzer (phase 2) emits its harness from the SAME
// functions, so it proves the exact reconstruct/build/apply the app ships rather
// than a re-implementation. Any read/write-set drop or Msg-arg-collision bug is
// therefore present identically on both legs the fuzzer diffs — which is the
// whole reason the fuzzer can act as a free oracle. Keep them byte-for-byte
// faithful to the split's emitted text; the `spa_split_flow` tests pin it.

/// SHARED WIRE EMIT — server leg: reconstruct the `update` input model from the
/// decoded request `p`. Returns the `let`-binding lines (absolute 16-space
/// indentation) that bind `m` (and `base`, where the read-set needs `init ()`).
/// Session / withRequest / guard overrides are layered on by the caller — they
/// are trust plumbing, not wire plumbing, so they stay out of the shared emit.
pub(crate) fn emit_reconstruct(io: &BranchIo, model_fields: &[ModelFieldTy]) -> String {
    // The request carries `read ∪ write` (see `BranchIo::request_fields`): a field
    // the response returns but the executed path only PRESERVES must be sent so
    // the server binds its real value here rather than `init ()`'s default.
    let whole = io.request_whole_model();
    let req_fields = io.request_fields();
    if req_fields == [spa_partition::BOXED_MODEL_FIELD] && !whole {
        // A non-record model rides whole in its one wire field.
        format!(
            "                m =\n                    p.{}\n",
            spa_partition::BOXED_MODEL_FIELD
        )
    } else if whole && io.msg_args.is_empty() {
        // Req IS the whole model.
        "                m =\n                    p\n".to_string()
    } else if embeds_whole_model(io, model_fields.len()) {
        // Whole model PLUS Msg-arg fields — the model rides as ONE embedded
        // record (`WHOLE_MODEL_FIELD`, flattened on the wire by `Codec.inline`);
        // the Msg args are read separately via `p.<arg>` in the ctor application
        // by the caller.
        format!("                m =\n                    p.{WHOLE_MODEL_FIELD}\n")
    } else if whole {
        // Whole model PLUS Msg-arg fields with no known model fields: select
        // the (empty) model field list back out.
        let sets = model_fields
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let sep = if i == 0 { "" } else { ", " };
                format!("{sep}{} = p.{}", f.name, f.name)
            })
            .collect::<String>();
        format!("                m =\n                    {{ {sets} }}\n")
    } else if req_fields.is_empty() {
        "                ( base, _ ) =\n                    init ()\n\n                m =\n                    base\n".to_string()
    } else {
        let sets = req_fields
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let sep = if i == 0 { "" } else { ", " };
                format!("{sep}{f} = p.{f}")
            })
            .collect::<String>();
        format!(
            "                ( base, _ ) =\n                    init ()\n\n                m =\n                    {{ base | {sets} }}\n"
        )
    }
}

const RETURNED_SCROLL_PROTOCOL_MARKER: &str =
    "\n-- returned-browser-command-wire-v2: response/init envelopes and SSR boot command data (scroll + nav)\n";

fn returned_scroll_route(handler: &str, enabled: bool) -> String {
    if enabled {
        format!("(spaScrollWireGuard_ {handler})")
    } else {
        handler.to_string()
    }
}

fn indent_scroll_apply(text: &str, amount: usize) -> String {
    let base = text
        .lines()
        .find(|s| !s.trim().is_empty())
        .map(|s| s.len() - s.trim_start().len())
        .unwrap_or(0);
    text.lines()
        .map(|s| {
            if s.trim().is_empty() {
                String::new()
            } else {
                format!("{}{}", " ".repeat(amount), s.get(base..).unwrap_or(s))
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn returned_scroll_response(io: &BranchIo, fields: &[String], model: &str) -> String {
    let mut parts: Vec<String> = fields
        .iter()
        .map(|name| {
            if name == spa_partition::BOXED_MODEL_FIELD || name == WHOLE_MODEL_FIELD {
                format!("{name} = {model}")
            } else {
                format!("{name} = {model}.{name}")
            }
        })
        .collect();
    // Both whole-model and field-set responses preserve original field order.
    let _ = io;
    parts.push("spaScroll_ = scrolls_".into());
    format!("{{ {} }}", parts.join(", "))
}
fn returned_scroll_model_apply(model: &str, fields: &[String]) -> String {
    if fields.is_empty() {
        return format!("( {model}, SpaCmd_.none )");
    }
    if fields == [spa_partition::BOXED_MODEL_FIELD] {
        return format!(
            "( resp.{}, SpaCmd_.none )",
            spa_partition::BOXED_MODEL_FIELD
        );
    }
    let sets = fields
        .iter()
        .map(|f| format!("{f} = resp.{f}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!("( {{ {model} | {sets} }}, SpaCmd_.none )")
}

/// SHARED WIRE EMIT — client leg: build the RPC `Req` value from the client
/// model + Msg args. The exact inverse of [`emit_reconstruct`]'s read-set — what
/// the frontend SENDS is what the backend reconstructs.
pub(crate) fn emit_build_req(
    io: &BranchIo,
    model_param: &str,
    model_field_names: &[String],
) -> String {
    // A `reads_whole_model` branch with NO Msg args sends bare `model` (the
    // backend `Req` IS the whole model). But a whole-model branch that ALSO binds
    // Msg args must NOT send bare `model` — the backend `Req` carries the Msg-arg
    // fields too (build_wire appends them) and the handler reads `p.<arg>`; bare
    // `model` has no such field, so the decode fails with "record is missing
    // field(s): <arg>". Build the explicit record covering every model field PLUS
    // each Msg arg.
    // What the client SENDS is the inverse of `emit_reconstruct`'s request set:
    // `read ∪ write` (see `BranchIo::request_fields`), so a preserved-and-returned
    // field reaches the server instead of defaulting.
    let whole = io.request_whole_model();
    if whole && io.msg_args.is_empty() {
        model_param.to_string()
    } else if embeds_whole_model(io, model_field_names.len()) {
        // The model rides as ONE embedded record (see `WHOLE_MODEL_FIELD`);
        // `Codec.inline` writes its fields flat, then the Msg args.
        let mut parts: Vec<String> = vec![format!("{WHOLE_MODEL_FIELD} = {model_param}")];
        for a in &io.msg_args {
            // Send the arg VALUE under its (possibly renamed) wire field, NOT
            // skipped — a name collision with a Model field must keep both (see
            // msg_arg_wire_name). `spaMsgArg_region = region` carries the NEW
            // region; the embedded model carries the old one under `region`.
            let collides = model_field_names.iter().any(|f| f == a);
            parts.push(format!("{} = {a}", msg_arg_wire_name(a, collides)));
        }
        format!("{{ {} }}", parts.join(", "))
    } else if whole {
        // Whole model with Msg args but no known model fields: the args only.
        let parts: Vec<String> = io
            .msg_args
            .iter()
            .map(|a| format!("{} = {a}", msg_arg_wire_name(a, false)))
            .collect();
        format!("{{ {} }}", parts.join(", "))
    } else {
        let mut parts: Vec<String> = io
            .request_fields()
            .iter()
            .map(|f| {
                if f == spa_partition::BOXED_MODEL_FIELD {
                    format!("{f} = {model_param}")
                } else {
                    format!("{f} = {model_param}.{f}")
                }
            })
            .collect();
        for a in &io.msg_args {
            // Same collision-safe wire name as build_wire + the handler.
            let collides = model_field_names.iter().any(|f| f == a);
            parts.push(format!("{} = {a}", msg_arg_wire_name(a, collides)));
        }
        if parts.is_empty() {
            "{}".to_string()
        } else {
            format!("{{ {} }}", parts.join(", "))
        }
    }
}

/// E-4: the hash of the generated wire schema: the shared wire module (every
/// request/response record and codec) plus the RPC route set. Two backends
/// that can read each other's requests share it; a deploy that changes the
/// wire changes it. 16 hex digits.
pub(crate) fn wire_schema_hash(shared_src: &str, server: &[(String, BranchIo)]) -> String {
    let mut h = crate::sha256::Sha256::new();
    h.update(shared_src.as_bytes());
    for (name, _) in server {
        h.update(b"\n/_rpc/");
        h.update(name.as_bytes());
    }
    h.finish()[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// SHARED WIRE EMIT — server leg: encode the write-set into the RPC `Resp` value,
/// read from the post-`update` model. The exact inverse of [`emit_apply_delta`].
/// `result_model` is the Sky binding holding the model to read (`m2`, or `mFinal`
/// for a settled server chain). The PATTERN-2 client-result response (a single
/// `result` field) is handled by the caller, not here.
pub(crate) fn emit_write_set_encode(
    io: &BranchIo,
    resp_field_names: &[String],
    result_model: &str,
) -> String {
    if io.writes_whole_model {
        result_model.to_string()
    } else if resp_field_names.is_empty() {
        "{}".to_string()
    } else {
        let sets = resp_field_names
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let sep = if i == 0 { "" } else { ", " };
                if f == spa_partition::BOXED_MODEL_FIELD {
                    format!("{sep}{f} = {result_model}")
                } else {
                    format!("{sep}{f} = {result_model}.{f}")
                }
            })
            .collect::<String>();
        format!("{{ {sets} }}")
    }
}

/// SHARED WIRE EMIT — client leg: fold the RPC `Resp` write-set back into the
/// client model. The exact inverse of [`emit_write_set_encode`]. Returns the
/// `( model, Cmd.none )` tuple body of an `Applied<Msg> (Ok resp)` arm. The
/// PATTERN-2 client-result apply (dispatch the result Msg into `update`) is
/// handled by the caller, not here.
pub(crate) fn emit_apply_delta(io: &BranchIo, model_param: &str) -> String {
    if io.writes_whole_model {
        format!("            ( resp, SpaCmd_.none )")
    } else if io.write_fields == [spa_partition::BOXED_MODEL_FIELD] {
        format!(
            "            ( resp.{}, SpaCmd_.none )",
            spa_partition::BOXED_MODEL_FIELD
        )
    } else if io.write_fields.is_empty() {
        format!("            ( {model_param}, SpaCmd_.none )")
    } else {
        let sets = io
            .write_fields
            .iter()
            .map(|f| format!("{f} = resp.{f}"))
            .collect::<Vec<_>>()
            .join(", ");
        format!("            ( {{ {model_param} | {sets} }}, SpaCmd_.none )")
    }
}

/// SHARED WIRE EMIT — server leg: reconstruct the Msg constructor application to
/// run, reading each arg from its (possibly renamed) wire field on the decoded
/// request record `p`. The exact inverse of the Msg-arg half of
/// [`emit_build_req`]: what the client SENT under `spaMsgArg_<arg>` (or the bare
/// name) is what the handler reads back. A name collision that is NOT renamed
/// reads `p.<arg>` = the OLD model field instead of the sent arg — the exact
/// region-switch bug — so the differential fuzzer emits from THIS function too,
/// making that bug present identically on both the real split and the harness.
/// The request variable is fixed as `p` (matching the backend handler + the
/// harness's reconstruct step).
pub(crate) fn emit_ctor_app(name: &str, io: &BranchIo, model_fields: &[ModelFieldTy]) -> String {
    emit_ctor_app_clock(name, io, model_fields, &[])
}

/// [`emit_ctor_app`], with each argument in `clock` (a tick time, v0.33.0
/// P3) taken from the server's clock instead of the request.
pub(crate) fn emit_ctor_app_clock(
    name: &str,
    io: &BranchIo,
    model_fields: &[ModelFieldTy],
    clock: &[String],
) -> String {
    if io.msg_args.is_empty() {
        name.to_string()
    } else {
        let args = io
            .msg_args
            .iter()
            .map(|a| {
                if clock.contains(a) {
                    return " (spaTrustClock_ ())".to_string();
                }
                let collides = model_fields.iter().any(|f| f.name == *a);
                format!(" p.{}", msg_arg_wire_name(a, collides))
            })
            .collect::<String>();
        format!("({name}{args})")
    }
}

fn build_wire(
    name: &str,
    io: &BranchIo,
    msg_arg_tys: &[ModelFieldTy],
    model_fields: &[ModelFieldTy],
    resolver: &mut CodecResolver,
    // PATTERN-2: when this branch is a client-result root, its RESPONSE is NOT the
    // write-set but a single `result : Result Error T` field (the task result the
    // frontend dispatches into `update`). The request is unchanged (read-set + Msg
    // args — the task's own inputs).
    client_result: Option<&ClientResultInfo>,
    // The Model's resolved fields, shared by every whole-model wire (#350 C7).
    model_cache: &mut ModelWireCache,
) -> Result<Wire, String> {
    // Request = `read ∪ write` (or whole model) + Msg args — see
    // `BranchIo::request_fields`: a field the response returns but the executed
    // path only preserves must be sent, else the server rebuilds it as the model
    // default (silent data loss). Must match `emit_build_req`/`emit_reconstruct`
    // exactly (they are inverses). Dedup by name (a Msg arg shadowing a model
    // field would otherwise emit a duplicate record field).
    let req_whole = io.request_whole_model();
    let mut req_own: Vec<ModelFieldTy> = if req_whole {
        Vec::new()
    } else {
        io.request_fields()
            .iter()
            .map(|f| lookup_field(model_fields, f))
            .collect()
    };
    // The record alias the Msg constructor declares for each argument
    // (`DoPaste PasteForm`), by wire field name: it names the codec of an
    // argument whose row matches several same-shape aliases. Positional, so
    // only when the binders line up one to one with the declared arguments.
    let shapes: &ProjectShapes = resolver.shapes;
    let declared = shapes.ctor_arg_records.get(name);
    let mut arg_prefer: HashMap<String, String> = HashMap::new();
    for a in msg_arg_tys {
        // Rename an arg whose name collides with a Model field so both ride the
        // request (see msg_arg_wire_name); keep the dedup as a final safety.
        let collides = model_fields.iter().any(|f| f.name == a.name);
        let mut a2 = a.clone();
        a2.name = msg_arg_wire_name(&a.name, collides);
        if let Some(Some(key)) = declared
            .filter(|d| d.len() == msg_arg_tys.len())
            .and_then(|d| {
                msg_arg_tys
                    .iter()
                    .position(|m| m.name == a.name)
                    .map(|i| &d[i])
            })
        {
            arg_prefer.insert(a2.name.clone(), key.clone());
        }
        let taken = (req_whole && model_fields.iter().any(|f| f.name == a2.name))
            || req_own.iter().any(|f| f.name == a2.name);
        if !taken {
            req_own.push(a2);
        }
    }
    let resp_whole = client_result.is_none() && io.writes_whole_model;
    let mut resp_own: Vec<ModelFieldTy> = if let Some(cr) = client_result {
        // PATTERN-2: the response is the task RESULT, carried as a single
        // `result : List (Result Error T)` field. The write-set is NOT the
        // response — the result Msg's client arm applies the model update in the
        // wasm client. The list is EMPTY when the branch's command ran no server
        // task (a `Cmd.none` leaf, the reject path of a guard helper): Sky.Live
        // dispatches nothing then, and the client maps `[]` to `( model,
        // Cmd.none )`. A `List`, not a `Maybe`: before v0.29 `Codec.maybe` decoded
        // a value it could not read as `Nothing`, which turned a broken answer into
        // a silent no-op. A list element that does not decode fails loudly.
        vec![ModelFieldTy {
            name: "result".to_string(),
            ty_name: String::new(),
            codec: None,
            ty: Some(std::sync::Arc::new(ty::Ty::app(
                "List",
                vec![cr.result_ty.clone()],
            ))),
        }]
    } else if resp_whole {
        Vec::new()
    } else {
        io.write_fields
            .iter()
            .map(|f| lookup_field(model_fields, f))
            .collect()
    };
    // Resolve every field's codec, in the order the fields are written:
    // the request (the Model first when it carries it), then the response.
    // A Model field's codec reads no Msg arg's declared alias (an arg that
    // shares a Model field's name is renamed), so the Model's resolved list
    // is the same for every branch, built once.
    let model_prefer_free = !model_fields
        .iter()
        .any(|f| arg_prefer.contains_key(&f.name));
    let mut model_part =
        |resolver: &mut CodecResolver| -> Result<std::sync::Arc<[ModelFieldTy]>, String> {
            if let (true, Some(m)) = (model_prefer_free, &model_cache.resolved) {
                return Ok(m.clone());
            }
            let mut fields: Vec<ModelFieldTy> = model_fields.to_vec();
            for f in fields.iter_mut() {
                resolve_wire_field(name, f, resolver, &arg_prefer)?;
            }
            let shared: std::sync::Arc<[ModelFieldTy]> = fields.into();
            if model_prefer_free {
                model_cache.resolved = Some(shared.clone());
            }
            Ok(shared)
        };
    let req_model = if req_whole {
        Some(model_part(resolver)?)
    } else {
        None
    };
    for f in req_own.iter_mut() {
        resolve_wire_field(name, f, resolver, &arg_prefer)?;
    }
    let resp_model = if resp_whole {
        Some(model_part(resolver)?)
    } else {
        None
    };
    for f in resp_own.iter_mut() {
        resolve_wire_field(name, f, resolver, &arg_prefer)?;
    }
    // A whole-model request that ALSO carries Msg args embeds the Model as one
    // field (see `WHOLE_MODEL_FIELD`) so its fields are declared once, not once
    // per branch. The fields above stay resolved and checked one by one.
    let req_embedded_model = if embeds_whole_model(io, model_fields.len()) {
        model_fields.len()
    } else {
        0
    };
    Ok(Wire {
        name: name.to_string(),
        req_fields: WireFields {
            model: req_model,
            own: req_own,
        },
        resp_fields: WireFields {
            model: resp_model,
            own: resp_own,
        },
        req_embedded_model,
        // Decided once the response's extra fields are known (`generate_inner`).
        resp_embedded_model: 0,
    })
}

/// Resolve one wire field of branch `name` in place: refuse a device key,
/// resolve its codec and surface when it has none, and refuse a surface that
/// leaves a type open.
fn resolve_wire_field(
    name: &str,
    f: &mut ModelFieldTy,
    resolver: &mut CodecResolver,
    arg_prefer: &HashMap<String, String>,
) -> Result<(), String> {
    if let Some(r) = f.ty.as_ref().and_then(|t| {
        never_on_wire_in(
            t,
            &resolver.unions,
            resolver.device_keys,
            resolver.session_state.as_ref(),
        )
    }) {
        return Err(format!(
            "branch `{name}`, field `{}`: {}",
            f.name,
            r.wire_error()
        ));
    }
    if f.codec.is_none() {
        let t = f.ty.clone().ok_or_else(|| {
            format!(
                "branch `{name}` field `{}` has no recoverable type — cannot wire a codec",
                f.name
            )
        })?;
        resolver.prefer = arg_prefer.get(&f.name).cloned();
        let r = resolver
            .resolve(&t)
            .map_err(|e| format!("branch `{name}`, field `{}`: {e}", f.name));
        resolver.prefer = None;
        let r = r?;
        f.codec = Some(r.codec);
        f.ty_name = r.surface;
    }
    // Every generated field type must be closed. `Shared` declares each wire
    // shape once, and every whole-model request shares the one annotated
    // builder `spaModelWireFields_`: an `any` or a type variable there is one
    // fixed type for all of them (the value restriction), so a resolver gap
    // would surface as `[E2012]` in generated code. Refuse it here instead.
    if let Some(open) = open_type_word(&f.ty_name) {
        return Err(format!(
            "branch `{name}`, field `{}`: internal error: the generated wire type `{}` leaves `{open}` open. Please report this; as a workaround, declare an annotated `Codec <T>` binding for the field's type.",
            f.name, f.ty_name
        ));
    }
    Ok(())
}

/// The first word of a generated type surface that is not a closed type: the
/// `any` wildcard or a type variable (a lowercase word that is not a record
/// field label). `None` when the surface is closed (`List Item`,
/// `{ status : Int, body : String }`, `Paged Item`).
fn open_type_word(surface: &str) -> Option<String> {
    let chars: Vec<char> = surface.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_alphanumeric() || c == '_' {
            let start = i;
            while i < chars.len()
                && (chars[i].is_alphanumeric() || chars[i] == '_' || chars[i] == '.')
            {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            let mut j = i;
            while j < chars.len() && chars[j] == ' ' {
                j += 1;
            }
            let is_label = j < chars.len() && chars[j] == ':';
            if !is_label && word.chars().next().is_some_and(|c| c.is_lowercase()) {
                return Some(word);
            }
        } else {
            i += 1;
        }
    }
    None
}

/// The field order a generated wire record is DECLARED in, keyed by its field
/// NAME set: the source order of the project record with exactly those fields
/// (`ProjectShapes::record_by_fields`). Go lowering gives every record alias
/// with one field set ONE struct, declared in the order of whichever alias it
/// meets first (`lower::record_fieldsets`), and `Codec.auto` writes JSON keys
/// in struct order. A wire record declared in chain (alphabetical) order with
/// the same fields and types as the app's `Model` therefore re-ordered the
/// keys of every `Codec.auto` encode of the Model: the SSR `sky-model` seed and
/// the client's saved model. Declaring the wire record in the project
/// record's order keeps that struct, and with it those bytes, as they are
/// without the split. The codec chain (the RPC JSON order) does not change.
type DeclOrders = HashMap<BTreeSet<String>, Vec<String>>;

/// [`DeclOrders`] for the project's records.
fn wire_decl_orders(shapes: &ProjectShapes) -> DeclOrders {
    shapes
        .record_by_fields
        .iter()
        .filter_map(|(set, keys)| {
            // Several records with one name set: an order only when they all
            // declare it alike.
            let mut orders = keys.iter().map(|key| {
                shapes
                    .records
                    .get(key)
                    .map(|fields| fields.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>())
            });
            let first = orders.next()??;
            if orders.all(|o| o.as_ref() == Some(&first)) {
                Some((set.clone(), first))
            } else {
                None
            }
        })
        .collect()
}

/// The declared field order of a wire record whose fields (in codec chain
/// order) are `fields`: a project record's order when [`DeclOrders`] has one
/// for the same name set and it differs from the chain, else `None` (declare
/// in chain order).
fn wire_decl_order(fields: &[ModelFieldTy], orders: &DeclOrders) -> Option<Vec<usize>> {
    let set: BTreeSet<String> = fields.iter().map(|f| f.name.clone()).collect();
    if set.len() != fields.len() {
        return None;
    }
    let order = orders.get(&set)?;
    let idx: Vec<usize> = order
        .iter()
        .map(|n| fields.iter().position(|f| &f.name == n))
        .collect::<Option<Vec<usize>>>()?;
    if idx.len() != fields.len() || idx.iter().enumerate().all(|(i, j)| i == *j) {
        return None;
    }
    Some(idx)
}

/// The `type alias <name> = { … }` declaration of a wire record and the
/// constructor its `Codec.object` takes. Declared in `decl` order when given
/// (see [`DeclOrders`]); the constructor then takes the fields in chain order
/// (`\spaW0_ spaW1_ … -> { … }`), because `Codec.object` applies its
/// constructor to the fields in the order the chain adds them.
fn render_wire_record(
    name: &str,
    fields: &[ModelFieldTy],
    decl: Option<&[usize]>,
) -> (String, String) {
    let order: Vec<usize> = match decl {
        Some(d) => d.to_vec(),
        None => (0..fields.len()).collect(),
    };
    let mut out = format!("type alias {name} =\n");
    for (i, j) in order.iter().enumerate() {
        let f = &fields[*j];
        let lead = if i == 0 { "    { " } else { "    , " };
        out.push_str(&format!("{lead}{} : {}\n", f.name, f.ty_name));
    }
    out.push_str("    }\n\n\n");
    let ctor = if decl.is_some() {
        let params: Vec<String> = (0..fields.len()).map(|i| format!("spaW{i}_")).collect();
        let sets: Vec<String> = fields
            .iter()
            .enumerate()
            .map(|(i, f)| format!("{} = spaW{i}_", f.name))
            .collect();
        format!("(\\{} -> {{ {} }})", params.join(" "), sets.join(", "))
    } else {
        name.to_string()
    };
    (out, ctor)
}

/// A `type alias <Name> = { … }` + its codec, rendered from a resolved field
/// list (every field's `codec` is `Some`).
fn render_wire_type(
    name: &str,
    codec_name: &str,
    fields: &[ModelFieldTy],
    orders: &DeclOrders,
) -> String {
    let mut out = String::new();
    let mut ctor = name.to_string();
    if fields.is_empty() {
        out.push_str(&format!("type alias {name} =\n    {{}}\n\n\n"));
    } else {
        let (decl, c) =
            render_wire_record(name, fields, wire_decl_order(fields, orders).as_deref());
        out.push_str(&decl);
        ctor = c;
    }
    out.push_str(&format!(
        "{codec_name} : SpaCodec_.Codec {name}\n{codec_name} =\n"
    ));
    out.push_str(&format!("    SpaCodec_.object {ctor}\n"));
    for f in fields {
        // Every field is resolved by construction; the fallback is defensive.
        let codec = f.codec.clone().unwrap_or_else(|| "SpaCodec_.string".into());
        out.push_str(&format!(
            "        |> SpaCodec_.field \"{0}\" .{0} {1}\n",
            f.name, codec
        ));
    }
    out.push_str("        |> SpaCodec_.buildObject\n");
    out
}

/// The wire records `Shared` has already rendered, keyed by their ordered field
/// list (name, Sky type, codec). See [`gen_shared`]: one record + codec per
/// distinct shape, an alias for every repeat. The whole Model embedded in a
/// request with Msg args ([`WHOLE_MODEL_FIELD`]) is one more shape: declared
/// once as `SpaModelWire_` with its field builder `spaModelWireFields_`.
#[derive(Default)]
struct WireShapes {
    owners: HashMap<Vec<(String, String, String)>, (String, String)>,
    models: HashMap<Vec<(String, String, String)>, (String, String)>,
    /// The `SpaModelWire_` declarations, rendered once each, ahead of the
    /// branch records.
    model_decls: String,
    /// The order each wire record is declared in (see [`DeclOrders`]).
    orders: DeclOrders,
}

impl WireShapes {
    /// The ordered shape key: exactly what [`render_wire_type`] writes for each
    /// field. Order is part of the key: `Codec.object` encodes fields in chain
    /// order, so two records with the same field SET in a different order write
    /// different JSON and must not share a codec.
    fn key(fields: &[ModelFieldTy]) -> Vec<(String, String, String)> {
        fields
            .iter()
            .map(|f| {
                (
                    f.name.clone(),
                    f.ty_name.clone(),
                    f.codec.clone().unwrap_or_else(|| "SpaCodec_.string".into()),
                )
            })
            .collect()
    }

    /// The `SpaModelWire_` record + field builder for an embedded model shape,
    /// declared on first use.
    fn model_wire(&mut self, fields: &[ModelFieldTy]) -> (String, String) {
        let key = Self::key(fields);
        if let Some(found) = self.models.get(&key) {
            return found.clone();
        }
        let n = self.models.len();
        let suffix = if n == 0 {
            String::new()
        } else {
            (n + 1).to_string()
        };
        let ty = format!("SpaModelWire{suffix}_");
        let builder = format!("spaModelWire{suffix}Fields_");
        let mut out = String::from(
            "-- | The whole Model, declared once and embedded in every whole-model\n\
             -- request that also carries Msg args. `Codec.inline` writes its fields\n\
             -- flat, so the request JSON is the Model fields, then the Msg args.\n",
        );
        let (decl, ctor) = render_wire_record(
            &ty,
            fields,
            wire_decl_order(fields, &self.orders).as_deref(),
        );
        out.push_str(&decl);
        out.push_str(&format!(
            "{builder} : SpaCodec_.ObjectCodec {ty} {ty}\n{builder} =\n    SpaCodec_.object {ctor}\n"
        ));
        for (name, _, codec) in &key {
            out.push_str(&format!(
                "        |> SpaCodec_.field \"{name}\" .{name} {codec}\n"
            ));
        }
        out.push_str("\n\n");
        self.model_decls.push_str(&out);
        self.models.insert(key, (ty.clone(), builder.clone()));
        (ty, builder)
    }

    /// Render `name` + `codec_name`: the full record + codec for a new shape, or
    /// a type alias + codec alias of the first record with the same shape. The
    /// first `embedded_model` fields are the whole Model, carried as one
    /// [`WHOLE_MODEL_FIELD`] record (zero: a plain record).
    fn render(
        &mut self,
        name: &str,
        codec_name: &str,
        fields: &WireFields,
        embedded_model: usize,
    ) -> String {
        let (model, rest) = fields.split_at(embedded_model.min(fields.len()));
        let (model, rest) = (model.as_ref(), rest.as_ref());
        let mut key = Vec::new();
        let mut embed = None;
        if !model.is_empty() {
            let (ty, builder) = self.model_wire(model);
            key.push((WHOLE_MODEL_FIELD.to_string(), ty.clone(), builder.clone()));
            embed = Some((ty, builder));
        }
        key.extend(Self::key(rest));
        if let Some((owner_ty, owner_codec)) = self.owners.get(&key) {
            return format!(
                "type alias {name} =\n    {owner_ty}\n\n\n\
                 {codec_name} : SpaCodec_.Codec {name}\n{codec_name} =\n    {owner_codec}\n"
            );
        }
        // A plain record that IS the embedded Model shape (a whole-model request
        // without Msg args, a whole-model response) reuses `SpaModelWire_`
        // rather than declaring the Model fields again.
        let model_shape = if embed.is_none() {
            self.models.get(&key).cloned()
        } else {
            None
        };
        self.owners
            .insert(key, (name.to_string(), codec_name.to_string()));
        if let Some((ty, builder)) = model_shape {
            return format!(
                "type alias {name} =\n    {ty}\n\n\n\
                 {codec_name} : SpaCodec_.Codec {name}\n{codec_name} =\n    SpaCodec_.buildObject {builder}\n"
            );
        }
        match embed {
            None => render_wire_type(name, codec_name, &fields.contiguous(), &self.orders),
            Some((ty, builder)) => render_embedded_wire_type(name, codec_name, &ty, &builder, rest),
        }
    }
}

/// [`render_wire_type`] for a whole-model request with Msg args: the record
/// holds the Model as one [`WHOLE_MODEL_FIELD`] field, and its codec inlines the
/// Model's field builder before the Msg-arg fields, so the JSON matches a flat
/// record of the Model fields followed by the args.
fn render_embedded_wire_type(
    name: &str,
    codec_name: &str,
    model_ty: &str,
    model_builder: &str,
    args: &[ModelFieldTy],
) -> String {
    let mut out = format!("type alias {name} =\n    {{ {WHOLE_MODEL_FIELD} : {model_ty}\n");
    for f in args {
        out.push_str(&format!("    , {} : {}\n", f.name, f.ty_name));
    }
    out.push_str("    }\n\n\n");
    out.push_str(&format!(
        "{codec_name} : SpaCodec_.Codec {name}\n{codec_name} =\n"
    ));
    out.push_str(&format!("    SpaCodec_.object {name}\n"));
    out.push_str(&format!(
        "        |> SpaCodec_.inline .{WHOLE_MODEL_FIELD} {model_builder}\n"
    ));
    for f in args {
        let codec = f.codec.clone().unwrap_or_else(|| "SpaCodec_.string".into());
        out.push_str(&format!(
            "        |> SpaCodec_.field \"{0}\" .{0} {1}\n",
            f.name, codec
        ));
    }
    out.push_str("        |> SpaCodec_.buildObject\n");
    out
}

/// Build `shared/Shared.sky`: the copied user types + codecs (the transitive
/// closure the wire codecs reference) followed by the generated per-branch
/// `<Msg>Req` / `<Msg>Resp` records + codecs. `copied_decls` is the verbatim
/// source of the copied declarations (in source order), `copied_exposing` the
/// names to re-export for them.
/// Render the synthesised auto-derived record codecs (§14 #2, option B): for each
/// record `N` the resolver auto-derived, a nominally-annotated blank
/// (`blank<N>_ : <N>`) plus `auto<N>Codec_ = Codec.auto blank<N>_`. The
/// annotation to the NOMINAL `<N>` is REQUIRED — an inline unannotated literal
/// types structurally with erased element types, so `Codec.auto` would reflect
/// `kind interface` and drop nested collections on decode (the `spaModelBlank_`
/// lesson). `<N>` itself is copied / imported into `Shared` via the type-copy
/// seed.
fn render_auto_codec_defs(auto_records: &BTreeMap<String, AutoRecord>) -> String {
    let mut out = String::new();
    for (name, rec) in auto_records {
        let ty = &rec.type_ref;
        let coded = wrap_arg(ty);
        let blank = &rec.blank;
        // A parameterised record is shown with its arguments (`Paged Item`).
        let shown = if ty.contains(' ') {
            ty.as_str()
        } else {
            ProjectShapes::bare(&rec.key)
        };
        let shown_coded = wrap_arg(shown);
        out.push_str(&format!(
            "-- Auto-derived codec for the plain record `{shown}` (no user `Codec {shown_coded}`).\n\
             blank{name}_ : {ty}\n\
             blank{name}_ =\n    \
             {blank}\n\n\n\
             auto{name}Codec_ : SpaCodec_.Codec {coded}\n\
             auto{name}Codec_ =\n    \
             {redacting}\n\n\n",
            redacting = redacting_codec(&format!("(SpaCodec_.auto blank{name}_)"))
        ));
    }
    out
}

fn gen_shared(
    wires: &[Wire],
    imports: &[String],
    copied_decls: &str,
    auto_codec_defs: &str,
    copied_exposing: &[String],
    session_proj: &[SessionProjField],
    decl_orders: DeclOrders,
    signed_field_tys: &[(String, String)],
) -> String {
    let mut exposing: Vec<String> = copied_exposing.to_vec();
    let mut bodies = String::new();
    // v0.33.0: the type of each signed field, for the backend's typed root
    // functions (`spa_signed::TypedRoots`).
    for (field, surface) in signed_field_tys {
        let alias = signed_field_ty_alias(field);
        exposing.push(alias.clone());
        bodies.push_str(&format!(
            "-- The type of the signed model field `{field}` (the backend's root\n\
             -- function of the field is annotated with it).\n\
             type alias {alias} =\n    {surface}\n\n\n"
        ));
    }
    // STATELESS SIGNED SESSION: a dedicated exported codec per identity field, so
    // the backend can name `spaSessionCodec<Field>_` to sign the value into the
    // `sky_sid` cookie and verify it back. It reuses the SAME resolved codec
    // expression the wire records use (an auto-derived or user codec, resolved in
    // `generate`), which lives in this module — never a hand-rolled rt.Coerce.
    for p in session_proj {
        let cname = session_codec_name(&p.name);
        exposing.push(cname.clone());
        bodies.push_str(&format!(
            "-- Stateless signed-session codec for identity field `{0}` — the backend\n\
             -- signs the value into `sky_sid` and verifies it back through this codec\n\
             -- (never trusting the wire model).\n\
             {1} : SpaCodec_.Codec {2}\n\
             {1} =\n    {3}\n\n\n",
            p.name,
            cname,
            wrap_arg(&p.surface),
            p.codec
        ));
    }
    // One record + codec per distinct wire SHAPE, not per branch. Every branch
    // that reads (or writes) the whole Model has the same request (or response)
    // record, and a full `Codec.object … |> Codec.field …` chain per branch made
    // the generated source grow with branches × Model fields (each chain is
    // type-checked and lowered on both legs). The first branch with a shape owns
    // the record + codec; a later branch with the identical ordered field list
    // gets a one-line alias of each. The JSON a codec writes depends only on the
    // ordered (name, codec) list, which the key holds, so the wire bytes are
    // unchanged.
    let mut shapes = WireShapes {
        orders: decl_orders,
        ..WireShapes::default()
    };
    // Declare the embedded Model first, so every whole-model record (with or
    // without Msg args) shares its one field list.
    for w in wires {
        if w.req_embedded_model > 0 && w.req_embedded_model <= w.req_fields.len() {
            shapes.model_wire(&w.req_fields.split_at(w.req_embedded_model).0);
        }
        if w.resp_embedded_model > 0 && w.resp_embedded_model <= w.resp_fields.len() {
            shapes.model_wire(&w.resp_fields.split_at(w.resp_embedded_model).0);
        }
    }
    for w in wires {
        let req_ty = format!("{}Req", w.name);
        let resp_ty = format!("{}Resp", w.name);
        let req_codec = format!("{}ReqCodec", lower_first(&w.name));
        let resp_codec = format!("{}RespCodec", lower_first(&w.name));
        exposing.push(req_ty.clone());
        exposing.push(req_codec.clone());
        exposing.push(resp_ty.clone());
        exposing.push(resp_codec.clone());
        bodies.push_str(&format!(
            "-- | {} RPC — request = read-set + Msg args, response = write-set.\n",
            w.name
        ));
        bodies.push_str(&shapes.render(&req_ty, &req_codec, &w.req_fields, w.req_embedded_model));
        bodies.push_str("\n\n");
        bodies.push_str(&shapes.render(
            &resp_ty,
            &resp_codec,
            &w.resp_fields,
            w.resp_embedded_model,
        ));
        bodies.push_str("\n\n");
    }
    // The embedded Model records go ahead of the branch records that use them.
    let bodies = format!("{}{bodies}", shapes.model_decls);
    // Dedup while preserving order (a type + its constructor could collide).
    let mut seen: HashSet<String> = HashSet::new();
    exposing.retain(|e| seen.insert(e.clone()));
    // A client-only app (no server branches) shares NO wire types, so the
    // exposing list is empty. An empty `exposing (\n    )` clause is a parse
    // error (there is no leading `    ,` for the `(` rewrite to land on), so fall
    // back to `exposing (..)` — a valid header for an export-nothing module.
    let module_header = if exposing.is_empty() {
        "module Shared exposing (..)".to_string()
    } else {
        let exposing_list = exposing
            .iter()
            .map(|s| format!("    , {s}"))
            .collect::<Vec<_>>()
            .join("\n")
            .replacen("    ,", "    (", 1);
        format!("module Shared exposing\n{exposing_list}\n    )")
    };
    let import_block = imports.join("\n");
    let copied_block = if copied_decls.trim().is_empty() {
        String::new()
    } else {
        format!(
            "-- Project types + codecs the wire contract references, copied verbatim\n\
             -- from the input so BOTH projects share ONE definition.\n{}\n\n\n",
            copied_decls.trim_end()
        )
    };
    let auto_block = if auto_codec_defs.trim().is_empty() {
        String::new()
    } else {
        format!("{}\n\n\n", auto_codec_defs.trim_end())
    };
    format!(
        "-- | Shared — the ONE RPC wire contract compiled into BOTH the Sky.Spa wasm\n\
         -- client and the native Sky.Http.Server backend. Generated by `sky spa-split`.\n\
         -- One type, one codec, one wire shape: change a field and BOTH stop compiling.\n\
         {module_header}\n\n\
         {import_block}\n\n\n\
         {copied_block}{auto_block}{bodies}"
    )
    .trim_end()
    .to_string()
        + "\n"
}

struct ImportInfo {
    module_path: String,
    text: String,
}

/// The names copied into `Shared`, with the module each was copied from.
/// A copied name is a BARE name, and another module may declare (or import)
/// an unrelated type of the same name: a local `type alias Plan` that shadows
/// an `exposing (..)` `Plan`. Only the copy's own source module drops its
/// declaration, and only an import FROM that module drops the name.
struct CopiedNames<'a> {
    names: &'a HashSet<String>,
    source: &'a BTreeMap<String, String>,
}

impl CopiedNames<'_> {
    /// Was `name`, declared in `module`, copied into `Shared` from there?
    fn declared_in(&self, module: &str, name: &str) -> bool {
        self.names.contains(name) && self.source.get(name).is_none_or(|m| m == module)
    }

    /// The copied names an import of `module` must stop exposing.
    fn from_module(&self, module: &str) -> HashSet<String> {
        self.names
            .iter()
            .filter(|n| self.source.get(*n).is_none_or(|m| m == module))
            .cloned()
            .collect()
    }
}

fn collect_imports(file: &SourceFile, src: &str) -> Vec<ImportInfo> {
    file.imports()
        .map(|imp| ImportInfo {
            module_path: imp.name().map(|n| n.text()).unwrap_or_default(),
            text: slice(src, imp.syntax()).to_string(),
        })
        .collect()
}

/// The import aliases the split reserves for the code it writes, with the
/// module each one names.
///
/// Generated code names a framework module ONLY through one of these aliases
/// (`SpaServer_.rpc`, `SpaCodec_.toJson`, `SpaCmd_.none`, …), never through the
/// short name an app usually writes (`Server`, `Codec`, `Cmd`). The app's own
/// imports are copied as written, so the two never meet: a project module
/// named `Server`, an `import Foo as Codec`, or an `import Sky.Http.Server as
/// Http` cannot capture or hide a generated reference. Before v0.29.7 the
/// split added `import Sky.Http.Server as Server` beside a user `import Server`
/// (the app's `Server.record` then named nothing), and skipped the import when
/// the app imported the module under another alias (the generated `Server.rpc`
/// then named nothing).
///
/// [`ensure_reserved_imports`] adds the `import <module> as <alias>` line for
/// every alias a written file uses (a module may be imported twice under two
/// aliases), and [`refuse_reserved_alias_use`] refuses an app that uses one of
/// these names itself. Generated code names builtin types (`Task`, `Result`,
/// `Error`, `Maybe`, `List`, `String`) bare: a project cannot redefine them.
pub(crate) const RESERVED_ALIASES: &[(&str, &str)] = &[
    ("SpaServer_", "Sky.Http.Server"),
    ("SpaStream_", "Sky.Http.Server.Stream"),
    ("SpaCodec_", "Std.Codec"),
    ("SpaSystem_", "Sky.Core.System"),
    ("SpaError_", "Sky.Core.Error"),
    ("SpaFfi_", "Sky.Ffi"),
    ("SpaTask_", "Sky.Core.Task"),
    ("SpaFile_", "Sky.Core.File"),
    ("SpaList_", "Sky.Core.List"),
    ("SpaDict_", "Sky.Core.Dict"),
    ("SpaSet_", "Sky.Core.Set"),
    ("SpaMaybe_", "Sky.Core.Maybe"),
    ("SpaResult_", "Sky.Core.Result"),
    ("SpaString_", "Sky.Core.String"),
    ("SpaSecret_", "Sky.Core.Secret"),
    ("SpaCmd_", "Std.Cmd"),
    ("SpaSub_", "Std.Sub"),
    ("SpaLib_", "Std.Spa"),
    ("SpaApp_", "Std.App"),
    ("SpaInitRpc_", "Std.Spa"),
    ("SpaInitCodec_", "Std.Codec"),
    ("SpaInitCmd_", "Std.Cmd"),
];

/// Every other qualifier the split writes into generated code: the Msg
/// module's fixed alias (its module varies, so it is imported where it is
/// used). An app may not use these names either.
const RESERVED_QUALIFIERS: &[&str] = &["SpaMsgMod_"];

/// The qualifier an `import` line binds: its alias, else its module path.
fn import_qualifier(text: &str) -> String {
    let w: Vec<&str> = text.split_whitespace().collect();
    w.iter()
        .position(|x| *x == "as")
        .and_then(|i| w.get(i + 1))
        .or_else(|| w.get(1))
        .map(|s| s.to_string())
        .unwrap_or_default()
}

/// The names an import's explicit `exposing (…)` list spells (`Codec`, `Item`
/// for `Item(..)`); none for `exposing (..)` or no list.
fn explicit_exposed_names(text: &str) -> Vec<String> {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let Some(at) = flat.find("exposing (") else {
        return Vec::new();
    };
    let inner = flat[at + "exposing (".len()..]
        .rsplit_once(')')
        .map(|(a, _)| a)
        .unwrap_or("");
    if inner.trim() == ".." {
        return Vec::new();
    }
    inner
        .split(',')
        .map(|n| n.trim().trim_end_matches("(..)").trim().to_string())
        .filter(|n| !n.is_empty() && n != "..")
        .collect()
}

/// Every qualifier `code` writes (`Codec` in `Codec.field`, `Geo.Shape` in
/// `Geo.Shape.origin`, `Codec` in `Codec.Codec`). String literals are skipped.
fn written_qualifiers(code: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let chars: Vec<char> = code.chars().collect();
    let mut i = 0;
    let mut in_str = false;
    while i < chars.len() {
        let c = chars[i];
        if in_str {
            if c == '\\' {
                i += 2;
                continue;
            }
            if c == '"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if c == '"' {
            in_str = true;
            i += 1;
            continue;
        }
        let prev_ident =
            i > 0 && (chars[i - 1].is_alphanumeric() || chars[i - 1] == '_' || chars[i - 1] == '.');
        if c.is_uppercase() && !prev_ident {
            let start = i;
            while i < chars.len()
                && (chars[i].is_alphanumeric() || chars[i] == '_' || chars[i] == '.')
            {
                i += 1;
            }
            let token: String = chars[start..i].iter().collect();
            let segs: Vec<&str> = token.trim_end_matches('.').split('.').collect();
            if segs.len() > 1 {
                for k in 1..segs.len() {
                    out.insert(segs[..k].join("."));
                }
            }
            continue;
        }
        i += 1;
    }
    out
}

/// Does `code` (comments already removed) name `alias` as a qualifier
/// (`alias.member`)? A longer name that ends in `alias` is not a use.
fn uses_qualifier(code: &str, alias: &str) -> bool {
    let pat = format!("{alias}.");
    code.match_indices(&pat).any(|(at, _)| {
        !code[..at]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.')
    })
}

/// Add `import <module> as <alias>` for every [`RESERVED_ALIASES`] alias that
/// `src` uses and does not import yet. Run on every Sky file the split writes,
/// so an import is present exactly when generated code uses its alias: no
/// generator site has to remember which framework module it calls.
pub(crate) fn ensure_reserved_imports(src: &str) -> String {
    let parse = syntax::parse(src, base::FileId(0));
    let tree = parse.tree();
    let mut imported: HashSet<String> = HashSet::new();
    let mut code = String::with_capacity(src.len());
    let mut at = 0usize;
    for imp in tree.imports() {
        if let Some(a) = imp.alias() {
            imported.insert(a.text().to_string());
        }
        let r = imp.syntax().text_range();
        let (s, e) = (usize::from(r.start()), usize::from(r.end()));
        if s >= at {
            code.push_str(&src[at..s]);
        }
        at = at.max(e);
    }
    code.push_str(&src[at.min(src.len())..]);
    let code = strip_sky_comments(&code);
    let mut out = src.to_string();
    for (alias, module) in RESERVED_ALIASES {
        if !imported.contains(*alias) && uses_qualifier(&code, alias) {
            out = ensure_import_line(&out, &format!("import {module} as {alias}"));
            imported.insert(alias.to_string());
        }
    }
    out
}

/// Refuse an app whose own code names a module or an import alias with one of
/// the split's reserved qualifiers ([`RESERVED_ALIASES`],
/// [`RESERVED_QUALIFIERS`]): the generated code could not then be told apart
/// from the app's. No real app is expected to hit this.
fn refuse_reserved_alias_use(db: &SkyDatabase, modules: &[ModuleId]) -> Result<(), String> {
    let reserved = |name: &str| {
        RESERVED_ALIASES.iter().any(|(a, _)| *a == name) || RESERVED_QUALIFIERS.contains(&name)
    };
    for m in modules {
        let mname = db.module_name(*m).to_string();
        if mname.split('.').any(reserved) {
            return Err(format!(
                "cannot auto-split: the module `{mname}` uses the name `{}`, which the Sky.Spa \
                 split reserves for the code it generates. Rename the module.",
                mname.split('.').find(|s| reserved(s)).unwrap_or_default()
            ));
        }
        let parse = db.module_parse(*m);
        for imp in parse.tree().imports() {
            if let Some(a) = imp.alias() {
                let a = a.text().to_string();
                if reserved(&a) {
                    return Err(format!(
                        "cannot auto-split: module `{mname}` imports a module `as {a}`, and the \
                         Sky.Spa split reserves `{a}` for the code it generates. Use another alias."
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Remove `names` from an import line's `exposing (...)` list. Those names are
/// provided by the generated `import Shared exposing (..)` (the copied types +
/// codecs), so keeping them on the original import — whose source module is
/// still copied verbatim into the backend — would be an ambiguous double-import
/// (E-level). Handles the single- and multi-line parenthesised list; leaves an
/// `exposing (..)` import and an import with no `exposing` clause unchanged
/// (nothing to strip per name). If every exposed name is stripped, the whole
/// `exposing (...)` clause is dropped, leaving a bare (possibly aliased) import.
fn strip_names_from_import_exposing(text: &str, names: &HashSet<String>) -> String {
    if names.is_empty() {
        return text.to_string();
    }
    let Some(exp_at) = text.find("exposing") else {
        return text.to_string();
    };
    let after = &text[exp_at + "exposing".len()..];
    let Some(open_rel) = after.find('(') else {
        return text.to_string();
    };
    let open = exp_at + "exposing".len() + open_rel;
    let bytes = text.as_bytes();
    let mut depth = 0i32;
    let mut close = None;
    for i in open..text.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(i);
                    break;
                }
            }
            _ => {}
        }
    }
    let Some(close) = close else {
        return text.to_string();
    };
    let inner = &text[open + 1..close];
    if inner.trim() == ".." {
        return text.to_string();
    }
    let kept: Vec<String> = inner
        .split(',')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .filter(|item| {
            // A union member is exposed as `Foo(..)`; its bare name is `Foo`.
            let bare = item.split('(').next().unwrap_or(item).trim();
            !names.contains(bare)
        })
        .map(|s| s.to_string())
        .collect();
    let head = text[..exp_at].trim_end();
    let tail = &text[close + 1..];
    if kept.is_empty() {
        format!("{head}{tail}")
    } else {
        format!("{head} exposing ({}){tail}", kept.join(", "))
    }
}

/// Drop, from every `import M exposing (…)` line of a frontend module text, the
/// server-tainted names of `M`: the client copy of `M` (a subset, kept for its
/// types and pure defs) does not define them. Per imported module, so a name
/// tainted in `M` never removes the same name exposed by another module.
fn strip_tainted_from_imports(
    src: &str,
    tainted_by_module: &HashMap<String, HashSet<String>>,
) -> String {
    let parse = syntax::parse(src, base::FileId(0));
    let mut out = src.to_string();
    for imp in parse.tree().imports() {
        let path = imp.name().map(|n| n.text()).unwrap_or_default();
        let Some(names) = tainted_by_module.get(&path) else {
            continue;
        };
        let text = slice(src, imp.syntax());
        let stripped = strip_names_from_import_exposing(text, names);
        if stripped != text {
            out = out.replacen(text, &stripped, 1);
        }
    }
    out
}

/// A module name → its `src/`-relative file path (`Domain` → `Domain.sky`,
/// `Data.Todo` → `Data/Todo.sky`), matching the compiler's dotted-module layout.
fn module_relpath(name: &str) -> String {
    format!("{}.sky", name.replace('.', "/"))
}

/// `role` is `"frontend"` or `"backend"`. The `[spa]` marker records that this
/// project was GENERATED by `sky spa-split` — `sky build`/`sky run` read it (via
/// `is_generated_split_project`) to NOT auto-split it again. It is the load-bearing
/// recursion guard: the generated frontend is itself a `Spa.app` (it imports
/// `Std.Spa`), so without this marker a plain `sky build frontend/src/Main.sky`
/// would re-split forever.
///
/// `entry` is the generated entry's path under the project (`src/Main.sky`, or
/// `src/Other.sky` for an app whose entry module is `Other`).
fn sky_toml(name: &str, role: &str, entry: &str) -> String {
    format!(
        "name = \"{name}\"\nversion = \"0.1.0\"\nentry = \"{entry}\"\n\n[source]\nroot = \"src\"\n\n[spa]\ngenerated = true\nrole = \"{role}\"\n"
    )
}

/// The entry file of a project the split generated (`backend/` or
/// `frontend/`), relative to that project: its `sky.toml` `entry`, else
/// `src/Main.sky`. The generated entry keeps the app entry's own module name
/// and path, so an app built from `src/Other.sky` has `src/Other.sky` here.
pub fn generated_entry(project: &Path) -> String {
    std::fs::read_to_string(project.join("sky.toml"))
        .ok()
        .and_then(|t| {
            t.lines().find_map(|l| {
                let (k, v) = l.split_once('=')?;
                (k.trim() == "entry").then(|| v.trim().trim_matches('"').to_string())
            })
        })
        .filter(|e| !e.is_empty())
        .unwrap_or_else(|| "src/Main.sky".to_string())
}

/// The generated backend and frontend entries are written as `module Main`.
/// For an app whose entry module has another name, they keep that name
/// instead, so a project module named `Main` stays an ordinary sibling.
fn rename_generated_entry(src: &str, module: &str) -> String {
    match src.strip_prefix("module Main exposing") {
        Some(rest) if module != "Main" => format!("module {module} exposing{rest}"),
        _ => src.to_string(),
    }
}

/// The module names the split generates in each tree besides the entry. A
/// project module with one of these names would be replaced by the
/// generated file, so it is refused.
const GENERATED_MODULES: &[&str] = &["Shared"];

/// Refuse a project module whose name the split generates
/// ([`GENERATED_MODULES`]).
fn refuse_generated_module_names(db: &SkyDatabase, modules: &[ModuleId]) -> Result<(), String> {
    for m in modules {
        let mname = db.module_name(*m);
        if GENERATED_MODULES.contains(&mname) {
            return Err(format!(
                "cannot auto-split: the project module `{mname}` has the name of a module the \
                 Sky.Spa split generates (`{mname}.sky`, the typed wire contract between the \
                 client and the server). Rename the module."
            ));
        }
    }
    Ok(())
}

/// The migration anchor of the v0.27.0 split refusals (two wire records with
/// one name, one module under several aliases, a server arm the split cannot
/// read).
pub(crate) const SPLIT_REFUSALS: &str = "spa-split-refusals";

/// A refusal is often reported inside a wider message (a follow-up Msg whose
/// argument has no codec, ...). Its migration link still ends the message.
fn refusal_link_last(e: String) -> String {
    let link = crate::migration_see(SPLIT_REFUSALS);
    if e.contains(&format!("#{SPLIT_REFUSALS}")) && !e.trim_end().ends_with(&link) {
        format!("{}\n{link}", e.trim_end())
    } else {
        e
    }
}

/// Generate the two projects. `out_dir` gets `shared/`, `backend/`, `frontend/`.
pub fn generate(
    repo_root: &Path,
    project_dir: &Path,
    entry_module: Option<&str>,
    out_dir: &Path,
    broker_url: Option<&str>,
    static_mount_override: Option<(String, String)>,
) -> Result<SpaSplitReport, String> {
    generate_split(
        repo_root,
        project_dir,
        entry_module,
        None,
        out_dir,
        broker_url,
        static_mount_override,
    )
}

/// [`generate`] over a program the build's front half has already loaded and
/// checked ([`crate::build::front_half_loaded`] on this same `project_dir` and
/// `entry_module`). The split then analyses that db instead of loading the
/// sources and type-checking them again. A program whose db is not the one
/// the split would load itself (a project with Sky dependencies) is loaded
/// afresh, exactly as [`generate`] does. The output is the same either way.
pub fn generate_with(
    repo_root: &Path,
    project_dir: &Path,
    entry_module: Option<&str>,
    loaded: crate::build::LoadedProgram,
    out_dir: &Path,
    broker_url: Option<&str>,
    static_mount_override: Option<(String, String)>,
) -> Result<SpaSplitReport, String> {
    generate_split(
        repo_root,
        project_dir,
        entry_module,
        Some(loaded),
        out_dir,
        broker_url,
        static_mount_override,
    )
}

/// The shared body of [`generate`] and [`generate_with`]. The first generation
/// analyses the already-loaded program when there is one; a generation the
/// frontend oracle asks for again ([`generate_checked`]) loads the sources
/// afresh, as [`generate`] does, so every generation sees the same program.
fn generate_split(
    repo_root: &Path,
    project_dir: &Path,
    entry_module: Option<&str>,
    loaded: Option<crate::build::LoadedProgram>,
    out_dir: &Path,
    broker_url: Option<&str>,
    static_mount_override: Option<(String, String)>,
) -> Result<SpaSplitReport, String> {
    let mut loaded = loaded;
    // v0.33.0 P2: the promoted arms, found by the trust classes. A generation
    // that finds a new one asks (with [`SPA_PROMOTE`]) to be run again with it
    // on the server; the set only grows, so this ends.
    let mut promote: BTreeMap<String, String> = BTreeMap::new();
    generate_checked(
        out_dir,
        |policy| {
            for _ in 0..8 {
                let mut p = policy.clone();
                p.promote = promote.clone();
                match generate_inner(
                    repo_root,
                    project_dir,
                    entry_module,
                    loaded.take(),
                    out_dir,
                    broker_url,
                    static_mount_override.clone(),
                    &p,
                ) {
                    Err(e) if e.starts_with(SPA_PROMOTE) => {
                        let before = promote.len();
                        for pair in e[SPA_PROMOTE.len()..].split(';') {
                            if let Some((c, f)) = pair.split_once('=') {
                                promote.entry(c.to_string()).or_insert_with(|| f.to_string());
                            }
                        }
                        if promote.len() == before {
                            return Err(
                                "sky.spa: internal error: the promotion of client arms did not \
                                 settle. Please report this."
                                    .to_string(),
                            );
                        }
                    }
                    r => return r,
                }
            }
            Err("sky.spa: internal error: the promotion of client arms did not settle. Please report this.".to_string())
        },
        |frontend| {
            crate::build::front_half_errors(repo_root, frontend, None)
                .iter()
                .map(|d| d.message.clone())
                .collect()
        },
    )
    .map_err(refusal_link_last)
}

/// v0.33.0 P2: the start of the error a generation returns when the trust
/// classes promote a client arm it ran in the client: `<ctor>=<field>;…`.
/// [`generate_split`] runs the generation again with those arms on the
/// server. It never reaches the user.
const SPA_PROMOTE: &str = "\u{0}spa-promote:";

/// One generation: the report, the constructors that run from a planned
/// client body, and the ones that would if the policy allowed it.
type PlannedGeneration = Result<(SpaSplitReport, BTreeSet<String>, BTreeSet<String>), String>;

/// The frontend build is the oracle for planned client arms (v0.27.9). A
/// generation whose planned arms do not compile is generated again with those
/// constructors on hold, each with a build note: first with every plan off
/// (when that fails too, the failure is not the plans', and is returned), then
/// turning the plans back on one constructor at a time.
fn generate_checked(
    out_dir: &Path,
    mut gen: impl FnMut(&PlanPolicy) -> PlannedGeneration,
    mut frontend_errors: impl FnMut(&Path) -> Vec<String>,
) -> Result<SpaSplitReport, String> {
    let frontend = out_dir.join("frontend");
    let first = gen(&PlanPolicy::default());
    let first_err = match &first {
        Ok((_, used, _)) if used.is_empty() => return first.map(|(rep, _, _)| rep),
        Ok(_) => match frontend_errors(&frontend).first() {
            None => return first.map(|(rep, _, _)| rep),
            Some(e) => format!("{PLAN_REPARSE}: the frontend does not compile: {e}"),
        },
        Err(e) => e.clone(),
    };
    let none = PlanPolicy {
        all_off: true,
        ..PlanPolicy::default()
    };
    let (_, _, candidates) = match gen(&none) {
        Ok(r) => r,
        // Not the plans' failure: report the first one as before.
        Err(_) => return first.map(|(rep, _, _)| rep),
    };
    if candidates.is_empty() || !frontend_errors(&frontend).is_empty() {
        // The frontend fails with every plan off too: not the plans' failure.
        // Generate as first asked; the build reports the error as before.
        return match first {
            Ok(_) => gen(&PlanPolicy::default()).map(|(rep, _, _)| rep),
            Err(_) => Err(first_err),
        };
    }
    let mut check = |r: PlannedGeneration| -> Result<(SpaSplitReport, BTreeSet<String>, BTreeSet<String>), String> {
        let (rep, used, cand) = r?;
        if used.is_empty() {
            return Ok((rep, used, cand));
        }
        let errs = frontend_errors(&frontend);
        match errs.first() {
            None => Ok((rep, used, cand)),
            Some(e) => Err(format!("{PLAN_REPARSE}: the frontend does not compile: {e}")),
        }
    };
    let reason = |e: &str| -> String {
        e.trim_start_matches(PLAN_REPARSE)
            .trim_start_matches(':')
            .trim()
            .lines()
            .next()
            .unwrap_or("")
            .to_string()
    };
    let mut accepted: BTreeSet<String> = BTreeSet::new();
    let mut failed: HashMap<String, String> = HashMap::new();
    for h in &candidates {
        let off: HashSet<String> = candidates
            .iter()
            .filter(|c| *c != h && !accepted.contains(*c))
            .cloned()
            .collect();
        let policy = PlanPolicy {
            all_off: false,
            off,
            why: HashMap::new(),
            ..PlanPolicy::default()
        };
        match check(gen(&policy)) {
            Ok(_) => {
                accepted.insert(h.clone());
            }
            Err(e) => {
                failed.insert(h.clone(), reason(&e));
            }
        }
    }
    let policy = PlanPolicy {
        all_off: false,
        off: failed.keys().cloned().collect(),
        why: failed,
        ..PlanPolicy::default()
    };
    check(gen(&policy)).map(|(rep, _, _)| rep)
}

fn generate_inner(
    repo_root: &Path,
    project_dir: &Path,
    entry_module: Option<&str>,
    loaded: Option<crate::build::LoadedProgram>,
    out_dir: &Path,
    broker_url: Option<&str>,
    // The app's declared static mount `(dir, url-prefix)`, supplied by the caller
    // when the entry `generate` sees has DROPPED the declaration — the `--target
    // web:app` synth entry, whose `App.withConfig (WebConfig { static })` is gone.
    // `None` → `generate` reads it from its own entry + `sky.toml` (the direct
    // `sky spa-split` path, whose entry still carries the declaration).
    static_mount_override: Option<(String, String)>,
    policy: &PlanPolicy,
) -> Result<(SpaSplitReport, BTreeSet<String>, BTreeSet<String>), String> {
    // Fail-closed gate: the generator writes the wasm frontend, so an
    // unclassified effect kernel silently defaulting to client would be a real
    // leak. Refuse to emit if the compiler knows a kernel the auto-split
    // classification has not decided a split side for. (The
    // `classification_is_exhaustive` test keeps this empty on a shipped tree; this
    // is the runtime backstop for a kernel added ahead of the lists.)
    let gaps = spa_partition::unclassified_kernel_families();
    if !gaps.is_empty() {
        return Err(format!(
            "kernel module(s) {} are not classified for the Sky.Spa auto-split — add each to EFFECT (server) or KNOWN_PURE (client) in spa_partition::classify_kernel; defaulting an unknown kernel to client would leak it into the wasm frontend.",
            gaps.join(", ")
        ));
    }

    let (db, entry, check_ids, checked) = match loaded.and_then(|l| l.for_split()) {
        Some(reused) => reused,
        None => {
            let (db, entry, check_ids) =
                crate::build::load_source_db(repo_root, project_dir, entry_module)?;
            (db, entry, check_ids, None)
        }
    };
    let proj_name = project_dir
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "app".to_string());
    // The generated code owns the `Spa…_` qualifiers; an app that uses one
    // itself is refused before anything is written.
    refuse_reserved_alias_use(&db, &check_ids)?;
    refuse_generated_module_names(&db, &check_ids)?;
    let (report, chain_notes) = analyze_for_split(
        &db,
        entry,
        &check_ids,
        proj_name.clone(),
        checked,
        &policy.promote,
    )?;

    // The generator needs a per-branch `case msg of` split — EXCEPT for an
    // `update` with no `case` that is entirely PURE: every Msg then runs in the
    // client and `update` is kept verbatim (there is nothing to route to the
    // server). An `update` that reaches an effect without a per-Msg `case` gets
    // a precise error naming the change.
    let upd_name = report
        .update_name
        .clone()
        .unwrap_or_else(|| "update".to_string());
    let no_case_msg = format!(
        "cannot auto-split: `{upd_name}` has no top-level `case msg of`, and it reaches a server effect, so the split cannot tell which Msgs run in the client and which must run on the server. Write it as `update msg model = case msg of …` with one arm per Msg constructor (a single-constructor `update (Line l) model = …` becomes `update msg model = case msg of Line l -> …`), or move the effect into a `Cmd.perform`."
    );
    let pure_whole_update = match &report.whole_update {
        Some(w) if w.server => return Err(no_case_msg),
        Some(_) => true,
        None if report.branches.is_empty() => return Err(no_case_msg),
        None => false,
    };

    // G5: `init`'s returned MODEL embeds a server read the wasm client cannot
    // reproduce. Emitting a frontend would either reference the backend-only read
    // (a leak / a build failure) or silently drop the data — so REFUSE with the
    // actionable fix (defer the read to `init`'s command + a `Got<Field>` arm).
    // A server read in `init`'s COMMAND is the supported deferred pattern and is
    // NOT flagged here (the analysis isolates the model, never the command).
    if !report.init_model_server_reads.is_empty() {
        return Err(format!(
            "cannot auto-split: `init`'s returned model embeds server read(s) the wasm client cannot reproduce: {}. \
Move the read out of the initial model — return the empty/default model from `init` and put the read in its COMMAND \
(`Cmd.perform <task> Got<Field>`), then fold the loaded value into the model via a `Got<Field>` update arm. \
The command runs server-side during SSR and the client hydrates from it; a read baked into the model has no client value.",
            report.init_model_server_reads.join("; ")
        ));
    }

    let mut notes: Vec<String> = chain_notes;
    let mut warnings: Vec<String> = Vec::new();

    // ---- multi-module routing (§17) ----
    // Every project module other than the entry is classified by whether it
    // contains a server-tainted def. A module with NO tainted def is PURE and is
    // copied into BOTH trees; a module with ANY tainted def is routed to the
    // BACKEND ONLY (whole module → backend, per §17's simpler+sound rule) and
    // its effects never reach the wasm frontend. `report.tainted` already tracks
    // server-tainted top-level bindings across every module.
    let entry_name = db.module_name(entry).to_string();
    let mut tainted_by_module: HashMap<String, HashSet<String>> = HashMap::new();
    for t in &report.tainted {
        tainted_by_module
            .entry(t.module.clone())
            .or_default()
            .insert(t.name.clone());
    }
    // A module is TAINTED when it has ANY server-tainted top-level binding.
    let module_has_tainted = |mid: ModuleId, db: &SkyDatabase| -> bool {
        let mname = db.module_name(mid).to_string();
        tainted_by_module
            .get(&mname)
            .map(|s| !s.is_empty())
            .unwrap_or(false)
    };
    // A module with NO tainted binding is a PURE sibling (copied to both trees
    // verbatim). A module WITH a tainted binding is routed PER-BINDING (§17,
    // GAP-2): its FULL body stays backend, and — when the frontend actually needs
    // one of its pure defs, or it declares `update` / the `Msg` union — a client
    // SUBSET of just its non-tainted defs is emitted into the frontend. A tainted
    // module whose pure defs the frontend never reaches keeps its whole body
    // backend-only (no frontend copy), exactly as before.
    let mut tainted_mods: Vec<ModuleId> = Vec::new();
    let mut pure_sibling_mods: Vec<ModuleId> = Vec::new();
    for m in check_ids.iter().copied().filter(|m| *m != entry) {
        if module_has_tainted(m, &db) {
            tainted_mods.push(m);
        } else {
            pure_sibling_mods.push(m);
        }
    }

    // GAP-1: the module that DECLARES `update` — the entry, OR a sibling module
    // (factored out — the sky-lang.org shape). Resolved cross-module by the
    // report; its partitioned `update` is regenerated in ITS OWN frontend copy,
    // never assumed to live in the entry.
    let update_module: ModuleId = report
        .update_module_name
        .as_deref()
        .and_then(|n| db.module_by_name(n))
        .filter(|m| check_ids.contains(m))
        .unwrap_or(entry);
    let update_in_entry = update_module == entry;

    // GAP-2: which tainted modules' PURE defs does the frontend actually reach? A
    // frontend-retained root (an entry non-tainted def, or any pure-sibling def)
    // that references a non-tainted def living in a tainted module means that
    // module must emit a client subset. This is the exact condition the build
    // used to REFUSE on; it now drives per-binding emission instead. `update` is
    // never in the tainted set, so the entry's `main` referencing a SIBLING
    // `update` flags that sibling here too.
    let mut tainted_pure_defs: HashMap<DefId, ModuleId> = HashMap::new();
    for m in &tainted_mods {
        let mname = db.module_name(*m).to_string();
        let tainted_here = tainted_by_module.get(&mname);
        for td in &db.resolve(*m).top_defs {
            let is_tainted = tainted_here
                .map(|s| s.contains(td.name.as_str()))
                .unwrap_or(false);
            if !is_tainted {
                tainted_pure_defs.insert(td.def, *m);
            }
        }
    }
    let mut referenced_subset_mods: HashSet<ModuleId> = HashSet::new();
    if !tainted_pure_defs.is_empty() {
        let entry_tainted = tainted_by_module.get(&entry_name);
        let mut roots: Vec<(ModuleId, DefId)> = Vec::new();
        for td in &db.resolve(entry).top_defs {
            let is_tainted = entry_tainted
                .map(|s| s.contains(td.name.as_str()))
                .unwrap_or(false);
            if !is_tainted {
                roots.push((entry, td.def));
            }
        }
        for m in &pure_sibling_mods {
            for td in &db.resolve(*m).top_defs {
                roots.push((*m, td.def));
            }
        }
        for (mid, def) in &roots {
            for c in spa_partition::body_def_callees(&db, *mid, *def) {
                if let Some(owner) = tainted_pure_defs.get(&c) {
                    referenced_subset_mods.insert(*owner);
                }
            }
        }
    }
    // A TYPE a frontend module names keeps its module in the client too, even
    // when every function of that module is server-side (v0.27.0: `Got (Result
    // Error Shape.Batch)` in the client `Msg` lost `Shape.Batch` when `Shape`'s
    // only function used `Http`). Read from the resolver: every type-name
    // occurrence (`type_occs`) and constructor reference of a frontend module,
    // mapped to its defining module. A subset copy keeps the module's type
    // declarations and its pure defs, so the fixpoint also follows the subset
    // modules' own type and pure-def references.
    // Modules kept ONLY because a frontend module names one of their types:
    // (type name, written qualified). When every such type is copied into
    // `Shared` and named bare, the client needs no copy of the module (the
    // copy in `Shared` serves), and it stays backend-only (see below, after
    // the copy set is known).
    let mut type_only_needs: HashMap<ModuleId, Vec<(String, bool)>> = HashMap::new();
    let mut needs_module_copy: HashSet<ModuleId> = referenced_subset_mods.clone();
    {
        let tainted_set: HashSet<ModuleId> = tainted_mods.iter().copied().collect();
        let mut frontier: Vec<ModuleId> = std::iter::once(entry)
            .chain(pure_sibling_mods.iter().copied())
            .chain(referenced_subset_mods.iter().copied())
            .collect();
        let mut visited: HashSet<ModuleId> = HashSet::new();
        while let Some(fm) = frontier.pop() {
            if !visited.insert(fm) {
                continue;
            }
            let resolved = db.resolve(fm);
            let fm_text = db.module_parse(fm).syntax().text().to_string();
            let mut owners: Vec<ModuleId> = Vec::new();
            for occ in &resolved.type_occs {
                if let Some(loc) = db.def_loc(occ.con) {
                    if loc.module.index() != u32::MAX
                        && loc.module != fm
                        && tainted_set.contains(&loc.module)
                    {
                        let at = occ.span.range.0 as usize;
                        let qualified = at > 0 && fm_text.as_bytes().get(at - 1) == Some(&b'.');
                        type_only_needs
                            .entry(loc.module)
                            .or_default()
                            .push((occ.name.as_str().to_string(), qualified));
                        owners.push(loc.module);
                    }
                }
            }
            for occ in &resolved.ref_occs {
                let target = match &occ.res {
                    hir::Res::Ctor(c) => Some(c.type_),
                    hir::Res::Def(d) if tainted_pure_defs.contains_key(d) => Some(*d),
                    // A reference occurrence is a name as written: a bind line
                    // placeholder is never one.
                    hir::Res::BindAndThen => ty::unchosen_bind("the split's type-only imports"),
                    _ => None,
                };
                if let Some(loc) = target.and_then(|d| db.def_loc(d)) {
                    if loc.module != fm && tainted_set.contains(&loc.module) {
                        needs_module_copy.insert(loc.module);
                    }
                    owners.push(loc.module);
                }
            }
            for owner in owners {
                if owner != fm && tainted_set.contains(&owner) {
                    referenced_subset_mods.insert(owner);
                    frontier.push(owner);
                }
            }
        }
    }

    // SERVER-INTERNAL Msgs (server-internal effect chaining) are dispatched ONLY
    // from a server `Cmd.perform` and settle inside the triggering branch's RPC —
    // they get NO /_rpc route, so they are excluded from the wire `server` set
    // even when they are server-CLASSIFIED (their own arm reaches an effect, e.g.
    // `EmailSent` logging its result). Their client arm + Msg-union constructor
    // are pruned from the frontend below.
    let server_internal_names: HashSet<String> = report.server_internal.iter().cloned().collect();

    // SERVER routes, one per Msg constructor with a server arm, with the RPC
    // I/O (the union over that constructor's server arms) + the typed Msg args.
    // Routing is per ARM (see `spa_partition::server_routes`): a client arm of
    // the same constructor stays in the client, and a server arm whose pattern
    // matches inside an argument sends each whole argument positionally.
    let routes = spa_partition::server_routes(&report.branches, &server_internal_names)?;
    let mut server: Vec<(String, BranchIo)> = routes
        .iter()
        .map(|r| (r.ctor.clone(), r.io.clone()))
        .collect();
    let server_args: HashMap<String, Vec<ModelFieldTy>> = routes
        .iter()
        .map(|r| (r.ctor.clone(), r.msg_arg_tys.clone()))
        .collect();
    // Returned browser commands (wire v2): a reachable scroll, or a URL
    // navigation that a SERVER branch (through any helper: the branch's
    // transitive effect families) or a server-run `init` reaches. A server
    // outcome's navigation is evaluated on the server and carried back in its
    // answer, so it keeps the scope and the control flow that created it. An
    // app whose navigations all run in the client keeps its wire unchanged.
    let server_navigates = report
        .branches
        .iter()
        .any(|b| b.server && b.effect_families.iter().any(|f| f == "Nav"));
    let init_server_navigates = {
        let init_mod = spa_partition::find_config_field_def(&db, &check_ids, entry, "init")
            .and_then(|d| db.def_loc(d).map(|l| l.module))
            .unwrap_or(entry);
        // The same predicate `plan_init_rpc` uses to run `init` on the server
        // (direct server kernels and qualified references included).
        spa_partition::init_reaches_url_navigation(&db, init_mod)
            && init_reaches_server(
                &db,
                init_mod,
                &tainted_def_ids(&db, &report),
                report.client_crypto,
            )
    };
    let returned_scrolls = spa_partition::returned_scrolls_reachable(&db, entry)
        || server_navigates
        || init_server_navigates;
    let mut arm_routes =
        ArmRoutes::from_report(&report.branches, &routes, &report.chaining_branches);
    arm_routes.returned_scrolls = returned_scrolls;
    if returned_scrolls {
        arm_routes.scroll_heads = spa_partition::returned_scroll_heads(&db, update_module)
            .unwrap_or_else(|| routes.iter().map(|r| r.ctor.clone()).collect());
    }
    let mut client_names: Vec<String> = Vec::new();
    for b in report.branches.iter().filter(|b| !b.server) {
        let name = ctor_name(&b.msg).to_string();
        if !server_internal_names.contains(&name) && !client_names.contains(&name) {
            client_names.push(name);
        }
    }
    if server.is_empty() {
        notes.push("no SERVER branches — the frontend is fully client-local and the backend only serves static assets.".into());
    }
    // SPA-4: the backend runs the `App.withGuard` guard on the model it REBUILDS
    // from each request (`init ()` + the request fields). A field the guard reads
    // that the branch itself does not read would arrive as `init ()`'s default,
    // so the guard would decide on a value the client never had (a false 403, or
    // a false allow). Add the guard's read-set to EVERY server branch's request
    // (the whole model when the guard's reads cannot be read precisely).
    match spa_partition::guard_readset(&db, entry) {
        spa_partition::GuardReads::NoGuard => {}
        spa_partition::GuardReads::Whole => {
            for (_, io) in server.iter_mut() {
                io.reads_whole_model = true;
            }
            notes.push(
                "App.withGuard: the guard's model reads could not be read precisely; every server-branch request carries the whole model so the server guard sees the client's values.".into(),
            );
        }
        spa_partition::GuardReads::Fields(fields) => {
            for (_, io) in server.iter_mut() {
                let mut all: BTreeSet<String> = io.read_fields.iter().cloned().collect();
                all.extend(fields.iter().cloned());
                io.read_fields = all.into_iter().collect();
            }
        }
    }
    // D6: a legacy request (no `X-Sky-Wire`) settles a branch's follow-ups on
    // the server, so the request carries what those follow-ups read. Else a
    // follow-up would compute from `init ()`'s default, and the merged answer
    // would hold a value the client never had.
    // A device key never rides a request (`App.withClientCrypto`), so a
    // follow-up's read of one is left out, as for any other request.
    {
        let key_unions = if report.client_crypto {
            Some(union_payloads(&db))
        } else {
            None
        };
        let is_key = |f: &str| -> bool {
            key_unions.as_ref().is_some_and(|u| {
                report
                    .model_fields
                    .iter()
                    .find(|m| m.name == f)
                    .and_then(|m| m.ty.as_ref())
                    .and_then(|t| device_key_in(t, u))
                    .is_some()
            })
        };
        for (name, io) in server.iter_mut() {
            if io.reads_whole_model || !report.follow_up.iter().any(|f| &f.branch == name) {
                continue;
            }
            let sets = legacy_follow_sets(name, &report.follow_up, &report.branches);
            let mut all: BTreeSet<String> = io.read_fields.iter().cloned().collect();
            if sets.reads_whole {
                all.extend(report.model_fields.iter().map(|m| m.name.clone()));
            } else {
                all.extend(sets.reads);
            }
            all.retain(|f| io.read_fields.contains(f) || !is_key(f));
            io.read_fields = all.into_iter().collect();
        }
    }

    // ---- `init`'s command on the server (INIT_RPC) ----
    // Resolve the module that declares `init`, decide the GET-safe strip (GAP-2,
    // below), and, when `init`'s command reaches a server-only binding and is
    // not stripped, plan the client `init` that asks the server to run it (see
    // [`plan_init_rpc`]). The plan adds the `SpaInit_` pseudo server branch, so
    // the Msg union, the `Applied` variant, the regenerated `update` and the
    // follow-up wire are set up as for any server branch.
    let init_def = spa_partition::find_config_field_def(&db, &check_ids, entry, "init");
    let init_mod = init_def
        .and_then(|d| db.def_loc(d).map(|l| l.module))
        .unwrap_or(entry);
    let init_in_entry = init_mod == entry;
    let init_src = {
        let iparse = db.module_parse(init_mod);
        let isrc = iparse.syntax().text().to_string();
        app_init_src(&iparse.tree(), &isrc)
    };
    let (init_plan, strip_init_cmd): (Option<InitRpcPlan>, bool) = {
        let tdefs = tainted_def_ids(&db, &report);
        let names_here = tainted_in_scope(&db, &tdefs, init_mod);
        let strip = !returned_scrolls
            && init_cmd_is_get_safe(&init_src)
            && names_here.iter().any(|t| references_word(&init_src, t));
        if strip {
            (None, true)
        } else {
            // The module that declares the Msg union: the union naming an
            // `update` arm's constructor.
            let heads: HashSet<String> = report
                .branches
                .iter()
                .map(|b| ctor_name(&b.msg).to_string())
                .collect();
            let msg_mod = check_ids.iter().copied().find(|m| {
                db.module_parse(*m).tree().decls().any(|d| {
                    matches!(decl_kind(&d), DeclKind::Union)
                        && union_variant_names(&d).iter().any(|v| heads.contains(v))
                })
            });
            let plan = plan_init_rpc(
                &db,
                init_mod,
                &tdefs,
                &names_here,
                msg_mod,
                report.settle.init_continuations.clone(),
                returned_scrolls,
                report.client_crypto,
            )?;
            (plan, false)
        }
    };
    if init_plan.is_some() {
        if pure_whole_update {
            return Err(format!(
                "cannot auto-split: `init`'s command reaches a server effect, and `{upd_name}` has no top-level `case msg of` for the server's answer to come back through. Write it as `update msg model = case msg of …` with one arm per Msg constructor."
            ));
        }
        server.push((INIT_RPC.to_string(), BranchIo::default()));
    }
    // The constructors that identify the Msg union: the real server branches,
    // else (only `init` runs on the server) every `update` arm's constructor.
    let msg_marks: HashSet<String> = {
        let real: HashSet<String> = server
            .iter()
            .filter(|(n, _)| n != INIT_RPC)
            .map(|(n, _)| n.clone())
            .collect();
        if real.is_empty() {
            report
                .branches
                .iter()
                .map(|b| ctor_name(&b.msg).to_string())
                .collect()
        } else {
            real
        }
    };

    // ---- GAP-A: resolve the module that DECLARES the `Msg` union ----
    // The generated frontend `update` references the `Applied<Msg>` RPC-response
    // variants, so they must be injected into the `Msg` union WHEREVER it is
    // declared. When `Msg` lives in a pure sibling (the sky-lang.org shape —
    // `Msg` in `State.sky`) the variants are spliced into that module's FRONTEND
    // copy (the entry-source injection in `gen_frontend` only fires for a `Msg`
    // in the entry); when it lives in a MIXED module (the compose case — `Msg`
    // next to `update` in a sibling), the injection is composed into that
    // module's client subset (render_module_client_subset). Identify the module
    // by the union whose variants include the SERVER branch constructors — robust
    // to the type's name and to a same-named `Msg` in an unrelated module (an
    // embedded example). Searched across EVERY non-entry module (pure siblings
    // AND tainted/mixed modules) so a `Msg` beside `update` in a mixed module is
    // found. Only relevant when there are server branches.
    let msg_module: Option<ModuleId> = if server.is_empty() {
        None
    } else {
        check_ids.iter().copied().filter(|m| *m != entry).find(|m| {
            db.module_parse(*m).tree().decls().any(|d| {
                matches!(decl_kind(&d), DeclKind::Union)
                    && union_variant_names(&d)
                        .iter()
                        .any(|v| msg_marks.contains(v))
            })
        })
    };

    // GAP-1c (bug #4c): the sibling module that declares `update` must be routed
    // for per-binding regeneration even when it holds NO tainted PROJECT binding —
    // its `update`'s server arm can call a server KERNEL (`File.writeFile`,
    // `Db.query`) DIRECTLY, which the project-binding-only `module_has_tainted`
    // does not flag, so it would be classified PURE and copied verbatim (the
    // server effect then leaks into the wasm frontend and `update` is never
    // regenerated → "case does not cover Applied<Msg>"). Move it into the tainted
    // set so the subset finalisation below regenerates it and keeps its full body
    // backend-only. Only `update_module` needs this — a standalone `msg_module`
    // (Msg co-located with wire types, update elsewhere) is already served by the
    // pure-inject branch and must stay there so its co-located types survive.
    if !server.is_empty() && update_module != entry {
        if let Some(pos) = pure_sibling_mods.iter().position(|m| *m == update_module) {
            tainted_mods.push(pure_sibling_mods.remove(pos));
        }
    }

    // ---- finalise the per-binding routing (GAP-1 / GAP-2 / §17) ----
    // A tainted module emits a frontend SUBSET when the frontend reaches one of
    // its pure defs, OR it declares `update` (regenerated there — GAP-1), OR it
    // declares the `Msg` union (Applied variants injected there — GAP-A).
    // Otherwise its whole body is backend-only (no frontend copy). The backend
    // copy of EVERY tainted module stays the FULL module.
    let mut subset_mods: Vec<ModuleId> = Vec::new();
    let mut no_frontend_mods: Vec<ModuleId> = Vec::new();
    for m in tainted_mods.iter().copied() {
        let is_update = m == update_module;
        let is_msg = Some(m) == msg_module;
        if referenced_subset_mods.contains(&m) || is_update || is_msg {
            subset_mods.push(m);
        } else {
            no_frontend_mods.push(m);
        }
    }
    let parse = db.module_parse(entry);
    let src = parse.syntax().text().to_string();
    let file = parse.tree();

    let imports = collect_imports(&file, &src);

    // Tainted binding names → excluded from the frontend, per module: the
    // names each module writes bare that resolve to a tainted def (never a
    // bare-name match across modules).
    let tainted_defs = tainted_def_ids(&db, &report);
    let scope_tainted: HashMap<ModuleId, HashSet<String>> = check_ids
        .iter()
        .map(|m| (*m, tainted_in_scope(&db, &tainted_defs, *m)))
        .collect();
    let sorted_scope = |m: ModuleId| -> Vec<String> {
        let mut v: Vec<String> = scope_tainted
            .get(&m)
            .map(|s| s.iter().cloned().collect())
            .unwrap_or_default();
        v.sort();
        v
    };
    let tainted_names: Vec<String> = sorted_scope(entry);
    // The report lists every excluded binding qualified by its module.
    let excluded_names: Vec<String> = report
        .tainted
        .iter()
        .map(|t| {
            if t.module == entry_name {
                t.name.clone()
            } else {
                format!("{}.{}", t.module, t.name)
            }
        })
        .collect();

    // ---- resolve the wire codecs (§14 #2) ----
    // Registry of the project's own `Codec <T>` bindings, scanned across the
    // entry module, every PURE sibling module (a codec may live in `Domain`) AND
    // every MIXED/tainted module. A `Codec <T>` binding is a zero-arg PURE value
    // even when it lives beside a server effect (the common `basketItemCodec`
    // next to `Db.query` shape), so it is eligible regardless of its module's
    // taint. Each binding remembers its module so the copy-vs-import decision
    // below can COPY an entry- or mixed-module codec into `Shared` but IMPORT a
    // pure-sibling one.
    let mut codec_scan_mods: Vec<ModuleId> = vec![entry];
    codec_scan_mods.extend(pure_sibling_mods.iter().copied());
    codec_scan_mods.extend(tainted_mods.iter().copied());
    let registry = build_codec_registry(&db, &codec_scan_mods, entry);
    let shapes = build_project_shapes(
        &db,
        &codec_scan_mods,
        &shape_modules(&db, &check_ids),
        &entry_name,
    );
    // PATTERN-2 (client-result perform): map each server root to its result Msg +
    // the task's result type (read from the result Msg's union-variant argument).
    // The map is the single source of truth consulted by build_wire / gen_backend
    // / gen_frontend; a result type we cannot recover leaves the root a plain wire
    // branch (fail closed, today's behaviour).
    let client_result_map = build_client_result_map(&db, &check_ids, &report.client_result);
    let mut resolver = CodecResolver::new(&registry, &shapes);
    resolver.device_keys = report.client_crypto;
    resolver.session_state = report.session_state.as_ref().map(|d| d.ty.clone());
    if report.client_crypto || report.session_state.is_some() {
        resolver.unions = union_payloads(&db);
    }
    // `withClientCrypto`: the model fields the first paint and the saved model
    // leave out (a `Maybe` key); any other key-holding field is refused here.
    let mut device_only: Vec<String> = if report.client_crypto {
        let declared = ssr_model_anno(&file, &src)
            .map(|t| declared_record_fields(&db, &check_ids, &t))
            .unwrap_or_default();
        device_only_fields(
            &with_declared_field_types(&report.model_fields, &declared, &resolver.unions),
            &resolver.unions,
        )?
    } else {
        Vec::new()
    };
    // A client-held runtime handle (`sock : Maybe WebSocket`, a socket the wasm
    // client opened) is written `Nothing` in the first-paint and saved model
    // the same way: a handle cannot be encoded (the `Encodable` rule), a
    // decoded one would be forged, and the socket is gone after a reload.
    {
        let declared = ssr_model_anno(&file, &src)
            .map(|t| declared_record_fields(&db, &check_ids, &t))
            .unwrap_or_default();
        for f in &report.model_fields {
            let declared_ty = declared.iter().find(|(n, _)| *n == f.name).map(|(_, t)| t);
            let held = [f.ty.as_deref(), declared_ty]
                .into_iter()
                .flatten()
                .any(is_maybe_client_handle);
            if held && !device_only.contains(&f.name) {
                device_only.push(f.name.clone());
            }
        }
    }
    // With device-only fields the model JSON is written by
    // `spaModelToJson_` (see [`DEVICE_MODEL_TO_JSON`]), not `Codec.auto`, so
    // the checker's `Encodable` bound no longer sees the model type. Apply the
    // same rule to every other field here, as a build error.
    if !device_only.is_empty() {
        for f in &report.model_fields {
            if device_only.contains(&f.name) {
                continue;
            }
            if let Some((ty_label, why)) = codec_auto_unencodable(f, Some(&db)) {
                return Err(format!(
                    "sky.spa: model field `{}` has type `{}`, which the first-paint and saved \
                     model cannot carry. {}",
                    f.name, ty_label, why
                ));
            }
        }
    }
    let mut wires: Vec<Wire> = Vec::new();
    let mut model_cache = ModelWireCache::default();
    for (name, io) in &server {
        // `init`'s RPC answers the follow-up JSON as a plain string: no wire.
        if name == INIT_RPC {
            continue;
        }
        let args = server_args.get(name).cloned().unwrap_or_default();
        wires.push(build_wire(
            name,
            io,
            &args,
            &report.model_fields,
            &mut resolver,
            client_result_map.get(name),
            &mut model_cache,
        )?);
    }
    // SPA-3: follow-up wires (built before the codec copy / seed passes read
    // `resolver` + `wires`).
    // `init`'s command is a follow-up branch too: its RPC runs the server
    // performs and answers the follow-up Msgs.
    let mut follow_up = report.follow_up.clone();
    if let Some(p) = &init_plan {
        follow_up.push(spa_partition::FollowUpBranch {
            branch: INIT_RPC.to_string(),
            ctors: p.ctors.clone(),
            native: p.native,
        });
    }
    let follow_ctx = build_follow_ctx(
        &db,
        &check_ids,
        &server,
        &follow_up,
        &msg_marks,
        &mut wires,
        &mut resolver,
        &report
            .server_internal
            .iter()
            .cloned()
            .collect::<HashSet<String>>(),
        &mut warnings,
        &report.branches,
        &report.model_fields,
    )?;
    if returned_scrolls {
        for wire in wires
            .iter_mut()
            .filter(|w| server.iter().any(|(name, _)| name == &w.name))
        {
            if wire.resp_fields.iter().any(|f| f.name == "spaScroll_") {
                return Err(
                    "sky.spa: response field `spaScroll_` is reserved for returned scroll commands"
                        .into(),
                );
            }
            wire.resp_fields.push(ModelFieldTy {
                name: "spaScroll_".into(),
                ty_name: "String".into(),
                codec: Some("SpaCodec_.string".into()),
                ty: None,
            });
        }
    }
    // A whole-model answer with extra fields carries the Model as one embedded
    // record (see `embeds_whole_model_response`), now that every extra field
    // (`spaFollow_`, `spaScroll_`) is on the wire.
    {
        let model_names: Vec<String> = report.model_fields.iter().map(|f| f.name.clone()).collect();
        for wire in wires.iter_mut() {
            let Some((_, io)) = server.iter().find(|(name, _)| name == &wire.name) else {
                continue;
            };
            let n = model_names.len();
            let extra = wire.resp_fields.len() > n;
            if embeds_whole_model_response(
                io,
                &model_names,
                extra,
                client_result_map.contains_key(&wire.name),
            ) {
                // `build_wire` puts the Model's fields first, in order.
                if !wire
                    .resp_fields
                    .iter()
                    .take(n)
                    .map(|f| &f.name)
                    .eq(model_names.iter())
                {
                    return Err(format!(
                        "sky.spa: internal error: the response of `{}` does not start with the Model's fields. Please report this.",
                        wire.name
                    ));
                }
                wire.resp_embedded_model = n;
            }
        }
    }
    // STATELESS SIGNED SESSION (security): the identity projection the backend
    // signs into an httpOnly `sky_sid` cookie and verifies on every RPC + SSR. A
    // model field whose type is nominally `Session` / `Maybe Session` AND which
    // some server branch writes (writes_whole_model ⇒ every field eligible), so
    // there is a trusted server-side value to sign. EMPTY → the app has no
    // server-trusted session and NOTHING is emitted (behaviour unchanged). Every
    // projection field is written by some server branch, so its type already rode
    // a Resp wire above and `resolve` is idempotent here — computed before
    // `auto_codec_defs` / `seed_ty` so any residual auto-record still reaches
    // `Shared`.
    let session_projection: Vec<SessionProjField> = {
        let any_writes_whole = server.iter().any(|(_, io)| io.writes_whole_model);
        let written: HashSet<String> = server
            .iter()
            .flat_map(|(_, io)| io.write_fields.iter().cloned())
            .collect();
        let mut out: Vec<SessionProjField> = Vec::new();
        let session_names = session_field_names(
            &db,
            entry,
            update_module,
            &upd_name,
            &report,
            &shapes,
            &mut notes,
        )?;
        for f in &report.model_fields {
            let Some(t) = &f.ty else { continue };
            if !session_names.contains(&f.name) {
                continue;
            }
            if !(any_writes_whole || written.contains(&f.name)) {
                warnings.push(format!(
                    "session: the model field `{}` holds the session, but no server branch \
                     writes it, so the build signs no session cookie for it",
                    f.name
                ));
                continue;
            }
            let r = resolver.resolve(t).map_err(|e| {
                format!(
                    "stateless signed session: cannot resolve a codec for identity field `{}`: {e}",
                    f.name
                )
            })?;
            out.push(SessionProjField {
                name: f.name.clone(),
                codec: r.codec,
                surface: r.surface,
            });
        }
        out
    };

    // v0.33.0 §7: the authorisation and taint gates, and the trust report.
    // P1: the signed values the backend enforces (§30).
    let signed_plan = spa_trust_gate(
        &db,
        entry,
        &check_ids,
        update_module,
        &upd_name,
        project_dir,
        &report,
        &routes,
        &shapes,
        &session_projection
            .iter()
            .map(|f| f.name.clone())
            .collect::<Vec<_>>(),
        &mut warnings,
    )?;
    // v0.33.0: the type of each signed field, as `Shared` names it, so the
    // backend's root function of the field is annotated with the field's own
    // type (`spa_signed::TypedRoots`). A field the resolver cannot name keeps
    // the inline root.
    let signed_field_tys: Vec<(String, String)> = report
        .model_fields
        .iter()
        .filter(|f| signed_plan.id(&f.name).is_some())
        .filter_map(|f| {
            let t = f.ty.as_ref()?;
            let r = resolver.resolve(t).ok()?;
            Some((f.name.clone(), r.surface))
        })
        .collect();
    for mb in &signed_plan.members {
        arm_routes
            .witnesses
            .entry(mb.ctor.clone())
            .or_default()
            .push(mb.clone());
    }

    // The synthesised blank + `Codec.auto` bodies for every auto-derived record,
    // rendered once here and emitted into `Shared` after the copied types.
    let auto_codec_defs = render_auto_codec_defs(&resolver.auto_records);

    // The nominal type names the wire field types drag in (the type-copy seed).
    let mut seed_ty: BTreeSet<String> = BTreeSet::new();
    // The same seed, module-qualified where the owner is known, so a bare seed
    // name only reaches the module that declares that type (seed_for_module).
    let mut seed_keys: BTreeSet<String> = BTreeSet::new();
    for f in wire_fields_once(&wires) {
        if let Some(t) = &f.ty {
            collect_ty_names(t, &shapes, &mut seed_ty);
            collect_ty_keys(t, &shapes, &mut seed_keys);
        }
    }
    // An auto-derived record is often a STRUCTURAL row in the wire field's solved
    // type (a record alias the solver expanded), so its nominal name never
    // appears in `collect_ty_names`. Seed each explicitly so `<N>` — and, via the
    // transitive type-copy closure, every nested type it mentions — reaches
    // `Shared`.
    for rec in resolver.auto_records.values() {
        if !shapes.is_external(&rec.key) {
            seed_ty.insert(ProjectShapes::bare(&rec.key).to_string());
            seed_keys.insert(rec.key.clone());
        }
        // The project types a parameterised record's arguments name (`Item` in
        // `Paged Item`): the record's own declaration does not mention them.
        seed_ty.extend(rec.arg_types.iter().cloned());
    }
    seed_ty.extend(resolver.named_types.iter().cloned());

    // ---- copy-vs-import: which modules feed `Shared` by COPY (§14 #2, §29) ----
    // `Shared` owns no type of a module it can import. It IMPORTS every module
    // that declares a wire type or a referenced codec, qualified only (`import
    // Store as SpaTy_Store_`), and every generated reference names the type,
    // constructor or codec through that alias ([`ProjectShapes::type_ref`]).
    // A module with a server function is imported too: since §23 each module
    // whose type the client names has a client copy that keeps its type
    // declarations and pure codecs, and the backend has the whole module. So
    // no module copy loses its own types, an alias chain (`View.CardView =
    // Store.CardView`) resolves in the user's own scope, and two modules that
    // export one name never meet in `Shared`.
    //
    // `Shared` COPIES the declarations only of a module it cannot import: the
    // entry, and every module whose import closure reaches a generated module
    // that imports `Shared` (R: the module that declares `update` or the `Msg`
    // union, the module of `init` with a server command, a copy that strips a
    // copied declaration, a module that names a union `Shared` owns). Importing
    // such a module would close a cycle (`Wire -> Tags -> Shared -> Wire`, the
    // v0.29.13 failure). A module that does not export a wire type or codec
    // `Shared` must name is copied too. R grows with the copy set (a copied
    // union moves into `Shared`, and the modules that name it import
    // `Shared`), so the two are computed to a fixpoint.
    let module_by_name: HashMap<String, ModuleId> = check_ids
        .iter()
        .map(|m| (db.module_name(*m).to_string(), *m))
        .collect();
    let project_mods: HashSet<ModuleId> = check_ids.iter().copied().collect();
    let dep_mods: HashSet<ModuleId> = dependency_modules(&db, &check_ids).into_iter().collect();
    // The project import graph as the user wrote it. The generated copies keep
    // a subset of these imports and add only `Shared` and the `SpaTy_` aliases,
    // so a path here over-approximates a path in either generated tree.
    let proj_imports: HashMap<ModuleId, Vec<ModuleId>> = check_ids
        .iter()
        .map(|m| {
            let p = db.module_parse(*m);
            let deps = collect_imports(&p.tree(), &p.syntax().text().to_string())
                .iter()
                .filter_map(|i| module_by_name.get(&i.module_path).copied())
                .filter(|d| d != m)
                .collect();
            (*m, deps)
        })
        .collect();
    // The import path from `m` (itself included) to a module of `targets`.
    let path_to = |m: ModuleId, targets: &HashSet<ModuleId>| -> Option<Vec<ModuleId>> {
        let mut prev: HashMap<ModuleId, ModuleId> = HashMap::new();
        let mut queue: std::collections::VecDeque<ModuleId> = std::collections::VecDeque::new();
        let mut seen: HashSet<ModuleId> = HashSet::from([m]);
        queue.push_back(m);
        while let Some(x) = queue.pop_front() {
            if targets.contains(&x) {
                let mut path = vec![x];
                let mut cur = x;
                while let Some(p) = prev.get(&cur) {
                    path.push(*p);
                    cur = *p;
                }
                path.reverse();
                return Some(path);
            }
            for d in proj_imports.get(&x).into_iter().flatten() {
                if seen.insert(*d) {
                    prev.insert(*d, x);
                    queue.push_back(*d);
                }
            }
        }
        None
    };
    let exports_type = |m: ModuleId, name: &str| db.module_exports(m).type_(name).is_some();
    let exports_value = |m: ModuleId, name: &str| db.module_exports(m).value(name).is_some();
    // The modules whose generated copies import `Shared` whatever `Shared`
    // copies: `update`'s module (its regenerated `update` reads the wire
    // codecs), the `Msg` module (the `Applied<Msg>` variants name the `Resp`
    // records), and `init`'s module when its command became an RPC.
    let mut r_base: HashSet<ModuleId> = HashSet::new();
    if !server.is_empty() {
        r_base.insert(update_module);
        if let Some(mm) = msg_module {
            r_base.insert(mm);
        }
    }
    if init_plan.is_some() {
        r_base.insert(init_mod);
    }
    r_base.remove(&entry);
    let tainted_set_c: HashSet<ModuleId> = tainted_mods.iter().copied().collect();
    let msg_union_name: Option<String> = msg_module.and_then(|m| {
        db.module_parse(m)
            .tree()
            .decls()
            .find(|d| {
                matches!(decl_kind(d), DeclKind::Union)
                    && union_variant_names(d).iter().any(|v| msg_marks.contains(v))
            })
            .and_then(|d| decl_name(&d))
    });
    let mut r_set: HashSet<ModuleId> = r_base.clone();
    let mut copy_mods: BTreeSet<ModuleId>;
    let mut copied_values_by_mod: BTreeMap<ModuleId, BTreeSet<String>>;
    // The moved NOMINAL unions: type name → the words that name it in source (the
    // type name plus every constructor). A `union` is a NOMINAL type — two
    // same-named unions in different modules are distinct `DefId`s that never
    // unify — so it cannot be duplicated copy-and-leave the way a structural
    // record `type alias` can. `Shared` therefore OWNS each moved union as its
    // SINGLE definition: every other module copy strips its declaration and
    // imports the name (with `(..)` for the constructors) from `Shared`. The
    // `Msg` union itself is NEVER moved (it is the `Applied<Msg>` inject target,
    // stays in its module, and is not a wire field), so it is excluded below.
    let mut moved_unions: BTreeMap<String, Vec<String>>;
    // Each moved union's HOME module name (the module that declared it).
    let mut moved_union_home: BTreeMap<String, String>;
    let copy_types_of = |m: ModuleId,
                         seed: &BTreeSet<String>,
                         keys: &BTreeSet<String>,
                         values_by_mod: &BTreeMap<ModuleId, BTreeSet<String>>|
     -> BTreeSet<String> {
        let mparse = db.module_parse(m);
        let mfile = mparse.tree();
        let mtypes = project_type_decls(&mfile);
        let mut values: BTreeSet<String> = values_by_mod.get(&m).cloned().unwrap_or_default();
        values.retain(|n| !mtypes.contains_key(n));
        let seed = seed_for_module(seed, keys, db.module_name(m));
        compute_type_copy(&mfile, &mtypes, &seed, &values)
    };
    // The byte ranges of module `m`'s declarations named `names`.
    let decl_ranges = |m: ModuleId, names: &BTreeSet<String>| -> Vec<(usize, usize)> {
        db.module_parse(m)
            .tree()
            .decls()
            .filter(|d| decl_name(d).is_some_and(|n| names.contains(&n)))
            .map(|d| {
                let r = d.syntax().text_range();
                (usize::from(r.start()), usize::from(r.end()))
            })
            .collect()
    };
    loop {
        // Every module that declares a wire type or owns a referenced codec,
        // and cannot be imported, is copied.
        copy_mods = BTreeSet::from([entry]);
        for m in check_ids.iter().copied().filter(|m| *m != entry) {
            let mname = db.module_name(m).to_string();
            let mtypes = project_type_decls(&db.module_parse(m).tree());
            // The wire types `Shared` names in `m`, by qualified key: a bare
            // seed name of unknown owner does not make `m` a wire module.
            let wire_types: Vec<String> = seed_keys
                .iter()
                .filter(|k| ProjectShapes::module_of(k) == mname)
                .map(|k| ProjectShapes::bare(k).to_string())
                .filter(|n| mtypes.contains_key(n))
                .collect();
            let codecs: Vec<&CodecBinding> = registry
                .iter()
                .filter(|b| b.module == m && resolver.needed.contains(&b.name))
                .collect();
            if wire_types.is_empty() && codecs.is_empty() {
                continue;
            }
            let hidden = wire_types.iter().any(|n| !exports_type(m, n))
                || codecs.iter().any(|b| !exports_value(m, &b.name));
            if hidden || path_to(m, &r_set).is_some() {
                copy_mods.insert(m);
            }
        }
        copied_values_by_mod = compute_value_copy(
            &db,
            &copy_mods,
            &registry,
            &resolver.needed,
            &tainted_by_module,
        )?;
        // A copied declaration that names a type of a module `Shared` cannot
        // import copies that module's type too (it is a wire type as well).
        // Copied VALUES count as well as copied types: a sibling's
        // `sessionCodec : Codec Session` names `Types.Session`, and the
        // rewrite below names a type of a copied module bare, so `Shared`
        // must declare it. (Before v0.32.2 only the copied types were read,
        // and such a name resolved by the program-wide alias table, or, for a
        // kernel type name such as `Session`, as the kernel type.)
        loop {
            let mut grew = false;
            for m in copy_mods.clone() {
                let mut names = copy_types_of(m, &seed_ty, &seed_keys, &copied_values_by_mod);
                names.extend(copied_values_by_mod.get(&m).cloned().unwrap_or_default());
                let mtext = db.module_parse(m).syntax().text().to_string();
                let ranges = decl_ranges(m, &names);
                let mut named: Vec<(ModuleId, String)> = type_occs_in(&db, m, &mtext, &ranges)
                    .into_iter()
                    .map(|(_, _, _, owner, tname)| (owner, tname))
                    .collect();
                // A constructor a copied declaration names (`Admin`, of
                // `type Role = Admin | Guest`) is written bare for a copied
                // module too, so its union is copied with it.
                for occ in &db.resolve(m).ref_occs {
                    let (a, b) = (occ.span.range.0 as usize, occ.span.range.1 as usize);
                    if !ranges.iter().any(|(s, e)| a >= *s && b <= *e) {
                        continue;
                    }
                    if let hir::Res::Ctor(c) = &occ.res {
                        if let Some(loc) = db.def_loc(c.type_) {
                            named.push((loc.module, loc.name.as_str().to_string()));
                        }
                    }
                }
                for (owner, tname) in named {
                    if !project_mods.contains(&owner) || owner == entry {
                        continue;
                    }
                    let blocked = path_to(owner, &r_set).is_some() || !exports_type(owner, &tname);
                    if blocked || copy_mods.contains(&owner) {
                        grew |= copy_mods.insert(owner);
                        let key = ty::nominal::qualify(db.module_name(owner), &tname);
                        grew |= seed_keys.insert(key);
                        grew |= seed_ty.insert(tname);
                    }
                }
            }
            if !grew {
                break;
            }
            copied_values_by_mod = compute_value_copy(
                &db,
                &copy_mods,
                &registry,
                &resolver.needed,
                &tainted_by_module,
            )?;
        }
        // The unions `Shared` now owns, and the modules that import `Shared`
        // because of them or because their copy strips a copied declaration.
        moved_unions = BTreeMap::new();
        moved_union_home = BTreeMap::new();
        for m in copy_mods.iter().copied() {
            let mtypes = project_type_decls(&db.module_parse(m).tree());
            for n in copy_types_of(m, &seed_ty, &seed_keys, &copied_values_by_mod) {
                let Some(d) = mtypes.get(&n) else { continue };
                if decl_kind(d) == DeclKind::Union && Some(&n) != msg_union_name.as_ref() {
                    let mut words = vec![n.clone()];
                    words.extend(union_variant_names(d));
                    moved_union_home.insert(n.clone(), db.module_name(m).to_string());
                    moved_unions.insert(n, words);
                }
            }
        }
        let mut next_r = r_base.clone();
        for m in copy_mods.iter().copied().filter(|m| *m != entry) {
            if tainted_set_c.contains(&m) {
                next_r.insert(m);
            }
        }
        if !moved_unions.is_empty() {
            for m in check_ids.iter().copied().filter(|m| *m != entry) {
                let msrc = db.module_parse(m).syntax().text().to_string();
                if moved_unions
                    .values()
                    .any(|words| words.iter().any(|w| module_mentions_word(&msrc, w)))
                {
                    next_r.insert(m);
                }
            }
        }
        if next_r == r_set {
            break;
        }
        r_set = next_r;
    }
    // A codec `Shared` names in place must not reach a server effect: the
    // client copy of its module drops every tainted def.
    for b in registry
        .iter()
        .filter(|b| resolver.needed.contains(&b.name) && !copy_mods.contains(&b.module))
    {
        let mname = db.module_name(b.module).to_string();
        if tainted_by_module
            .get(&mname)
            .is_some_and(|s| s.contains(&b.name))
        {
            return Err(format!(
                "no codec: the `Codec` binding `{mname}.{}` reaches a server effect, so the wasm client cannot use it. Move the codec (and its pure helpers) into a module that runs no effect, or reduce the wire field to a primitive / `List` / `Maybe`.",
                b.name
            ));
        }
    }

    // #352: a copied VALUE name that two modules declare (`Data.sessionCodec`
    // and `Other.sessionCodec`, each copied) gets a name of its own origin in
    // `Shared` (`sessionCodec_Data`), so both definitions live there. The
    // entry's own value keeps the plain name (the entry strips it and reads it
    // from `Shared` bare). Every rewrite that names the copy in `Shared` (the
    // codec references of the wire, the copied declarations, the qualified
    // client references and the forwarder in the client copy of its home)
    // uses the shared name.
    let shared_value_names: BTreeMap<(ModuleId, String), String> = {
        let mut origins: BTreeMap<String, Vec<ModuleId>> = BTreeMap::new();
        for (m, values) in &copied_values_by_mod {
            for v in values {
                if v.starts_with(|c: char| c.is_ascii_lowercase()) {
                    origins.entry(v.clone()).or_default().push(*m);
                }
            }
        }
        let mut taken: HashSet<String> = HashSet::new();
        for m in check_ids.iter().copied() {
            for d in db.module_parse(m).tree().decls() {
                if let Some(n) = decl_name(&d) {
                    taken.insert(n);
                }
            }
        }
        let mut out: BTreeMap<(ModuleId, String), String> = BTreeMap::new();
        for (v, ms) in &origins {
            if ms.len() < 2 {
                continue;
            }
            for m in ms.iter().copied().filter(|m| *m != entry) {
                let mut n = format!("{v}_{}", db.module_name(m).to_string().replace('.', "_"));
                while !taken.insert(n.clone()) {
                    n.push('_');
                }
                out.insert((m, v.clone()), n);
            }
        }
        out
    };

    // Assemble the copied declarations + `exposing` list per source module, then
    // concatenate. Each module contributes its own value + type closure, rendered
    // verbatim from its own source. A type-name occurrence in a copied
    // declaration names a type `Shared` copies bare, and any other project or
    // dependency type through its `SpaTy_` alias (`Shared` imports that module).
    let mut copied_names: HashSet<String> = HashSet::new();
    let mut copied_decls = String::new();
    let mut copied_exposing: Vec<String> = Vec::new();
    // Every copied name → the source module NAME that declared it. A consumer that
    // still reaches the name through a surviving `import <src> exposing (..)` reads
    // it from there; only a consumer that lost it (declared-and-stripped, or an
    // explicit import that was stripped) needs it re-imported from `Shared`. Used
    // by `shared_expose_clause` to keep a copied structural type single-sourced per
    // consumer (never imported from BOTH `Shared` and its origin — an ambiguity).
    let mut copied_name_source: BTreeMap<String, String> = BTreeMap::new();
    let mut foreign_stdlib_imports: Vec<String> = Vec::new();
    for m in copy_mods.iter().copied() {
        let mparse = db.module_parse(m);
        let mfile = mparse.tree();
        let msrc = mparse.syntax().text().to_string();
        let mtypes = project_type_decls(&mfile);
        let mut values: BTreeSet<String> =
            copied_values_by_mod.get(&m).cloned().unwrap_or_default();
        // A record-alias constructor (`Codec.object Item`) resolves to a def named
        // like the type — keep those in the TYPE-copy set, never the value set.
        values.retain(|n| !mtypes.contains_key(n));
        let types = copy_types_of(m, &seed_ty, &seed_keys, &copied_values_by_mod);
        let mut names: HashSet<String> = HashSet::new();
        names.extend(values.iter().cloned());
        names.extend(types.iter().cloned());
        if names.is_empty() {
            continue;
        }
        let mimports = collect_imports(&mfile, &msrc);
        let mut rewrites: Vec<(usize, usize, String)> = Vec::new();
        // #352: a value `Shared` names after its origin is declared (its
        // annotation and its definition) under that name.
        let renamed_here = |n: &str| shared_value_names.get(&(m, n.to_string()));
        for d in mfile.decls() {
            let tok = match &d {
                syntax::ast::Decl::Value(v) => v.name(),
                syntax::ast::Decl::TypeAnno(t) => t.name(),
                _ => None,
            };
            if let Some(tok) = tok {
                if let Some(new) = renamed_here(tok.text()) {
                    let r = tok.text_range();
                    rewrites.push((usize::from(r.start()), usize::from(r.end()), new.clone()));
                }
            }
        }
        let copied_set: BTreeSet<String> = names.iter().cloned().collect();
        for (a, b, written, owner, tname) in
            type_occs_in(&db, m, &msrc, &decl_ranges(m, &copied_set))
        {
            if copy_mods.contains(&owner) {
                if written.contains('.') {
                    rewrites.push((a, b, tname));
                }
            } else if project_mods.contains(&owner) || dep_mods.contains(&owner) {
                rewrites.push((
                    a,
                    b,
                    format!("{}.{tname}", external_alias(db.module_name(owner))),
                ));
            } else if m != entry {
                // A stdlib type keeps the source module's own import line.
                let oname = db.module_name(owner).to_string();
                if let Some(i) = mimports.iter().find(|i| i.module_path == oname) {
                    if !imports.iter().any(|e| e.module_path == oname)
                        && !foreign_stdlib_imports.contains(&i.text)
                    {
                        foreign_stdlib_imports.push(i.text.clone());
                    }
                }
            }
        }
        // A copied VALUE (a user codec) may name a value or constructor of
        // another module (`P1.kindCodec`, or `kindCodec` through `exposing
        // (..)`): the same rule, read from the resolver (`ref_occs`).
        let value_ranges = decl_ranges(m, &values);
        let bytes = msrc.as_bytes();
        for occ in &db.resolve(m).ref_occs {
            let (a, b) = (occ.span.range.0 as usize, occ.span.range.1 as usize);
            if !value_ranges.iter().any(|(s, e)| a >= *s && b <= *e) {
                continue;
            }
            let target = match &occ.res {
                hir::Res::Def(d) => *d,
                hir::Res::Ctor(c) => c.def,
                // A reference occurrence is a name as written: a bind line
                // placeholder is never one.
                hir::Res::BindAndThen => ty::unchosen_bind("the split's codec references"),
                _ => continue,
            };
            let Some(loc) = db.def_loc(target) else {
                continue;
            };
            let owner = loc.module;
            if !(project_mods.contains(&owner) || dep_mods.contains(&owner)) {
                continue;
            }
            let name = loc.name.as_str().to_string();
            let shared_name = shared_value_names.get(&(owner, name.clone()));
            if owner == m && shared_name.is_none() {
                continue;
            }
            // A reference span can start at the whitespace before the name
            // (`Codec.auto Helpers.blankSession`): the rewrite keeps it.
            let mut start = a;
            while start < b && bytes[start].is_ascii_whitespace() {
                start += 1;
            }
            while start > 0 && bytes[start - 1] == b'.' {
                let mut q = start - 1;
                while q > 0 && (bytes[q - 1].is_ascii_alphanumeric() || bytes[q - 1] == b'_') {
                    q -= 1;
                }
                if q == start - 1 || !bytes[q].is_ascii_uppercase() {
                    break;
                }
                start = q;
            }
            let written = msrc.get(start..b).unwrap_or("");
            // The span must end in the name it resolves to (a record-field
            // access or an operator section is not a rewritable reference).
            if !written.ends_with(name.as_str()) {
                continue;
            }
            let with = if let Some(s) = shared_name {
                s.clone()
            } else if copy_mods.contains(&owner) {
                name
            } else {
                format!("{}.{name}", external_alias(db.module_name(owner)))
            };
            if written != with {
                rewrites.push((start, b, with));
            }
        }
        rewrites.sort_by(|x, y| y.0.cmp(&x.0));
        rewrites.dedup_by(|x, y| x.0 == y.0 && x.1 == y.1);
        if rewrites.is_empty() {
            copied_decls.push_str(&render_copied_decls(&mfile, &msrc, &names));
        } else {
            rewrites.sort_by(|x, y| y.0.cmp(&x.0));
            let mut t = msrc.clone();
            for (a, b, n) in rewrites {
                t.replace_range(a..b, &n);
            }
            let rparse = syntax::parse(&t, base::FileId(0));
            // A value named after its origin is declared under that name now.
            let shared_names: HashSet<String> = names
                .iter()
                .map(|n| renamed_here(n).cloned().unwrap_or_else(|| n.clone()))
                .collect();
            copied_decls.push_str(&render_copied_decls(&rparse.tree(), &t, &shared_names));
        }
        let shared_values: BTreeSet<String> = values
            .iter()
            .map(|n| renamed_here(n).cloned().unwrap_or_else(|| n.clone()))
            .collect();
        for e in copied_exposing_list(&mtypes, &types, &shared_values) {
            copied_exposing.push(e);
        }
        let mname = db.module_name(m).to_string();
        // A value named after its origin is not the plain name in `Shared`:
        // no module imports it from there by its plain name, and the client
        // copy of its home forwards it (`render_module_client_subset`).
        names.retain(|n| renamed_here(n).is_none());
        for n in &names {
            if let Some(other) = copied_name_source.insert(n.clone(), mname.clone()) {
                if other != mname {
                    return Err(format!(
                        "cannot auto-split: `Shared` must declare `{n}` from both `{other}` and `{mname}` (it cannot import either: the entry, or a module that imports one that imports `Shared`). Rename one of them.\n{}",
                        crate::migration_see(SPLIT_REFUSALS)
                    ));
                }
            }
        }
        copied_names.extend(names);
    }
    // A VALUE copied into `Shared` from a sibling (a user codec, `itemCodec =
    // Codec.object Item |> …`) names stdlib modules through ITS module's
    // imports. Carry each such import, under the qualifier the value wrote.
    // Before v0.29.7 `Shared` always imported `Std.Codec as Codec`, which hid
    // this for `Codec.` alone and collided with a project module `Codec`.
    let project_names: HashSet<String> = project_mods
        .iter()
        .map(|p| db.module_name(*p).to_string())
        .collect();
    for m in copy_mods.iter().copied() {
        let Some(names) = copied_values_by_mod.get(&m) else {
            continue;
        };
        let mparse = db.module_parse(m);
        let msrc = mparse.syntax().text().to_string();
        let mimports = collect_imports(&mparse.tree(), &msrc);
        for d in mparse.tree().decls() {
            if !decl_name(&d).is_some_and(|n| names.contains(&n)) {
                continue;
            }
            let text = strip_sky_comments(slice(&msrc, d.syntax()));
            // A name the sibling exposes from a stdlib import (`Codec` in
            // `itemCodec : Codec Item`, from `exposing (Codec)`).
            if m != entry {
                for i in &mimports {
                    if project_names.contains(&i.module_path) {
                        continue;
                    }
                    for n in explicit_exposed_names(&i.text) {
                        if references_word(&text, &n) {
                            let line = format!("import {} exposing ({n})", i.module_path);
                            if !foreign_stdlib_imports.contains(&line) {
                                foreign_stdlib_imports.push(line);
                            }
                        }
                    }
                }
            }
            for q in written_qualifiers(&text) {
                let Some(i) = mimports.iter().find(|i| import_qualifier(&i.text) == q) else {
                    continue;
                };
                // A project module's references were rewritten to its
                // `SpaTy_` alias (or made bare) above; the entry's stdlib
                // imports are `Shared`'s own.
                if project_names.contains(&i.module_path) || m == entry {
                    continue;
                }
                let line = if q == i.module_path {
                    format!("import {}", i.module_path)
                } else {
                    format!("import {} as {q}", i.module_path)
                };
                if let Some(e) = imports
                    .iter()
                    .find(|e| import_qualifier(&e.text) == q && e.module_path != i.module_path)
                {
                    return Err(format!(
                        "sky.spa: `{}` is copied into `Shared` and names `{q}` as `{}`, but \
                         the entry imports `{}` as `{q}`. Use one name for `{q}` in both \
                         modules.\n{}",
                        decl_name(&d).unwrap_or_default(),
                        i.module_path,
                        e.module_path,
                        crate::migration_see(SPLIT_REFUSALS)
                    ));
                }
                let carried_by_entry = imports.iter().any(|e| import_qualifier(&e.text) == q);
                if !carried_by_entry && !foreign_stdlib_imports.contains(&line) {
                    foreign_stdlib_imports.push(line);
                }
            }
        }
    }
    // De-dup the exposing list (a name never appears twice across modules).
    let mut seen_exp: HashSet<String> = HashSet::new();
    copied_exposing.retain(|e| seen_exp.insert(e.clone()));

    // The `SpaTy_` alias of every project and dependency module, and the
    // aliases of the modules `Shared` copies from (their qualifier is removed:
    // `Shared` declares those types itself).
    let mut spaty_modules: HashMap<String, String> = HashMap::new();
    for m in project_mods.iter().chain(dep_mods.iter()) {
        let name = db.module_name(*m).to_string();
        if let Some(other) = spaty_modules.insert(external_alias(&name), name.clone()) {
            if other != name {
                return Err(format!(
                    "sky.spa: the modules `{other}` and `{name}` get the same generated import alias `{}`. Rename one of them.\n{}",
                    external_alias(&name),
                    crate::migration_see(SPLIT_REFUSALS)
                ));
            }
        }
    }
    // A stdlib module whose record crosses the wire (shape_modules) is named
    // through its alias as well. It is imported, never copied: every leg has
    // the stdlib.
    for m in shape_modules(&db, &check_ids) {
        let name = db.module_name(m).to_string();
        if hir::is_reserved_sky_namespace(&name) {
            spaty_modules.entry(external_alias(&name)).or_insert(name);
        }
    }
    let owned_aliases: Vec<String> = copy_mods
        .iter()
        .map(|m| external_alias(db.module_name(*m)))
        .collect();
    // The modules `Shared` names through their alias: each needs a client
    // copy (a module with a server function gets its client subset).
    let shared_named_modules: BTreeSet<ModuleId> = {
        let mut text = String::new();
        text.push_str(&auto_codec_defs);
        text.push_str(&copied_decls);
        for f in wire_fields_once(&wires) {
            text.push_str(&f.ty_name);
            text.push('\n');
            if let Some(c) = &f.codec {
                text.push_str(c);
                text.push('\n');
            }
        }
        for p in &session_projection {
            text.push_str(&p.surface);
            text.push('\n');
            text.push_str(&p.codec);
            text.push('\n');
        }
        let text = strip_owned_qualifiers(&text, &owned_aliases);
        spaty_aliases_in(&text)
            .iter()
            .filter_map(|a| spaty_modules.get(a))
            .filter_map(|n| module_by_name.get(n).copied())
            .collect()
    };
    for m in &shared_named_modules {
        if let Some(path) = path_to(*m, &r_set) {
            let shown: Vec<String> = path
                .iter()
                .map(|p| db.module_name(*p).to_string())
                .collect();
            return Err(format!(
                "cannot auto-split: `Shared` must import `{}` for the wire types it names, but `{}` imports `Shared`, so the import path {} -> Shared would be a cycle. Move the wire types out of the modules on that path.\n{}",
                shown[0],
                shown[shown.len() - 1],
                shown.join(" -> "),
                crate::migration_see(SPLIT_REFUSALS)
            ));
        }
        if tainted_set_c.contains(m) && !subset_mods.contains(m) {
            subset_mods.push(*m);
            no_frontend_mods.retain(|x| x != m);
        }
    }

    // A module kept only for types that `Shared` now owns, each named bare,
    // needs no client copy: the frontend reads those types from `Shared`.
    for m in subset_mods.clone() {
        let only_copied_types = !needs_module_copy.contains(&m)
            && !shared_named_modules.contains(&m)
            && m != update_module
            && Some(m) != msg_module
            && type_only_needs.get(&m).is_some_and(|needs| {
                needs
                    .iter()
                    .all(|(name, qualified)| !qualified && copied_names.contains(name))
            });
        if only_copied_types {
            subset_mods.retain(|x| *x != m);
            no_frontend_mods.push(m);
        }
    }
    // Modules with NO frontend copy — the security spine drops any import of one.
    let no_frontend_names: HashSet<String> = no_frontend_mods
        .iter()
        .map(|m| db.module_name(*m).to_string())
        .collect();
    // What each server-only module's `T(..)` / `(..)` imports bind, for the
    // usage gate that keeps a client copy's import while a name it binds is used.
    let exposed_names = ExposedNames::from_db(&db);
    if !tainted_mods.is_empty() || !pure_sibling_mods.is_empty() {
        let pure: Vec<String> = pure_sibling_mods
            .iter()
            .map(|m| db.module_name(*m).to_string())
            .collect();
        let subset: Vec<String> = subset_mods
            .iter()
            .map(|m| db.module_name(*m).to_string())
            .collect();
        let back: Vec<String> = no_frontend_mods
            .iter()
            .map(|m| db.module_name(*m).to_string())
            .collect();
        notes.push(format!(
            "multi-module split (per-binding): pure module(s) {pure:?} copied to BOTH trees; server-only module(s) {back:?} routed backend-only; mixed module(s) {subset:?} split per-binding (client-safe bindings copied to the frontend; server bindings kept backend-only)."
        ));
    }

    // EVERY non-entry project module — Shared drops the entry's import of any of
    // them. `Shared` imports a project module only under its `SpaTy_` alias
    // (added once its text is final, see `finish_type_refs`) or as a copied
    // value names it (above). Carrying the entry's own sibling imports (`import
    // Data`, `import Routes`) would be both unnecessary and unsound: those
    // modules may import a module that imports `Shared` (a cycle, E1010).
    let all_project_sibling_names: HashSet<String> = check_ids
        .iter()
        .copied()
        .filter(|m| *m != entry)
        .map(|m| db.module_name(m).to_string())
        .collect();
    let mut shared_imports =
        shared_import_lines(&imports, &no_frontend_names, &all_project_sibling_names);
    shared_imports.extend(foreign_stdlib_imports);
    // The text every generated file is finished with: a `SpaTy_` qualifier of
    // a module `Shared` copies from, or of the file's own module, is removed,
    // and each other `SpaTy_` alias the file uses gets its `import <Mod> as
    // SpaTy_<Mod>_` line.
    let finish_type_refs = |content: &str, own_module: Option<&str>| -> String {
        let mut owned = owned_aliases.clone();
        if let Some(own) = own_module {
            owned.push(external_alias(own));
        }
        // #352: `SpaTy_Data_.sessionCodec` names the copy `Shared` declares
        // as `sessionCodec_Data` (outside `Data` itself).
        let mut content = content.to_string();
        for ((om, v), to) in &shared_value_names {
            let home = db.module_name(*om).to_string();
            if own_module == Some(home.as_str()) {
                continue;
            }
            content = rename_qualified_word(
                &content,
                &format!("{}.{v}", external_alias(&home)),
                &format!("{}.{to}", external_alias(&home)),
            );
        }
        let out = strip_owned_qualifiers(&content, &owned);
        let lines: Vec<String> = spaty_aliases_in(&out)
            .into_iter()
            .filter_map(|alias| {
                spaty_modules
                    .get(&alias)
                    .map(|module| format!("import {module} as {alias}"))
            })
            .collect();
        add_import_lines(&out, &lines)
    };

    // ---- `update`'s DECLARING module (GAP-1) ----
    // `update` may live in the entry OR a sibling. Read its param names +
    // annotation from the module that DECLARES it (the entry's `update_decl` is
    // absent when it is factored into a sibling, which would otherwise default the
    // params to `msg`/`model` and lose the real annotation). The model type name
    // still comes from the entry's `view`/`update` annotation.
    let upd_parse = db.module_parse(update_module);
    let upd_src = upd_parse.syntax().text().to_string();
    let upd_file = upd_parse.tree();
    // Std.Nav: how `update`'s module names the navigation commands, and the
    // names a client residual may not use there.
    arm_routes.nav_names = NavNames::of_module(&upd_file, &upd_src);
    arm_routes.nav_tainted = scope_tainted
        .get(&update_module)
        .cloned()
        .unwrap_or_default();
    let update_decl = upd_file
        .decls()
        .find(|d| decl_name(d).as_deref() == Some("update") && is_value_decl(d));
    let (msg_param, model_param) = update_decl
        .as_ref()
        .map(|d| value_params(d))
        .map(|ps| {
            (
                ps.first()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "msg".into()),
                // A wildcard or a pattern cannot be read as an expression; the
                // regenerated `update` binds the model as `spaModel_` then.
                ps.get(1)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .map(|s| {
                        if is_plain_param(&s) {
                            s
                        } else {
                            spa_partition::BOXED_MODEL_FIELD.to_string()
                        }
                    })
                    .unwrap_or_else(|| "model".into()),
            )
        })
        .unwrap_or_else(|| ("msg".into(), "model".into()));
    let update_anno = decl_text_by(&upd_file, &upd_src, "update", DeclKind::TypeAnno)
        .unwrap_or_else(|| "update : Msg -> Model -> ( Model, Cmd Msg )".to_string());
    let model_ty = model_type_name(&file, &src).unwrap_or_else(|| "Model".to_string());

    // `App.withRpcError` presence — the synthesised `spaRpcError_` binding lives
    // in the ENTRY, so resolve the flag here (once) and thread it into both the
    // entry `update` regeneration and any sibling one (the lookup stays against
    // the entry even when `update` is regenerated in a sibling module).
    let has_rpc_error = file
        .decls()
        .any(|d| decl_name(&d).as_deref() == Some("spaRpcError_"));
    // SPA-4: a guard that reaches a server effect (an env read, a DB lookup)
    // cannot run in the wasm client. The backend still enforces it on every
    // server branch; client-local branches then run unguarded, so say so.
    if tainted_names.iter().any(|t| t == "spaGuard_") {
        warnings.push(
            "`App.withGuard`'s guard reaches a server effect, so it cannot run in the wasm client. The backend enforces it on every server branch; client-local Msgs are NOT guarded. Keep the guard pure (read only the model) to guard every Msg like Sky.Live.".into(),
        );
    }

    // ---- literal SSR route patterns, across EVERY project module (§4.1) ----
    // The per-route SSR registration needs each route's literal URL pattern so
    // the backend can mount `GET <pat>` (a more-specific mux entry than
    // `Server.static "/"`, so asset GETs still fall through to the file server).
    // The route table is often FACTORED INTO A SIBLING module and referenced as
    // `App.withRoutes Routes.routes` — the synthesised `spaRoutes_` binding is
    // then `List.concatMap App.spaRoute (Routes.routes)`, which carries no
    // literal of its own. Scanning only that binding text (the old behaviour)
    // therefore found nothing and left every non-root route falling to
    // `Server.static` → 404 (the sky-lang.org `/blog` gap). Scan the SOURCE of
    // every project module (entry + siblings) so a `Routes.sky` full of
    // `App.route "/blog" …` literals is seen. Deduped, source order; the bare
    // root `/` is dropped (the caller mounts it as the exact-root `GET /{$}`).
    let mut ssr_route_patterns: Vec<String> = Vec::new();
    for m in &check_ids {
        let msrc = db.module_parse(*m).syntax().text().to_string();
        for pat in spa_ssr_route_patterns(&msrc) {
            if !ssr_route_patterns.contains(&pat) {
                ssr_route_patterns.push(pat);
            }
        }
    }

    // ---- FINDING A: dedupe page SSR mounts against `App.api` GET endpoints ----
    // A path that is BOTH an `App.route` PAGE route (mounted below as
    // `GET <path>` by the per-route SSR block) AND an `App.api "GET <path>"`
    // server endpoint (mounted via `App.apiServerRoute spaApiRoutes_`) would
    // register `GET <path>` on the Go 1.22 mux TWICE — `http.ServeMux` PANICS at
    // boot on the duplicate pattern (rt_server.go), crash-looping the backend.
    // The Live build tolerates this: its single `/` dispatcher resolves
    // api-before-page inside ONE handler, so it never makes a second
    // registration; the split, which mounts each route as its own mux entry, does.
    // PRECEDENCE — the API handler WINS: an explicit `App.api "GET <path>"` is a
    // deliberate server endpoint (the sky-lang.org `/admin/login` OAuth entry),
    // so the auto-derived SSR page mount for the SAME method+path is suppressed
    // and the request reaches the api handler. Dedupe on METHOD+PATH, not path:
    // the SSR mounts are all `GET`, so only a GET api endpoint on a page path
    // collides — an `App.api "POST <path>"` sharing a page path is a DISTINCT mux
    // pattern and is left to mount. Scanned across every project module (the api
    // table is often a sibling / entry `apiRoutes`), same as the page patterns.
    let mut api_get_paths: HashSet<String> = HashSet::new();
    for m in &check_ids {
        let msrc = db.module_parse(*m).syntax().text().to_string();
        for p in spa_api_get_paths(&msrc) {
            api_get_paths.insert(p);
        }
    }
    ssr_route_patterns.retain(|p| !api_get_paths.contains(p));

    // ---- resolve `init`'s DECLARING module for the GET-safe SSR scan (§4.2) ----
    // `init` may be factored into a SIBLING module (the sky-lang.org shape — its
    // `init` lives in `Model.sky`, not the entry). Resolve the config's `init`
    // field to its declaring module via the import graph and read THAT module's
    // `init` source for the curated GET-safe read decision. Scanning only the
    // entry (the old `app_init_src(file, src)`) missed a sibling `init`, so the
    // SSR settle was skipped and the first paint shipped an empty `#sky-model`.
    // (`init_def`, `init_mod`, `init_in_entry` and `init_src` are resolved
    // above, where `init`'s server command is planned.)

    // ---- GAP-2: the frontend init-command strip is init-MODULE-aware ----
    // The client keeps `init` but must NOT run its command when that command is a
    // curated GET-safe read reaching a server-tainted binding the frontend drops
    // (a `db` CAF): the server settles the read + embeds `#sky-model`, and the
    // client boots from that blob. This decision was previously computed from the
    // ENTRY source only (`gen_frontend`), so a sibling-module `init` (the
    // sky-lang.org shape — `init` in `Boot`/`Model`, not the entry) was copied
    // VERBATIM into the wasm frontend with its `Cmd.perform (Db.query db …)`,
    // leaving `Undefined name: db` + the server-only `Db.query` kernel. Compute
    // it here from the RESOLVED init module so a sibling init is stripped in its
    // own module copy (below), exactly as an entry init is stripped in
    // `gen_frontend`.
    // (`strip_init_cmd` is decided above, beside the `init` RPC plan.)
    let init_tainted = sorted_scope(init_mod);
    // `init`'s PURE model — the client SSR model decoder is derived from it
    // (`Codec.fromJson (Codec.auto <model>)`). The blank is the model `init ()`
    // returns ([`init_pure_model_expr`]), so every name the model uses is read
    // in `init`'s own scope, for an entry or a sibling init alike.
    //
    // SPA-8: the SAME pure model expr also derives the client PERSISTENCE codec
    // (`Codec.auto <model>`), so it is computed for EVERY app — not only one
    // whose init is a GET-safe server read — and a reload restores the client
    // scratch state on every web:app build, as Sky.Live keeps its session. It is
    // dropped only when the expr itself names a server-tainted binding (it could
    // not compile in the client tree).
    let init_pure_model: Option<String> = {
        let iparse = db.module_parse(init_mod);
        let isrc = iparse.syntax().text().to_string();
        iparse
            .tree()
            .decls()
            .find(|d| decl_name(d).as_deref() == Some("init") && is_value_decl(d))
            .filter(|d| {
                // Only a REAL reference to a server-tainted binding stops the
                // decoder: a record FIELD LABEL with the same name (`{ m |
                // products = [] }` beside a tainted `products` binding) is not
                // one. A textual word match here dropped the decoder, and with it
                // the SSR seed boot and persistence, for such an app.
                !init_model_refs(d)
                    .iter()
                    .any(|r| init_tainted.iter().any(|t| t == r))
            })
            .and_then(|d| init_pure_model_expr(&isrc, &d))
    };

    // ---- write the three trees ----
    let mut shared_src = gen_shared(
        &wires,
        &shared_imports,
        &copied_decls,
        &auto_codec_defs,
        &copied_exposing,
        &session_projection,
        wire_decl_orders(&shapes),
        &[],
    );
    // Name each project and dependency type through its `SpaTy_` alias (and
    // import it), or bare when `Shared` declares it.
    shared_src = finish_type_refs(&shared_src, None);
    if returned_scrolls {
        // Includes init-only String RPCs: their INNER envelope changed even if
        // there are no ordinary response fields. Existing409/reload gate binds it.
        shared_src.push_str(RETURNED_SCROLL_PROTOCOL_MARKER);
    }
    // The backend's copy of `Shared` also declares the type of each signed
    // field (`SpaFieldTy_<f>_`, read only by the backend's typed root
    // functions), so the client leg checks none of them.
    let mut backend_shared_src = if signed_field_tys.is_empty() {
        None
    } else {
        let mut b = finish_type_refs(
            &gen_shared(
                &wires,
                &shared_imports,
                &copied_decls,
                &auto_codec_defs,
                &copied_exposing,
                &session_projection,
                wire_decl_orders(&shapes),
                &signed_field_tys,
            ),
            None,
        );
        if returned_scrolls {
            b.push_str(RETURNED_SCROLL_PROTOCOL_MARKER);
        }
        Some(b)
    };
    let push_mode = report.subscribes_topics || report.publishes;
    let broker_url = broker_url.map(str::trim).filter(|s| !s.is_empty());
    if push_mode {
        match broker_url {
            Some(url) => notes.push(format!(
                "server->client PUSH enabled: mounted `GET /_sky/sub` (SSE) + a shared broker; RPC handlers fan their returned Cmd.publish through it. Cross-replica broker BAKED via --broker ({url}); SKY_LIVE_BROKER_URL still overrides it."
            )),
            None => notes.push(
                "server->client PUSH enabled: mounted `GET /_sky/sub` (SSE) + a shared broker; RPC handlers fan their returned Cmd.publish through it. In-process broker (single replica); pass --broker <url> (or set SKY_LIVE_BROKER_URL) for cross-replica fan-out.".into(),
            ),
        }
    } else if broker_url.is_some() {
        notes.push(
            "note: --broker <url> was given but the app has no Cmd.publish / Sub.subscribeTopic, so no push broker is generated; the flag is ignored.".into(),
        );
    }
    // The generated wire names + a per-consumer `import Shared exposing (…)`
    // clause. The clause keeps a copied structural type single-sourced in each
    // consumer: the entry / a subset re-read their own stripped copies from
    // `Shared`, but never re-import a name they still get from a surviving
    // `exposing (..)` origin (which would be an ambiguous double-import — the
    // failure mode of the co-located Msg shape). The ENTRY strips its own copied
    // decls, so `strips_self = true`.
    let mut generated = generated_wire_names(&server);
    if let Some(fc) = &follow_ctx {
        for (c, _) in &fc.ctors {
            generated.push(format!("SpaFollow{c}Req"));
            generated.push(format!("spaFollow{c}ReqCodec"));
            generated.push(format!("SpaFollow{c}Resp"));
            generated.push(format!("spaFollow{c}RespCodec"));
        }
    }
    let entry_name = db.module_name(entry).to_string();
    let entry_shared_expose = shared_expose_clause(
        &src,
        &entry_name,
        &copied_name_source,
        &generated,
        &moved_unions,
        true,
    );
    // STATELESS SIGNED SESSION: the BACKEND additionally imports the per-field
    // `spaSessionCodec<Field>_` bindings `Shared` exports (the frontend never
    // signs / verifies, so its clause is left unchanged — no unused import). When
    // the entry clause is the `exposing (..)` catch-all the exported codecs are
    // already in scope, so no injection is needed.
    let backend_shared_expose = if (session_projection.is_empty() && signed_field_tys.is_empty())
        || entry_shared_expose.contains("exposing (..)")
    {
        entry_shared_expose.clone()
    } else {
        let extra: Vec<String> = session_projection
            .iter()
            .map(|p| session_codec_name(&p.name))
            .chain(
                signed_field_tys
                    .iter()
                    .map(|(f, _)| signed_field_ty_alias(f)),
            )
            .collect();
        let trimmed = entry_shared_expose.trim_end();
        let base = trimmed.strip_suffix(')').unwrap_or(trimmed);
        format!("{base}, {})", extra.join(", "))
    };
    // Server-internal effect chaining: the Msgs to DROP from the frontend and the
    // server branches whose RPC handler settles a `Cmd.perform` chain server-side.
    let server_internal: HashSet<String> = report.server_internal.iter().cloned().collect();
    let chaining_set: HashSet<String> = report.chaining_branches.iter().cloned().collect();
    // A server-internal Msg's arm is DROPPED from the client, so it is no longer
    // a client-local branch — drop it from the reported client set.
    client_names.retain(|n| !server_internal.contains(n));
    for w in &report.server_chain_warnings {
        warnings.push(w.clone());
    }
    if !report.chaining_branches.is_empty() {
        notes.push(format!(
            "server-internal effect chaining: branch(es) [{}] settle a Cmd.perform chain server-side; Msg(s) [{}] are server-internal (no /_rpc route, no Applied variant, no client arm).",
            report.chaining_branches.join(", "),
            report.server_internal.join(", "),
        ));
    }
    if !client_result_map.is_empty() {
        let pairs: Vec<String> = report
            .client_result
            .iter()
            .filter(|(root, _)| client_result_map.contains_key(root))
            .map(|(root, rm)| format!("{root} -> {rm}"))
            .collect();
        notes.push(format!(
            "client-result perform (pattern-2): branch(es) [{}] run a server task in their RPC and return its RESULT; the frontend dispatches the result Msg client-side (the result Msg stays a client arm, no /_rpc route, no Req).",
            pairs.join(", "),
        ));
    }
    let model_field_names: Vec<String> =
        report.model_fields.iter().map(|f| f.name.clone()).collect();
    // The static mount: the caller's override (the synth entry dropped the
    // declaration), else read from this entry + its `sky.toml`.
    let static_mount = static_mount_override.or_else(|| app_static_mount(&src, project_dir));
    // SPA-3: the follow-up context seen from one module (its Msg qualifier, its
    // Std.Native alias) + the tainted names a client residual may not use.
    let no_tainted: HashSet<String> = HashSet::new();
    let fc_q = |fc: &FollowCtx, m: ModuleId| -> &'static str { fc.q(m) };
    let follow_here = |m: ModuleId| -> Option<FollowHere<'_>> {
        follow_ctx.as_ref().map(|fc| FollowHere {
            ctx: fc,
            q: fc.q(m),
            native_alias: fc.native_alias.get(&m).map(|s| s.as_str()),
            tainted: scope_tainted.get(&m).unwrap_or(&no_tainted),
        })
    };
    let settle_plan = build_settle_plan(&db, &check_ids, entry, &report, &model_field_names);
    let wire_hash = wire_schema_hash(&shared_src, &server);
    // v0.33.0: the server branches a `Ui.onFile` / `Ui.onImage` fills, so
    // their `/_rpc` routes take the upload limit (see [`rpc_route_line`]).
    let upload_msgs = {
        let texts: Vec<String> = check_ids
            .iter()
            .map(|m| db.module_parse(*m).syntax().text().to_string())
            .collect();
        let names: HashSet<&str> = server.iter().map(|(n, _)| n.as_str()).collect();
        upload_msg_ctors(&texts, &names)
    };
    let mut backend_src = gen_backend(
        &file,
        &src,
        &imports,
        &server,
        &report.model_fields,
        &CopiedNames {
            names: &copied_names,
            source: &copied_name_source,
        },
        db.module_name(entry),
        &backend_shared_expose,
        push_mode,
        broker_url,
        &ssr_route_patterns,
        &init_src,
        &chaining_set,
        &client_result_map,
        static_mount.as_ref(),
        &session_projection,
        &mut warnings,
        follow_ctx.as_ref().map(|fc| (fc, fc_q(fc, entry))),
        &settle_plan,
        &device_only,
        ssr_model_anno(&file, &src).as_deref(),
        &wire_hash,
        returned_scrolls,
        &upload_msgs,
        &db,
        report.session_state.is_some(),
        &forge_arm_families(&report),
        &signed_plan,
        &signed_field_tys,
    )?;
    // P2 client persistence: the SESSION projection field NAMES threaded into the
    // frontend so the client keeps them from the server-verified SSR seed on
    // restore (never from localStorage). Empty → the whole stored model restores.
    let session_field_names: Vec<String> =
        session_projection.iter().map(|p| p.name.clone()).collect();
    // R2 (replaces K5): on a full load the seed wins only for the fields the
    // server settled for the page. The `withRequest` hook runs on EVERY SSR
    // request, so its fields are a constant list (`Spa.withPersistSeedFields`);
    // the init / onNavigate fields travel per page (`data-sky-seed-fields`).
    // v0.33.0 P1: a signed value always takes the seed on a full load: the
    // page's tags are for the seed's values, and a value restored from
    // storage carries no tag (§30).
    let mut seed_field_names = settle_plan
        .request_fields
        .iter()
        .filter(|f| !session_field_names.contains(f))
        .cloned()
        .collect::<Vec<_>>();
    for f in signed_plan.fields.keys() {
        if !session_field_names.contains(f) && !seed_field_names.contains(f) {
            seed_field_names.push(f.clone());
        }
    }
    // v0.27.9: which server arms run ASYNC from a planned client body (their
    // own model write runs in the client), and a build note for every arm that
    // holds later Msgs while its request runs.
    {
        let guard_reads_identity = match spa_partition::guard_readset(&db, entry) {
            spa_partition::GuardReads::NoGuard => false,
            spa_partition::GuardReads::Whole => true,
            spa_partition::GuardReads::Fields(fields) => {
                fields.iter().any(|f| session_field_names.contains(f))
            }
        };
        let mut copy_modules: HashSet<String> = subset_mods
            .iter()
            .map(|m| db.module_name(*m).to_string())
            .collect();
        copy_modules.insert(entry_name.clone());
        copy_modules.insert(db.module_name(update_module).to_string());
        let upd_module_name = db.module_name(update_module).to_string();
        let plan_notes = arm_routes.finalize_plans(
            &report.branches,
            &routes,
            &report.chaining_branches,
            &PlanInputs {
                db: &db,
                upd_file: &upd_file,
                upd_src: &upd_src,
                upd_module: &upd_module_name,
                copy_modules: &copy_modules,
                identity: &session_field_names,
                guard_reads_identity,
                policy,
            },
        );
        notes.extend(plan_notes);
    }
    // v0.29.0: which input Msgs may run while a given hold RPC is in flight.
    let hold_free = spa_partition::hold_free_table(
        &report,
        &spa_partition::guard_readset(&db, entry),
        has_rpc_error,
    );
    let mut frontend_src = gen_frontend(
        &file,
        &src,
        &imports,
        &server,
        &client_names,
        &tainted_names,
        &CopiedNames {
            names: &copied_names,
            source: &copied_name_source,
        },
        db.module_name(entry),
        &entry_shared_expose,
        &msg_param,
        &model_param,
        &update_anno,
        &model_ty,
        &no_frontend_names,
        strip_init_cmd,
        init_in_entry,
        init_pure_model.as_deref(),
        update_in_entry && !pure_whole_update,
        has_rpc_error,
        &server_internal,
        &model_field_names,
        &client_result_map,
        &session_field_names,
        &seed_field_names,
        follow_here(entry),
        pure_whole_update && update_in_entry,
        &device_only,
        &arm_routes,
        &hold_free,
    )?;

    // Enforce the client-builder invariant: every synthesised `spa*_` wrapper the
    // client `Spa.config` / builder chain references MUST be defined in the
    // frontend. A server-tainted OPTIONAL step (`|> Spa.withHead spaHead_`) is
    // dropped from the client chain; a server-tainted MANDATORY `view = spaView_`
    // fails with a clear diagnostic instead of a dangling `E1001`.
    let entry_taint_reason: HashMap<String, String> = report
        .tainted
        .iter()
        .filter(|t| t.module == entry_name)
        .map(|t| (t.name.clone(), t.reason.clone()))
        .collect();
    frontend_src =
        enforce_client_builder_invariant(&frontend_src, &entry_taint_reason, &mut notes)?;

    // The names `Shared` owns that a generated module may still name through
    // their home module: each moved union, and each copied value (a user
    // codec) of a module other than the entry.
    let entry_name = db.module_name(entry).to_string();
    let mut shared_owned: Vec<SharedOwned> = Vec::new();
    for (u, words) in &moved_unions {
        if let Some(home) = moved_union_home.get(u) {
            shared_owned.push(SharedOwned {
                home: home.clone(),
                expose: format!("{u}(..)"),
                words: words.clone(),
                shared_name: None,
            });
        }
    }
    for (m, values) in &copied_values_by_mod {
        let home = db.module_name(*m).to_string();
        if home == entry_name {
            continue;
        }
        for v in values {
            if v.starts_with(|c: char| c.is_ascii_lowercase()) {
                let shared_name = shared_value_names.get(&(*m, v.clone())).cloned();
                shared_owned.push(SharedOwned {
                    home: home.clone(),
                    // A value with a name of its own origin is never exposed
                    // by its plain name: no import is stripped for it.
                    expose: shared_name.clone().unwrap_or_else(|| v.clone()),
                    words: vec![v.clone()],
                    shared_name,
                });
            }
        }
    }
    let mut files: Vec<String> = Vec::new();
    // The frontend entry: the file the whole hold-free table goes into.
    let frontend_entry = format!("frontend/src/{}", module_relpath(&entry_name));
    let write = |rel: &str, content: &str, files: &mut Vec<String>| -> Result<(), String> {
        // Every Sky file the split writes imports exactly the reserved aliases
        // its code uses ([`RESERVED_ALIASES`]); a verbatim copy uses none.
        let reserved;
        let expanded;
        let content = if rel.ends_with(".sky") {
            // The module the file declares (`backend/src/Geo/Shape.sky` is
            // `Geo.Shape`): a `SpaTy_` reference to its own types is bare.
            let own = rel
                .rsplit_once("src/")
                .map(|(_, m)| m)
                .unwrap_or(rel)
                .trim_end_matches(".sky")
                .replace('/', ".");
            // Each step's input is dropped once the next exists, so a large
            // generated module is held at most twice here (#350 C7).
            let finished = finish_type_refs(content, Some(&own));
            let finished =
                retarget_shared_owned(&finished, &own, &shared_owned, rel.starts_with("frontend/"));
            reserved = ensure_reserved_imports(&finished);
            drop(finished);
            generated_source_parses(rel, &reserved)?;
            // The whole hold-free table, now that the module has been
            // rewritten and checked with its first pair (#350 C7).
            let full = if rel == frontend_entry && !hold_free.is_empty() {
                expand_hold_free(&reserved, &hold_free).map_err(|()| {
                    format!(
                        "sky.spa: internal error: the generated `{rel}` holds its \
                         `Spa.withHoldFree` step twice. Please report this."
                    )
                })?
            } else {
                None
            };
            match full {
                Some(full) => {
                    expanded = full;
                    expanded.as_str()
                }
                None => reserved.as_str(),
            }
        } else {
            content
        };
        // Never replace a file this split already wrote: two sources for one
        // path (a project module with the name of a generated one) would
        // otherwise build whichever was written last, silently.
        if files.iter().any(|f| f == rel) {
            return Err(format!(
                "cannot auto-split: two sources would both write `{rel}` (the split generates \
                 it, and a project module has the same name). This is a defect in the split \
                 generator; please report it."
            ));
        }
        let full = out_dir.join(rel);
        if let Some(p) = full.parent() {
            std::fs::create_dir_all(p).map_err(|e| format!("mkdir {}: {e}", p.display()))?;
        }
        std::fs::write(&full, content).map_err(|e| format!("write {}: {e}", full.display()))?;
        files.push(rel.to_string());
        Ok(())
    };

    // The generated modules are rewritten in place below: each step drops the
    // text before it, so a large module is not held once per step (#350 C7).
    shared_src =
        drop_dangling_sibling_imports(&shared_src, &no_frontend_names, Some(&exposed_names));
    write("shared/Shared.sky", &shared_src, &mut files)?;
    match backend_shared_src.take() {
        Some(b) => {
            let b = drop_dangling_sibling_imports(&b, &no_frontend_names, Some(&exposed_names));
            write("backend/src/Shared.sky", &b, &mut files)?;
        }
        None => write("backend/src/Shared.sky", &shared_src, &mut files)?,
    }
    write("frontend/src/Shared.sky", &shared_src, &mut files)?;
    // The generated entry keeps the app entry's module name and path
    // (`src/Main.sky`, or `src/Other.sky` for `module Other`), so a project
    // module named `Main` is an ordinary sibling, never replaced.
    let entry_rel = format!("src/{}", module_relpath(&entry_name));
    backend_src = rename_generated_entry(&backend_src, &entry_name);
    write(&format!("backend/{entry_rel}"), &backend_src, &mut files)?;
    drop(backend_src);
    // `init`'s server command: the client `init` sends the RPC instead.
    frontend_src = match &init_plan {
        Some(p) if init_in_entry => apply_init_rpc(&frontend_src, p, &no_frontend_names, None)?,
        _ => frontend_src,
    };
    frontend_src = strip_tainted_from_imports(&frontend_src, &tainted_by_module);
    frontend_src = with_helper_copies(
        &frontend_src,
        arm_routes.helper_copies.get(&entry_name),
        false,
    )?;
    // The server-only imports `gen_frontend` kept go unless the client source
    // still uses a name they bind.
    frontend_src =
        drop_dangling_sibling_imports(&frontend_src, &no_frontend_names, Some(&exposed_names));
    frontend_src = rename_generated_entry(&frontend_src, &entry_name);
    write(&format!("frontend/{entry_rel}"), &frontend_src, &mut files)?;
    drop(frontend_src);
    // The generated projects must be able to REBUILD any third-party imports the
    // app uses: carry the `[dependencies]` (Sky packages) + `["go.dependencies"]`
    // (Go FFI) sections into each manifest, and copy the fetched `.skydeps/` /
    // `sky-ffi/` trees alongside (below). Without this, an app that imports an
    // external Sky library analyses fine but the generated frontend/backend can't
    // resolve the import.
    let dep_sections = emit_dep_sections(project_dir);
    // The backend records sign-outs in the app's session store
    // (runtime-go/rt/spa_session_revocation.go), so it carries the project's
    // `[live] store` / `storePath` (the frontend has no server state).
    let live_store = emit_live_store_section(project_dir);
    // The backend runs the app's effects, so it carries the runtime tables the
    // build bakes into the binary (`[database]` above all: without it a
    // database-backed app's backend answered every read with "no path given").
    let runtime_sections = emit_backend_runtime_sections(project_dir);
    // `[i18n]` goes into BOTH halves: the server renders the first paint and
    // the wasm client re-renders it, so both embed the same catalogue and the
    // same CLDR data (the catalogue folder made absolute, i18n.rs).
    let i18n_section = crate::i18n::spa_section(project_dir);
    write(
        "backend/sky.toml",
        &format!(
            "{}{dep_sections}{live_store}{runtime_sections}{i18n_section}",
            sky_toml(&format!("{proj_name}-backend"), "backend", &entry_rel)
        ),
        &mut files,
    )?;
    // v0.33.0 P2: the per-route tag table, which the static index carries as
    // `<meta name="sky-tag-routes">` (spa_signed::tag_routes).
    let tag_routes = {
        let t = crate::spa_signed::tag_routes(
            &signed_plan,
            &server,
            &report
                .model_fields
                .iter()
                .map(|f| f.name.clone())
                .collect::<Vec<_>>(),
        );
        if t.is_empty() {
            String::new()
        } else {
            format!("tagRoutes = \"{t}\"\n")
        }
    };
    write(
        "frontend/sky.toml",
        &format!(
            "{}wire = \"{wire_hash}\"\n{tag_routes}{dep_sections}{i18n_section}",
            sky_toml(&format!("{proj_name}-frontend"), "frontend", &entry_rel)
        ),
        &mut files,
    )?;

    // (The GAP-A cycle guard that used to refuse here — "Move `Msg` into its own
    // module" — is DELETED. The co-located `Msg` + wire-types shape now resolves
    // by MOVING the wire declarations into `Shared` (copy_mods, above) so `Shared`
    // never imports the Msg module: there is no cycle left to guard. The one
    // genuinely-unavoidable residual — a NOMINAL union the Msg module must keep
    // for its `exposing (..)` consumers yet `Shared` must own — is refused at the
    // copy site, where the union is identified precisely.)

    // ---- copy the sibling project modules (§17) ----
    // PURE modules go into BOTH trees verbatim (with the `Applied<Msg>` inject /
    // init-strip for the entry-adjacent shapes). A TAINTED module always copies
    // its FULL body to the backend; whether it also emits a frontend copy is the
    // per-binding decision above:
    //   * subset_mods — a client SUBSET of its non-tainted defs (GAP-2), with the
    //     partitioned `update` regenerated (GAP-1) / the `Applied<Msg>` variants
    //     injected (GAP-A) when it declares them.
    //   * no_frontend_mods — backend only, never emitted into the wasm frontend.
    let subset_set: HashSet<ModuleId> = subset_mods.iter().copied().collect();
    let server_ctors: Vec<&str> = server.iter().map(|(n, _)| n.as_str()).collect();
    for m in &pure_sibling_mods {
        let rel = module_relpath(&db.module_name(*m).to_string());
        let mparse = db.module_parse(*m);
        let text = mparse.syntax().text().to_string();
        // The BACKEND copy is verbatim EXCEPT for `Shared`'s ownership of a moved
        // union: strip the union's declaration (the Msg module declares it; only
        // `Shared` keeps a copy) and import `Name(..)` from `Shared` wherever the
        // module references it (the native server reads the same single type).
        let backend_text = own_moved_nominals_verbatim(&mparse.tree(), &text, &moved_unions);
        write(&format!("backend/src/{rel}"), &backend_text, &mut files)?;
        let frontend_text = if Some(*m) == msg_module {
            // The pure Msg module KEEPS its copied STRUCTURAL wire decls (its
            // `exposing (..)` consumers read them from here), so `strips_self =
            // false`; but a moved UNION is stripped by the inject helper and
            // imported `Name(..)` from `Shared` (its single definition).
            let ms_name = db.module_name(*m).to_string();
            let ms_expose = shared_expose_clause(
                &text,
                &ms_name,
                &copied_name_source,
                &generated,
                &moved_unions,
                false,
            );
            inject_applied_variants_into_module(
                &mparse.tree(),
                &text,
                &server,
                &ms_expose,
                &moved_unions,
                &server_internal,
                &msg_marks,
            )
        } else if strip_init_cmd && !init_in_entry && *m == init_mod {
            // GAP-2: the sibling that declares `init` reads through a
            // backend-only `db` CAF. Copied verbatim it would leave
            // `Undefined name: db` + the server-only `Db.query` kernel in the
            // wasm frontend. Strip its command to `Cmd.none` (the server
            // settles the read + embeds `#sky-model`) and drop the now-dangling
            // server-only / backend-only imports — the same treatment an ENTRY
            // `init` already gets in `gen_frontend`. (This module never declares
            // the moved union — the Msg module does — so the moved-union pass
            // below only needs to inject its `Shared` import.)
            let stripped_init = frontend_sibling_with_stripped_init(
                &text,
                &mparse.tree(),
                &no_frontend_names,
                &exposed_names,
            )
            .unwrap_or_else(|| text.clone());
            own_moved_nominals_verbatim(&mparse.tree(), &stripped_init, &moved_unions)
        } else {
            own_moved_nominals_verbatim(&mparse.tree(), &text, &moved_unions)
        };
        let frontend_text = match &init_plan {
            Some(p) if *m == init_mod => {
                apply_init_rpc(&frontend_text, p, &no_frontend_names, Some(&exposed_names))?
            }
            _ => frontend_text,
        };
        let frontend_text = strip_tainted_from_imports(&frontend_text, &tainted_by_module);
        write(&format!("frontend/src/{rel}"), &frontend_text, &mut files)?;
    }
    for m in &tainted_mods {
        let rel = module_relpath(&db.module_name(*m).to_string());
        let mparse = db.module_parse(*m);
        let text = mparse.syntax().text().to_string();
        // The backend always carries the FULL tainted module (it runs the effect).
        // A moved union it declares is stripped (owned by `Shared`) and any moved
        // union it references is imported `Name(..)` from `Shared` — the native
        // server sees the same single definition the RPC fold does.
        let backend_text = own_moved_nominals_verbatim(&mparse.tree(), &text, &moved_unions);
        write(&format!("backend/src/{rel}"), &backend_text, &mut files)?;
        // The frontend gets a client subset only when this module was routed for
        // per-binding emission (GAP-1 / GAP-2); otherwise it stays backend-only.
        if subset_set.contains(m) {
            let mname = db.module_name(*m).to_string();
            let empty = HashSet::new();
            let tainted_here = tainted_by_module.get(&mname).unwrap_or(&empty);
            let regen_here = *m == update_module && !update_in_entry && !pure_whole_update;
            let inject_here = Some(*m) == msg_module;
            // A tainted subset STRIPS its own copied decls, so it re-reads them
            // from `Shared` (`strips_self = true`); a copied name it still gets
            // from another module's surviving `exposing (..)` is excluded.
            let sub_expose = shared_expose_clause(
                &text,
                &mname,
                &copied_name_source,
                &generated,
                &moved_unions,
                true,
            );
            let mut copied_here = CopiedNames {
                names: &copied_names,
                source: &copied_name_source,
            }
            .from_module(&mname);
            // #352: a value `Shared` names after this module is stripped and
            // forwarded to that name.
            let forward_to: HashMap<String, String> = shared_value_names
                .iter()
                .filter(|((om, _), _)| om == m)
                .map(|((_, v), s)| (v.clone(), s.clone()))
                .collect();
            copied_here.extend(forward_to.keys().cloned());
            let subset = render_module_client_subset(
                &mparse.tree(),
                &text,
                tainted_here,
                &copied_here,
                &forward_to,
                &server,
                &server_ctors,
                regen_here,
                inject_here,
                &sub_expose,
                &moved_unions,
                &msg_param,
                &model_param,
                &update_anno,
                &no_frontend_names,
                has_rpc_error,
                &server_internal,
                &model_field_names,
                &client_result_map,
                follow_here(*m),
                &arm_routes,
                &msg_marks,
            )?;
            // Bug #4b: a regenerated SIBLING `update` references `spaRpcError_`,
            // which the synthesis placed in the ENTRY. The sibling cannot import
            // the entry (cycle), so copy the handler decls into this module.
            let subset = if regen_here && has_rpc_error {
                match extract_rpc_error_decls(&file, &src) {
                    Some(decls) => format!("{subset}{decls}"),
                    None => subset,
                }
            } else {
                subset
            };
            let subset = match &init_plan {
                Some(p) if *m == init_mod => apply_init_rpc(&subset, p, &no_frontend_names, None)?,
                _ => subset,
            };
            let subset = strip_tainted_from_imports(&subset, &tainted_by_module);
            let subset = with_helper_copies(&subset, arm_routes.helper_copies.get(&mname), true)?;
            // The server-only imports go unless the finished copy (its helper
            // copies included) still uses a name they bind.
            let subset =
                drop_dangling_sibling_imports(&subset, &no_frontend_names, Some(&exposed_names));
            write(&format!("frontend/src/{rel}"), &subset, &mut files)?;
        }
    }

    // ---- propagate shipped assets (Bundle.withAsset / withAssetDir) ----
    // The `bundle` binding already copies into frontend/src/Main.sky verbatim, so
    // `sky build --target` (run on frontend/) reads the SAME declarations; copy
    // the declared asset files/dirs alongside it so it can stage them into dist/.
    propagate_bundle_assets(&src, project_dir, &out_dir.join("frontend"))?;

    // ---- FINDING C: propagate the app's DECLARED static-file dir into dist/ ----
    // A `Std.App` web app can serve a static-file directory (WebConfig `static` /
    // `Live.withStatic`, mounted at `staticUrl`, default `/static`; or sky.toml
    // `[live] static`). The Live runtime mounts it; the split has NO Live mount —
    // the generated backend only serves the frontend `dist/`. So the declared
    // static dir must be copied into `dist/<mount-prefix>/`, or every asset the
    // Live build served 404s under `--target web:app`. (Assets the compiler
    // cannot SEE — e.g. a reverse-proxy / Caddy static route configured only at
    // deploy time, as with sky-lang.org's `/brand/…` — are out of reach here by
    // construction: declare them to the app, or keep serving them at the proxy.)
    propagate_static_dir(&src, project_dir, &out_dir.join("frontend"))?;

    // ---- propagate external dependencies (Sky `.skydeps/`, Go `sky-ffi/`) ----
    // so `sky build --target` run on the generated frontend/backend can resolve
    // the same third-party imports the app declared.
    propagate_deps(project_dir, &out_dir.join("frontend"))?;
    propagate_deps(project_dir, &out_dir.join("backend"))?;

    if let Some(p) = &init_plan {
        let follows = match &p.ctors {
            Some(cs) if !cs.is_empty() => {
                format!(" and dispatches the follow-up Msg(s) [{}]", cs.join(", "))
            }
            _ => String::new(),
        };
        notes.push(format!(
            "init's command reaches server-only bindings: the client init sends one RPC (POST /_rpc/{INIT_RPC}), the backend runs init's command{follows}."
        ));
    }

    // The generated trees must not import in a cycle through `Shared`: the
    // copy set above is chosen so that none does, and this check turns any
    // shape it missed into a refusal that names the path, never a raw
    // `[E1010]` from a generated file.
    check_shared_acyclic(out_dir, &files)?;

    // What needs the backend at run time (`App.withBundledClient` refuses
    // each one): a server arm, init's server command, server push, a signed
    // session field, and the synthesised server-only bindings (App.api routes,
    // the console gate, main's boot setup).
    let mut server_needs: Vec<String> = Vec::new();
    for (n, _) in &server {
        if n == INIT_RPC {
            server_needs.push(
                "`init`'s command (it reaches a server-only binding, so the client sends it to the server)".into(),
            );
        } else {
            server_needs.push(format!("the `update` arm `{n}` (it runs on the server)"));
        }
    }
    if push_mode {
        server_needs.push(
            "server push (`Cmd.publish` / `Sub.subscribeTopic` stream over `GET /_sky/sub`)".into(),
        );
    }
    for p in &session_projection {
        server_needs.push(format!(
            "the session field `{}` (the server signs it)",
            p.name
        ));
    }
    if session_projection.is_empty() && !signed_plan.fields.is_empty() {
        let mut names: Vec<&String> = signed_plan.fields.keys().collect();
        names.sort();
        server_needs.push(format!(
            "the server-signed model field(s) {}",
            names
                .iter()
                .map(|n| format!("`{n}`"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    let top_level = |name: &str| {
        src.lines().any(|l| {
            l.strip_prefix(name)
                .is_some_and(|r| r.starts_with(" =") || r.starts_with(" :") || r == " ")
        })
    };
    if top_level("spaApiRoutes_") {
        server_needs.push("the `App.api` routes (the backend serves them)".into());
    }
    if top_level("spaConsoleAuth_") {
        server_needs.push("`App.withConsoleAuth` (the backend mounts the Sky Console)".into());
    }
    if top_level("spaBootSetup_") {
        server_needs
            .push("the boot setup in `main` (the backend runs it before it listens)".into());
    }

    Ok((
        SpaSplitReport {
            out_dir: out_dir.to_string_lossy().to_string(),
            files,
            server_branches: server
                .iter()
                .filter(|(n, _)| n != INIT_RPC)
                .map(|(n, _)| n.clone())
                .collect(),
            client_branches: client_names,
            excluded: excluded_names,
            notes,
            warnings,
            server_needs,
        },
        arm_routes.plan_heads.clone(),
        arm_routes.plan_candidates.clone(),
    ))
}

/// Refuse a generated tree whose modules import in a cycle through `Shared`
/// (see [`generate_inner`]), naming the path.
fn check_shared_acyclic(out_dir: &Path, files: &[String]) -> Result<(), String> {
    for leg in ["frontend/src/", "backend/src/"] {
        let mut graph: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for rel in files
            .iter()
            .filter(|f| f.starts_with(leg) && f.ends_with(".sky"))
        {
            let module = rel[leg.len()..].trim_end_matches(".sky").replace('/', ".");
            let text = std::fs::read_to_string(out_dir.join(rel)).unwrap_or_default();
            let deps = text
                .lines()
                .filter_map(|l| l.strip_prefix("import "))
                .filter_map(|r| r.split_whitespace().next())
                .map(str::to_string)
                .collect();
            graph.insert(module, deps);
        }
        // Breadth-first from `Shared`'s imports back to `Shared`.
        let mut prev: HashMap<String, String> = HashMap::new();
        let mut queue: std::collections::VecDeque<String> = std::collections::VecDeque::new();
        for d in graph.get("Shared").into_iter().flatten() {
            if graph.contains_key(d) && !prev.contains_key(d) {
                prev.insert(d.clone(), "Shared".to_string());
                queue.push_back(d.clone());
            }
        }
        while let Some(x) = queue.pop_front() {
            if x == "Shared" {
                let mut path = vec!["Shared".to_string()];
                let mut cur = prev.get("Shared").cloned();
                while let Some(c) = cur {
                    if c == "Shared" {
                        break;
                    }
                    path.push(c.clone());
                    cur = prev.get(&c).cloned();
                }
                path.push("Shared".to_string());
                path.reverse();
                return Err(format!(
                    "cannot auto-split: the generated modules would import each other in a cycle ({}). The wire types `Shared` names live in a module that imports a module the split extends with `import Shared`. Move those wire types into a module that imports neither `update`'s module nor the `Msg` module.\n{}",
                    path.join(" -> "),
                    crate::migration_see(SPLIT_REFUSALS)
                ));
            }
            for d in graph.get(&x).into_iter().flatten() {
                if graph.contains_key(d) && !prev.contains_key(d) {
                    prev.insert(d.clone(), x.clone());
                    queue.push_back(d.clone());
                }
            }
        }
    }
    Ok(())
}

/// A module's frontend text with the client copies of the helpers it
/// declares appended (see [`helper_copy`]), each exposed when the module
/// exposes an explicit list (`expose`: another module calls them). Re-parsed:
/// each copy must be one value declaration of the result, or the planned arms
/// hold (the caller sees [`PLAN_REPARSE`]).
fn with_helper_copies(
    text: &str,
    copies: Option<&Vec<(String, String)>>,
    expose: bool,
) -> Result<String, String> {
    let Some(copies) = copies.filter(|c| !c.is_empty()) else {
        return Ok(text.to_string());
    };
    let mut out = text.trim_end().to_string();
    for (_, decl) in copies {
        out.push_str("\n\n\n");
        out.push_str(decl.trim_end());
    }
    out.push('\n');
    if expose {
        let names: Vec<String> = copies.iter().map(|(n, _)| n.clone()).collect();
        out = expose_more(&out, &names);
    }
    let parse = syntax::parse(&out, base::FileId(0));
    for (name, _) in copies {
        let n = parse
            .tree()
            .decls()
            .filter(|d| decl_name(d).as_deref() == Some(name.as_str()) && is_value_decl(d))
            .count();
        if n != 1 || !parse.errors().is_empty() {
            return Err(format!(
                "{PLAN_REPARSE}: the client copy `{name}` re-parses as {n} declaration(s)"
            ));
        }
    }
    Ok(out)
}

/// Add `names` to a module's explicit `exposing (…)` list (an `exposing (..)`
/// module already exposes them).
fn expose_more(src: &str, names: &[String]) -> String {
    let parse = syntax::parse(src, base::FileId(0));
    let file = parse.tree();
    let Some(list) = file.module_header().and_then(|h| {
        h.syntax()
            .children()
            .find(|c| c.kind() == SyntaxKind::ExposingList)
    }) else {
        return src.to_string();
    };
    let r = list.text_range();
    let (a, b) = (usize::from(r.start()), usize::from(r.end()));
    let t = &src[a..b];
    if t.contains("..") {
        return src.to_string();
    }
    let Some(close) = t.rfind(')') else {
        return src.to_string();
    };
    let extra: String = names.iter().map(|n| format!(", {n}")).collect();
    format!("{}{}{}{}", &src[..a], &t[..close], extra, &src[a + close..])
}

/// The report of a `sky spa-diff-fuzz` generation.
pub struct DiffFuzzReport {
    /// The generated harness project directory.
    pub out_dir: String,
    /// The harness entry file, relative to `out_dir` (`src/Main.sky`).
    pub entry_rel: String,
    /// The Msg ctors the harness actually diffs.
    pub checked: Vec<String>,
    /// Loud skips (fenced-out branches, withheld generators, …).
    pub notes: Vec<String>,
    /// The harness's own top-level definitions in the entry module, which a
    /// fuzz coverage report leaves out. Empty for the differential harness.
    pub generated: Vec<String>,
    /// The entry module's name (where the generated definitions live).
    pub entry_module: String,
}

/// Generate the differential split-fuzzer harness project for an auto-split app
/// (phase 2 of `docs/design/auto-testing.md`). Produces a self-contained CLI
/// project under `out_dir`: a copy of the app's `src/` with the entry module's
/// `main` replaced by the fuzz driver + the emitted per-branch differential
/// checks (see `spa_diff_harness`). `sky build`+run the result; it exits non-zero
/// on the first divergence. Read-only against the input project.
/// The differential fuzzer's leaf tags: each `( model', cmd )` leaf's command
/// in `update` becomes `(spaDiffLeaf_ <n> (cmd))`, and the module gains the
/// `spaDiffLeaf_` binding ([`crate::spa_diff_harness::LEAF_TAG_DECL`]). `text`
/// is the harness's copy of the module, `db_src` the source the spans were taken
/// from: when they differ the leaves stay untagged (the command shapes are still
/// compared) and a note says so.
fn tag_update_leaves(
    text: &str,
    db_src: &str,
    spans: &[(u32, u32)],
    notes: &mut Vec<String>,
) -> String {
    let mut out = text.to_string();
    if text != db_src {
        notes.push(
            "the harness copy of `update`'s module differs from the analysed source: leaves are not tagged"
                .to_string(),
        );
    } else {
        for (k, (a, b)) in spans.iter().enumerate().rev() {
            let (a, b) = (*a as usize, *b as usize);
            let tagged = format!("(spaDiffLeaf_ {k} ({}))", &text[a..b]);
            out.replace_range(a..b, &tagged);
        }
    }
    out.push_str(crate::spa_diff_harness::LEAF_TAG_DECL);
    out
}

/// Fill each checkable route's [`crate::spa_diff_harness::ClientArm`]s: the
/// client's copy of each server arm the client runs itself, built by the same
/// emitter the split uses ([`client_arm_body`], after the same plan decisions,
/// [`ArmRoutes::finalize_plans`]), with the RPC replaced by the harness's `rpc`
/// stand-in:
///   * an async arm that makes its own model write in the client (a planned
///     arm, or a direct tuple): its model and where it sends are compared;
///   * an async planned arm that writes nothing (a client-result root among
///     them): where it sends.
///
/// Returns the client copies of the helpers those arms call (declarations to
/// append to the harness module). A helper in another module has no copy
/// here: its arms are checked through the server leg only.
#[allow(clippy::too_many_arguments)]
fn add_client_legs(
    db: &dyn hir::SkyDb,
    ufile: &SourceFile,
    usrc: &str,
    upd_module: &str,
    report: &SpaPartitionReport,
    checkable: &mut [crate::spa_diff_harness::CheckableBranch],
    notes: &mut Vec<String>,
) -> String {
    use crate::spa_diff_harness::{ClientArm, ClientLegCheck};
    let Some(update_val) = ufile
        .decls()
        .find(|d| decl_name(d).as_deref() == Some("update") && is_value_decl(d))
    else {
        return String::new();
    };
    let params = value_params(&update_val);
    let (Some(msg_param), Some(model_param)) = (params.first(), params.get(1)) else {
        return String::new();
    };
    if !is_plain_param(msg_param) || !is_plain_param(model_param) {
        notes.push("`update`'s parameters are not plain names: no client leg".to_string());
        return String::new();
    }
    let Some(case) = update_val
        .syntax()
        .descendants()
        .find(|n| n.kind() == SyntaxKind::CaseExpr)
        .and_then(syntax::ast::CaseExpr::cast)
    else {
        return String::new();
    };
    let arms: Vec<syntax::ast::MatchArm> = case.arms().collect();
    let internal: HashSet<String> = report.server_internal.iter().cloned().collect();
    let Ok(routes) = spa_partition::server_routes(&report.branches, &internal) else {
        return String::new();
    };
    let mut ar = ArmRoutes::from_report(&report.branches, &routes, &report.chaining_branches);
    let copy_modules: HashSet<String> = std::iter::once(upd_module.to_string()).collect();
    let _ = ar.finalize_plans(
        &report.branches,
        &routes,
        &report.chaining_branches,
        &PlanInputs {
            db,
            upd_file: ufile,
            upd_src: usrc,
            upd_module,
            copy_modules: &copy_modules,
            identity: &[],
            guard_reads_identity: false,
            policy: &PlanPolicy::default(),
        },
    );
    for b in checkable.iter_mut() {
        for v in report
            .branches
            .iter()
            .filter(|v| v.server && ctor_name(&v.msg) == b.ctor)
        {
            let Some(a) = &v.arm else {
                continue;
            };
            let Some(arm) = arms.get(a.index) else {
                continue;
            };
            let Ok(body) = client_arm_body(
                arm,
                a.index,
                &b.ctor,
                usrc,
                "(spaDiffRpcCmd_ ())",
                model_param.trim(),
                &ar,
            ) else {
                continue;
            };
            let check = match body.kind {
                ClientArmKind::Planned | ClientArmKind::DirectTuple
                    if ar.client_model.contains(&b.ctor) =>
                {
                    ClientLegCheck::ModelAndSends
                }
                ClientArmKind::Planned => ClientLegCheck::Sends,
                _ => continue,
            };
            b.client_arms.insert(
                a.index,
                ClientArm {
                    pat: a.pat_src.clone(),
                    msg_param: msg_param.trim().to_string(),
                    model_param: model_param.trim().to_string(),
                    body: body.text,
                    check,
                },
            );
        }
    }
    let mut copies = String::new();
    if let Some(cs) = ar.helper_copies.get(upd_module) {
        for (_, decl) in cs {
            copies.push_str("\n\n");
            copies.push_str(decl.trim_end());
            copies.push('\n');
        }
    }
    copies
}

pub fn generate_diff_fuzz(
    repo_root: &Path,
    project_dir: &Path,
    entry_module: Option<&str>,
    out_dir: &Path,
    iters: usize,
    seed: i64,
) -> Result<DiffFuzzReport, String> {
    let (db, entry, check_ids) =
        crate::build::load_source_db(repo_root, project_dir, entry_module)?;
    let proj_name = project_dir
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "app".to_string());
    let (report, _) = analyze_for_split(
        &db,
        entry,
        &check_ids,
        proj_name.clone(),
        None,
        &BTreeMap::new(),
    )?;
    if report.whole_update.is_some() || report.branches.is_empty() {
        return Err(
            "cannot fuzz: `update` has no resolvable `case msg of` (per-branch analysis unavailable)".into(),
        );
    }

    // Model / Msg type names, from the entry `view`/`update` annotation + the
    // `update` annotation's first arrow segment.
    let entry_parse = db.module_parse(entry);
    let esrc = entry_parse.syntax().text().to_string();
    let efile = entry_parse.tree();
    // `update`'s annotation lives in whatever module DECLARES it (may be a sibling).
    let update_anno = report
        .update_module_name
        .as_deref()
        .and_then(|un| {
            check_ids
                .iter()
                .find(|m| db.module_name(**m) == un)
                .copied()
        })
        .map(|um| {
            let p = db.module_parse(um);
            let s = p.syntax().text().to_string();
            (p.tree(), s)
        })
        .and_then(|(f, s)| decl_text_by(&f, &s, "update", DeclKind::TypeAnno))
        .or_else(|| decl_text_by(&efile, &esrc, "update", DeclKind::TypeAnno))
        .unwrap_or_else(|| "update : Msg -> Model -> ( Model, Cmd Msg )".to_string());
    let model_ty = model_type_name(&efile, &esrc).unwrap_or_else(|| "Model".to_string());
    let msg_ty = nth_arrow_segment(&update_anno, 0).unwrap_or_else(|| "Msg".to_string());

    // Build the type resolver from the project's own declarations, so the value
    // generators can build the app's nominal record/union types (the DS `Page`
    // route union, `BasketLine`, …), keyed by module-qualified identity.
    let tymap = project_type_map(&db, &check_ids);

    // Fence + emit.
    let (mut checkable, mut fence_notes) = crate::spa_diff_harness::select_checkable(&report);
    // The module that declares `update`, and its source: the leaf tags and the
    // client legs are taken from it.
    let update_mod = report
        .update_module_name
        .as_deref()
        .and_then(|un| {
            check_ids
                .iter()
                .find(|m| db.module_name(**m) == un)
                .copied()
        })
        .unwrap_or(entry);
    let uparse = db.module_parse(update_mod);
    let usrc = uparse.syntax().text().to_string();
    let ufile = uparse.tree();
    // The client legs: a client-result arm the client runs itself up to its
    // leaves, as the split generates it, with the RPC replaced by the harness's
    // `rpc` stand-in. Only when `update` sits in the entry module, where the
    // harness snippet lives and the arm's names resolve.
    let helper_copies = if update_mod == entry {
        add_client_legs(
            &db,
            &ufile,
            &usrc,
            db.module_name(update_mod),
            &report,
            &mut checkable,
            &mut fence_notes,
        )
    } else {
        String::new()
    };
    let resolver =
        crate::spa_diff_harness::MapTypeResolver::new(tymap, db.module_name(entry).to_string());
    let out = crate::spa_diff_harness::emit_harness(
        &model_ty,
        &msg_ty,
        &report.model_fields,
        &checkable,
        &resolver,
        iters,
        seed,
    );
    let mut notes = fence_notes;
    notes.extend(out.notes.iter().cloned());
    let harness_src = out_dir.join("src");
    if out.checked.is_empty() {
        return Err(format!(
            "no runnable differential harness for `{proj_name}` — nothing proven. Notes: {}",
            notes.join("; ")
        ));
    }

    // Copy the app's source tree, then rewrite the entry module copy.
    let source_root = crate::build::configured_source_root(project_dir);
    let src_root = project_dir.join(&source_root);
    if harness_src.exists() {
        std::fs::remove_dir_all(&harness_src)
            .map_err(|e| format!("clean {}: {e}", harness_src.display()))?;
    }
    copy_tree(&src_root, &harness_src)?;

    let entry_rel = module_relpath(&db.module_name(entry));
    let entry_file = harness_src.join(&entry_rel);
    let orig = std::fs::read_to_string(&entry_file)
        .map_err(|e| format!("read entry {}: {e}", entry_file.display()))?;
    // Tag each `( model', cmd )` leaf of `update` with its number, in the
    // module that declares it, so the two legs show which leaf each took.
    let spans = spa_partition::update_leaf_cmd_spans(&db, update_mod, &usrc);
    let orig = if update_mod == entry {
        tag_update_leaves(&orig, &usrc, &spans, &mut notes)
    } else {
        let rel = module_relpath(&db.module_name(update_mod));
        let ufile_path = harness_src.join(&rel);
        let utext = std::fs::read_to_string(&ufile_path)
            .map_err(|e| format!("read update module {}: {e}", ufile_path.display()))?;
        let tagged = tag_update_leaves(&utext, &usrc, &spans, &mut notes);
        let tparse = syntax::parse(&tagged, base::FileId(0));
        let with_ffi = inject_harness_imports(
            &tagged,
            &collect_imports(&tparse.tree(), &tagged),
            &["import Sky.Ffi as SpaFfi_".to_string()],
        );
        std::fs::write(&ufile_path, ensure_reserved_imports(&with_ffi))
            .map_err(|e| format!("write update module {}: {e}", ufile_path.display()))?;
        orig
    };
    let oparse = syntax::parse(&orig, base::FileId(0));
    let ofile = oparse.tree();
    // Strip the app's `main` (Spa.app) — the harness supplies its own CLI `main`.
    let mut strip = BTreeSet::new();
    strip.insert("main".to_string());
    let stripped = strip_decls_by_name(&ofile, &orig, &strip);
    // Inject the harness's imports, deduped by module path (the shared-alias ones)
    // or always added (the unique-alias ones — a second alias never collides).
    let existing = collect_imports(&ofile, &orig);
    let with_imports = inject_harness_imports(&stripped, &existing, &out.required_imports);
    let final_src = format!("{with_imports}\n\n{}{helper_copies}", out.snippet);
    std::fs::write(&entry_file, ensure_reserved_imports(&final_src))
        .map_err(|e| format!("write harness entry {}: {e}", entry_file.display()))?;

    // sky.toml — a plain CLI project (the harness `main : Task Error ()`). The
    // `[spa] generated` marker is unnecessary (main is not `Spa.app`), but set it
    // so `sky build` never mistakes the copied `view`/`subscriptions` for an app.
    let toml = format!(
        "name = \"{proj_name}-difffuzz\"\nversion = \"0.1.0\"\nentry = \"src/{entry_rel}\"\n\n[source]\nroot = \"src\"\n\n[spa]\ngenerated = true\nrole = \"difffuzz\"\n"
    );
    std::fs::write(out_dir.join("sky.toml"), toml)
        .map_err(|e| format!("write harness sky.toml: {e}"))?;
    // Carry the app's third-party deps so the copied modules resolve.
    propagate_deps(project_dir, out_dir)?;

    Ok(DiffFuzzReport {
        out_dir: out_dir.to_string_lossy().to_string(),
        entry_rel: format!("src/{entry_rel}"),
        checked: out.checked,
        notes,
        generated: Vec::new(),
        entry_module: String::new(),
    })
}

/// Generate the MODEL-FUZZER harness project for ANY TEA app (Sky.Live, Sky.Spa,
/// or a `Std.App` terminal/desktop app). Unlike the differential fuzzer this does
/// not touch the split — it folds random Msgs through the app's REAL `update` from
/// `init ()` and asserts no unclassified panic — so it is the automatic net for
/// Sky.Live apps, which have no split to diff. Produces a self-contained CLI
/// project under `out_dir`; the caller builds + runs it (in test mode, so effects
/// go through the deterministic substrate + ephemeral DB).
pub fn generate_model_fuzz(
    repo_root: &Path,
    project_dir: &Path,
    entry_module: Option<&str>,
    out_dir: &Path,
    iters: usize,
    seed: i64,
    guided: bool,
) -> Result<DiffFuzzReport, String> {
    let (db, entry, check_ids) =
        crate::build::load_source_db(repo_root, project_dir, entry_module)?;
    let proj_name = project_dir
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "app".to_string());
    // Confirm this is a TEA app (has an `update` reachable from an App/Spa config).
    // The model fuzzer does NOT need a resolvable `case msg of` — any `update`
    // works — so a `whole_update` verdict is fine here (unlike the differential
    // fuzzer, which needs per-branch I/O).
    let report = spa_partition::analyze_loaded(&db, entry, &check_ids, proj_name.clone())?;

    let entry_parse = db.module_parse(entry);
    let esrc = entry_parse.syntax().text().to_string();
    let efile = entry_parse.tree();
    let update_anno = report
        .update_module_name
        .as_deref()
        .and_then(|un| {
            check_ids
                .iter()
                .find(|m| db.module_name(**m) == un)
                .copied()
        })
        .map(|um| {
            let p = db.module_parse(um);
            let s = p.syntax().text().to_string();
            (p.tree(), s)
        })
        .and_then(|(f, s)| decl_text_by(&f, &s, "update", DeclKind::TypeAnno))
        .or_else(|| decl_text_by(&efile, &esrc, "update", DeclKind::TypeAnno))
        .unwrap_or_else(|| "update : Msg -> Model -> ( Model, Cmd Msg )".to_string());
    let model_ty = model_type_name(&efile, &esrc).unwrap_or_else(|| "Model".to_string());
    let msg_ty = nth_arrow_segment(&update_anno, 0).unwrap_or_else(|| "Msg".to_string());

    // Resolver over the project's own type decls (for the Msg union + nested types).
    let tymap = project_type_map(&db, &check_ids);

    let resolver =
        crate::spa_diff_harness::MapTypeResolver::new(tymap, db.module_name(entry).to_string());
    let out = crate::spa_diff_harness::emit_model_fuzz(
        &model_ty, &msg_ty, &resolver, iters, seed, guided,
    );
    if out.covered.is_empty() {
        return Err(format!(
            "no runnable model fuzzer for `{proj_name}` — no Msg ctor was generatable. Notes: {}",
            out.notes.join("; ")
        ));
    }

    let source_root = crate::build::configured_source_root(project_dir);
    let src_root = project_dir.join(&source_root);
    let harness_src = out_dir.join("src");
    if harness_src.exists() {
        std::fs::remove_dir_all(&harness_src)
            .map_err(|e| format!("clean {}: {e}", harness_src.display()))?;
    }
    copy_tree(&src_root, &harness_src)?;

    let entry_rel = module_relpath(&db.module_name(entry));
    let entry_file = harness_src.join(&entry_rel);
    let orig = std::fs::read_to_string(&entry_file)
        .map_err(|e| format!("read entry {}: {e}", entry_file.display()))?;
    let oparse = syntax::parse(&orig, base::FileId(0));
    let ofile = oparse.tree();
    let mut strip = BTreeSet::new();
    strip.insert("main".to_string());
    let stripped = strip_decls_by_name(&ofile, &orig, &strip);
    let existing = collect_imports(&ofile, &orig);
    let with_imports = inject_harness_imports(&stripped, &existing, &out.required_imports);
    let final_src = format!("{with_imports}\n\n{}", out.snippet);
    std::fs::write(&entry_file, ensure_reserved_imports(&final_src))
        .map_err(|e| format!("write model-fuzz entry {}: {e}", entry_file.display()))?;

    let toml = format!(
        "name = \"{proj_name}-modelfuzz\"\nversion = \"0.1.0\"\nentry = \"src/{entry_rel}\"\n\n[source]\nroot = \"src\"\n\n[spa]\ngenerated = true\nrole = \"modelfuzz\"\n"
    );
    std::fs::write(out_dir.join("sky.toml"), toml)
        .map_err(|e| format!("write model-fuzz sky.toml: {e}"))?;
    propagate_deps(project_dir, out_dir)?;

    Ok(DiffFuzzReport {
        out_dir: out_dir.to_string_lossy().to_string(),
        entry_rel: format!("src/{entry_rel}"),
        checked: out.covered,
        notes: out.notes,
        generated: out.generated,
        entry_module: db.module_name(entry).to_string(),
    })
}

/// Inject the harness's required imports into a module source, after the last
/// existing import (or after the module header when there are none). A
/// `import <Mod> as <Alias>` line is skipped when `<Mod>` is already imported AND
/// its declared alias is a SHARED one (`Cmd` / `String`) — those exist only to
/// provide the bare `Cmd.none` / `String.fromInt` the emitted plumbing uses, so
/// an existing import of the same module already provides them. The UNIQUE-alias
/// lines (`as SpaDiffLog` / `as SpaDiffError`) are always added.
/// The project's record aliases and unions for the fuzz value generators,
/// keyed by MODULE-QUALIFIED name, with every constructor argument and record
/// field type resolved in its declaring module. A bare-name map resolved a
/// `Msg` payload of the stdlib's `Cpace.Pending` to an app type named
/// `Pending`.
fn project_type_map(
    db: &SkyDatabase,
    check_ids: &[ModuleId],
) -> HashMap<String, crate::spa_diff_gen::TypeDef> {
    use ty::TyDb;
    let world = db.type_world();
    let mut tymap: HashMap<String, crate::spa_diff_gen::TypeDef> = HashMap::new();
    for m in check_ids {
        let mname = db.module_name(*m).to_string();
        let tree = db.module_parse(*m).tree();
        for decl in tree.decls() {
            match decl {
                syntax::ast::Decl::Union(u) => {
                    if let Some(nm) = u.name() {
                        let ctors: Vec<(String, Vec<ty::Ty>)> = u
                            .variants()
                            .into_iter()
                            .filter_map(|v| {
                                v.name().map(|cn| {
                                    (
                                        cn.text().to_string(),
                                        world.variant_arg_types_resolved(db, *m, v.syntax()),
                                    )
                                })
                            })
                            .collect();
                        tymap.insert(
                            ty::nominal::qualify(&mname, nm.text()),
                            crate::spa_diff_gen::TypeDef::Union(ctors),
                        );
                    }
                }
                syntax::ast::Decl::Alias(a) => {
                    if let Some(nm) = a.name() {
                        let fields = world.record_alias_fields_resolved(db, *m, a.syntax());
                        if !fields.is_empty() {
                            tymap.insert(
                                ty::nominal::qualify(&mname, nm.text()),
                                crate::spa_diff_gen::TypeDef::Record(fields),
                            );
                        }
                    }
                }
                _ => {}
            }
        }
    }
    tymap
}

fn inject_harness_imports(src: &str, existing: &[ImportInfo], required: &[String]) -> String {
    let mut to_add: Vec<String> = Vec::new();
    for line in required {
        // Parse `import <Mod> as <Alias>`.
        let rest = line.trim_start_matches("import ").trim();
        let module_path = rest.split_whitespace().next().unwrap_or("").to_string();
        // Every harness alias is one the split reserves (`SpaDiffLog`,
        // `SpaFfi_`, …): always added, a second alias never collides.
        let is_unique_alias = line.contains(" as Spa");
        if is_unique_alias {
            to_add.push(line.clone());
        } else if !existing.iter().any(|i| i.module_path == module_path) {
            to_add.push(line.clone());
        }
    }
    if to_add.is_empty() {
        return src.to_string();
    }
    let block = to_add.join("\n");
    // Insert after the last `import ` statement, else after the first line (the
    // module header). The last import may carry a bracket-balanced MULTI-LINE
    // `exposing (\n a,\n b\n)` list; inserting after only its first physical line
    // would drop the new import INTO that list and break it (bug #3). So skip to
    // the end of the whole import statement, past its exposing paren span.
    let insert_at = src
        .match_indices("\nimport ")
        .last()
        .map(|(i, _)| import_stmt_end(src, i + 1))
        .or_else(|| src.find('\n'));
    match insert_at {
        Some(pos) => format!("{}\n{block}{}", &src[..pos], &src[pos..]),
        None => format!("{src}\n{block}\n"),
    }
}

/// Extract the synthesised `spaRpcError_` binding AND the `withRpcError` handler
/// it names (`spaRpcError_ = (onRpcError)` → also `onRpcError`), as source text
/// ready to append to another frontend module. Used for bug #4b: when `update`
/// lives in a SIBLING module, its regenerated `Applied<Msg> (Err e)` arm calls
/// `spaRpcError_`, but the synthesis put that binding in the ENTRY, which the
/// sibling cannot import (the entry imports the sibling for `update` — a cycle).
/// Copying the (pure `Error -> Msg`) handler into the sibling keeps it
/// self-contained; the handler's own references (the `Msg` constructors) resolve
/// through the sibling's existing `Msg` import. `None` when the app declares no
/// `withRpcError` (no `spaRpcError_` binding).
fn extract_rpc_error_decls(entry_tree: &SourceFile, entry_src: &str) -> Option<String> {
    let mut spa_text: Option<String> = None;
    let mut handler_name: Option<String> = None;
    for d in entry_tree.decls() {
        if decl_name(&d).as_deref() == Some("spaRpcError_") && is_value_decl(&d) {
            let t = slice(entry_src, d.syntax());
            // The body is `(onRpcError)` — recover the referenced identifier.
            handler_name = t.split_once('=').map(|(_, rhs)| {
                rhs.trim()
                    .trim_matches(|c: char| c == '(' || c == ')' || c.is_whitespace())
                    .to_string()
            });
            spa_text = Some(t.to_string());
        }
    }
    let spa_text = spa_text?;
    let mut out = String::from(
        "\n\n-- bug #4b: the withRpcError handler, copied so the sibling `update` resolves it.\n",
    );
    if let Some(h) = handler_name
        .filter(|h| !h.is_empty() && h.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
    {
        for d in entry_tree.decls() {
            if decl_name(&d).as_deref() == Some(h.as_str()) {
                out.push_str(slice(entry_src, d.syntax()).trim_end());
                out.push_str("\n\n\n");
            }
        }
    }
    out.push_str(spa_text.trim_end());
    out.push('\n');
    Some(out)
}

/// The byte offset of the end of the import statement that starts at
/// `import_start` (the `i` of `import …`) — the newline that closes its LAST
/// physical line. An import's only multi-line shape is a bracket-balanced
/// `exposing ( … )` list, so balance that paren span (it may cross newlines) and
/// return the newline after its close; an import with no `exposing` ends at its
/// first newline. Used by [`inject_harness_imports`] so a new import lands AFTER
/// a multi-line `exposing` list, never inside it (bug #3).
fn import_stmt_end(src: &str, import_start: usize) -> usize {
    let first_nl = src[import_start..]
        .find('\n')
        .map(|n| import_start + n)
        .unwrap_or(src.len());
    let rest = &src[import_start..];
    // Only an `exposing` clause opened on this statement can extend it past its
    // first line. `exposing` appears only in an import header, and this is the
    // LAST import, so a match here belongs to this statement.
    let Some(exp_rel) = rest.find("exposing") else {
        return first_nl;
    };
    let after_exp = import_start + exp_rel + "exposing".len();
    let Some(open_rel) = src[after_exp..].find('(') else {
        return first_nl;
    };
    let open = after_exp + open_rel;
    let bytes = src.as_bytes();
    let mut depth = 0i32;
    let mut i = open;
    while i < src.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            _ => {}
        }
        i += 1;
    }
    // `i` is the matching close paren (or end of source on an unbalanced list —
    // then the whole tail is the statement, which the caller appends after).
    let close = i.min(src.len());
    src[close..]
        .find('\n')
        .map(|n| close + n)
        .unwrap_or(src.len())
}

/// Every string-literal argument of a `Bundle.<func>` call in `src`, matched on
/// word boundaries (so `withAsset` does not match `withAssetDir`). Mirrors
/// `scan_bundle_calls_all` in the sky crate — kept local to avoid a cross-crate
/// dependency for a 15-line scan.
fn scan_bundle_asset_calls(src: &str, func: &str) -> Vec<String> {
    let bytes = src.as_bytes();
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(rel) = src[from..].find(func) {
        let at = from + rel;
        from = at + func.len();
        let before_ok = at == 0 || !is_word(bytes[at - 1]);
        let after_ok = bytes
            .get(at + func.len())
            .map(|b| !is_word(*b))
            .unwrap_or(true);
        if !before_ok || !after_ok {
            continue;
        }
        let rest = &src[at + func.len()..];
        if let Some(q) = rest.find('"') {
            let after_q = &rest[q + 1..];
            if let Some(end) = after_q.find('"') {
                out.push(after_q[..end].to_string());
            }
        }
    }
    out
}

/// Recursively copy `from` into `to` (skipping dot-files), preserving structure.
fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    std::fs::create_dir_all(to).map_err(|e| format!("create {}: {e}", to.display()))?;
    let rd = std::fs::read_dir(from).map_err(|e| format!("read {}: {e}", from.display()))?;
    for entry in rd {
        let entry = entry.map_err(|e| format!("read entry: {e}"))?;
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let src_path = entry.path();
        let dst_path = to.join(&name);
        if src_path.is_dir() {
            copy_tree(&src_path, &dst_path)?;
        } else {
            std::fs::copy(&src_path, &dst_path)
                .map_err(|e| format!("copy {}: {e}", src_path.display()))?;
        }
    }
    Ok(())
}

/// Copy the app's `Bundle.withAsset` / `withAssetDir` sources from the input
/// project into the generated frontend project (at the same relative path), so
/// `sky build --target` run on `frontend/` finds and stages them. A declared
/// path that does not exist is left for `stage_bundle_assets` to report at build
/// time (a clearer, target-specific error than one raised here).
fn propagate_bundle_assets(
    src: &str,
    project_dir: &Path,
    frontend_dir: &Path,
) -> Result<(), String> {
    for dir in scan_bundle_asset_calls(src, "withAssetDir") {
        let from = project_dir.join(&dir);
        if from.is_dir() {
            copy_tree(&from, &frontend_dir.join(&dir))?;
        }
    }
    for file in scan_bundle_asset_calls(src, "withAsset") {
        let from = project_dir.join(&file);
        if from.is_file() {
            let to = frontend_dir.join(&file);
            if let Some(parent) = to.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("create {}: {e}", parent.display()))?;
            }
            std::fs::copy(&from, &to).map_err(|e| format!("copy asset {file}: {e}"))?;
        }
    }
    Ok(())
}

/// The app's declared static-file directory + its URL mount prefix, or `None`.
/// Sources, in order: the entry's `App.withConfig (WebConfig { static = Just
/// "<dir>", staticUrl = Just "<url>" })` fields (the Std.App shape), then
/// `sky.toml` `[live] static`. The prefix defaults to `/static` (the Live
/// runtime default, live.go). The returned prefix is normalised — leading and
/// trailing slashes trimmed — so it is the relative path under `dist/` the dir
/// is copied into (`""` = the dist root, when the app mounts static at `/`).
fn app_static_mount(src: &str, project_dir: &Path) -> Option<(String, String)> {
    let dir = scan_config_string_field(src, "static").or_else(|| toml_live_static(project_dir))?;
    let url = scan_config_string_field(src, "staticUrl").unwrap_or_else(|| "/static".to_string());
    Some((dir, url.trim_matches('/').to_string()))
}

/// Find a record field `field = Just "<s>"` / `field = "<s>"` in `src` and return
/// `<s>`. `field` is matched as a whole word (so `static` does not match
/// `staticUrl`), comments stripped first. Returns `None` when the field is
/// absent or set to a non-string (`Nothing`, the `webDefaults` default) — the
/// non-string guard stops it scooping up an unrelated later literal.
fn scan_config_string_field(src: &str, field: &str) -> Option<String> {
    let src = strip_sky_comments(src);
    let src = src.as_str();
    let bytes = src.as_bytes();
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut from = 0;
    while let Some(rel) = src[from..].find(field) {
        let at = from + rel;
        from = at + field.len();
        let before_ok = at == 0 || !is_word(bytes[at - 1]);
        let after_ok = bytes
            .get(at + field.len())
            .map(|b| !is_word(*b))
            .unwrap_or(true);
        if !before_ok || !after_ok {
            continue;
        }
        // Expect `= [Just] "<s>"`, only whitespace / the `Just` ctor between.
        let mut rest = src[at + field.len()..].trim_start();
        let Some(after_eq) = rest.strip_prefix('=') else {
            continue;
        };
        rest = after_eq.trim_start();
        if let Some(j) = rest.strip_prefix("Just") {
            rest = j.trim_start();
        }
        // The next char MUST open a string literal — otherwise this field is not
        // a string (e.g. `Nothing`) and we do not scan past it.
        if let Some(after_q) = rest.strip_prefix('"') {
            if let Some(end) = after_q.find('"') {
                return Some(after_q[..end].to_string());
            }
        }
    }
    None
}

/// `sky.toml` `[live] static = "<dir>"`, or `None`. A section-scoped scan — the
/// field is only read while inside the `[live]` table.
fn toml_live_static(project_dir: &Path) -> Option<String> {
    let toml = std::fs::read_to_string(project_dir.join("sky.toml")).ok()?;
    let mut in_live = false;
    for line in toml.lines() {
        let l = line.trim();
        if l.starts_with('[') {
            in_live = l == "[live]";
            continue;
        }
        if in_live {
            if let Some(rest) = l.strip_prefix("static") {
                // `static` (not `staticUrl`): the next non-space must be `=`.
                if let Some(v) = rest.trim_start().strip_prefix('=') {
                    let v = v.trim().trim_matches('"');
                    if !v.is_empty() {
                        return Some(v.to_string());
                    }
                }
            }
        }
    }
    None
}

/// Copy the app's declared static-file directory (see [`app_static_mount`], read
/// from `entry_src` + `source_root`) into `dist/<mount-prefix>/`, so the split
/// backend's `Server.static "/" "../frontend/dist"` serves it same-origin at the
/// SAME URL the Live runtime mounted it — closing the `--target web:app` 404 for
/// every asset the Live build served (FINDING C). No-op when the app declares no
/// static dir, or the declared dir is absent (a missing declared dir is an
/// authoring/deploy concern, not a split failure — the Live build would 404 it
/// identically). `dist/` need not exist yet: `copy_tree` creates it, and the
/// frontend build (`stage_web_bundle`) only replaces the wasm + index.html,
/// leaving these files in place; called after that build, they simply coexist.
fn copy_static_dir(entry_src: &str, source_root: &Path, dist: &Path) -> Result<(), String> {
    let Some((dir, rel)) = app_static_mount(entry_src, source_root) else {
        return Ok(());
    };
    let from = source_root.join(&dir);
    if !from.is_dir() {
        return Ok(());
    }
    let to = if rel.is_empty() {
        dist.to_path_buf()
    } else {
        dist.join(&rel)
    };
    copy_tree(&from, &to)
}

/// The split generator's own static-dir propagation: reads the entry it was
/// given (the direct `sky spa-split` path, whose entry still carries the
/// `WebConfig` static declaration, or an app whose static dir is declared in
/// `sky.toml [live]`) and copies into `frontend/dist`. For the `--target
/// web:app` path the entry generate sees is the SYNTHESISED Spa entry, which no
/// longer carries the `App.withConfig` declaration — so that path drives the copy
/// from the ORIGINAL entry via [`stage_declared_static_into_dist`] instead; this
/// call then no-ops (nothing declared in the synthesised source / staged toml).
fn propagate_static_dir(src: &str, project_dir: &Path, frontend_dir: &Path) -> Result<(), String> {
    copy_static_dir(src, project_dir, &frontend_dir.join("dist"))
}

/// The generated backend's baked wasm-name binding, as the generator writes it
/// (empty). [`bake_built_wasm_name`] replaces the empty string with the
/// frontend's `main.<hash>.wasm` after the frontend leg has built.
const SPA_BUILT_WASM_NAME_EMPTY: &str = "spaBuiltWasmName_ : String\nspaBuiltWasmName_ =\n    \"\"";

/// Write the frontend's wasm file name into a generated backend source (the
/// `spaBuiltWasmName_` binding), so the backend's SSR page names that wasm
/// without reading `../frontend/dist` at run time. Returns the new source, or
/// `None` when the source has no empty binding (no SSR, or already baked) or
/// the name is not a plain `main.<hex>.wasm` / `main.wasm` file name.
pub fn bake_built_wasm_name(backend_src: &str, wasm_name: &str) -> Option<String> {
    let plain = wasm_name == "main.wasm"
        || (wasm_name.starts_with("main.")
            && wasm_name.ends_with(".wasm")
            && wasm_name.len() > "main..wasm".len()
            && wasm_name["main.".len()..wasm_name.len() - ".wasm".len()]
                .chars()
                .all(|c| c.is_ascii_hexdigit()));
    if !plain || !backend_src.contains(SPA_BUILT_WASM_NAME_EMPTY) {
        return None;
    }
    Some(backend_src.replacen(
        SPA_BUILT_WASM_NAME_EMPTY,
        &format!("spaBuiltWasmName_ : String\nspaBuiltWasmName_ =\n    \"{wasm_name}\""),
        1,
    ))
}

/// The generated backend's baked `sky-ai-engine` meta content, as the
/// generator writes it (empty). [`bake_built_ai_engine`] fills it from the
/// built frontend's `index.html` after the frontend leg.
const SPA_BUILT_AI_ENGINE_EMPTY: &str = "spaBuiltAiEngine_ : String\nspaBuiltAiEngine_ =\n    \"\"";

/// Write the frontend's `sky-ai-engine` meta content (the attribute value,
/// already `&quot;`-escaped) into a generated backend source, so the
/// server-rendered page names the same engines as the frontend's own
/// `index.html`. Returns `None` when the source has no empty binding or the
/// content holds a character outside the engine-name JSON alphabet (nothing
/// but names the build itself wrote is written into source).
pub fn bake_built_ai_engine(backend_src: &str, content: &str) -> Option<String> {
    let safe = !content.is_empty()
        && content
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "{}:,/._-&;".contains(c));
    if !safe || !backend_src.contains(SPA_BUILT_AI_ENGINE_EMPTY) {
        return None;
    }
    Some(backend_src.replacen(
        SPA_BUILT_AI_ENGINE_EMPTY,
        &format!("spaBuiltAiEngine_ : String\nspaBuiltAiEngine_ =\n    \"{content}\""),
        1,
    ))
}

/// The `sky-ai-engine` meta content of a built frontend's `index.html`.
pub fn built_ai_engine(dist: &Path) -> Option<String> {
    let html = std::fs::read_to_string(dist.join("index.html")).ok()?;
    let at = html.find("<meta name=\"sky-ai-engine\" content=\"")?;
    let rest = &html[at + "<meta name=\"sky-ai-engine\" content=\"".len()..];
    Some(rest[..rest.find('"')?].to_string())
}

/// Whether a generated backend source carries the empty baked wasm-name
/// binding, so its build must wait for the frontend's wasm name.
pub fn needs_built_wasm_name(backend_src: &str) -> bool {
    backend_src.contains(SPA_BUILT_WASM_NAME_EMPTY)
}

/// The single `main.<hash>.wasm` (else `main.wasm`) in a built frontend dist.
pub fn built_wasm_name(dist: &Path) -> Option<String> {
    let mut plain = None;
    for e in std::fs::read_dir(dist).ok()?.flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        if n == "main.wasm" {
            plain = Some(n);
        } else if n.starts_with("main.") && n.ends_with(".wasm") {
            return Some(n);
        }
    }
    plain
}

/// Copy the app's declared static dir into `out_dir/frontend/dist` from the
/// ORIGINAL project (`entry_src` + `source_root`) — the authority for a
/// `--target web:app` build, whose synthesised Spa entry has DROPPED the
/// `App.withConfig (WebConfig { static = … })` declaration the split generator
/// would otherwise read. Called by `sky build` after the split + frontend build
/// so the generated backend serves the same static assets the Live build did
/// (FINDING C). No-op when the app declares no static dir.
pub fn stage_declared_static_into_dist(
    entry_src: &str,
    source_root: &Path,
    out_dir: &Path,
) -> Result<(), String> {
    copy_static_dir(
        entry_src,
        source_root,
        &out_dir.join("frontend").join("dist"),
    )
}

/// Copy a declared static mount `(dir, url-prefix)` from `source_root/dir`
/// into `out_dir/frontend/dist/<prefix>` BEFORE the frontend leg builds, for a
/// native shell that carries the client inside the app
/// (`App.withBundledClient`): the shell copies `dist/` when the leg builds it,
/// so the static files must be there first. No-op when the dir is absent.
pub fn stage_static_mount_into_dist(
    mount: &(String, String),
    source_root: &Path,
    out_dir: &Path,
) -> Result<(), String> {
    let (dir, rel) = mount;
    let from = source_root.join(dir);
    if !from.is_dir() {
        return Ok(());
    }
    let dist = out_dir.join("frontend").join("dist");
    let to = if rel.is_empty() { dist } else { dist.join(rel) };
    copy_tree(&from, &to)
}

/// The app's declared static mount `(dir, url-prefix)`, read from the ORIGINAL
/// entry + its `sky.toml` — the value the `--target web:app` caller passes into
/// [`generate`] as the `static_mount_override`, because the synthesised Spa entry
/// the split sees has dropped the `App.withConfig (WebConfig { static = … })`
/// declaration. `None` when the app declares no static dir.
pub fn declared_static_mount(entry_src: &str, source_root: &Path) -> Option<(String, String)> {
    app_static_mount(entry_src, source_root)
}

/// Copy the app's declared static dir into `out_dir/backend/<dir>` — the LIVE
/// dir the generated backend serves at request time (see the `static_mount` route
/// in [`gen_backend`]) and the SAME cwd-relative dir the app's runtime writes
/// (`File.writeFile "public/…"`) land in, since the backend runs with its own dir
/// as cwd. This seeds the committed assets alongside the runtime uploads so both
/// serve from one place. Read from the ORIGINAL entry (`entry_src` + `source_root`)
/// for the same reason as [`stage_declared_static_into_dist`]: the synthesised Spa
/// entry has dropped the declaration. No-op when the app declares no static dir,
/// the declared dir is absent, or the mount prefix is empty (the app mounts static
/// at `/`, so no live mount is emitted and the dist copy is the only route).
pub fn stage_declared_static_into_backend(
    entry_src: &str,
    source_root: &Path,
    out_dir: &Path,
) -> Result<(), String> {
    let Some((dir, prefix)) = app_static_mount(entry_src, source_root) else {
        return Ok(());
    };
    if prefix.is_empty() {
        return Ok(());
    }
    let from = source_root.join(&dir);
    if !from.is_dir() {
        return Ok(());
    }
    copy_tree(&from, &out_dir.join("backend").join(&dir))
}

/// Reconstruct the `[dependencies]` (Sky packages) and `["go.dependencies"]` (Go
/// FFI) sections from the project's `sky.toml`, to append to a generated
/// manifest. Empty string when the project declares no external deps.
fn emit_dep_sections(project_dir: &Path) -> String {
    let sky_toml = project_dir.join("sky.toml");
    let mut out = String::new();
    // Local path dependencies are written with an ABSOLUTE path: the
    // generated project's root is a different directory, so the relative path
    // the user's manifest carries would resolve against the wrong place.
    use crate::path_deps::{self, PathDepKind};
    let path_entries = |kind: PathDepKind| -> Vec<String> {
        path_deps::read_path_dependencies_of(&sky_toml, kind)
            .into_iter()
            .map(|d| {
                let abs = d.resolve(project_dir);
                format!(
                    "\"{}\" = {}\n",
                    d.key,
                    path_deps::inline_value(&abs.to_string_lossy())
                )
            })
            .collect()
    };
    let sky_deps = crate::ffi_ops::read_sky_dependencies(&sky_toml);
    let sky_paths = path_entries(PathDepKind::Sky);
    if !sky_deps.is_empty() || !sky_paths.is_empty() {
        out.push_str("\n[dependencies]\n");
        for (k, v) in sky_deps {
            out.push_str(&format!("\"{k}\" = \"{v}\"\n"));
        }
        for e in sky_paths {
            out.push_str(&e);
        }
    }
    let go_deps = crate::ffi_ops::read_go_dependencies(&sky_toml);
    let go_paths = path_entries(PathDepKind::Go);
    if !go_deps.is_empty() || !go_paths.is_empty() {
        out.push_str("\n[\"go.dependencies\"]\n");
        for (k, v) in go_deps {
            out.push_str(&format!("\"{k}\" = \"{v}\"\n"));
        }
        for e in go_paths {
            out.push_str(&e);
        }
    }
    out
}

/// The project's `sky.toml` `[live] store` / `storePath` lines, re-emitted as a
/// `[live]` section for the generated BACKEND manifest (empty when neither is
/// set). The split backend is a `Sky.Http.Server` app, not a Sky.Live one, but
/// it keeps its sign-out records in the same session store a Sky.Live build of
/// the app would use, so a store shared by the replicas refuses a signed-out
/// cookie on every replica. The lines are copied verbatim (a trailing `#`
/// comment included): `build.rs` parses them exactly as it parses the
/// project's own manifest. The operator's `SKY_LIVE_STORE` /
/// `SKY_LIVE_STORE_PATH` still win at run time.
/// The `sky.toml` tables the split BACKEND must carry verbatim: the runtime
/// sections the build bakes into the binary as defaults (`project::build`'s
/// sky.toml reader) other than `[live]`, whose keys are the client shell's
/// except the session store ([`emit_live_store_section`]). A database-backed
/// app (`[database] path`) otherwise lost its DSN under `--target web:app`.
const BACKEND_RUNTIME_SECTIONS: &[&str] =
    &["database", "log", "analytics", "jobs", "env", "security"];

fn emit_backend_runtime_sections(project_dir: &Path) -> String {
    let Ok(toml) = std::fs::read_to_string(project_dir.join("sky.toml")) else {
        return String::new();
    };
    let mut out = String::new();
    let mut keep = false;
    for line in toml.lines() {
        let l = line.trim();
        if l.starts_with('[') {
            let name = l
                .trim_start_matches('[')
                .split(']')
                .next()
                .unwrap_or("")
                .trim();
            keep = BACKEND_RUNTIME_SECTIONS.contains(&name);
            if keep {
                out.push_str(&format!("\n[{name}]\n"));
            }
            continue;
        }
        if keep && !l.is_empty() && !l.starts_with('#') {
            out.push_str(l);
            out.push('\n');
        }
    }
    out
}

fn emit_live_store_section(project_dir: &Path) -> String {
    let Ok(toml) = std::fs::read_to_string(project_dir.join("sky.toml")) else {
        return String::new();
    };
    let mut in_live = false;
    let mut lines: Vec<String> = Vec::new();
    for line in toml.lines() {
        let l = line.trim();
        if l.starts_with('[') {
            in_live = l == "[live]";
            continue;
        }
        if !in_live {
            continue;
        }
        let key = l.split('=').next().unwrap_or("").trim();
        if (key == "store" || key == "storePath") && l.contains('=') {
            lines.push(l.to_string());
        }
    }
    if lines.is_empty() {
        return String::new();
    }
    format!("\n[live]\n{}\n", lines.join("\n"))
}

/// Copy the project's fetched external-dependency trees (`.skydeps/` Sky sources,
/// `sky-ffi/` Go FFI surface) and its own `native/` extension tree (native
/// Swift/Kotlin/Java + entitlement/manifest fragments) into a generated project,
/// so `sky build --target` run there can rebuild the same imports AND link the
/// same native code. No-op for trees that don't exist (a dep-free app).
fn propagate_deps(project_dir: &Path, gen_dir: &Path) -> Result<(), String> {
    for tree in [".skydeps", "sky-ffi", "native"] {
        let from = project_dir.join(tree);
        if from.is_dir() {
            copy_tree(&from, &gen_dir.join(tree))?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Codec registry + copy-closure helpers (§14 #2).
// ---------------------------------------------------------------------------

/// Read the project's record + union declarations from `mods` into a
/// [`ProjectShapes`] — the raw material the codec resolver uses to AUTO-DERIVE a
/// record codec (§14 #2, option B). Reads the CST only (no lowering), so a record
/// alias's field kinds and a union's constructors are recovered without touching
/// the type solver.
/// The Sky DEPENDENCY modules in `db` (`[dependencies]` packages, path or
/// registry): every loaded module that is neither one of the project's own
/// (`check_ids`) nor in the reserved stdlib namespaces.
/// The modules whose record and union shapes the codec resolver may name: the
/// Sky dependency packages, and every stdlib module a project module imports.
/// A stdlib record alias (`Std.Auth.Passkey.Challenge`) in a Msg then crosses
/// the wire with an auto-derived codec, as a dependency's record does. Before
/// v0.34.0 the stdlib was left out, so its records reached the resolver as an
/// anonymous row and the split refused them ("no codec for an anonymous
/// record").
fn shape_modules(db: &SkyDatabase, check_ids: &[ModuleId]) -> Vec<ModuleId> {
    let mut out = dependency_modules(db, check_ids);
    let mut seen: HashSet<ModuleId> = out.iter().copied().collect();
    for m in check_ids {
        let p = db.module_parse(*m);
        for imp in collect_imports(&p.tree(), &p.syntax().text().to_string()) {
            if !hir::is_reserved_sky_namespace(&imp.module_path) {
                continue;
            }
            if let Some(id) = db.module_by_name(&imp.module_path) {
                if seen.insert(id) {
                    out.push(id);
                }
            }
        }
    }
    out
}

fn dependency_modules(db: &SkyDatabase, check_ids: &[ModuleId]) -> Vec<ModuleId> {
    let own: HashSet<ModuleId> = check_ids.iter().copied().collect();
    db.module_ids()
        .into_iter()
        .filter(|m| !own.contains(m))
        .filter(|m| !hir::is_reserved_sky_namespace(db.module_name(*m)))
        .collect()
}

fn build_project_shapes(
    db: &SkyDatabase,
    mods: &[ModuleId],
    deps: &[ModuleId],
    entry_module: &str,
) -> ProjectShapes {
    use syntax::ast::Decl;
    use ty::TyDb;
    let world = db.type_world();
    // Pass 1: every record alias (key, module, syntax, source-surface fields)
    // and every union's constructor table, keyed by the qualified name.
    struct RawRecord {
        key: String,
        module: ModuleId,
        syntax: syntax::SyntaxNode,
        surfaces: Vec<(String, String)>,
    }
    let mut raw_records: Vec<RawRecord> = Vec::new();
    let mut unions: HashMap<String, Vec<(String, bool)>> = HashMap::new();
    let mut by_bare: HashMap<String, Vec<String>> = HashMap::new();
    let mut project_modules: HashSet<String> = HashSet::new();
    let mut external_modules: HashSet<String> = HashSet::new();
    let mut ctor_args_raw: Vec<(String, String, Vec<String>)> = Vec::new();
    let mut external_keys: HashSet<String> = HashSet::new();
    let mut union_modules: HashMap<String, (ModuleId, String)> = HashMap::new();
    for (&mid, external) in mods
        .iter()
        .map(|m| (m, false))
        .chain(deps.iter().map(|m| (m, true)))
    {
        let mname = db.module_name(mid).to_string();
        // A stdlib module (shape_modules) adds its types under their
        // qualified keys only: its bare names and constructor names never
        // make a project's own bare name or constructor ambiguous.
        let stdlib = hir::is_reserved_sky_namespace(&mname);
        let add_bare = |by_bare: &mut HashMap<String, Vec<String>>, name: String, key: String| {
            if !stdlib || !by_bare.contains_key(&name) {
                by_bare.entry(name).or_default().push(key);
            }
        };
        if external {
            external_modules.insert(mname.clone());
        } else {
            project_modules.insert(mname.clone());
        }
        let parse = db.module_parse(mid);
        let file = parse.tree();
        let src = parse.syntax().text().to_string();
        for d in file.decls() {
            match d {
                Decl::Alias(a) => {
                    let Some(name) = a.name().map(|n| n.text().to_string()) else {
                        continue;
                    };
                    let Some(fields) = record_alias_fields(&a, &src) else {
                        continue; // not a record alias (e.g. `type alias Id = Int`)
                    };
                    let key = ty::nominal::qualify(&mname, &name);
                    add_bare(&mut by_bare, name, key.clone());
                    if external {
                        external_keys.insert(key.clone());
                    }
                    raw_records.push(RawRecord {
                        key,
                        module: mid,
                        syntax: a.syntax().clone(),
                        surfaces: fields.into_iter().map(|(f, _, surf)| (f, surf)).collect(),
                    });
                }
                Decl::Union(u) => {
                    let Some(name) = u.name().map(|n| n.text().to_string()) else {
                        continue;
                    };
                    let ctors: Vec<(String, bool)> = u
                        .variants()
                        .iter()
                        .filter_map(|v| {
                            let cn = v.name()?.text().to_string();
                            let arg_texts: Vec<String> = v
                                .syntax()
                                .children()
                                .filter_map(syntax::ast::Type::cast)
                                .map(|t| t.syntax().text().to_string().trim().to_string())
                                .collect();
                            if !stdlib {
                                ctor_args_raw.push((cn.clone(), mname.clone(), arg_texts));
                            }
                            let nullary = v
                                .syntax()
                                .children()
                                .filter_map(syntax::ast::Type::cast)
                                .next()
                                .is_none();
                            Some((cn, nullary))
                        })
                        .collect();
                    let key = ty::nominal::qualify(&mname, &name);
                    add_bare(&mut by_bare, name, key.clone());
                    if external {
                        external_keys.insert(key.clone());
                    }
                    union_modules.insert(key.clone(), (mid, mname.clone()));
                    unions.insert(key, ctors);
                }
                _ => {}
            }
        }
    }
    let record_keys: HashSet<String> = raw_records.iter().map(|r| r.key.clone()).collect();
    // A field's RESOLVED type names its target by key (the resolver's own
    // identity); a bare name resolves only when unique.
    let lookup = |n: &str| -> Option<String> {
        if n.contains('.') {
            return (record_keys.contains(n) || unions.contains_key(n)).then(|| n.to_string());
        }
        match by_bare.get(n) {
            Some(keys) if keys.len() == 1 => Some(keys[0].clone()),
            _ => None,
        }
    };
    // Pass 2: classify each record field from its RESOLVED type (resolved in
    // the declaring module), and build the field-SET → unique-key index.
    let mut records: HashMap<String, Vec<(String, FieldKind)>> = HashMap::new();
    let mut generic_records: HashMap<String, GenericRecord> = HashMap::new();
    let mut by_fields_multi: HashMap<BTreeSet<String>, Vec<String>> = HashMap::new();
    let mut record_field_tys: HashMap<String, Vec<(String, ty::Ty)>> = HashMap::new();
    for raw in raw_records {
        let resolved = world.record_alias_fields_resolved(db, raw.module, &raw.syntax);
        let params = alias_type_params(&raw.syntax);
        if !params.is_empty() {
            generic_records.insert(
                raw.key.clone(),
                GenericRecord {
                    params,
                    fields: resolved
                        .iter()
                        .map(|(n, t)| (n.clone(), world.expand_ty(t)))
                        .collect(),
                },
            );
        }
        let rmod = db.module_name(raw.module).to_string();
        record_field_tys.insert(
            raw.key.clone(),
            resolved
                .iter()
                .map(|(n, t)| (n.clone(), world.expand_ty_in_module(t, &rmod)))
                .collect(),
        );
        let set: BTreeSet<String> = raw.surfaces.iter().map(|(f, _)| f.clone()).collect();
        by_fields_multi
            .entry(set)
            .or_default()
            .push(raw.key.clone());
        let expand = |t: &ty::Ty| world.expand_ty_in_module(t, &rmod);
        let classified: Vec<(String, FieldKind)> = raw
            .surfaces
            .into_iter()
            .map(|(f, surface)| {
                let kind = match resolved.iter().find(|(n, _)| *n == f) {
                    Some((_, t)) => {
                        classify_field_kind(t, &surface, &lookup, &record_keys, &expand)
                    }
                    None => FieldKind::Unsupported(surface),
                };
                (f, kind)
            })
            .collect();
        records.insert(raw.key, classified);
    }
    // Each union constructor with arguments, with the default class of each
    // argument, read from the constructor's scheme (its argument types are
    // resolved and expanded in the union's module). A union with no nullary
    // constructor defaults to the first of these whose arguments all have a
    // default.
    let mut union_payloads: HashMap<String, Vec<(String, Vec<FieldKind>)>> = HashMap::new();
    for (key, ctors) in &unions {
        let Some((umid, umod)) = union_modules.get(key) else {
            continue;
        };
        let expand = |t: &ty::Ty| world.expand_ty_in_module(t, umod);
        let mut out = Vec::new();
        for (cn, nullary) in ctors {
            if *nullary {
                continue;
            }
            let def = hir::SkyDb::intern_def(db, *umid, &base::Name::new(cn), hir::DefKind::Ctor);
            let args: Vec<FieldKind> = match world.ctors_by_def().get_scheme(&def) {
                Some(scheme) => {
                    let mut t = &scheme.ty;
                    let mut args = Vec::new();
                    while let ty::Ty::Fun(a, b) = t {
                        args.push(classify_field_kind(
                            a,
                            &render_ty(a),
                            &lookup,
                            &record_keys,
                            &expand,
                        ));
                        t = b;
                    }
                    args
                }
                None => vec![FieldKind::Unsupported(cn.clone())],
            };
            out.push((cn.clone(), args));
        }
        union_payloads.insert(key.clone(), out);
    }
    // A field set held by several records keeps them all; `record_for_row`
    // tells them apart by field types. PROJECT records win over dependency
    // records (the project's own types are the ones its code builds): when
    // any project record holds the set, the dependency records drop out.
    let record_by_fields: HashMap<BTreeSet<String>, Vec<String>> = by_fields_multi
        .into_iter()
        .map(|(set, keys)| {
            let own: Vec<String> = keys
                .iter()
                .filter(|k| !external_keys.contains(*k))
                .cloned()
                .collect();
            let mut keep = if own.is_empty() { keys } else { own };
            keep.sort();
            (set, keep)
        })
        .collect();
    // The record each Msg constructor argument names. A bare name resolves in
    // the declaring module first, then by a unique bare name. A constructor
    // name declared by more than one union gives no hint.
    let mut ctor_arg_records: HashMap<String, Vec<Option<String>>> = HashMap::new();
    let mut ctor_seen: HashMap<String, usize> = HashMap::new();
    for (cn, cmod, texts) in ctor_args_raw {
        *ctor_seen.entry(cn.clone()).or_default() += 1;
        let args = texts
            .iter()
            .map(|t| {
                if t.is_empty() || !t.chars().all(|c| c.is_alphanumeric() || c == '_') {
                    return None;
                }
                let own = ty::nominal::qualify(&cmod, t);
                if record_keys.contains(&own) {
                    return Some(own);
                }
                lookup(t).filter(|k| record_keys.contains(k))
            })
            .collect();
        ctor_arg_records.insert(cn, args);
    }
    ctor_arg_records.retain(|cn, _| ctor_seen.get(cn) == Some(&1));
    ProjectShapes {
        records,
        record_by_fields,
        record_field_tys,
        ctor_arg_records,
        unions,
        union_payloads,
        by_bare,
        external_modules,
        project_modules,
        generic_records,
        entry_module: entry_module.to_string(),
    }
}

/// The type parameters an alias declares (`type alias Paged a = …` → `["a"]`).
fn alias_type_params(alias: &syntax::SyntaxNode) -> Vec<String> {
    alias
        .children()
        .find(|c| c.kind() == syntax::SyntaxKind::TypeVarList)
        .map(|list| {
            list.children_with_tokens()
                .filter_map(|e| e.into_token())
                .filter(|t| t.kind() == syntax::SyntaxKind::LowerIdent)
                .map(|t| t.text().to_string())
                .collect()
        })
        .unwrap_or_default()
}

/// Bind each of `params` that occurs in the generic type `g` to the matching
/// part of the solved type `c`. A part whose shape differs is skipped: the
/// parameter may still be bound through another field.
fn bind_type_params(g: &ty::Ty, c: &ty::Ty, params: &[String], out: &mut HashMap<String, ty::Ty>) {
    // One level per level of the tree it walks: grow the stack on demand.
    base::ensure_stack(|| match (g, c) {
        (ty::Ty::Var(v), _) if params.iter().any(|p| p == v.as_str()) => {
            out.entry(v.as_str().to_string())
                .or_insert_with(|| c.clone());
        }
        (ty::Ty::App(_, gs), ty::Ty::App(_, cs)) | (ty::Ty::Tuple(gs), ty::Ty::Tuple(cs))
            if gs.len() == cs.len() =>
        {
            for (g, c) in gs.iter().zip(cs) {
                bind_type_params(g, c, params, out);
            }
        }
        (ty::Ty::Fun(ga, gb), ty::Ty::Fun(ca, cb)) => {
            bind_type_params(ga, ca, params, out);
            bind_type_params(gb, cb, params, out);
        }
        (ty::Ty::Record(gf, _), ty::Ty::Record(cf, _)) => {
            for (n, g) in gf {
                if let Some((_, c)) = cf.iter().find(|(m, _)| m == n) {
                    bind_type_params(g, c, params, out);
                }
            }
        }
        _ => {}
    })
}

/// The declared fields of a record-alias `type alias N = { … }` — each as
/// `(field-name, head-constructor, surface-text)`. `None` when the alias body is
/// not a record (a `List`/function/primitive alias).
fn record_alias_fields(
    a: &syntax::ast::AliasDecl,
    src: &str,
) -> Option<Vec<(String, Option<String>, String)>> {
    let mut ty = a.ty()?;
    while let syntax::ast::Type::Paren(p) = &ty {
        ty = p.syntax().children().find_map(syntax::ast::Type::cast)?;
    }
    let rec = match ty {
        syntax::ast::Type::Record(r) => r,
        _ => return None,
    };
    let mut out: Vec<(String, Option<String>, String)> = Vec::new();
    for f in rec
        .syntax()
        .children()
        .filter(|c| c.kind() == SyntaxKind::TypeRecordField)
    {
        let Some(fname) = f
            .children_with_tokens()
            .filter_map(|e| e.into_token())
            .find(|t| t.kind() == SyntaxKind::LowerIdent)
            .map(|t| t.text().to_string())
        else {
            continue;
        };
        let fty = f.children().find_map(syntax::ast::Type::cast);
        let head = fty.as_ref().and_then(type_head_name);
        let surface = fty
            .as_ref()
            .map(|t| slice(src, t.syntax()).trim().to_string())
            .unwrap_or_else(|| "?".to_string());
        out.push((fname, head, surface));
    }
    Some(out)
}

/// The head (outermost) constructor NAME of a CST type, tail-normalised
/// (`List Todo` → `List`, `Maybe (List X)` → `Maybe`, `Types.Foo` → `Foo`).
/// `None` for a function / tuple / var / unit / inline-record head.
fn type_head_name(t: &syntax::ast::Type) -> Option<String> {
    use syntax::ast::Type;
    match t {
        Type::App(a) => a
            .syntax()
            .children()
            .find_map(Type::cast)
            .and_then(|inner| type_head_name(&inner)),
        Type::Paren(p) => p
            .syntax()
            .children()
            .find_map(Type::cast)
            .and_then(|inner| type_head_name(&inner)),
        Type::Con(_) | Type::Qual(_) => t
            .syntax()
            .descendants_with_tokens()
            .filter_map(|e| e.into_token())
            .filter(|tok| tok.kind() == SyntaxKind::UpperIdent)
            .last()
            .map(|tok| tok.text().to_string()),
        _ => None,
    }
}

/// Classify one record field's RESOLVED type into its blank default class.
/// `lookup` maps a type name to the record / union key it declares. `expand`
/// expands a type through the alias table, in the declaring module's scope:
/// a field of an alias type (`type alias Count = Int`, `type alias Total =
/// Count`, an alias another module declares) takes the class of the type the
/// aliases stand for. v0.33.0: the alias was classified by its own name, which
/// names neither a record nor a union, so an `Int` alias (and a `Dict`, which
/// had no class) had no default and the record had no codec.
fn classify_field_kind(
    t: &ty::Ty,
    surface: &str,
    lookup: &dyn Fn(&str) -> Option<String>,
    records: &HashSet<String>,
    expand: &dyn Fn(&ty::Ty) -> ty::Ty,
) -> FieldKind {
    classify_field_kind_at(t, surface, lookup, records, expand, 0)
}

fn classify_field_kind_at(
    t: &ty::Ty,
    surface: &str,
    lookup: &dyn Fn(&str) -> Option<String>,
    records: &HashSet<String>,
    expand: &dyn Fn(&ty::Ty) -> ty::Ty,
    depth: usize,
) -> FieldKind {
    if depth > 64 {
        return FieldKind::Unsupported(surface.to_string());
    }
    let inner = |t: &ty::Ty| -> FieldKind {
        classify_field_kind_at(t, &render_ty(t), lookup, records, expand, depth + 1)
    };
    match t {
        ty::Ty::Unit => FieldKind::Unit,
        ty::Ty::Tuple(items) => FieldKind::Tuple(items.iter().map(inner).collect()),
        ty::Ty::Record(fields, None) => FieldKind::Inline(
            fields
                .iter()
                .map(|(n, t)| (n.as_str().to_string(), inner(t)))
                .collect(),
        ),
        ty::Ty::App(name, args) => {
            let full = name.as_str();
            if let Some(k) = lookup(full) {
                return if records.contains(&k) {
                    FieldKind::Record(k)
                } else {
                    FieldKind::Union(k)
                };
            }
            // A builtin or stdlib kernel type: named bare, or through its
            // stdlib home (`Sky.Core.Maybe.Maybe`). A project alias that
            // happens to be named `Dict` is qualified by its own module and
            // expands below.
            let stdlib =
                !full.contains('.') || full.starts_with("Sky.") || full.starts_with("Std.");
            if stdlib {
                let kind = match (tail_seg(full), args.len()) {
                    ("String", 0) => Some(FieldKind::Str),
                    ("Int", 0) => Some(FieldKind::Int),
                    ("Float", 0) => Some(FieldKind::Float),
                    ("Bool", 0) => Some(FieldKind::Bool),
                    ("Char", 0) => Some(FieldKind::Char),
                    ("List", 1) => Some(FieldKind::ListLike),
                    ("Maybe", 1) => Some(FieldKind::MaybeLike),
                    ("Dict", 2) => Some(FieldKind::DictLike),
                    ("Set", 1) => Some(FieldKind::SetLike),
                    _ => None,
                };
                if let Some(kind) = kind {
                    return kind;
                }
            }
            // An alias: classify what it stands for.
            let expanded = expand(t);
            if !matches!(expanded, ty::Ty::Error) && expanded != *t {
                return classify_field_kind_at(
                    &expanded,
                    surface,
                    lookup,
                    records,
                    expand,
                    depth + 1,
                );
            }
            FieldKind::Unsupported(surface.to_string())
        }
        _ => FieldKind::Unsupported(surface.to_string()),
    }
}

/// Scan `mods` (the entry module + every PURE sibling project module) for the
/// project's own zero-arg `Codec <T>` bindings. Each binding records the module
/// it lives in, so the generator can decide whether to COPY it into `Shared`
/// (entry-module codecs) or reference it via an `import` (sibling-module codecs).
fn build_codec_registry(db: &SkyDatabase, mods: &[ModuleId], entry: ModuleId) -> Vec<CodecBinding> {
    let mut out: Vec<CodecBinding> = Vec::new();
    let user_mods: HashSet<ModuleId> = mods
        .iter()
        .copied()
        .chain(dependency_modules(db, mods))
        .collect();
    for &mid in mods {
        let resolved = db.resolve(mid);
        let parse = db.module_parse(mid);
        let file = parse.tree();
        let src = parse.syntax().text().to_string();
        for td in &resolved.top_defs {
            let Some(body) = db.elaborated_body_of(mid, td.def) else {
                continue;
            };
            let body: &hir::Body = &body;
            // Only a zero-arg value binding IS a `Codec <T>` value (a function
            // `mkCodec : X -> Codec Y` is not directly referenceable as a codec).
            if !body.params.is_empty() {
                continue;
            }
            let typer = ty::Typer::new(db);
            // A def whose signature is a function, a record, a tuple or the
            // unit type is not a `Codec <T>` binding: its body's result has
            // the signature's type. Skip it
            // without typing its body (#350): the `infer` memo keeps every
            // body it types for the whole split, and a point-free def
            // (`stampK = \m -> …` over the app's `Model`) holds the `Model` in
            // its own table, so typing every zero-arg def kept one copy of
            // the `Model` per def.
            if typer.value_sig_head(td.def) == Some(ty::SigHead::Structural) {
                continue;
            }
            let result = typer.body_types(mid, td.def, body).result();
            if let Some(ty::Ty::App(name, args)) = &result {
                if tail_seg(name.as_str()) == "Codec" && args.len() == 1 {
                    let bname = td.name.as_str().to_string();
                    // Prefer the user's declared surface (`Codec (List Todo)` →
                    // `List Todo`); fall back to the solved (alias-expanded) type.
                    // Each project type the annotation names is spelt the way
                    // generated code names it (`SpaTy_<Mod>_.<Name>`), so the
                    // surface means the same type in `Shared` as in `mid`.
                    let surface = file
                        .decls()
                        .find(|d| {
                            decl_name(d).as_deref() == Some(bname.as_str())
                                && decl_kind(d) == DeclKind::TypeAnno
                        })
                        .and_then(|d| {
                            let r = d.syntax().text_range();
                            let range = (usize::from(r.start()), usize::from(r.end()));
                            let anno = qualify_type_refs(db, mid, &src, range, &|owner, name| {
                                if !user_mods.contains(&owner) {
                                    None
                                } else if owner == entry {
                                    Some(name.to_string())
                                } else {
                                    Some(format!(
                                        "{}.{name}",
                                        external_alias(db.module_name(owner))
                                    ))
                                }
                            });
                            codec_arg_surface(&anno)
                        });
                    let reference = if mid == entry {
                        bname.clone()
                    } else {
                        format!("{}.{bname}", external_alias(db.module_name(mid)))
                    };
                    out.push(CodecBinding {
                        name: bname,
                        def: td.def,
                        module: mid,
                        coded_ty: args[0].clone(),
                        surface,
                        reference,
                    });
                }
            }
        }
    }
    out
}

/// The text `src[range]` of module `m` with each type-name occurrence the
/// resolver records in it (`type_occs`) replaced by `name_for(owner, name)`,
/// qualifier included (`S.Point` is one occurrence). An occurrence whose
/// `name_for` is `None` (a stdlib type, a builtin) keeps its text.
fn qualify_type_refs(
    db: &SkyDatabase,
    m: ModuleId,
    src: &str,
    range: (usize, usize),
    name_for: &dyn Fn(ModuleId, &str) -> Option<String>,
) -> String {
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    for (a, b, _written, owner, tname) in type_occs_in(db, m, src, &[range]) {
        if let Some(n) = name_for(owner, &tname) {
            edits.push((a, b, n));
        }
    }
    let mut out = src.get(range.0..range.1).unwrap_or("").to_string();
    edits.sort_by(|x, y| y.0.cmp(&x.0));
    for (a, b, n) in edits {
        out.replace_range(a - range.0..b - range.0, &n);
    }
    out
}

/// The type-name occurrences of module `m` inside the byte `ranges` of its
/// source `src`, from the resolver (`type_occs`): (start including any
/// qualifier, end, the text as written, the declaring module, the type's own
/// name). A builtin (the sentinel module) is left out; a type `m` declares
/// itself is kept.
fn type_occs_in(
    db: &SkyDatabase,
    m: ModuleId,
    src: &str,
    ranges: &[(usize, usize)],
) -> Vec<(usize, usize, String, ModuleId, String)> {
    let mut out = Vec::new();
    let bytes = src.as_bytes();
    for occ in &db.resolve(m).type_occs {
        let (a, b) = (occ.span.range.0 as usize, occ.span.range.1 as usize);
        if !ranges.iter().any(|(s, e)| a >= *s && b <= *e) {
            continue;
        }
        let Some(loc) = db.def_loc(occ.con) else {
            continue;
        };
        // Builtin and kernel-implicit types live in the sentinel module
        // `ModuleId(u32::MAX)`, which is not a real module.
        if loc.module.index() == u32::MAX {
            continue;
        }
        // The occurrence span covers the type's own name; a qualifier (`S.`
        // in `S.Point`) sits right before it. A span that starts at the
        // whitespace before the name keeps that whitespace.
        let mut start = a;
        while start < b && bytes[start].is_ascii_whitespace() {
            start += 1;
        }
        while start > 0 && bytes[start - 1] == b'.' {
            let mut q = start - 1;
            while q > 0 && (bytes[q - 1].is_ascii_alphanumeric() || bytes[q - 1] == b'_') {
                q -= 1;
            }
            if q == start - 1 || !bytes[q].is_ascii_uppercase() {
                break;
            }
            start = q;
        }
        let written = src.get(start..b).unwrap_or("").to_string();
        out.push((start, b, written, loc.module, occ.name.as_str().to_string()));
    }
    out
}

/// Extract the `T` surface from a `<name> : Codec <T>` annotation, dropping one
/// layer of enclosing parentheses (`todoListCodec : Codec (List Todo)` →
/// `List Todo`). Returns `None` if the annotation is not a `Codec <T>` shape.
fn codec_arg_surface(anno: &str) -> Option<String> {
    let rhs = anno.split_once(':')?.1.trim();
    // `Codec T` or the qualified `Codec.Codec T`; not a longer name that only
    // starts with `Codec` (`CodecFor T`).
    let after = ["Codec.Codec", "Codec"].iter().find_map(|head| {
        rhs.strip_prefix(head)
            .filter(|rest| rest.starts_with([' ', '(']))
    })?;
    let s = after.trim();
    // Strip a single fully-enclosing pair of parens.
    let s = if s.starts_with('(') && s.ends_with(')') {
        let inner = &s[1..s.len() - 1];
        // only strip if the parens are balanced as one group
        if paren_balanced_single_group(inner) {
            inner.trim().to_string()
        } else {
            s.to_string()
        }
    } else {
        s.to_string()
    };
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// True if `inner` never drops to depth 0 before its end — i.e. the stripped
/// outer parens were a single enclosing group, not `(A) (B)`.
fn paren_balanced_single_group(inner: &str) -> bool {
    let mut depth = 0i32;
    for c in inner.chars() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0
}

/// The transitive, project-local, PURE value-def closure of the codec bindings
/// the wire references, GROUPED by the module that declares each def. Only defs
/// living in `copy_mods` are copied (a def in a pure sibling is reached via an
/// `import`, not a copy, and is skipped here — the historical entry-only
/// behaviour, now generalised to the entry PLUS the mixed modules that own a
/// referenced codec).
///
/// Fails closed: if a referenced codec's transitive closure reaches a
/// SERVER-TAINTED def (in a `copy_mods` module), that codec cannot be copied
/// without dragging an effect into `Shared` — so the whole split is refused with
/// the same actionable "no codec" wording, rather than emit a `Shared` that
/// would not compile or that would leak. `tainted_by_module` maps a module name
/// to its server-tainted top-level binding names.
fn compute_value_copy(
    db: &SkyDatabase,
    copy_mods: &BTreeSet<ModuleId>,
    registry: &[CodecBinding],
    needed: &BTreeSet<String>,
    tainted_by_module: &HashMap<String, HashSet<String>>,
) -> Result<BTreeMap<ModuleId, BTreeSet<String>>, String> {
    let mut result: BTreeMap<ModuleId, BTreeSet<String>> = BTreeMap::new();
    let mut work: Vec<DefId> = registry
        .iter()
        .filter(|b| needed.contains(&b.name))
        .map(|b| b.def)
        .collect();
    let mut seen: HashSet<DefId> = HashSet::new();
    while let Some(d) = work.pop() {
        if !seen.insert(d) {
            continue;
        }
        let Some(loc) = db.def_loc(d) else {
            continue;
        };
        // A def in a module we do not copy from (a pure sibling, or an unrelated
        // module) is reached via an import, not a copy — skip it.
        if !copy_mods.contains(&loc.module) {
            continue;
        }
        let name = loc.name.as_str().to_string();
        let mname = db.module_name(loc.module).to_string();
        // A copied codec's closure that reaches a server-tainted def is NOT
        // eligible — copying it would drag the effect into `Shared`. Fail closed.
        if tainted_by_module
            .get(&mname)
            .map(|s| s.contains(&name))
            .unwrap_or(false)
        {
            return Err(format!(
                "no codec: a referenced `Codec` binding reaches the server-tainted def `{name}` in module `{mname}`, so it cannot be copied into `Shared` without leaking a server effect into the wasm frontend. Move the codec (and its pure helpers) into a module that runs no effect, or reduce the wire field to a primitive / `List` / `Maybe`."
            ));
        }
        result.entry(loc.module).or_default().insert(name);
        for c in spa_partition::body_def_callees(db, loc.module, d) {
            if !seen.contains(&c) {
                work.push(c);
            }
        }
    }
    Ok(result)
}

/// The project type declarations (aliases + unions) by name.
fn project_type_decls(file: &SourceFile) -> HashMap<String, syntax::ast::Decl> {
    let mut out: HashMap<String, syntax::ast::Decl> = HashMap::new();
    for d in file.decls() {
        if matches!(decl_kind(&d), DeclKind::Alias | DeclKind::Union) {
            if let Some(n) = decl_name(&d) {
                out.insert(n, d);
            }
        }
    }
    out
}

/// Every `UpperIdent` token under a node (type names a decl mentions).
fn upper_idents(node: &syntax::SyntaxNode) -> Vec<String> {
    node.descendants_with_tokens()
        .filter_map(|e| e.into_token())
        .filter(|t| t.kind() == SyntaxKind::UpperIdent)
        .map(|t| t.text().to_string())
        .collect()
}

/// The transitive set of project type declarations the wire drags in: seeded
/// from the wire field types + the copied codec bodies, closed over each copied
/// type declaration's own referenced type names.
fn compute_type_copy(
    file: &SourceFile,
    project_types: &HashMap<String, syntax::ast::Decl>,
    seed: &BTreeSet<String>,
    copied_values: &BTreeSet<String>,
) -> BTreeSet<String> {
    let mut result: BTreeSet<String> = BTreeSet::new();
    let mut work: Vec<String> = Vec::new();
    for n in seed {
        if project_types.contains_key(n) {
            work.push(n.clone());
        }
    }
    // A copied codec body (`Codec.object Todo …`) names its record type.
    for d in file.decls() {
        if is_value_decl(&d) {
            if let Some(n) = decl_name(&d) {
                if copied_values.contains(&n) {
                    for u in upper_idents(d.syntax()) {
                        if project_types.contains_key(&u) {
                            work.push(u);
                        }
                    }
                }
            }
        }
    }
    while let Some(n) = work.pop() {
        if !result.insert(n.clone()) {
            continue;
        }
        if let Some(decl) = project_types.get(&n) {
            for u in upper_idents(decl.syntax()) {
                if project_types.contains_key(&u) && !result.contains(&u) {
                    work.push(u);
                }
            }
        }
    }
    result
}

/// The verbatim source of the copied declarations, in source order (each copied
/// name's type-annotation AND value declaration are emitted, as both match by
/// name).
fn render_copied_decls(file: &SourceFile, src: &str, copied: &HashSet<String>) -> String {
    let mut out = String::new();
    for d in file.decls() {
        if let Some(n) = decl_name(&d) {
            if copied.contains(&n) {
                out.push_str(slice(src, d.syntax()).trim_end());
                out.push_str("\n\n\n");
            }
        }
    }
    out
}

/// The `exposing` entries for the copied declarations (a union exports `(..)`).
fn copied_exposing_list(
    project_types: &HashMap<String, syntax::ast::Decl>,
    copied_types: &BTreeSet<String>,
    copied_values: &BTreeSet<String>,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in copied_types {
        let is_union = project_types
            .get(t)
            .map(|d| decl_kind(d) == DeclKind::Union)
            .unwrap_or(false);
        out.push(if is_union {
            format!("{t}(..)")
        } else {
            t.clone()
        });
    }
    for v in copied_values {
        out.push(v.clone());
    }
    out
}

/// Shared's imports: the input's imports (a server-only stdlib module's goes
/// through the usage gate on the finished `Shared`), minus the `Std.Spa`
/// framework (Shared is pure wire types + codecs), any **backend-only** project
/// module (whose effects must never reach the wasm client) and every other
/// project module, with Prelude guaranteed present. A project module `Shared`
/// names is imported under its generated `SpaTy_` alias once the text is final
/// (`finish_type_refs` in [`generate_inner`]), never `exposing (..)`: two
/// modules that export one name (`P1.Matched`, `P2.Matched`) would make every
/// bare use ambiguous (`[E1012]`).
fn shared_import_lines(
    imports: &[ImportInfo],
    backend_only: &HashSet<String>,
    project_siblings: &HashSet<String>,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for i in imports {
        // A server-only stdlib module's import is kept here: the usage gate
        // (`drop_dangling_sibling_imports`) on the finished `Shared` drops it
        // unless a copied type or codec still names something it binds.
        if i.module_path.rsplit('.').next() == Some("Spa") {
            continue;
        }
        if backend_only.contains(&i.module_path) {
            continue;
        }
        // Drop EVERY project sibling module import: `Shared` names a project
        // module only through its `SpaTy_` alias. Carrying the entry's sibling
        // imports (`import Data`, `import Routes`, `import State`) is both
        // unnecessary and unsound — those modules may import the `Msg`
        // module, whose frontend copy imports `Shared` for the injected
        // `Applied<Msg>` variants (GAP-A): a `Shared` → sibling → `Msg` →
        // `Shared` cycle (E1010).
        if project_siblings.contains(&i.module_path) {
            continue;
        }
        out.push(i.text.clone());
    }
    if !imports.iter().any(|i| i.module_path == "Sky.Core.Prelude") {
        out.insert(0, "import Sky.Core.Prelude exposing (..)".to_string());
    }
    out
}

/// `text` with every `SpaTy_<Mod>_.` qualifier whose alias is in `owned`
/// removed: `Shared` declares those types itself (it copies them from a module
/// it cannot import), so it, and every module that reads them from `Shared`,
/// names them bare.
/// `text` with every `from` (a qualified name, `SpaTy_Data_.sessionCodec`)
/// that ends at an identifier boundary replaced by `to`.
fn rename_qualified_word(text: &str, from: &str, to: &str) -> String {
    let bytes = text.as_bytes();
    let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let mut out = String::with_capacity(text.len());
    let mut at = 0usize;
    while let Some(rel) = text[at..].find(from) {
        let s = at + rel;
        let e = s + from.len();
        let starts = s == 0 || !(ident(bytes[s - 1]) || bytes[s - 1] == b'.');
        let ends = e >= bytes.len() || !ident(bytes[e]);
        out.push_str(&text[at..s]);
        out.push_str(if starts && ends { to } else { from });
        at = e;
    }
    out.push_str(&text[at..]);
    out
}

fn strip_owned_qualifiers(text: &str, owned: &[String]) -> String {
    let mut out = text.to_string();
    for alias in owned {
        let q = format!("{alias}.");
        if out.contains(&q) {
            out = out.replace(&q, "");
        }
    }
    out
}

/// Every generated `SpaTy_<Mod>_` alias `text` uses as a qualifier.
fn spaty_aliases_in(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let bytes = text.as_bytes();
    let mut from = 0usize;
    while let Some(rel) = text[from..].find("SpaTy_") {
        let at = from + rel;
        let mut end = at;
        while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
            end += 1;
        }
        let boundary = at == 0 || !(bytes[at - 1].is_ascii_alphanumeric() || bytes[at - 1] == b'_');
        if boundary && bytes.get(end) == Some(&b'.') && text[at..end].ends_with('_') {
            out.insert(text[at..end].to_string());
        }
        from = end.max(at + 1);
    }
    out
}

/// `src` with `lines` (whole `import` statements) added after its last import
/// statement (a multi-line `exposing` list included), skipping a line it has.
fn add_import_lines(src: &str, lines: &[String]) -> String {
    let to_add: Vec<&str> = lines
        .iter()
        .map(|l| l.as_str())
        .filter(|l| !src.lines().any(|x| x.trim() == l.trim()))
        .collect();
    if to_add.is_empty() {
        return src.to_string();
    }
    let block = to_add.join("\n");
    let insert_at = src
        .match_indices("\nimport ")
        .last()
        .map(|(i, _)| import_stmt_end(src, i + 1))
        .or_else(|| src.find('\n'));
    match insert_at {
        Some(pos) => format!("{}\n{block}{}", &src[..pos], &src[pos..]),
        None => format!("{src}\n{block}\n"),
    }
}

/// The GENERATED wire names `Shared` publishes for each server branch: the
/// per-branch `<Msg>Req` / `<Msg>Resp` records and their codecs. Every module
/// that consumes the wire (the entry's regenerated `update`, a sibling `update`,
/// the injected `Applied<Msg>` variants) references a subset of these, so they
/// are ALWAYS in a consumer's `import Shared exposing (…)` list — unlike the
/// COPIED user types, which a consumer may already read from their origin module.
fn generated_wire_names(server: &[(String, BranchIo)]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (name, _) in server.iter().filter(|(n, _)| n != INIT_RPC) {
        out.push(format!("{name}Req"));
        out.push(format!("{}ReqCodec", lower_first(name)));
        out.push(format!("{name}Resp"));
        out.push(format!("{}RespCodec", lower_first(name)));
    }
    out
}

/// True when `src` imports module `module_name` with an `exposing (..)` clause —
/// i.e. every name that module exports is in unqualified scope here. Used to
/// decide whether a copied name is still reachable from its origin in a consumer
/// (so it must NOT also be imported from `Shared`, which would be an ambiguous
/// double-import). An explicit `exposing (Foo)` import does NOT count: the split
/// strips copied names out of explicit lists, so the name is no longer reachable
/// through it.
fn imports_module_exposing_all(src: &str, module_name: &str) -> bool {
    for line in src.lines() {
        let t = line.trim_start();
        let Some(rest) = t.strip_prefix("import ") else {
            continue;
        };
        if rest.split_whitespace().next() != Some(module_name) {
            continue;
        }
        if let Some(open) = rest.find("exposing") {
            let after = &rest[open + "exposing".len()..];
            if let Some(lp) = after.find('(') {
                let inner = &after[lp + 1..];
                if let Some(rp) = inner.find(')') {
                    if inner[..rp].trim() == ".." {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// The `import Shared exposing (…)` clause a consumer module needs.
///
/// `Shared` publishes BOTH the generated wire names (always needed by a consumer
/// that touches the wire) AND copies of user types the wire references. A copied
/// name must be imported from `Shared` ONLY when the consumer has otherwise LOST
/// it, never when it still reads it from the type's origin module — importing the
/// same structural type from two places is an ambiguous double-import.
///
///   * A name whose origin is THIS module: needed iff `strips_self` (the entry /
///     a tainted subset strips its own copied decls, so it re-reads them from
///     `Shared`; the pure Msg module KEEPS its decls, so it does not).
///   * A name from another origin: needed iff this module does NOT still import
///     that origin via `exposing (..)` (an explicit import of the name was
///     stripped, so it is gone; a surviving `exposing (..)` still provides it).
///
/// A MOVED UNION (`moved_unions`) is handled separately from the structural
/// rule: `Shared` owns its single definition, so its origin no longer declares
/// it and `exposing (..)` cannot surface it. Any module that references the type
/// name OR one of its constructors therefore imports `Name(..)` from `Shared`
/// (the `(..)` brings the constructors so a `case`/construct still resolves).
///
/// Falls back to `exposing (..)` only when the resulting list is empty (a
/// server-less app whose `Shared` exports nothing), which is a valid header.
fn shared_expose_clause(
    module_src: &str,
    self_name: &str,
    copied_name_source: &BTreeMap<String, String>,
    generated: &[String],
    moved_unions: &BTreeMap<String, Vec<String>>,
    strips_self: bool,
) -> String {
    let mut names: Vec<String> = generated.to_vec();
    for (n, origin) in copied_name_source {
        // A moved union is imported via the `(..)` form below, never as a plain
        // structural name — skip it here so it is not added twice / bare.
        if moved_unions.contains_key(n) {
            continue;
        }
        let needed = if origin == self_name {
            strips_self
        } else {
            !imports_module_exposing_all(module_src, origin)
        };
        if needed {
            names.push(n.clone());
        }
    }
    for (u, words) in moved_unions {
        if words.iter().any(|w| module_mentions_word(module_src, w)) {
            names.push(format!("{u}(..)"));
        }
    }
    let mut seen: HashSet<String> = HashSet::new();
    names.retain(|n| seen.insert(n.clone()));
    if names.is_empty() {
        "import Shared exposing (..)".to_string()
    } else {
        format!("import Shared exposing ({})", names.join(", "))
    }
}

/// True when module source `src` mentions the identifier `word` at a token
/// boundary, ignoring `--` line comments. Used to decide whether a module copy
/// references a moved union (by its type name or a constructor) and so must
/// import it from `Shared`. A qualified reference (`Foo.word`) is NOT a match —
/// a moved union is imported UNQUALIFIED, so a dotted occurrence is a different
/// name (and a lowercase field like `.page` never collides with a `Page` type).
fn module_mentions_word(src: &str, word: &str) -> bool {
    if word.is_empty() {
        return false;
    }
    for line in src.lines() {
        // Drop a `--` line comment (a crude but safe over-approximation: a `--`
        // inside a string literal only causes us to MISS a mention, which at
        // worst omits an import the compiler would then flag — never a false
        // resolve). Keeps a comment-only mention from forcing a spurious import.
        let code = match line.find("--") {
            Some(i) => &line[..i],
            None => line,
        };
        let bytes = code.as_bytes();
        let mut start = 0usize;
        while let Some(rel) = code[start..].find(word) {
            let at = start + rel;
            let before = code[..at].chars().last();
            let after_idx = at + word.len();
            let after = code[after_idx..].chars().next();
            let ok_before = before
                .map(|c| !c.is_alphanumeric() && c != '_' && c != '.')
                .unwrap_or(true);
            let ok_after = after
                .map(|c| !c.is_alphanumeric() && c != '_')
                .unwrap_or(true);
            if ok_before && ok_after {
                return true;
            }
            // Advance past this occurrence (bytes are ASCII for identifiers).
            start = at + word.len().max(1);
            if start >= bytes.len() {
                break;
            }
        }
    }
    false
}

/// Drop, from a GENERATED module's own `exposing (…)` list, every value the
/// module no longer defines.
///
/// The split removes declarations from its copies (a server-tainted `head` from
/// the client half, a codec copied into `Shared`), and the header used to keep
/// listing them. That was a dangling export: before v0.25.19 it compiled and a
/// qualified use of the name lowered to `nil`; since v0.25.19 it is `[E1015]`.
/// A generated module must never expose a value it does not define, so every
/// rewrite that drops declarations passes its output through here. Types and
/// operators are left alone (an imported type may be re-exposed). A list that
/// ends up empty becomes `exposing (..)`, since `exposing ()` does not parse.
fn prune_own_exposing(src: &str) -> String {
    let parse = syntax::parse(src, base::FileId(0));
    let file = parse.tree();
    let Some(list) = file.module_header().and_then(|h| {
        h.syntax()
            .children()
            .find(|c| c.kind() == SyntaxKind::ExposingList)
    }) else {
        return src.to_string();
    };
    let defined: HashSet<String> = file
        .decls()
        .filter_map(|d| match d {
            syntax::ast::Decl::Value(v) => v.name().map(|t| t.text().to_string()),
            _ => None,
        })
        .collect();
    let items: Vec<syntax::SyntaxNode> = list
        .children()
        .filter(|c| {
            matches!(
                c.kind(),
                SyntaxKind::ExposedValue | SyntaxKind::ExposedType | SyntaxKind::ExposedOperator
            )
        })
        .collect();
    if items.is_empty() {
        return src.to_string(); // `exposing (..)`
    }
    let item_text = |n: &syntax::SyntaxNode| -> String {
        n.descendants_with_tokens()
            .filter_map(|e| e.into_token())
            .filter(|t| !t.kind().is_trivia())
            .map(|t| t.text().to_string())
            .collect::<Vec<_>>()
            .join("")
            .replace(',', ", ")
    };
    let mut dropped = false;
    let kept: Vec<String> = items
        .iter()
        .filter(|n| {
            if n.kind() != SyntaxKind::ExposedValue {
                return true;
            }
            let name = n
                .descendants_with_tokens()
                .filter_map(|e| e.into_token())
                .find(|t| t.kind() == SyntaxKind::LowerIdent)
                .map(|t| t.text().to_string());
            match name {
                Some(v) if !defined.contains(&v) => {
                    dropped = true;
                    false
                }
                _ => true,
            }
        })
        .map(item_text)
        .collect();
    if !dropped {
        return src.to_string();
    }
    let clause = if kept.is_empty() {
        "exposing (..)".to_string()
    } else {
        format!("exposing ({})", kept.join(", "))
    };
    let r = list.text_range();
    let (a, b) = (usize::from(r.start()), usize::from(r.end()));
    // The node's range carries the whitespace around the clause (the space
    // after the module name, the newline before the first import); keep both.
    let node_text = &src[a..b];
    let leading = &node_text[..node_text.len() - node_text.trim_start().len()];
    let trailing = &node_text[node_text.trim_end().len()..];
    format!("{}{leading}{clause}{trailing}{}", &src[..a], &src[b..])
}

/// Reassemble a module's source with the declarations named in `names` REMOVED
/// (both a `type`/`union`/`alias` decl and any same-named value/annotation).
/// Used to give up OWNERSHIP of a moved union: `Shared` declares it once, so
/// every other copy must not re-declare it. `file` MUST be the parse of `src`
/// (the caller applies this to a VERBATIM copy, where tree and text agree).
fn strip_decls_by_name(file: &SourceFile, src: &str, names: &BTreeSet<String>) -> String {
    if names.is_empty() {
        return src.to_string();
    }
    let first_decl_start = file
        .decls()
        .next()
        .map(|d| usize::from(d.syntax().text_range().start()))
        .unwrap_or(src.len());
    let prefix = src[..first_decl_start].trim_end();
    let mut out = String::with_capacity(src.len());
    out.push_str(prefix);
    out.push_str("\n\n\n");
    for d in file.decls() {
        if let Some(n) = decl_name(&d) {
            if names.contains(&n) {
                continue;
            }
        }
        out.push_str(slice(src, d.syntax()).trim_end());
        out.push_str("\n\n\n");
    }
    prune_own_exposing(&out)
}

/// Apply `Shared`'s ownership of the moved unions to a VERBATIM module copy (a
/// pure sibling, or a tainted module's full backend copy). `file` MUST be the
/// parse of `text`. Two steps:
///   1. strip any moved-union declaration this module makes (`Shared` owns it),
///   2. when the copy references a moved union (type or constructor), ensure
///      `import Shared exposing (Name(..), …)` so the reference resolves to
///      `Shared`'s single definition.
/// A module that neither declares nor references a moved union is returned
/// unchanged — no `Shared` import is added (which would be needless, and could
/// re-open a cycle for a module `Shared` itself imports).
fn own_moved_nominals_verbatim(
    file: &SourceFile,
    text: &str,
    moved_unions: &BTreeMap<String, Vec<String>>,
) -> String {
    if moved_unions.is_empty() {
        return text.to_string();
    }
    let declared: BTreeSet<String> = file
        .decls()
        .filter_map(|d| decl_name(&d))
        .filter(|n| moved_unions.contains_key(n))
        .collect();
    let stripped = strip_decls_by_name(file, text, &declared);
    let mut exposes: Vec<String> = Vec::new();
    for (u, words) in moved_unions {
        if words.iter().any(|w| module_mentions_word(&stripped, w)) {
            exposes.push(format!("{u}(..)"));
        }
    }
    if exposes.is_empty() {
        return stripped;
    }
    let clause = format!("import Shared exposing ({})", exposes.join(", "));
    ensure_import_present(&stripped, "Shared", &clause)
}

/// One name `Shared` now owns and its home module no longer gives every
/// generated module: a MOVED UNION (`expose` = `Role(..)`, `words` = the type
/// and its constructors) or a COPIED VALUE, a user codec (`expose` = `words[0]`
/// = `sessionCodec`; the client copy of its home drops it).
struct SharedOwned {
    home: String,
    expose: String,
    words: Vec<String>,
    /// The name `Shared` declares a copied value under when it is not the
    /// plain name (#352: two homes declare it, `sessionCodec_Data`). Such a
    /// value is never exposed from `Shared` by its plain name, so an import
    /// that exposes it keeps it (the client copy of its home forwards it).
    shared_name: Option<String>,
}

/// Point a generated module's references to a name `Shared` owns
/// ([`SharedOwned`]) at `Shared`, when the module named it through its HOME
/// module:
///   * `import Types exposing (Session, Role(..))` drops `Role(..)` (else
///     `[E1011] module Types does not expose the type Role`), and
///   * `Types.Admin` / `T.Role` / `Data.sessionCodec` (the module name, or its
///     `as` alias) become `Shared.Admin` / `Shared.Role` /
///     `Shared.sessionCodec` (else `[E1001] Undefined name`).
/// String literals, characters and comments are never rewritten. The module
/// then imports `Shared` exposing each name it names this way (merged into an
/// existing `import Shared exposing (…)`), so a bare `Admin` that came from the
/// dropped exposing entry still resolves. `Shared` itself is unchanged.
fn retarget_shared_owned(
    text: &str,
    own_module: &str,
    owned: &[SharedOwned],
    client: bool,
) -> String {
    if owned.is_empty() || own_module == "Shared" {
        return text.to_string();
    }
    // A copied value is missing only from the CLIENT copy of its home (the
    // backend keeps the whole module), so a backend file keeps naming it
    // there: retargeting it could add `import Shared` to a module `Shared`
    // imports (a cycle).
    let kept: Vec<&SharedOwned> = owned
        .iter()
        .filter(|o| client || o.expose.ends_with("(..)"))
        .collect();
    let owned: Vec<SharedOwned> = kept
        .into_iter()
        .map(|o| SharedOwned {
            home: o.home.clone(),
            expose: o.expose.clone(),
            words: o.words.clone(),
            shared_name: o.shared_name.clone(),
        })
        .collect();
    let owned = owned.as_slice();
    if owned.is_empty() {
        return text.to_string();
    }
    let parse = syntax::parse(text, base::FileId(0));
    let file = parse.tree();
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut quals: Vec<(String, usize)> = Vec::new();
    let mut touched: BTreeSet<usize> = BTreeSet::new();
    // Names rewritten to `Shared.x`: they need `import Shared`, never an
    // exposing entry (a bare name could then be ambiguous with a home that
    // `exposing (..)` still gives it, on the backend).
    let mut qualified_any = false;
    for imp in file.imports() {
        let Some(path) = imp.name().map(|n| n.text()) else {
            continue;
        };
        let here: Vec<usize> = (0..owned.len())
            .filter(|i| owned[*i].home == path && owned[*i].home != own_module)
            .collect();
        if here.is_empty() {
            continue;
        }
        let r = imp.syntax().text_range();
        let (a, b) = (usize::from(r.start()), usize::from(r.end()));
        let t = &text[a..b];
        let names: HashSet<String> = here
            .iter()
            .map(|i| owned[*i].expose.trim_end_matches("(..)").to_string())
            .collect();
        let exposed = explicit_exposed_names(t);
        let stripped = strip_names_from_import_exposing(t, &names);
        if stripped != t {
            for i in &here {
                if exposed
                    .iter()
                    .any(|e| names.contains(e) && owned[*i].expose.starts_with(e.as_str()))
                {
                    touched.insert(*i);
                }
            }
            edits.push((a, b, stripped));
        }
        let q = imp
            .alias()
            .map(|t| t.text().to_string())
            .unwrap_or_else(|| path.clone());
        for i in here {
            quals.push((q.clone(), i));
        }
    }
    // Text a rewrite never touches: imports, string literals, characters
    // and comments.
    let mut skip: Vec<(usize, usize)> = Vec::new();
    for imp in file.imports() {
        let r = imp.syntax().text_range();
        skip.push((usize::from(r.start()), usize::from(r.end())));
    }
    for tok in parse
        .syntax()
        .descendants_with_tokens()
        .filter_map(|e| e.into_token())
    {
        if matches!(
            tok.kind(),
            SyntaxKind::String
                | SyntaxKind::MultilineString
                | SyntaxKind::StringChunk
                | SyntaxKind::Char
                | SyntaxKind::LineComment
                | SyntaxKind::BlockComment
        ) {
            let r = tok.text_range();
            skip.push((usize::from(r.start()), usize::from(r.end())));
        }
    }
    // A module may import its home twice (`import Types exposing (..)` and
    // `import Types`): one qualifier, one rewrite.
    quals.sort();
    quals.dedup();
    let bytes = text.as_bytes();
    let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'.';
    for (q, i) in &quals {
        for w in &owned[*i].words {
            let from = format!("{q}.{w}");
            let mut at = 0usize;
            while let Some(rel) = text[at..].find(&from) {
                let s = at + rel;
                let e = s + from.len();
                at = e;
                if s > 0 && ident(bytes[s - 1]) {
                    continue;
                }
                // `Data.blank.userId`: a `.` after a value is a field access.
                let field_access = e < bytes.len()
                    && bytes[e] == b'.'
                    && w.starts_with(|c: char| c.is_ascii_lowercase());
                if e < bytes.len() && ident(bytes[e]) && !field_access {
                    continue;
                }
                if skip.iter().any(|(a, b)| s >= *a && s < *b) {
                    continue;
                }
                let to = owned[*i].shared_name.as_deref().unwrap_or(w);
                edits.push((s, e, format!("Shared.{to}")));
                qualified_any = true;
            }
        }
    }
    let mut out = text.to_string();
    edits.sort_by(|x, y| y.0.cmp(&x.0).then(y.1.cmp(&x.1)));
    edits.dedup_by(|x, y| x.0 == y.0 && x.1 == y.1);
    for (a, b, n) in edits {
        out.replace_range(a..b, &n);
    }
    if touched.is_empty() {
        if !qualified_any {
            return out;
        }
        return ensure_import_present(&out, "Shared", "import Shared");
    }
    let wanted: Vec<String> = touched.iter().map(|i| owned[*i].expose.clone()).collect();
    // Merge into an existing `import Shared exposing (…)`, else add one.
    let parse = syntax::parse(&out, base::FileId(0));
    let file = parse.tree();
    if let Some(imp) = file
        .imports()
        .find(|i| i.name().map(|n| n.text()).as_deref() == Some("Shared"))
    {
        let r = imp.syntax().text_range();
        let (a, b) = (usize::from(r.start()), usize::from(r.end()));
        let t = out[a..b].to_string();
        let have = explicit_exposed_names(&t);
        let missing: Vec<&String> = wanted
            .iter()
            .filter(|w| !have.iter().any(|h| h == w.trim_end_matches("(..)")))
            .collect();
        if t.contains("exposing (..)") || missing.is_empty() {
            return out;
        }
        let extra: String = missing.iter().map(|m| format!(", {m}")).collect();
        let new = match t.rfind(')') {
            Some(close) if t.contains("exposing") => {
                format!("{}{}{}", &t[..close], extra, &t[close..])
            }
            _ => format!("{t} exposing ({})", wanted.join(", ")),
        };
        out.replace_range(a..b, &new);
        return out;
    }
    let clause = format!("import Shared exposing ({})", wanted.join(", "));
    ensure_import_present(&out, "Shared", &clause)
}

// ---------------------------------------------------------------------------
// Backend generation — copy the app verbatim, swap `main`, append handlers.
// ---------------------------------------------------------------------------

/// The curated GET-safe kernel allowlist (design §4.2). These are the
/// idempotent READ effects that are safe to run server-side on an SSR GET, so
/// the first paint carries real data. There is NO type-level idempotency
/// guarantee in Sky's uniform `Task Error a` boundary — this is a hand-curated
/// list, matched against the app's `init` source. Anything NOT on this list
/// (a write, a non-deterministic effect, an unrecognised shape) is fail-closed:
/// the route renders the pure `init` model (chrome-only) and the client resolves
/// the data post-hydrate, exactly as P1 did. Keep this list conservative — a GET
/// that mutates or is non-deterministic is a correctness + security bug.
const SSR_GET_SAFE_KERNELS: &[&str] = &[
    "File.readFile",
    "File.readFileLimit",
    "File.readFileBytes",
    "File.readDir",
    "Http.get",
    "Db.query",
    "Db.queryDecode",
    "Db.findOneByField",
];

/// Kernels that MUST NOT run on an SSR GET — writes + non-deterministic effects.
/// Their presence anywhere in `init`'s source forces fail-closed (chrome-only),
/// even if a GET-safe read is also present, because running `init`'s command
/// would fire them. This is the explicit "GET must never mutate" denylist.
const SSR_GET_UNSAFE_KERNELS: &[&str] = &[
    "File.writeFile",
    "File.writeFileBytes",
    "File.appendFile",
    "File.deleteFile",
    "Http.post",
    "Http.put",
    "Http.delete",
    "Http.patch",
    "Db.exec",
    "Db.execMany",
    "Db.insert",
    "Db.update",
    "Db.delete",
    "Time.now",
    "Uuid.",
    "Random.",
    "Crypto.random",
    "postJson",
];

/// Decide, FAIL-CLOSED, whether the app's `init` command is a curated GET-safe
/// read that the SSR handler may settle server-side (design §4.2). Sound because
/// it errs toward chrome-only, checked POSITIVELY per `Cmd.perform`:
///
///   * every `Cmd.perform` in `init` must apply a task whose HEAD is an
///     allowlisted read kernel (`SSR_GET_SAFE_KERNELS`) — a `Cmd.perform` of a
///     write, a non-deterministic effect, or an opaque task/helper value
///     (`Cmd.perform someTask …`, whose head we cannot prove safe) disqualifies
///     the whole `init`;
///   * there must be at least one such perform (a `Cmd.none` init has nothing to
///     settle → chrome-only, which is correct — there is no data to resolve);
///   * belt-and-suspenders, any unsafe kernel token anywhere in `init` also
///     disqualifies it.
///
/// Requiring the safe kernel at the PERFORM HEAD (not merely somewhere in the
/// text) closes the gap where `init` reads via one perform but writes via a
/// helper whose name is not a denylist token. The transitive, per-effect
/// positive allowlist that follows kernel identity through the compiler (rather
/// than this `init`-source scan) is the documented follow-on; this scan is
/// deliberately conservative and only ever under-approximates "safe".
fn init_cmd_is_get_safe(init_src: &str) -> bool {
    if SSR_GET_UNSAFE_KERNELS.iter().any(|k| init_src.contains(k)) {
        return false;
    }
    let mut saw_perform = false;
    let mut rest = init_src;
    while let Some(i) = rest.find("Cmd.perform") {
        saw_perform = true;
        // The task argument follows `Cmd.perform`, optionally wrapped in `(`.
        let after = rest[i + "Cmd.perform".len()..].trim_start();
        let head = after.trim_start_matches('(').trim_start();
        // The head must be an allowlisted kernel at a WORD BOUNDARY, so a prefix
        // like `File.readFile` cannot accept a longer, unlisted `File.readFileX`.
        let head_ok = SSR_GET_SAFE_KERNELS.iter().any(|k| {
            head.starts_with(k)
                && !head[k.len()..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_')
        });
        if !head_ok {
            // This perform's head is not a proven GET-safe read → fail-closed.
            return false;
        }
        rest = &rest[i + "Cmd.perform".len()..];
    }
    saw_perform
}

/// The generated route that runs `init`'s command on the server. It is a
/// pseudo SERVER branch: it has no Msg constructor of its own, its client
/// result arrives as `AppliedSpaInit_ (Result Error String)` (the follow-up
/// JSON), and its backend handler runs `init ()`'s command instead of an
/// `update` arm.
pub(crate) const INIT_RPC: &str = "SpaInit_";

/// The `Applied<Msg>` variant line spliced into the `Msg` union for a server
/// branch: its RPC response, or for [`INIT_RPC`] the follow-up JSON.
fn applied_variant_line(m: &str) -> String {
    if m == INIT_RPC {
        format!("\n    | Applied{m} (Result Error String)")
    } else {
        format!("\n    | Applied{m} (Result Error {m}Resp)")
    }
}

/// The client `init` command that asks the server to run `init`'s real
/// command (see [`plan_init_rpc`]).
struct InitRpcPlan {
    /// `init`'s value decl as the source writes it (trimmed).
    original: String,
    /// The same decl with its command replaced by the RPC, and every `let`
    /// binding only the command used set to `Cmd.none`.
    rewritten: String,
    /// The import lines the module's frontend copy needs for `rewritten`.
    imports: Vec<String>,
    /// The Msg constructors the command dispatches (`None`: unreadable).
    ctors: Option<Vec<String>>,
    /// The command holds a `Std.Native` leaf (the client runs it).
    native: bool,
}

/// The module byte ranges, inside `within`, of references that resolve to a
/// server-tainted definition (qualified or bare).
fn tainted_refs_in(
    db: &SkyDatabase,
    m: ModuleId,
    tainted: &HashSet<DefId>,
    within: (usize, usize),
    client_crypto: bool,
) -> Vec<(usize, usize)> {
    let resolved = db.resolve(m);
    let mut out: Vec<(usize, usize)> = resolved
        .ref_occs
        .iter()
        .filter_map(|occ| {
            let (a, b) = (occ.span.range.0 as usize, occ.span.range.1 as usize);
            if a < within.0 || b > within.1 {
                return None;
            }
            let server = matches!(&occ.res, hir::Res::Def(d) if tainted.contains(d))
                || spa_partition::reference_is_server_kernel(db, &occ.res, client_crypto);
            server.then_some((a, b))
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Plan the client side of `init`'s server command.
///
/// `init`'s command runs once when the client starts (unless the SSR page
/// settled it). When that command reaches a server-only binding (a task that
/// opens the database, a model slot), the wasm client cannot hold it: it is
/// excluded from the frontend, and a verbatim `init` fails with `Undefined
/// name`. `update` arms get the RPC rewrite; this is the same treatment for
/// `init`. The client `init` keeps its model and sends one RPC
/// (`POST /_rpc/SpaInit_`); the backend runs `init ()`'s command, every
/// server perform leaf, and answers with the follow-up Msgs, which the client
/// dispatches through `update` in order (SPA-3). The command's shape does not
/// matter to the backend (it evaluates `init ()` itself), so a direct
/// `Cmd.perform`, a `Cmd.batch`, a helper and a `let`-bound command all work.
/// A `Std.Native` or `Std.Nav` leaf runs in the client when the RPC is sent.
///
/// `Ok(None)` when `init` reaches no server-tainted binding (it stays
/// verbatim). An `Err` names a shape the split cannot rewrite.
fn init_decl_range(decl: &syntax::ast::Decl) -> (usize, usize) {
    let node = decl.syntax();
    (
        u32::from(node.text_range().start()) as usize,
        u32::from(node.text_range().end()) as usize,
    )
}

/// Whether `plan_init_rpc` runs `init`'s command on the server: its body
/// reaches a server-only binding or kernel. One predicate for both, so the
/// returned-command mode and the init RPC plan cannot disagree.
fn init_reaches_server(
    db: &SkyDatabase,
    init_mod: ModuleId,
    tainted: &HashSet<DefId>,
    client_crypto: bool,
) -> bool {
    let parse = db.module_parse(init_mod);
    parse
        .tree()
        .decls()
        .find(|d| decl_name(d).as_deref() == Some("init") && is_value_decl(d))
        .is_some_and(|decl| {
            !tainted_refs_in(db, init_mod, tainted, init_decl_range(&decl), client_crypto)
                .is_empty()
        })
}

fn plan_init_rpc(
    db: &SkyDatabase,
    init_mod: ModuleId,
    tainted: &HashSet<DefId>,
    tainted_names_here: &HashSet<String>,
    msg_module: Option<ModuleId>,
    ctors: Option<Vec<String>>,
    returned_scrolls: bool,
    client_crypto: bool,
) -> Result<Option<InitRpcPlan>, String> {
    use syntax::ast::Expr as E;
    let parse = db.module_parse(init_mod);
    let src = parse.syntax().text().to_string();
    let file = parse.tree();
    let Some(decl) = file
        .decls()
        .find(|d| decl_name(d).as_deref() == Some("init") && is_value_decl(d))
    else {
        return Ok(None);
    };
    let (d0, d1) = init_decl_range(&decl);
    let refs = tainted_refs_in(db, init_mod, tainted, (d0, d1), client_crypto);
    if refs.is_empty() {
        return Ok(None);
    }
    let names = |rs: &[(usize, usize)]| -> String {
        let mut v: Vec<String> = rs.iter().map(|(a, b)| src[*a..*b].to_string()).collect();
        v.sort();
        v.dedup();
        v.join(", ")
    };
    let Some((model, cmd)) = init_return_tuple(&decl) else {
        return Err(format!(
            "sky.spa: `init` reaches server-only binding(s) ({}), so its command must run on the \
             server, but its body is not a `( model, cmd )` tuple the split can read. Return the \
             tuple directly from `init` (a `let … in ( model, cmd )` is fine).",
            names(&refs)
        ));
    };
    // A node's range without its leading and trailing trivia (the parser
    // attaches the white space around an expression to it).
    let range_of = |n: &syntax::SyntaxNode| -> (usize, usize) {
        let (a, b) = (
            u32::from(n.text_range().start()) as usize,
            u32::from(n.text_range().end()) as usize,
        );
        let t = &src[a..b];
        let lead = t.len() - t.trim_start().len();
        let trail = t.len() - t.trim_end().len();
        (a + lead, (b - trail).max(a + lead))
    };
    let inside = |r: &(usize, usize), outer: (usize, usize)| r.0 >= outer.0 && r.1 <= outer.1;
    let model_range = range_of(model.syntax());
    let model_text = src[model_range.0..model_range.1].to_string();
    let in_model: Vec<(usize, usize)> = refs
        .iter()
        .copied()
        .filter(|r| inside(r, model_range))
        .collect();
    if !in_model.is_empty() {
        return Err(format!(
            "sky.spa: `init`'s returned model uses server-only binding(s) ({}), which the wasm \
             client cannot run. Return the default model from `init` and load the value in its \
             command (`Cmd.perform <task> Got<Field>`).",
            names(&in_model)
        ));
    }
    // The replacements, as absolute module ranges: the command, and every
    // `let` binding on the way to the tuple that uses a server-only binding
    // (only the command can use it: the model was checked above).
    let cmd_range = range_of(cmd.syntax());
    let mut repl: Vec<((usize, usize), String)> = Vec::new();
    let mut covered: Vec<(usize, usize)> = vec![cmd_range];
    if let syntax::ast::Decl::Value(v) = &decl {
        let mut cur = v.body();
        while let Some(E::Let(l)) = cur {
            for b in l.bindings() {
                let Some(body) = b.body() else { continue };
                let br = range_of(body.syntax());
                if !refs.iter().any(|r| inside(r, br)) {
                    continue;
                }
                let bname = b.name().map(|t| t.text().to_string()).unwrap_or_default();
                if bname.is_empty() || references_word(&model_text, &bname) {
                    return Err(format!(
                        "sky.spa: `init`'s model and its server command share a `let` binding \
                         that uses server-only binding(s) ({}). Keep the server work in the \
                         command only.",
                        names(&refs)
                    ));
                }
                repl.push((br, "SpaCmd_.none".to_string()));
                covered.push(br);
            }
            cur = l.body();
        }
    }
    let outside: Vec<(usize, usize)> = refs
        .iter()
        .copied()
        .filter(|r| !covered.iter().any(|c| inside(r, *c)))
        .collect();
    if !outside.is_empty() {
        return Err(format!(
            "sky.spa: `init` uses server-only binding(s) ({}) outside its `( model, cmd )` \
             result, so the client cannot run it. Use them in the command only.",
            names(&outside)
        ));
    }
    // Client residual: the leaves the backend cannot run (a `Std.Native`
    // effect, a navigation) run in the client when the RPC is sent.
    let cmd_text = src[cmd_range.0..cmd_range.1].to_string();
    let tuple = model
        .syntax()
        .parent()
        .ok_or_else(|| "sky.spa: `init`'s result tuple could not be read".to_string())?;
    let mut residual: Vec<String> = Vec::new();
    let native_alias = collect_imports(&file, &src)
        .into_iter()
        .find(|i| i.module_path == "Std.Native")
        .map(|i| {
            i.text
                .split_whitespace()
                .skip_while(|w| *w != "as")
                .nth(1)
                .unwrap_or("Std.Native")
                .to_string()
        });
    let native = native_alias
        .as_ref()
        .is_some_and(|a| cmd_text.contains(&format!("{a}.")));
    if let (true, Some(alias)) = (native, native_alias.as_deref()) {
        residual.push(native_residual(
            &tuple,
            &src,
            alias,
            tainted_names_here,
            "init",
        )?);
    }
    let nav = NavNames::of_module(&file, &src);
    // With returned browser commands the server's settled init command carries
    // its navigation back in the init answer (never copied source).
    if !returned_scrolls
        && spa_partition::init_reaches_url_navigation(db, init_mod)
        && nav.names_nav(&cmd_text)
    {
        residual.push(nav_residual(
            &tuple,
            &src,
            &nav,
            tainted_names_here,
            "init",
        )?);
    }
    let mut imports = vec![
        "import Std.Spa as SpaInitRpc_".to_string(),
        "import Std.Codec as SpaInitCodec_".to_string(),
    ];
    let q = match msg_module {
        Some(mm) if mm != init_mod => {
            imports.push(format!("import {} as SpaMsgMod_", db.module_name(mm)));
            "SpaMsgMod_."
        }
        _ => "",
    };
    let rpc_kind = if returned_scrolls {
        "rpcScrollHold"
    } else {
        "rpc"
    };
    let rpc = format!(
        "SpaInitRpc_.{rpc_kind} SpaInitCodec_.string SpaInitCodec_.string \"/_rpc/{INIT_RPC}\" \"\" {q}Applied{INIT_RPC}"
    );
    let call = if residual.is_empty() {
        rpc
    } else {
        imports.push("import Std.Cmd as SpaInitCmd_".to_string());
        let batch = format!("SpaInitCmd_.batch [ {}, {rpc} ]", residual.join(", "));
        if returned_scrolls {
            format!("SpaInitRpc_.scrollRpcScope ({batch})")
        } else {
            batch
        }
    };
    repl.push((cmd_range, call));
    repl.sort_by(|a, b| b.0 .0.cmp(&a.0 .0));
    let mut rewritten = src[d0..d1].to_string();
    for ((a, b), t) in repl {
        rewritten.replace_range(a - d0..b - d0, &t);
    }
    Ok(Some(InitRpcPlan {
        original: src[d0..d1].trim_end().to_string(),
        rewritten: rewritten.trim_end().to_string(),
        imports,
        ctors,
        native,
    }))
}

/// Put the planned client `init` into a frontend module copy: replace the
/// verbatim `init` decl, add the imports the RPC needs, and drop the imports
/// the old command alone used. Fails closed when the decl is not found
/// verbatim exactly once.
fn apply_init_rpc(
    text: &str,
    plan: &InitRpcPlan,
    backend_only: &HashSet<String>,
    exposed: Option<&ExposedNames>,
) -> Result<String, String> {
    if text.matches(plan.original.as_str()).count() != 1 {
        return Err(
            "sky.spa: internal error: the frontend copy of `init` is not the source's `init` \
             (the client `init` command could not be rewritten)"
                .to_string(),
        );
    }
    let mut out = text.replacen(plan.original.as_str(), &plan.rewritten, 1);
    for line in &plan.imports {
        out = ensure_import_line(&out, line);
    }
    Ok(drop_dangling_sibling_imports(&out, backend_only, exposed))
}

/// The joined source of every decl named `init` (the type annotation and the
/// value binding are separate decls), so a scan sees the body. Shared by the
/// backend settle decision ([`init_cmd_is_get_safe`]) and the frontend
/// init-command strip below.
fn app_init_src(file: &SourceFile, src: &str) -> String {
    file.decls()
        .filter(|d| decl_name(d).as_deref() == Some("init"))
        .map(|d| slice(src, d.syntax()).to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Whole-word membership: `needle` occurs in `hay` bounded by non-identifier
/// bytes on both sides (so `db` does NOT match inside `dbPool` / `mydb`). Used
/// to decide whether the client `init` references a server-tainted top-level
/// binding that the frontend drops.
fn references_word(hay: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let bytes = hay.as_bytes();
    let mut from = 0;
    while let Some(rel) = hay[from..].find(needle) {
        let i = from + rel;
        let before_ok = i == 0 || !is_ident_byte(bytes[i - 1]);
        let after = i + needle.len();
        let after_ok = after >= bytes.len() || !is_ident_byte(bytes[after]);
        if before_ok && after_ok {
            return true;
        }
        from = i + needle.len();
    }
    false
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Rewrite the client `init` VALUE decl so its returned command is `Cmd.none`,
/// leaving the pure model expression unchanged — `init _ = ( <model>, <cmd> )`
/// becomes `init _ = ( <model>, Cmd.none )`.
///
/// The crux of the SSR client-leg (design §4.4/§4.5, blocker #3). `spa_partition`
/// routes a `Task.run` CAF (a `db` handle reaching `Db.open`/`Db.connect`) to the
/// BACKEND ONLY — it never reaches the wasm frontend. But the client keeps `init`
/// verbatim, so a DB-backed `init`'s `Cmd.perform (Db.query db …)` references the
/// dropped `db` and the frontend fails to compile (`Undefined name: db`). Under
/// SSR-on-by-default the backend SETTLES that GET-safe read and embeds the
/// resolved model in `#sky-model`; the client boots from that blob and NEVER runs
/// `init`'s command (the runtime drops `cmd0`). Stripping the command to
/// `Cmd.none` therefore both COMPILES the client tree without `db` and matches the
/// runtime behaviour — the server owns the read, the client must not.
///
/// Returns `None` when `init`'s body is not the expected `( model, cmd )` shape
/// (possibly through a `let … in`); the caller then keeps it verbatim so a genuine
/// mismatch surfaces as a normal compile error rather than a silent wrong strip.
fn frontend_init_value_without_cmd(src: &str, init_val: &syntax::ast::Decl) -> Option<String> {
    let (_model, cmd) = init_return_tuple(init_val)?;
    let cmd_node = cmd.syntax();
    let decl_node = init_val.syntax();
    let decl_start = u32::from(decl_node.text_range().start()) as usize;
    let a = u32::from(cmd_node.text_range().start()) as usize - decl_start;
    let b = u32::from(cmd_node.text_range().end()) as usize - decl_start;
    let mut out = slice(src, decl_node).to_string();
    out.replace_range(a..b, "SpaCmd_.none");
    Some(out)
}

/// GAP-2: transform a SIBLING module's FRONTEND copy when that module declares
/// the app's `init` and the init command must be stripped (a GET-safe read
/// through a backend-only `db` CAF). Rewrites the `init` value decl's command to
/// `Cmd.none` in place, then drops the imports that the strip leaves dangling —
/// a backend-only PROJECT module (never present in the frontend tree) or a
/// server-only module no longer referenced. Returns `None` if the module has no
/// `init` value decl in the expected `( model, cmd )` shape (the caller then keeps
/// the module verbatim so a genuine mismatch surfaces as a normal compile error).
fn frontend_sibling_with_stripped_init(
    msrc: &str,
    mfile: &SourceFile,
    backend_only: &HashSet<String>,
    exposed: &ExposedNames,
) -> Option<String> {
    let init_decl = mfile
        .decls()
        .find(|d| decl_name(d).as_deref() == Some("init") && is_value_decl(d))?;
    let rewritten = frontend_init_value_without_cmd(msrc, &init_decl)?;
    let node = init_decl.syntax();
    let a = u32::from(node.text_range().start()) as usize;
    let b = u32::from(node.text_range().end()) as usize;
    let mut out = String::with_capacity(msrc.len());
    out.push_str(&msrc[..a]);
    out.push_str(&rewritten);
    out.push_str(&msrc[b..]);
    Some(drop_dangling_sibling_imports(
        &out,
        backend_only,
        Some(exposed),
    ))
}

/// Drop `import` lines that a sibling's init-strip leaves dangling: a backend-only
/// PROJECT module (which is never emitted into the wasm frontend, so any import of
/// it is `E1001`) always goes; a server-only module (`Std.Db`, `Sky.Core.File`, …)
/// goes only when none of the names it binds (its alias + any `exposing (…)`
/// names) is still referenced in the module's code after the strip. Mirrors the
/// server-only import drop `gen_frontend` applies to the entry, but usage-gated so
/// a legitimately-used server-only import (a pure sibling reading a literal path)
/// is untouched.
///
/// The gate reads every name the import binds, including the ones it binds
/// without spelling them: the constructors of an `exposing (T(..))` and every
/// export of an `exposing (..)` ([`ExposedNames`]). It used to see only the
/// spelled names, so a pure helper whose one use of `Std.Db` was a constructor
/// (`SqlString id`, through `exposing (SqlValue(..))`) lost the import in its
/// client copy and failed with `Undefined name: SqlString`. Imports are read as
/// parsed nodes, so a multi-line import goes or stays whole.
fn drop_dangling_sibling_imports(
    src: &str,
    backend_only: &HashSet<String>,
    exposed: Option<&ExposedNames>,
) -> String {
    let parse = syntax::parse(src, base::FileId(0));
    let imports: Vec<(usize, usize, String)> = parse
        .tree()
        .imports()
        .map(|imp| {
            // A node can own the whitespace around it (the newline before an
            // import is its leading trivia), so trim the range to the
            // import's own text: dropping one import must keep the newline
            // that separates its neighbours.
            let r = imp.syntax().text_range();
            let (s, e) = (usize::from(r.start()), usize::from(r.end()));
            let text = &src[s..e];
            let s = s + (text.len() - text.trim_start().len());
            let e = s + text.trim().len();
            (s, e, imp.name().map(|n| n.text()).unwrap_or_default())
        })
        .collect();
    // The module's code with comments + imports removed, so an import's own
    // text does not count as a reference to itself.
    let mut code = String::with_capacity(src.len());
    let mut at = 0;
    for (s, e, _) in &imports {
        code.push_str(&src[at..*s]);
        at = *e;
    }
    code.push_str(&src[at..]);
    let body = strip_sky_comments(&code);
    let mut out = String::with_capacity(src.len());
    let mut at = 0;
    for (s, e, path) in &imports {
        // `exposed: None` is an intermediate step: more client code (a helper
        // copy) may still be appended, so a server-only import stays until the
        // gate runs on the finished file.
        let drop = backend_only.contains(path) // never exists in the frontend tree
            || exposed.is_some_and(|ex| {
                is_server_only_module(path)
                    && !import_referenceable_names(&src[*s..*e], ex)
                        .iter()
                        .any(|n| references_word(&body, n)) // unused after the strip
            });
        if drop {
            // The newline skipped after a dropped import can be the first
            // byte of the next import node, so `at` may already be past `s`.
            if *s > at {
                out.push_str(&src[at..*s]);
            }
            at = at.max(*e);
            if src[at..].starts_with('\n') {
                at += 1;
            }
        }
    }
    out.push_str(&src[at..]);
    out
}

/// The names a server-only module binds through an import that does not spell
/// them: per `(module, union)`, the constructors `exposing (T(..))` brings in,
/// and per module, every export `exposing (..)` brings in. Read from the
/// resolver's exports ([`hir::ModuleExports`]), never guessed from text.
#[derive(Default)]
pub(crate) struct ExposedNames {
    ctors: HashMap<(String, String), Vec<String>>,
    all: HashMap<String, Vec<String>>,
}

impl ExposedNames {
    fn from_db(db: &SkyDatabase) -> Self {
        let mut out = ExposedNames::default();
        for mid in db.module_ids() {
            let path = db.module_name(mid).to_string();
            if !is_server_only_module(&path) {
                continue;
            }
            let ex = db.module_exports(mid);
            let all = out.all.entry(path.clone()).or_default();
            all.extend(ex.values.iter().map(|(n, _)| n.as_str().to_string()));
            all.extend(ex.aliases.iter().map(|a| a.name.as_str().to_string()));
            for u in &ex.unions {
                let ctors: Vec<String> = u
                    .ctors
                    .iter()
                    .map(|c| c.name.as_str().to_string())
                    .collect();
                all.push(u.name.as_str().to_string());
                all.extend(ctors.iter().cloned());
                out.ctors
                    .insert((path.clone(), u.name.as_str().to_string()), ctors);
            }
        }
        out
    }
}

/// The names an `import` clause binds into scope: its alias (`import X.Y as A` → `A`,
/// else the last path segment `Y`) plus every name in an `exposing (…)` list
/// (`Foo(..)` → `Foo` and its constructors, `(..)` → every export, both from
/// `exposed`). `text` is the whole import, from `import` (multi-line is fine).
fn import_referenceable_names(text: &str, exposed: &ExposedNames) -> Vec<String> {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let rest = flat.strip_prefix("import ").unwrap_or(&flat);
    let mut names: Vec<String> = Vec::new();
    let path = rest.split_whitespace().next().unwrap_or("");
    // alias, else the last dotted segment.
    let alias = rest
        .split_whitespace()
        .position(|t| t == "as")
        .and_then(|i| rest.split_whitespace().nth(i + 1))
        .map(|s| s.to_string())
        .unwrap_or_else(|| path.rsplit('.').next().unwrap_or(path).to_string());
    if !alias.is_empty() {
        names.push(alias);
    }
    if let Some(open) = rest.find("exposing") {
        if let Some(lp) = rest[open..].find('(') {
            let after = &rest[open + lp + 1..];
            if let Some(rp) = after.rfind(')') {
                let inner = &after[..rp];
                if inner.trim() == ".." {
                    names.extend(exposed.all.get(path).into_iter().flatten().cloned());
                }
                for tok in inner.split(',') {
                    let tok = tok.trim();
                    let name: String = tok
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                        .collect();
                    if name.is_empty() {
                        continue;
                    }
                    if tok[name.len()..].trim_start().starts_with('(') {
                        names.extend(
                            exposed
                                .ctors
                                .get(&(path.to_string(), name.clone()))
                                .into_iter()
                                .flatten()
                                .cloned(),
                        );
                    }
                    names.push(name);
                }
            }
        }
    }
    names
}

/// Wire the SSR-hydration + client-persistence builders onto the config chain in
/// `main` (the synthesised `main = Spa.app (Spa.config {…} |> Spa.with… )`):
///
///   * `|> Spa.withModelDecoder spaModelDecoder_`   — boot from the SSR seed;
///   * `|> Spa.withModelEncoder spaModelEncoder_`   — persist the whole model to
///     localStorage after each update (P2);
///   * `|> Spa.withPersistProtectedFields [ … ]`    — the session field names the
///     runtime keeps from the SSR seed on restore, NEVER from localStorage, so a
///     stale stored session cannot override the signed cookie (P3 precedence).
///
/// The three are inserted as their own lines, indented to match the chain,
/// immediately before the line that closes the `Spa.app` argument. Idempotent; a
/// `main` with no closing paren is returned unchanged (the bindings then stay
/// unused, never a compile break). `session_fields` is the projection field-name
/// list (empty for a client-only / no-auth app → `[]`, i.e. restore the whole
/// stored model as-is).
fn inject_model_decoder_into_main(
    main_text: &str,
    session_fields: &[String],
    seed_fields: &[String],
    generated_encoder_setter: &str,
) -> String {
    if main_text.contains("Spa.withModelDecoder") || main_text.contains("Spa.withPersistDecoder") {
        return main_text.to_string();
    }
    // The builder chain lives in the VALUE decl (`main = Spa.app (Spa.config …)`),
    // never the type annotation (`main : Task Error ()`, whose `()` would
    // otherwise catch `rfind(')')`). Only inject into the decl that builds the app.
    if !main_text.contains("Spa.app") && !main_text.contains("Spa.config") {
        return main_text.to_string();
    }
    let close = match main_text.rfind(')') {
        Some(i) => i,
        None => return main_text.to_string(),
    };
    // Start of the line that holds the closing paren.
    let line_start = main_text[..close].rfind('\n').map(|n| n + 1).unwrap_or(0);
    let lit = |fs: &[String]| {
        if fs.is_empty() {
            "[]".to_string()
        } else {
            let quoted: Vec<String> = fs.iter().map(|f| format!("\"{f}\"")).collect();
            format!("[ {} ]", quoted.join(", "))
        }
    };
    let fields_lit = lit(session_fields);
    let seed_lit = lit(seed_fields);
    // Every app boots from the SSR seed when the page carries one (SPA-10).
    // The seed is the model the server RENDERED (init, the request seed, the
    // route, the settled init read and the settled onNavigate load), so a
    // client that boots from `init` instead paints a model the page does not
    // show and builds its first RPC from it. Which commands the client still
    // runs is the page's `data-sky-settled` marker (spa_ssr.go spaPlanBoot),
    // not this build-time choice. Without an SSR page (a static deploy) the
    // decoder only restores localStorage.
    let decoder_line = "SpaLib_.withModelDecoder spaModelDecoder_";
    let block = format!(
        "            |> {decoder_line}\n\
         \x20           |> {generated_encoder_setter} spaModelEncoder_\n\
         \x20           |> SpaLib_.withPersistProtectedFields {fields_lit}\n\
         \x20           |> SpaLib_.withPersistSeedFields {seed_lit}\n"
    );
    let mut out = main_text.to_string();
    insert_before_closing_paren(&mut out, line_start, close, &block);
    out
}

/// R2: what the SSR settle writes, resolved into field lists for the backend
/// page (`data-sky-seed-fields`) and the client (`Spa.withPersistSeedFields`).
/// A `None` field list means "could not be read": the page then claims
/// nothing for that command (and an unreadable onNavigate is not marked
/// finished, so the client runs it again, as v0.25.16 did).
#[derive(Default)]
pub(crate) struct SettlePlan {
    /// Fields the finished init command chain writes.
    pub init_fields: Option<Vec<String>>,
    /// Fields the `withRequest` hook (and its command chain) writes.
    pub request_fields: Vec<String>,
    /// Per onNavigate Msg constructor (with its arity): the fields its arm and
    /// its command chain write. Empty when the app has no onNavigate hook.
    pub nav: Vec<(String, usize, Option<Vec<String>>)>,
    /// The Msg union name, and the module that declares it.
    pub msg_ty: String,
    pub msg_module: Option<ModuleId>,
    pub msg_module_name: String,
    /// How many constructors the Msg union has.
    pub all_ctors: usize,
    /// The qualifier for Msg constructors in the backend entry (`""` when the
    /// entry declares the union, else the `SpaMsgMod_` import alias).
    pub msg_q: String,
}

/// R2: the backend tables behind `data-sky-seed-fields` — the fields init's
/// finished command chain writes (`spaInitSeedFields_`), and per onNavigate
/// Msg constructor the fields its arm and command chain write
/// (`spaNavSeedFields_`; `Nothing` = could not be read, so the page does not
/// mark that navigation finished and the client runs it again).
fn render_settle_tables(settle: &SettlePlan) -> String {
    let list = |fs: &[String]| {
        if fs.is_empty() {
            "[]".to_string()
        } else {
            format!(
                "[ {} ]",
                fs.iter()
                    .map(|f| format!("\"{f}\""))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
    };
    let mut out = format!(
        "-- R2: the model fields init's finished command chain writes. On a full\n\
         -- load the client takes these from the seed; it restores the rest.\n\
         spaInitSeedFields_ : List String\n\
         spaInitSeedFields_ =\n\
         \x20   {}\n\n\n",
        list(settle.init_fields.as_deref().unwrap_or(&[]))
    );
    if settle.nav.is_empty() {
        return out;
    }
    let q = &settle.msg_q;
    let mut arms = String::new();
    for (c, n, fields) in &settle.nav {
        let body = match fields {
            Some(fs) => format!("Just {}", list(fs)),
            None => "Nothing".to_string(),
        };
        arms.push_str(&format!(
            "        {q}{c}{} ->\n            {body}\n\n",
            " _".repeat(*n)
        ));
    }
    if settle.nav.len() < settle.all_ctors {
        arms.push_str("        _ ->\n            Nothing\n\n");
    }
    out.push_str(&format!(
        "-- R2: per onNavigate Msg, the model fields its arm and command chain\n\
         -- write (`Nothing`: not readable, so the navigation is not marked done).\n\
         spaNavSeedFields_ : {q}{ty} -> Maybe (List String)\n\
         spaNavSeedFields_ m_ =\n\
         \x20   case m_ of\n\
         {arms}\n",
        ty = settle.msg_ty
    ));
    out
}
/// The model fields that running Msg `ctor` through `update` — and every Msg
/// its command dispatches, transitively — can write. `None` when an arm's
/// write-set is unknown or the whole model, or a command cannot be read.
fn settle_closure(
    ctor: &str,
    report: &spa_partition::SpaPartitionReport,
    memo: &mut HashMap<String, Option<BTreeSet<String>>>,
    on_path: &mut HashSet<String>,
) -> Option<BTreeSet<String>> {
    if let Some(m) = memo.get(ctor) {
        return m.clone();
    }
    if !on_path.insert(ctor.to_string()) {
        // A cycle adds nothing its first visit does not already add.
        return Some(BTreeSet::new());
    }
    let result = (|| {
        let mut out: BTreeSet<String> = BTreeSet::new();
        let mut any_arm = false;
        for b in report.branches.iter().filter(|b| ctor_name(&b.msg) == ctor) {
            any_arm = true;
            let io = if b.server {
                b.io.as_ref()
            } else {
                b.client_io.as_ref()
            }?;
            if io.writes_whole_model {
                return None;
            }
            out.extend(io.write_fields.iter().cloned());
        }
        if !any_arm {
            return None;
        }
        let conts = report.settle.continuations.get(ctor)?.as_ref()?;
        for k in conts {
            out.extend(settle_closure(k, report, memo, on_path)?);
        }
        Some(out)
    })();
    on_path.remove(ctor);
    memo.insert(ctor.to_string(), result.clone());
    result
}

/// The fields a list of dispatched Msgs settles (see [`settle_closure`]).
fn settle_closure_all(
    ctors: &[String],
    report: &spa_partition::SpaPartitionReport,
    memo: &mut HashMap<String, Option<BTreeSet<String>>>,
) -> Option<BTreeSet<String>> {
    let mut out: BTreeSet<String> = BTreeSet::new();
    for c in ctors {
        out.extend(settle_closure(c, report, memo, &mut HashSet::new())?);
    }
    Some(out)
}

/// Build the [`SettlePlan`] (R2) from the partition report's settle facts.
fn build_settle_plan(
    db: &SkyDatabase,
    check_ids: &[ModuleId],
    entry: ModuleId,
    report: &spa_partition::SpaPartitionReport,
    model_fields: &[String],
) -> SettlePlan {
    let facts = &report.settle;
    let mut memo: HashMap<String, Option<BTreeSet<String>>> = HashMap::new();
    let keep_model = |s: BTreeSet<String>| -> Vec<String> {
        model_fields
            .iter()
            .filter(|f| s.contains(*f))
            .cloned()
            .collect()
    };
    let mut plan = SettlePlan {
        init_fields: facts
            .init_continuations
            .as_ref()
            .and_then(|cs| settle_closure_all(cs, report, &mut memo))
            .map(keep_model),
        ..Default::default()
    };
    if facts.has_request_hook {
        let mut fs: BTreeSet<String> = facts.request_writes.iter().flatten().cloned().collect();
        if let Some(cs) = &facts.request_continuations {
            if let Some(more) = settle_closure_all(cs, report, &mut memo) {
                fs.extend(more);
            }
        }
        plan.request_fields = keep_model(fs);
    }
    let Some(nav_ctors) = &facts.nav_ctors else {
        return plan;
    };
    // The Msg union: the one whose variants include an `update` head.
    let heads: HashSet<&str> = facts.continuations.keys().map(|s| s.as_str()).collect();
    let mut found: Option<(ModuleId, syntax::ast::Decl)> = None;
    'mods: for m in check_ids {
        for d in db.module_parse(*m).tree().decls() {
            if matches!(decl_kind(&d), DeclKind::Union)
                && union_variant_names(&d)
                    .iter()
                    .any(|v| heads.contains(v.as_str()))
            {
                found = Some((*m, d));
                break 'mods;
            }
        }
    }
    let Some((msg_module, msg_decl)) = found else {
        return plan;
    };
    let variants = union_variant_names(&msg_decl);
    plan.msg_ty = decl_name(&msg_decl).unwrap_or_else(|| "Msg".to_string());
    plan.msg_module = Some(msg_module);
    plan.msg_module_name = db.module_name(msg_module).to_string();
    plan.msg_q = if msg_module == entry {
        String::new()
    } else {
        "SpaMsgMod_.".to_string()
    };
    plan.all_ctors = variants.len();
    for c in nav_ctors.iter().filter(|c| variants.contains(c)) {
        let arity = union_variant_arity(&msg_decl, c).unwrap_or(0);
        let fields = settle_closure(c, report, &mut memo, &mut HashSet::new()).map(keep_model);
        plan.nav.push((c.clone(), arity, fields));
    }
    plan
}

/// Insert builder `lines` (each ending in `\n`) before the paren at `close` that
/// ends the `Spa.app` argument. When that paren opens its own line (the
/// synthesised form) the lines go before it; when it shares a line with the
/// config record (`… })`, a hand-written entry) they go after a line break at
/// the paren, so the record's closing brace is never split from its fields.
fn insert_before_closing_paren(out: &mut String, line_start: usize, close: usize, lines: &str) {
    if out[line_start..close].trim().is_empty() {
        out.insert_str(line_start, lines);
    } else {
        out.insert_str(close, &format!("\n{lines}        "));
    }
}

/// Insert one `|> Spa.with… ` builder line into the synthesised `main`'s config
/// chain, immediately before the line that closes the `Spa.app` argument (the
/// same placement as [`inject_model_decoder_into_main`]). Idempotent on
/// `marker`; a `main` that is not the app builder is returned unchanged.
fn inject_config_builder_into_main(main_text: &str, marker: &str, line: &str) -> String {
    if main_text.contains(marker) {
        return main_text.to_string();
    }
    if !main_text.contains("Spa.app") && !main_text.contains("Spa.config") {
        return main_text.to_string();
    }
    let close = match main_text.rfind(')') {
        Some(i) => i,
        None => return main_text.to_string(),
    };
    let line_start = main_text[..close].rfind('\n').map(|n| n + 1).unwrap_or(0);
    let mut out = main_text.to_string();
    insert_before_closing_paren(&mut out, line_start, close, line);
    out
}

/// The names the pure model expression of `init` REFERENCES (plain and the last
/// segment of qualified references), read from the syntax tree. Record field
/// labels and string contents are not references.
fn init_model_refs(init_val: &syntax::ast::Decl) -> Vec<String> {
    let Some((model, _cmd)) = init_return_tuple(init_val) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for n in model.syntax().descendants() {
        match n.kind() {
            SyntaxKind::RefExpr => out.push(n.text().to_string().trim().to_string()),
            SyntaxKind::QualRefExpr => {
                let t = n.text().to_string();
                if let Some(last) = t.trim().rsplit('.').next() {
                    out.push(last.to_string());
                }
            }
            _ => {}
        }
    }
    out
}

/// The client's first-paint model BLANK: the model `init ()` returns, read in
/// the generated client entry (`Codec.auto <blank>` derives the model codec).
///
/// It is a CALL, never a copy of the model expression's text. The text kept
/// its references and lost their scope: a name bound by a `let` around the
/// returned tuple, a parameter of `init`, and a private top-level binding (or
/// import alias) of a sibling module that declares `init` all named nothing in
/// the client entry, so `sky build --target web:app` failed with `Undefined
/// name` on a program that checks (`examples/19-skyforum`: `seedComments`).
/// `init` itself is in the client tree and resolves every name in its own
/// scope; the generated backend calls `init ()` on the same contract (its SSR
/// seed, the request model). `None` when `init` does not return a
/// `( model, cmd )` tuple the split can read (the caller then omits the codec).
fn init_pure_model_expr(_src: &str, init_val: &syntax::ast::Decl) -> Option<String> {
    init_return_tuple(init_val)?;
    Some(
        "case init () of\n        ( spaBlankModel_, _ ) ->\n            spaBlankModel_".to_string(),
    )
}

/// Drill `init`'s value body (through any `let … in`) to its returning
/// `( model, cmd )` tuple and return the two element exprs. `None` when the body
/// is not a 2-tuple.
fn init_return_tuple(
    init_val: &syntax::ast::Decl,
) -> Option<(syntax::ast::Expr, syntax::ast::Expr)> {
    let vd = match init_val {
        syntax::ast::Decl::Value(v) => v,
        _ => return None,
    };
    let mut ret = vd.body()?;
    while let syntax::ast::Expr::Let(l) = ret {
        ret = l.body()?;
    }
    let tuple = match ret {
        syntax::ast::Expr::Tuple(t) => t,
        _ => return None,
    };
    let mut elems = tuple
        .syntax()
        .children()
        .filter_map(syntax::ast::Expr::cast);
    let model = elems.next()?;
    let cmd = elems.next()?;
    if elems.next().is_some() {
        return None; // not a 2-tuple
    }
    Some((model, cmd))
}

/// Extract the literal route PATTERN strings from a synthesised `spaRoutes_`
/// binding source (e.g. `List.concatMap App.spaRoute ([ App.route "/" Home,
/// App.route "/items" Items ])`) so the backend can register one SSR GET handler
/// per pattern. Per-pattern registration (not one wildcard) is what lets asset
/// GETs fall through to `Server.static`: each literal pattern is a more-specific
/// mux entry that beats the static catch-all, while `main.wasm` / `wasm_exec.js`
/// match none of them (design §4.1). Only LITERAL patterns are extracted — a
/// pattern built from a variable is not statically visible and simply is not
/// pre-registered (its route resolves client-side); the root `/` is always
/// covered by the `GET /{$}` fallback the caller keeps. Returns patterns in
/// source order, de-duplicated, with the bare root `/` dropped (the caller emits
/// it as the exact-root `GET /{$}`).
fn spa_ssr_route_patterns(routes_src: &str) -> Vec<String> {
    // Strip comments FIRST. This scan now runs over whole module sources
    // (spa_split::generate scans every project module so a sibling `Routes.sky`
    // is seen), and a `--`/`{- -}` comment that mentions `App.route "…"` — a
    // docstring, a code sample — would otherwise be scraped as a real pattern
    // and emitted as a malformed `Server.api "GET …"` the Go mux rejects.
    let routes_src = strip_sky_comments(routes_src);
    let routes_src = routes_src.as_str();
    let mut out: Vec<String> = Vec::new();
    // Walk each `App.route`/`App.routeInt`/`App.routeParam`/`Spa.route` head and
    // take its first string-literal argument as the pattern.
    for head in ["App.route", "App.routeInt", "App.routeParam", "Spa.route"] {
        let mut rest = routes_src;
        while let Some(i) = rest.find(head) {
            let after = &rest[i + head.len()..];
            // Find the first quote after the head (the pattern literal).
            if let Some(q) = after.find('"') {
                let tail = &after[q + 1..];
                if let Some(end) = tail.find('"') {
                    let pat = &tail[..end];
                    // A valid route pattern is an absolute path (`/…`); requiring
                    // the leading slash rejects a stray non-path literal the scan
                    // might otherwise pick up and hand to the Go mux.
                    if pat.starts_with('/') && pat != "/" && !out.contains(&pat.to_string()) {
                        out.push(pat.to_string());
                    }
                    rest = &tail[end + 1..];
                    continue;
                }
            }
            rest = &after[..];
        }
    }
    out
}

/// The PATHS of every `App.api "GET <path>" …` / `Spa.api "GET <path>" …`
/// endpoint in `routes_src`, its method verb parsed off the `"METHOD /path"`
/// literal — the set the per-route SSR page mounts must NOT duplicate (FINDING
/// A). Only GET endpoints are returned: the SSR page mounts are all
/// `GET <path>`, so a GET api endpoint on the same path is the sole collision
/// that double-registers a mux pattern; a `POST`/`PUT`/… endpoint on a page path
/// is a distinct pattern. Comments are stripped first (a `--` / `{- -}` sample
/// mentioning `App.api` must not be scraped as a real endpoint), matching
/// `spa_ssr_route_patterns`. The head match is boundary-guarded so `App.api`
/// does not fire inside the GENERATED `App.apiServerRoute` (this scan runs over
/// original module sources, which have none, but the guard keeps it robust).
fn spa_api_get_paths(routes_src: &str) -> Vec<String> {
    let routes_src = strip_sky_comments(routes_src);
    let routes_src = routes_src.as_str();
    let mut out: Vec<String> = Vec::new();
    for head in ["App.api", "Spa.api"] {
        let mut rest = routes_src;
        while let Some(i) = rest.find(head) {
            let after = &rest[i + head.len()..];
            // Boundary: `App.api` must be followed by the call's argument, i.e.
            // whitespace or `(` (rejects `App.apiServerRoute`).
            let boundary_ok = after
                .chars()
                .next()
                .map(|c| c.is_whitespace() || c == '(')
                .unwrap_or(false);
            if !boundary_ok {
                rest = after;
                continue;
            }
            if let Some(q) = after.find('"') {
                let tail = &after[q + 1..];
                if let Some(end) = tail.find('"') {
                    let lit = &tail[..end];
                    let mut it = lit.split_whitespace();
                    let method = it.next().unwrap_or("");
                    let path = it.next().unwrap_or("");
                    if method.eq_ignore_ascii_case("GET")
                        && path.starts_with('/')
                        && !out.contains(&path.to_string())
                    {
                        out.push(path.to_string());
                    }
                    rest = &tail[end + 1..];
                    continue;
                }
            }
            rest = after;
        }
    }
    out
}

/// Blank out Sky comments (`--` line, `{- -}` block, nestable) so a
/// text-level scan does not read code samples or docstrings as source. String
/// literals are respected (a `--` inside `"…"` is not a comment). A best-effort
/// scanner — triple-quoted strings are not special-cased — sufficient for the
/// route-literal extraction it guards.
fn strip_sky_comments(src: &str) -> String {
    let chars: Vec<char> = src.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(src.len());
    let mut i = 0usize;
    let mut in_str = false;
    let mut block_depth = 0usize;
    while i < n {
        let c = chars[i];
        let c2 = if i + 1 < n { Some(chars[i + 1]) } else { None };
        if block_depth > 0 {
            if c == '{' && c2 == Some('-') {
                block_depth += 1;
                i += 2;
                continue;
            }
            if c == '-' && c2 == Some('}') {
                block_depth -= 1;
                i += 2;
                continue;
            }
            // Preserve newlines so line structure is roughly kept.
            if c == '\n' {
                out.push('\n');
            }
            i += 1;
            continue;
        }
        if in_str {
            out.push(c);
            if c == '\\' {
                if let Some(nc) = c2 {
                    out.push(nc);
                    i += 2;
                    continue;
                }
            }
            if c == '"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if c == '"' {
            in_str = true;
            out.push(c);
            i += 1;
            continue;
        }
        if c == '-' && c2 == Some('-') {
            while i < n && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '{' && c2 == Some('-') {
            block_depth = 1;
            i += 2;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

/// The NotFound fallback of a route-less Std.App backend (F8): the page `/`
/// serves, sent with 404. With a server render that is `ssrHandler`; without
/// one it is the dist shell (`index.html`), and a dist the backend cannot read
/// stays a plain 404.
fn routeless_not_found_handler(emit_ssr: bool) -> String {
    let (param, page) = if emit_ssr {
        ("req", "ssrHandler req")
    } else {
        ("_", 
        "SpaFile_.readFile \"../frontend/dist/index.html\"\n\
         \x20       |> SpaTask_.map SpaServer_.html\n\
         \x20       |> SpaTask_.onError (\\_ -> SpaTask_.succeed (SpaServer_.text \"404 page not found\"))")
    };
    format!(
        "-- A route-less app shows its view for every path (as on Sky.Live): an\n\
         -- unknown path is the page `/` serves, with 404.\n\
         spaRoutelessNotFound_ : SpaServer_.Handler\n\
         spaRoutelessNotFound_ {param} =\n\
         \x20   {page}\n\
         \x20       |> SpaTask_.map (SpaServer_.withStatus 404)\n\n\n"
    )
}

/// The wire codec of an `Error` in a Sky.Spa RPC answer: `Codec.error`, with
/// `Error.redactForClient` on the encode side (v0.33.0). In production the
/// client gets an internal error's kind and a reference id; the server log
/// gets the full text under the same id. Dev, and `App.withRpcErrorDetail`,
/// keep the full text (sky-stdlib/Sky/Core/Error.sky).
pub(crate) const SPA_ERROR_WIRE_CODEC: &str =
    "(SpaCodec_.map (\\spaErr_ -> spaErr_) SpaError_.redactForClient SpaCodec_.error)";

/// Redacts every `Error` inside a value the backend sends to the client
/// through a codec that does not redact by itself (v0.33.0): the first-paint
/// model seed and an auto-derived record codec, both `Codec.auto`, whose
/// reflective encoder wrote an `Error`'s text as it was. Same policy as
/// [`SPA_ERROR_WIRE_CODEC`] (`Error.redactAllForClient` applies
/// `Error.redactForClient` at every depth).
pub(crate) const SPA_REDACT_ALL: &str = "SpaError_.redactAllForClient";

/// `codec` with [`SPA_REDACT_ALL`] on its encode side.
fn redacting_codec(codec: &str) -> String {
    format!("SpaCodec_.map (\\spaV_ -> spaV_) {SPA_REDACT_ALL} {codec}")
}

/// The session state machinery of a backend whose app declares
/// `App.withSessionState` (#374, runtime-go/rt/session_state.go). Emitted only
/// then: an app without it gets none of it.
const SESSION_STATE_SCOPE_DECLS: &str = "\
-- SESSION STATE (#374, App.withSessionState). Each handler runs in the\n\
-- request's session state scope: `Session.get` / `Session.update` find the\n\
-- session of the signed `sky_spa` cookie (verified on the first Session call\n\
-- only), and a request with no valid cookie gets an anonymous one when it\n\
-- writes (a page response mints it up front). The handler's task is built\n\
-- inside the scope (`Task.lazy`).\n\
spaSessionStateScopeK_ : Bool -> SpaSecret_.Secret -> SpaServer_.Request -> Task Error SpaServer_.Response -> Task Error SpaServer_.Response\n\
spaSessionStateScopeK_ =\n\
\x20   SpaFfi_.kernel \"Spa_sessionStateScope\"\n\n\n\
spaStateSecretK_ : () -> SpaSecret_.Secret\n\
spaStateSecretK_ =\n\
\x20   SpaFfi_.kernel \"Spa_sessionSecret\"\n\n\n\
spaStateSecret_ : SpaSecret_.Secret\n\
spaStateSecret_ =\n\
\x20   spaStateSecretK_ ()\n\n\n\
spaStateScope_ : Bool -> SpaServer_.Handler -> SpaServer_.Request -> Task Error SpaServer_.Response\n\
spaStateScope_ page handler req =\n\
\x20   spaSessionStateScopeK_ page spaStateSecret_ req (SpaTask_.lazy (\\_ -> handler req) |> SpaTask_.andThen (\\spaInner_ -> spaInner_))\n\n\n\
-- Boot: opens the session store and turns the state on. In production it\n\
-- refuses a `memory` store shared by several replicas.\n\
spaSessionStateBoot_ : () -> Task Error ()\n\
spaSessionStateBoot_ =\n\
\x20   SpaFfi_.kernel \"Spa_sessionStateBoot\"\n\n\n";

/// The body limit of a generated `/_rpc/<Msg>` route that carries no file:
/// max(1 MiB, the 3,000,000-byte saved-model ceiling), so a whole-model
/// request always fits (v0.33.0).
pub(crate) const SPA_RPC_MAX_BODY: u64 = 3_000_000;

/// The upload limit of an upload Msg's route when the app sets no
/// `App.withMaxUpload` (v0.33.0): 25 MiB.
pub(crate) const SPA_DEFAULT_MAX_UPLOAD: u64 = 25 * 1024 * 1024;

/// One generated `/_rpc/<Msg>` route of the backend's route list, with its
/// request limit: `upload` (an Int expression) for a Msg a `Ui.onFile` /
/// `Ui.onImage` fills, else [`SPA_RPC_MAX_BODY`]. Config only: the
/// request-limit phase enforces it (`rt.RouteSecurityConfig`).
fn rpc_route_line(name: &str, handler: &str, upload: Option<&str>) -> String {
    let limit = match upload {
        Some(n) => format!("SpaServer_.withMaxUpload ({n})"),
        None => format!("SpaServer_.withMaxBody {SPA_RPC_MAX_BODY}"),
    };
    format!("        , SpaServer_.rpc \"POST /_rpc/{name}\" {handler} |> {limit}")
}

/// The server branches whose payload a `Ui.onFile` / `Ui.onImage` fills: each
/// constructor in `server` named in the argument of an `onFile` / `onImage`
/// (a constructor, a lambda that applies one, a qualified name) in `texts`.
/// A Msg built through a helper the scan cannot see keeps the plain body
/// limit; an app that uploads through one sets `App.withMaxBody`.
pub(crate) fn upload_msg_ctors(texts: &[String], server: &HashSet<&str>) -> HashSet<String> {
    let mut out = HashSet::new();
    for text in texts {
        let b = text.as_bytes();
        for kw in ["onFile", "onImage"] {
            let mut from = 0;
            while let Some(off) = text[from..].find(kw) {
                let at = from + off;
                from = at + kw.len();
                let before_ok = at == 0 || {
                    let c = b[at - 1];
                    !(c.is_ascii_alphanumeric() || c == b'_')
                };
                let after_ok = b
                    .get(from)
                    .is_none_or(|c| !(c.is_ascii_alphanumeric() || *c == b'_'));
                if !before_ok || !after_ok {
                    continue;
                }
                // The argument: up to a top-level `,` `]` `)` or the line end.
                let mut depth = 0i32;
                let mut end = from;
                while end < b.len() {
                    match b[end] {
                        b'(' | b'[' | b'{' => depth += 1,
                        b')' | b']' | b'}' if depth == 0 => break,
                        b')' | b']' | b'}' => depth -= 1,
                        b',' if depth == 0 => break,
                        b'\n' if depth == 0 => break,
                        _ => {}
                    }
                    end += 1;
                }
                for word in text[from..end]
                    .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '.'))
                {
                    let last = word.rsplit('.').next().unwrap_or("");
                    if server.contains(last) {
                        out.insert(last.to_string());
                    }
                }
            }
        }
    }
    out
}

/// Each server arm whose static effect set (the partition's transitive
/// families, the set the trust gate reads) holds a family
/// [`crate::spa_trust::is_guarded_effect`] guards, mapped to those families,
/// sorted and comma separated. Several branches of one constructor merge.
fn forge_arm_families(report: &SpaPartitionReport) -> BTreeMap<String, String> {
    let mut by_ctor: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for b in report.branches.iter().filter(|b| b.server) {
        for f in &b.effect_families {
            if crate::spa_trust::is_guarded_effect(f) {
                by_ctor
                    .entry(ctor_name(&b.msg).to_string())
                    .or_default()
                    .insert(f.clone());
            }
        }
    }
    by_ctor
        .into_iter()
        .map(|(c, fs)| (c, fs.into_iter().collect::<Vec<_>>().join(",")))
        .collect()
}

fn gen_backend(
    file: &SourceFile,
    src: &str,
    imports: &[ImportInfo],
    server: &[(String, BranchIo)],
    model_fields: &[ModelFieldTy],
    copied: &CopiedNames<'_>,
    // The entry module's name (the source of the copies its own decls give).
    entry_name: &str,
    // The `import Shared exposing (…)` clause for the entry (an explicit list that
    // excludes copied names still reachable via a surviving `exposing (..)`).
    shared_expose: &str,
    push_mode: bool,
    broker_url: Option<&str>,
    ssr_route_patterns: &[String],
    init_src: &str,
    // Server branch ctor names whose RPC handler settles a `Cmd.perform` chain
    // server-side (server-internal effect chaining).
    chaining: &HashSet<String>,
    // PATTERN-2 (client-result perform): a server root whose RPC RUNS its server
    // task and answers with the task RESULT (`spaRunPerform_ cmd`), for the
    // frontend to dispatch client-side.
    client_result: &HashMap<String, ClientResultInfo>,
    // The app's declared static-file mount `(dir, url-prefix)` (see
    // [`app_static_mount`]). `Some` → the backend gets a LIVE `Server.static`
    // mount reading that dir from disk at request time, so files WRITTEN at
    // runtime (an admin image upload to `public/products/<uuid>`) serve — exactly
    // as Sky.Live serves its static dir live. The build-time `dist` copy only
    // covers assets present at build. `None` (or an empty prefix) → no live
    // mount, the `dist` catch-all is the only static route.
    static_mount: Option<&(String, String)>,
    // STATELESS SIGNED SESSION: the identity fields the backend signs into the
    // `sky_sid` cookie and verifies on every RPC + SSR (empty → nothing emitted).
    session_proj: &[SessionProjField],
    warnings: &mut Vec<String>,
    // SPA-3: the follow-up context + the Msg qualifier for the backend entry.
    follow: Option<(&FollowCtx, &str)>,
    // R2: what the SSR settle writes, for the page's seed-field marker.
    settle: &SettlePlan,
    // `withClientCrypto`: the `Maybe` key fields the first paint writes as
    // `Nothing` (see [`device_only_fields`]).
    device_only: &[String],
    // The model's type as the entry can name it (see [`ssr_model_anno`]):
    // the first-paint encoder is annotated with it.
    model_anno: Option<&str>,
    // E-4: the hash of the generated wire schema, set at boot and carried by
    // every page (`<meta name="sky-wire">`), so a tab from an older deploy is
    // told to reload instead of sending a request the backend cannot read.
    wire_hash: &str,
    returned_scrolls: bool,
    // v0.33.0: the server branches whose payload a `Ui.onFile` / `Ui.onImage`
    // fills ([`upload_msg_ctors`]); their routes take the upload limit.
    upload_msgs: &HashSet<String>,
    // The type world, for the shared `Encodable` check on the first-paint model.
    db: &dyn ty::TyDb,
    // #374: the app declares `App.withSessionState`. Each RPC, SSR page, init
    // RPC, sign-out and `App.api` handler then runs in the request's session
    // state scope, and `main` boots the state. `false`: the backend is
    // byte-identical to one built before Std.Session existed.
    session_state: bool,
    // v0.33.0: each server arm whose static effect set holds a family the
    // trust gate guards, with those families (sorted, comma separated). Its
    // handler passes the Msg through `spaForgeArm_` before `update`, so the
    // `sky fuzz --forge` counter sees the arm even when no span or kernel of
    // the family counts ([`forge_arm_families`]).
    forge_arms: &BTreeMap<String, String>,
    // v0.33.0 P1: the signed values the backend tags and checks
    // (spa_signed.rs, docs/skyspa/auto-split.md §30). Inactive: nothing is
    // emitted and the backend is unchanged.
    signed: &crate::spa_signed::SignedPlan,
    // The signed fields whose type `Shared` names (`SpaFieldTy_<f>_`).
    signed_field_tys: &[(String, String)],
) -> Result<String, String> {
    // Imports: keep every input import EXCEPT Std.Spa (framework, main-only),
    // then add the server-side machinery.
    let mut import_lines: Vec<String> = imports
        .iter()
        .filter(|i| i.module_path.rsplit('.').next() != Some("Spa"))
        // A type/codec copied into `Shared` arrives via `import Shared exposing
        // (..)`; drop it from any original import (e.g. a verbatim `import Data
        // exposing (Item, itemCodec, …)`) so the backend does not double-import it.
        .map(|i| strip_names_from_import_exposing(&i.text, &copied.from_module(&i.module_path)))
        .collect();
    // The framework modules the generated code calls are NOT added here: the
    // generated code names them only through the split's reserved aliases
    // (`SpaServer_`, `SpaCodec_`, … — [`RESERVED_ALIASES`]), and
    // [`ensure_reserved_imports`] adds `import <module> as <alias>` for each
    // alias a written file uses. The app's own imports stay as written, so a
    // project module named `Server` or an `import Sky.Http.Server as Http` can
    // never capture or hide a generated reference.
    // Server-internal effect chaining: a chaining branch's handler calls the
    // `Spa_settleServerChain` kernel alias, which needs `Sky.Ffi`.
    // Push mode (an app with `Cmd.publish` / `Sub.subscribeTopic`) runs both as
    // well: before v0.33.0 it left them out, so a client-result branch's
    // handler answered `{}` for a `{ result }` response and did not build, and
    // a chaining branch answered its first model without running the chain.
    let any_chaining = server.iter().any(|(n, _)| chaining.contains(n));
    // PATTERN-2: a client-result root's handler runs `spaRunPerform_`, a
    // `Sky.Ffi` kernel alias, so it needs `Sky.Ffi` too.
    let any_client_result = server.iter().any(|(n, _)| client_result.contains_key(n));
    let any_follow = follow
        .map(|(fc, _)| server.iter().any(|(n, _)| fc.branches.contains_key(n)))
        .unwrap_or(false);
    if let Some((fc, q)) = follow {
        if any_follow && !q.is_empty() {
            import_lines.push(format!("import {} as SpaMsgMod_", fc.msg_module_name));
        }
    }
    // R2: the per-constructor onNavigate seed-field table names Msg
    // constructors; import the union's module under the same alias.
    let msg_alias_line = format!("import {} as SpaMsgMod_", settle.msg_module_name);
    if !settle.nav.is_empty() && !settle.msg_q.is_empty() && !import_lines.contains(&msg_alias_line)
    {
        import_lines.push(msg_alias_line);
    }
    // SSR (design §4.1): a backend that carries `view`/`init` (≥1 server branch,
    // or push) gets an SSR `GET /{$}` route that renders the first paint. It
    // needs `Sky.Ffi` (the `Spa_ssr*` render-kernel aliases) and `Sky.Core.Task`
    // (the handler answers `Task Error Response`). Two gates narrow it:
    //   - a static-only backend (§2.5 — no app decls copied) has no `view` to
    //     render and is skipped (P2); and
    //   - the SSR route references the `spaView_` + `spaHead_` bindings that the
    //     App→Spa synthesis emits (main.rs::synthesize_spa_source), so SSR is
    //     scoped to the AUTO-SYNTHESISED `Std.App` path — a HAND-authored
    //     `Spa.app` backend has `view`/`init` under their own names + an inline
    //     `Spa.withHead`, no `spaView_`/`spaHead_`, so it keeps today's static
    //     shell (design §10 q2: require Std.App for automatic SSR).
    let has_synth_view = file
        .decls()
        .any(|d| decl_name(&d).as_deref() == Some("spaView_"));
    let has_synth_head = file
        .decls()
        .any(|d| decl_name(&d).as_deref() == Some("spaHead_"));
    // The `<html>` attribute builder (`App.withDocument`): the synthesis emits
    // `spaDocument_` (a `[]` default when the app sets none). The SSR page
    // writes its attributes through `Spa_ssrWithDocument`.
    let has_synth_document = file
        .decls()
        .any(|d| decl_name(&d).as_deref() == Some("spaDocument_"));
    // Per-route SSR (design §4.1): the App→Spa synthesis emits named
    // `spaRoutes_` / `spaNotFound_` bindings (main.rs synthesize_spa_source) so
    // the SSR handler can resolve the REQUEST path to the route's page
    // server-side (Spa_ssrResolveModel), rendering `/`, `/items`, … each to its
    // own content instead of only the root P1 rendered. A route-less app has
    // neither binding and keeps the root-only render.
    let has_synth_routes = file
        .decls()
        .any(|d| decl_name(&d).as_deref() == Some("spaRoutes_"));
    // GAP-1: the App→Spa synthesis emits a `spaApiRoutes_` binding (main.rs
    // synthesize_spa_source) when `withRoutes` MIXES page routes with `App.api`
    // server endpoints. The backend mounts those as real `Server` handlers
    // (`List.concatMap App.apiServerRoute spaApiRoutes_`), appended to the
    // `Server.listen` route list — the client (Spa) cannot carry a server handler.
    let has_synth_api_routes = file
        .decls()
        .any(|d| decl_name(&d).as_deref() == Some("spaApiRoutes_"));
    // Boot setup: the App→Spa synthesis (main.rs synthesize_spa_source) captures
    // the app `main`'s boot-setup `let`-prefix (schema creation, migrations,
    // seeding, env load) into a NAMED, server-tainted `spaBootSetup_ : Task Error
    // ()` binding. The backend `main` must FORCE it before `Server.listen`, so
    // the server runs the setup before it starts serving; otherwise a deployed
    // backend serves empty data (no schema / no seed). It is dropped from the
    // wasm frontend by the taint analysis, so only the backend runs it.
    // Configuration is code: the synthesis carries `App.withConfig` /
    // `App.withBase` into a `spaServerConfig_` task (`App.applyServerConfig`),
    // run first at boot so the store, TTL, log and database the code names are
    // in place before anything opens them.
    let has_synth_server_config = file
        .decls()
        .any(|d| decl_name(&d).as_deref() == Some("spaServerConfig_"));
    let has_synth_boot_setup = file
        .decls()
        .any(|d| decl_name(&d).as_deref() == Some("spaBootSetup_"));
    // Fix 5: the App→Spa synthesis (main.rs synthesize_spa_source) carries
    // `App.withGuard` into a NAMED top-level `spaGuard_` binding so this backend
    // can reference it. It is the per-Msg authorisation guard the backend
    // enforces on every `/_rpc/<Msg>` handler BEFORE `update` runs — the TRUSTED
    // check, because the wasm client is untrusted and can forge any RPC call. A
    // hand-authored Sky.Spa backend has no such binding.
    let has_synth_guard = file
        .decls()
        .any(|d| decl_name(&d).as_deref() == Some("spaGuard_"));
    // `App.withConsoleAuth` is carried into a NAMED top-level `spaConsoleAuth_`
    // binding (main.rs synthesize_spa_source). The backend mounts the Sky
    // Console, so it registers the gate with `Server.setConsoleAuth` before
    // `Server.listen`; `SKY_CONSOLE_AUTH=app` then admits only the app's own
    // users. A hand-authored Sky.Spa backend has no such binding.
    let has_synth_console_auth = file
        .decls()
        .any(|d| decl_name(&d).as_deref() == Some("spaConsoleAuth_"));
    // Fix 2: `spaOnRequest_` seeds `init`'s SSR model from the real request
    // (path / query / cookies / headers), and `spaOnNavigate_` is fired per
    // resolved route so per-route data (not just init's path-independent read)
    // is settled into the embedded `#sky-model`. Both settle under the
    // goroutine-local SSR-safe guard (spa_ssr_safe.go), so a destructive effect
    // in the folded command self-suppresses — a GET never mutates.
    let has_synth_on_request = file
        .decls()
        .any(|d| decl_name(&d).as_deref() == Some("spaOnRequest_"));
    // The app's `subscriptions` function, for the `GET /_sky/sub` authorisation.
    // The App→Spa synthesis names it `spaSubscriptions_` (main.rs
    // synthesize_spa_source) whatever the app wrote in the `App.app` record (a
    // name, a sibling-module reference, an inline lambda). A hand-authored
    // `Spa.app` entry is read by its conventional top-level name. Neither →
    // `None`, and the sub endpoint fails closed.
    let subs_fn: Option<&'static str> = if file
        .decls()
        .any(|d| decl_name(&d).as_deref() == Some("spaSubscriptions_"))
    {
        Some("spaSubscriptions_")
    } else if file
        .decls()
        .any(|d| decl_name(&d).as_deref() == Some("subscriptions"))
    {
        Some("subscriptions")
    } else {
        None
    };
    let has_synth_on_navigate = file
        .decls()
        .any(|d| decl_name(&d).as_deref() == Some("spaOnNavigate_"));
    // Data-resolved SSR (design §4.2): the GET-safe allowlist, applied
    // FAIL-CLOSED at synthesis over the app's `init` source. The settle
    // (Spa_ssrSettle) runs `init`'s `cmd0` to a data-bearing model server-side —
    // so the first paint carries REAL per-route content (the item list, the blog
    // post body) a crawler sees — but ONLY when `init`'s command is provably a
    // curated GET-safe read. See init_cmd_is_get_safe: this is where the
    // "a GET must never mutate / run a non-deterministic effect" boundary is
    // enforced. An `init` whose command is a write, is non-deterministic, or is
    // any shape this scan cannot recognise gets NO settle and renders the pure
    // `init` model (chrome-only, exactly P1) — the fail-closed default.
    // The `init` source (its declaring module resolved by the caller — `init`
    // may live in a sibling module, the sky-lang.org shape) joins EVERY decl
    // named `init` (annotation + value binding are separate decls) so the scan
    // sees the body — matching only the annotation `init : () -> ( Model, Cmd
    // Msg )` would miss the `File.readFile` in the body.
    let init_get_safe = init_cmd_is_get_safe(init_src);
    // Emit the SSR route for a synthesised (`Std.App`) app when the backend has
    // real per-request work to do: EITHER a server branch / push, OR a GET-safe
    // `init` read to settle (the sky-lang.org content-site shape — a DB read at
    // `init` with a purely-navigational `update` and therefore NO server branch).
    // Without the `init_get_safe` arm that shape falls to a static-only backend
    // (no SSR, no `#sky-model`), so the client-leg strip would compile but the
    // client would boot to empty data. `has_synth_view && has_synth_head` scopes
    // this to the synthesis output, whose `init`/`view` are plain TEA safe to run
    // server-side (a hand-authored Sky.Spa client, whose `init`/`view` reference
    // client-only `Std.Spa`, has no `spaView_`/`spaHead_` and keeps today's shell).
    // Fix 2: a routed `onNavigate` is ALSO real per-request work to settle — the
    // per-route data lives in `onNavigate page`'s command, not in `init`. Its
    // reads settle under the SSR-safe guard, so this needs no static allowlist
    // proof (a destructive effect in the fired command self-suppresses at
    // runtime — spa_ssr_safe.go). So SSR now emits for the onNavigate content-site
    // shape (`init = Cmd.none`, per-route data loaded on navigation) too.
    let nav_ssr = has_synth_routes && has_synth_on_navigate;
    // F1: a routed app's route paths are pages. A cold GET of `/about` must be
    // 200 with that route's first paint and an unknown path the NotFound page
    // with 404 (docs/skyspa/overview.md), even when every arm runs in the
    // client. Without this a fully client-local routed app got a static-only
    // backend: `/` served the static shell and every other route was the file
    // server's plain 404.
    let route_ssr = has_synth_routes;
    let emit_ssr = (!(server.is_empty() && !push_mode) || init_get_safe || nav_ssr || route_ssr)
        && has_synth_view
        && has_synth_head;
    if emit_ssr {
        // Fix 7: the SSR first paint embeds the WHOLE model via
        // `Codec.toJson (Codec.auto resolved)` and the client decodes it with the
        // symmetric `Codec.fromJson (Codec.auto blank)`. `Codec.auto` compiles for
        // ANY model, so a field whose type it cannot round-trip (today: the opaque
        // `Secret`) used to fail ONLY at runtime — a console.error + a silent
        // fall-back to `init` (empty) while Sky.Live rendered the real value.
        // Catch it HERE, at `sky build --target web:app`, naming the field + type.
        // (A Secret carried in an RPC read/write set is already a HARD build error
        // in build_wire; this covers the SSR-embed path, which build_wire never
        // sees because it runs `Codec.auto` over the whole value at runtime.)
        for f in model_fields {
            // A device-only key field is written as `Nothing` (cleared below).
            if device_only.contains(&f.name) {
                continue;
            }
            if let Some((ty_label, why)) = codec_auto_unencodable(f, Some(db)) {
                // A secret in the model is an error (#374): the first paint
                // would put it in the page. It belongs in the session state.
                if field_holds_secret(f) {
                    return Err(format!(
                        "sky.spa: model field `{}` has type `{}`, which holds a secret. The \
                         model goes to the browser: the first paint writes it into the page. \
                         Keep it in `App.withSessionState` (server-only state for each \
                         session, read with `Session.get` in a server branch), never in the \
                         model. {}",
                        f.name, ty_label, why
                    ));
                }
                warnings.push(format!(
                    "model field `{}` has type `{}`, which `Codec.auto` cannot round-trip through the Sky.Spa SSR model embed. {}",
                    f.name, ty_label, why
                ));
            }
        }
    }
    import_lines.push(shared_expose.to_string());

    // All decls except `main` (both its annotation and value), verbatim —
    // MINUS the types/codecs copied into Shared (they arrive via `import Shared
    // exposing (..)`; re-declaring them here would be a duplicate definition).
    //
    // EXCEPTION: a STATIC-ONLY backend (no server branches, no push) runs no app
    // logic at all — it only serves the wasm client's assets. Its `init`/`update`/
    // `view`/`subscriptions` are dead here, and for a hand-authored Sky.Spa client
    // (issue #195) they reference the client-only `Std.Spa` framework
    // (`Spa.getJson`/`postJson`, and the `Spa_app`/`Spa_config` kernels are
    // `//go:build js` wasm-only), whose import this backend drops (above). Copying
    // them would leave `Spa.*` undefined server-side. So a static-only backend
    // copies NONE of the app's `*.sky` decls — just Shared + serverPort + main.
    // (When there ARE server branches, `update` is reused by the RPC handlers and
    // — in a well-formed auto-split input — contains no `Std.Spa` references, so
    // it is copied verbatim as before.)
    //
    // EXCEPTION to the exception: when SSR is emitted for a GET-safe `init` on a
    // synthesised app with no server branch (`emit_ssr && server.is_empty()`), the
    // backend DOES run app logic — the SSR handler settles `init` + renders
    // `spaView_`/`spaHead_` — so it must copy those decls. `emit_ssr`'s
    // `has_synth_view && has_synth_head` guard already restricts this to the
    // synthesis output, whose decls carry no client-only `Std.Spa` reference.
    // An app with `App.api` server endpoints (`spaApiRoutes_`) is NOT static-only:
    // the backend must carry the api route binding + its handlers to mount them,
    // so its (synthesised, TEA-safe) decls are copied like any server-bearing app.
    // The same holds for a synthesised boot setup (`spaBootSetup_`, the app
    // `main`'s `let _ = <task>` prefix): the backend must run it before it
    // listens, whether or not `update` has a server branch. A static-only
    // backend used to drop it in silence, so a schema creation or seed in
    // `main` never ran under `--target web:app` for a fully client-local app.
    let static_only_backend = server.is_empty()
        && !push_mode
        && !emit_ssr
        && !has_synth_api_routes
        && !has_synth_console_auth
        && !has_synth_boot_setup;
    let mut body = String::new();
    if !static_only_backend {
        for d in file.decls() {
            if decl_name(&d).as_deref() == Some("main") {
                continue;
            }
            if let Some(n) = decl_name(&d) {
                if copied.declared_in(entry_name, &n) {
                    continue;
                }
            }
            body.push_str(slice(src, d.syntax()).trim_end());
            body.push_str("\n\n\n");
        }
    }

    // The generated handlers + serverPort + main.
    let mut handlers = String::new();
    let mut routes: Vec<String> = Vec::new();
    // #374: a handler in the request's session state scope (`page`: a page
    // response, which mints the anonymous `sky_spa` id up front). Without
    // `App.withSessionState` the handler is written as before.
    let scoped = |handler: &str, page: bool| -> String {
        if session_state {
            format!(
                "(spaStateScope_ {} {handler})",
                if page { "True" } else { "False" }
            )
        } else {
            handler.to_string()
        }
    };
    if session_state {
        handlers.push_str(SESSION_STATE_SCOPE_DECLS);
    }
    // v0.33.0 per-Msg request limits (config only; the request-limit phase
    // enforces them): an upload Msg's route takes `App.withMaxUpload`'s value
    // (`spaMaxUpload_`, main.rs synthesize_spa_source), else the default.
    let upload_limit = if file
        .decls()
        .any(|d| decl_name(&d).as_deref() == Some("spaMaxUpload_"))
    {
        "spaMaxUpload_".to_string()
    } else {
        SPA_DEFAULT_MAX_UPLOAD.to_string()
    };
    handlers.push_str("badRequest : String -> SpaServer_.Response\nbadRequest msg =\n    SpaServer_.withStatus 400 (SpaServer_.text msg)\n\n\n");
    // Fix 5: the 403 the server-side guard returns when it DENIES a message. A
    // denied `/_rpc/<Msg>` never runs `update` (no effect fires); a denied SSR
    // navigation renders the NotFound shell with no protected data settled.
    if has_synth_guard {
        handlers.push_str("forbidden : String -> SpaServer_.Response\nforbidden msg =\n    SpaServer_.withStatus 403 (SpaServer_.text msg)\n\n\n");
    }

    if returned_scrolls {
        handlers.push_str("spaCollectScrolls_ : any -> String\nspaCollectScrolls_ =\n    SpaFfi_.kernel \"Spa_collectScrolls\"\n\n\nspaInitScrollResponse_ : any -> String -> String\nspaInitScrollResponse_ =\n    SpaFfi_.kernel \"Spa_initScrollResponse\"\n\n\n");
    }
    if returned_scrolls {
        handlers.push_str("spaSsrScrollSettle_ : model -> any -> any -> ( model, Bool, String )\nspaSsrScrollSettle_ =\n    SpaFfi_.kernel \"Spa_ssrSettleFullScrolls\"\n\n\nspaJoinScrolls_ : List String -> String\nspaJoinScrolls_ =\n    SpaFfi_.kernel \"Spa_joinScrolls\"\n\n\nspaSsrPageScrolls_ : String -> String -> String -> String -> Bool -> Bool -> List String -> String -> String\nspaSsrPageScrolls_ =\n    SpaFfi_.kernel \"Spa_ssrPageSeededScrolls\"\n\n\n");
    }
    if returned_scrolls {
        handlers.push_str("spaScrollLegacy_ : SpaServer_.Request -> Bool\nspaScrollLegacy_ =\n    SpaFfi_.kernel \"Spa_isLegacyRpc\"\n\n\nspaScrollWireGuard_ : SpaServer_.Handler -> SpaServer_.Handler\nspaScrollWireGuard_ handler_ req_ =\n    if spaScrollLegacy_ req_ then\n        SpaTask_.succeed (SpaServer_.withHeader \"X-Sky-Status\" \"reload\" (SpaServer_.withStatus 409 (SpaServer_.text \"This page must reload before using the returned-scroll protocol\")))\n\n    else\n        handler_ req_\n\n\n");
    }
    // Server-internal effect chaining (docs/skyspa/auto-split.md). A server
    // branch that returns `Cmd.perform serverTask ToMsg` (where `ToMsg` is
    // dispatched ONLY server-side) must run the WHOLE chain inside its RPC and
    // answer with the final settled model — mirroring Sky.Live, where the loop
    // is server-side. `spaChainSettle_ model cmd update` folds every
    // server-runnable perform leaf back through `update` to a fixpoint and
    // returns the settled model (runtime-go/rt/spa_chain_notjs.go). `model` is a
    // plain type variable (the concrete Model binds it at the call site).
    let any_follow = follow
        .map(|(fc, _)| !fc.branches.is_empty())
        .unwrap_or(false);
    if any_chaining || any_follow {
        handlers.push_str(
            "-- Server-internal effect chaining: settle a `Cmd.perform` chain\n\
             -- server-side to its fixpoint and answer with the final model diff\n\
             -- (runtime-go/rt/spa_chain_notjs.go).\n\
             spaChainSettle_ : model -> any -> any -> ( model, any )\n\
             spaChainSettle_ =\n\
             \x20   SpaFfi_.kernel \"Spa_settleServerChain\"\n\n\n",
        );
    }
    if any_follow {
        handlers.push_str(
            "-- E-4: a request with no `X-Sky-Wire` header came from a page built\n\
             -- before v0.27.0, which cannot run follow-ups itself.\n\
             spaIsLegacyRpc_ : SpaServer_.Request -> Bool\n\
             spaIsLegacyRpc_ =\n\
             \x20   SpaFfi_.kernel \"Spa_isLegacyRpc\"\n\n\n\
             spaLegacySettle_ req m cmd =\n\
             \x20   if spaIsLegacyRpc_ req then\n\
             \x20       spaChainSettle_ m cmd update\n\n\
             \x20   else\n\
             \x20       ( m, cmd )\n\n\n",
        );
    }
    // PATTERN-2 (client-result perform): run the single server task inside a
    // branch's returned command and RETURN its RESULT, for the client to dispatch
    // through `update` (runtime-go/rt/spa_perform_notjs.go). The result type
    // `result` is a plain type variable — the concrete `Result Error T` binds it
    // at the call site (`result = spaRunPerform_ cmd`).
    if let Some((fc, q)) = follow {
        if any_follow {
            handlers.push_str(&render_follow_backend(fc, q));
        }
    }
    if server
        .iter()
        .any(|(n, _)| forge_arms.contains_key(n.as_str()))
    {
        handlers.push_str(
            "-- The `sky fuzz --forge` arm marker (runtime-go/rt/spa_fuzz.go): returns\n\
             -- the Msg unchanged and, when the forge counter is on, records that an\n\
             -- arm reaching a guarded effect family ran past the guard.\n\
             spaForgeArm_ : String -> String -> msg -> msg\n\
             spaForgeArm_ =\n\
             \x20   SpaFfi_.kernel \"Spa_forgeArm\"\n\n\n",
        );
    }
    if any_client_result {
        handlers.push_str(
            "-- Client-result perform: run the server task in the branch's command\n\
             -- and return its RESULT for the client to dispatch (pattern-2,\n\
             -- runtime-go/rt/spa_perform_notjs.go): `[ result ]`, or `[]` when\n\
             -- the command ran no server task (a `Cmd.none` leaf).\n\
             spaRunPerform_ : any -> result\n\
             spaRunPerform_ =\n\
             \x20   SpaFfi_.kernel \"Spa_runServerPerform\"\n\n\n",
        );
    }

    // Server→client PUSH: one process-shared broker, a Cmd-publish interpreter,
    // and the SSE stream handler body — all thin kernel aliases (spa_push.go).
    if push_mode {
        // The broker URL baked by `sky spa-split --broker <url>` (empty string
        // when absent → env/in-process). SKY_LIVE_BROKER_URL still overrides it
        // at runtime (effectiveBrokerUrl, live_redis_broker.go).
        let baked_url = sky_string_literal(broker_url.unwrap_or(""));
        handlers.push_str(&format!(
            "-- Server->client PUSH (SSE) — the auto-split's Sub.subscribeTopic /\n\
             -- Cmd.publish channel (docs/skyspa/auto-split.md §16). One process-shared\n\
             -- broker (a memoised CAF); each RPC handler fans its returned Cmd's\n\
             -- publishes through it; `GET /_sky/sub?topic=…` streams them as SSE. The\n\
             -- broker URL below is baked by `--broker`; SKY_LIVE_BROKER_URL overrides it.\n\
             spaNewBroker : String -> any\n\
             spaNewBroker =\n\
             \x20   SpaFfi_.kernel \"Spa_newBroker\"\n\n\n\
             spaBroker : any\n\
             spaBroker =\n\
             \x20   spaNewBroker {baked_url}\n\n\n\
             spaInterpretPublish : any -> Cmd Msg -> Task Error ()\n\
             spaInterpretPublish =\n\
             \x20   SpaFfi_.kernel \"Spa_interpretPublish\"\n\n\n\
             spaStreamTopic : any -> String -> (SpaStream_.StreamWriter -> Task Error ())\n\
             spaStreamTopic =\n\
             \x20   SpaFfi_.kernel \"Spa_streamTopic\"\n\n\n"
        ));
        // `GET /_sky/sub` AUTHORISATION (security). The topic comes from the
        // query string, so without a check anyone could stream any topic —
        // including a per-user one ("user:42"). FAIL CLOSED: the backend
        // rebuilds the model THIS visitor's app would hold (`init ()`, the
        // `withRequest` seed, and every session field from the VERIFIED
        // `sky_sid` cookie — the same composition the RPC handlers and the
        // console gate use), runs the app's OWN `subscriptions` on it, and
        // streams the topic only when that Sub names it (Spa_subAllowsTopic,
        // spa_push.go). Everything else answers 403. A subscription that
        // depends on a NON-identity model field (a room the user navigated to)
        // is computed from `init`'s value here, so such a topic is refused —
        // the documented fail-closed trade-off (docs/skyspa/auto-split.md §16).
        let refuse = "SpaTask_.succeed (SpaServer_.withStatus 403 (SpaServer_.text \"this topic is not in the app's subscriptions for this session\"))";
        // v0.33.0 P3: with signed values a client arm stores from a push,
        // the stream tags each frame (Spa_streamTopicSigned).
        let push_tags = signed.active()
            && !(model_fields.len() == 1
                && model_fields[0].name == spa_partition::BOXED_MODEL_FIELD)
            && signed.follow_tags_fn().is_some();
        match subs_fn {
            Some(subs) => {
                let stream = if push_tags {
                    handlers.push_str(
                        "spaStreamTopicSigned_ : any -> String -> any -> (List Msg -> List String) -> SpaServer_.Request -> (SpaStream_.StreamWriter -> Task Error ())\n\
                         spaStreamTopicSigned_ =\n\
                         \x20   SpaFfi_.kernel \"Spa_streamTopicSigned\"\n\n\n",
                    );
                    format!("spaStreamTopicSigned_ spaBroker topic_ ({subs} (spaSubModel_ req)) spaFollowTags_ req")
                } else {
                    "spaStreamTopic spaBroker topic_".to_string()
                };
                handlers.push_str(&verified_model_decl(
                    "spaSubModel_",
                    "The signed-in model the /_sky/sub authorisation runs `subscriptions` on.",
                    has_synth_on_request,
                    session_proj,
                ));
                handlers.push_str(&format!(
                    "spaSubAllowsTopic_ : any -> String -> Bool\n\
                     spaSubAllowsTopic_ =\n\
                     \x20   SpaFfi_.kernel \"Spa_subAllowsTopic\"\n\n\n\
                     subHandler : SpaServer_.Request -> Task Error SpaServer_.Response\n\
                     subHandler req =\n\
                     \x20   let\n\
                     \x20       topic_ =\n\
                     \x20           SpaMaybe_.withDefault \"\" (SpaServer_.queryParam \"topic\" req)\n\
                     \x20   in\n\
                     \x20   if spaSubAllowsTopic_ ({subs} (spaSubModel_ req)) topic_ then\n\
                     \x20       SpaStream_.stream \"text/event-stream\" ({stream})\n\n\
                     \x20   else\n\
                     \x20       {refuse}\n\n\n"
                ));
            }
            None => {
                warnings.push(
                    "the backend cannot find the app's `subscriptions` function (a top-level `subscriptions` in the entry module), so `GET /_sky/sub` refuses every topic (fail closed). Name the function `subscriptions` in the entry module, or use `Std.App`, to stream topics.".to_string(),
                );
                handlers.push_str(&format!(
                    "subHandler : SpaServer_.Request -> Task Error SpaServer_.Response\n\
                     subHandler _ =\n\
                     \x20   {refuse}\n\n\n"
                ));
            }
        }
    }
    // STATELESS SIGNED SESSION machinery — emitted once, only when the projection
    // is non-empty (an app with no server-trusted session is unchanged).
    if !session_proj.is_empty() {
        // The signing secret: the unary `Spa_sessionSecret` kernel
        // (SKY_SPA_SESSION_SECRET >= 32 bytes, else auto-mint + persist under the
        // data dir — runtime-go/rt/spa_session_secret.go) plus a memoised CAF
        // applying it, matching the existing `spaWasmName` shape.
        handlers.push_str(
            "-- STATELESS SIGNED SESSION (security). The backend signs the identity\n\
             -- projection into an httpOnly `sky_sid` cookie on the establishing branch\n\
             -- and VERIFIES it on every RPC + SSR, taking the session from the cookie —\n\
             -- never from the forgeable wire model. No server session store, so the\n\
             -- backend stays stateless; it reuses Std.Auth's own token logic.\n\
             --\n\
             -- SIGN-OUT (v0.27.0). Each token carries a session id. Sign-out, and any\n\
             -- change of the signed identity, records the old id as ended in the\n\
             -- configured session store, and verification refuses an ended id, so a\n\
             -- copy of the cookie taken before sign-out stops working at once\n\
             -- (runtime-go/rt/spa_session_revocation.go).\n\
             spaSessionSecret_ : () -> SpaSecret_.Secret\n\
             spaSessionSecret_ =\n\
             \x20   SpaFfi_.kernel \"Spa_sessionSecret\"\n\n\n\
             sessionSecret_ : SpaSecret_.Secret\n\
             sessionSecret_ =\n\
             \x20   spaSessionSecret_ ()\n\n\n\
             spaVerifySession_ : SpaSecret_.Secret -> String -> Result Error a\n\
             spaVerifySession_ =\n\
             \x20   SpaFfi_.kernel \"Spa_verifySession\"\n\n\n\
             spaSignSession_ : SpaSecret_.Secret -> String -> a -> Result Error String\n\
             spaSignSession_ =\n\
             \x20   SpaFfi_.kernel \"Spa_signSession\"\n\n\n\
             spaEndSession_ : SpaSecret_.Secret -> String -> Task Error ()\n\
             spaEndSession_ =\n\
             \x20   SpaFfi_.kernel \"Spa_endSession\"\n\n\n\
             -- v0.27.0: the Spa session cookie is `sky_spa` (A-2b). The runtime reads\n\
             -- it, else a legacy `sky_sid` that verifies as a Spa token, converting a\n\
             -- pre-v0.27 token once (E-3); `spaSessionCookies_` moves the cookie on\n\
             -- the response (runtime-go/rt/spa_session_legacy.go).\n\
             spaSessionToken_ : SpaSecret_.Secret -> SpaServer_.Request -> String\n\
             spaSessionToken_ =\n\
             \x20   SpaFfi_.kernel \"Spa_sessionToken\"\n\n\n\
             spaSessionCookies_ : SpaSecret_.Secret -> SpaServer_.Request -> SpaServer_.Response -> SpaServer_.Response\n\
             spaSessionCookies_ =\n\
             \x20   SpaFfi_.kernel \"Spa_sessionCookies\"\n\n\n\
             -- v0.29.0: `sky_spa` carries a Max-Age, the session's lifetime\n\
             -- (App.withSessionLifetime / SKY_SPA_SESSION_LIFETIME, default 30 days),\n\
             -- so a browser does not drop it on quit while the token is valid.\n\
             spaSessionCookieAttrs_ : () -> String\n\
             spaSessionCookieAttrs_ =\n\
             \x20   SpaFfi_.kernel \"Spa_sessionCookieAttrs\"\n\n\n\
             spaSessionCookie_ : SpaServer_.Request -> String\n\
             spaSessionCookie_ req =\n\
             \x20   spaSessionToken_ sessionSecret_ req\n\n\n\
             -- Every RPC, SSR and sign-out answer passes through here, so a\n\
             -- request that came in on the legacy cookie leaves on `sky_spa`.\n\
             spaWithSession_ : SpaServer_.Request -> Task Error SpaServer_.Response -> Task Error SpaServer_.Response\n\
             spaWithSession_ req answer_ =\n\
             \x20   SpaTask_.map (spaSessionCookies_ sessionSecret_ req) answer_\n\n\n",
        );
        // One verify helper per identity field: return the TRUSTED value from the
        // signed cookie, or the init value when there is no valid cookie — NEVER
        // the wire value. `claims.p<N>` reads the JSON claim keyed by the field's
        // INDEX off the (erased) verifyToken result; `Codec.fromJson <field codec>`
        // round-trips it back to the field type. The claim key is index-based
        // (`p0`, `p1`, …) rather than the field name so the polymorphic claims
        // record cannot unify with the app's nominal `Model` (which carries the
        // identity field under its own name), which would coerce the signed JSON
        // string back into the field's own type.
        for (idx, p) in session_proj.iter().enumerate() {
            let vname = session_verify_name(&p.name);
            let cname = session_codec_name(&p.name);
            handlers.push_str(&format!(
                "{vname} req initVal =\n\
                 \x20   let\n\
                 \x20       tok =\n\
                 \x20           spaSessionCookie_ req\n\
                 \x20   in\n\
                 \x20   if tok == \"\" then\n\
                 \x20       initVal\n\n\
                 \x20   else\n\
                 \x20       case spaVerifySession_ sessionSecret_ tok of\n\
                 \x20           Ok claims ->\n\
                 \x20               case SpaCodec_.fromJson {cname} claims.p{idx} of\n\
                 \x20                   Ok v ->\n\
                 \x20                       v\n\n\
                 \x20                   Err _ ->\n\
                 \x20                       initVal\n\n\
                 \x20           Err _ ->\n\
                 \x20               initVal\n\n\n",
            ));
        }
        // signedResponse_ req m resp: re-issue the `sky_sid` cookie from the model
        // the establishing branch produced, signing every identity field through
        // its codec (30-day expiry, set by the kernel). The request's current
        // cookie goes in too: the kernel keeps its session id when the identity
        // is unchanged, and otherwise mints a new id and ENDS the old one, so a
        // copy of the pre-change cookie stops working at once
        // (Spa_signSession, runtime-go/rt/spa_session_revocation.go). A sign
        // failure (server misconfig) leaves the response cookie-less rather than
        // failing the request.
        let claims = session_proj
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let sep = if i == 0 { "" } else { ", " };
                format!(
                    "{sep}p{i} = SpaCodec_.toJson {0} m.{1}",
                    session_codec_name(&p.name),
                    p.name
                )
            })
            .collect::<String>();
        handlers.push_str(&format!(
            "signedResponse_ req m resp =\n\
             \x20   case spaSignSession_ sessionSecret_ (spaSessionCookie_ req) {{ {claims} }} of\n\
             \x20       Ok tok ->\n\
             \x20           SpaServer_.withCookie \"sky_spa\" tok (spaSessionCookieAttrs_ ()) resp\n\n\
             \x20       Err _ ->\n\
             \x20           resp\n\n\n"
        ));
        // The framework sign-out endpoint. The wasm client calls it when the
        // session field transitions Just -> Nothing. It ENDS the cookie's session
        // id in the session store (so a copy of the cookie is refused from now
        // on, on every replica that shares the store) and clears `sky_sid`
        // (Max-Age=0). When the store cannot record the sign-out it still clears
        // the cookie but answers 503, so the failure is not silent.
        handlers.push_str(
            "spaSignOutHandler : SpaServer_.Handler\n\
             spaSignOutHandler req =\n\
             \x20   spaWithSession_ req (spaSignOutInner_ req)\n\n\n\
             -- Clears `sky_spa` only: `sky_sid` may be a Sky.Live app's cookie on the\n\
             -- same host (A-2b).\n\
             spaSignOutInner_ : SpaServer_.Handler\n\
             spaSignOutInner_ req =\n\
             \x20   let\n\
             \x20       cleared_ =\n\
             \x20           SpaServer_.withCookie \"sky_spa\" \"\" \"Path=/; HttpOnly; SameSite=Lax; Max-Age=0\" (SpaServer_.json \"{}\")\n\
             \x20   in\n\
             \x20   spaEndSession_ sessionSecret_ (spaSessionCookie_ req)\n\
             \x20       |> SpaTask_.map (\\_ -> cleared_)\n\
             \x20       |> SpaTask_.onError (\\_ -> SpaTask_.succeed (SpaServer_.withStatus 503 cleared_))\n\n\n",
        );
    }
    let trust = signed.active()
        && !(model_fields.len() == 1 && model_fields[0].name == spa_partition::BOXED_MODEL_FIELD);
    // One typed root function per signed field whose type the wire writes
    // (see `spa_signed::TypedRoots`); the guard lives until the backend is
    // written.
    let typed_root_fields: Vec<(String, String)> = if trust {
        signed_field_tys
            .iter()
            .map(|(f, _)| (f.clone(), signed_field_ty_alias(f)))
            .collect()
    } else {
        Vec::new()
    };
    let (_typed_roots, typed_root_decls) =
        crate::spa_signed::TypedRoots::install(&typed_root_fields);
    let follow_tags = if trust {
        handlers.push_str(crate::spa_signed::KERNELS);
        handlers.push_str(&typed_root_decls);
        if let Some(anno) = model_anno {
            handlers.push_str(&signed.carry_roots_fn(anno, &clear_device_only("b_", device_only)));
        }
        let f = signed.follow_tags_fn();
        if let Some(f) = &f {
            handlers.push_str(f);
        }
        f.is_some()
    } else {
        false
    };
    if signed.has_reach_checks() {
        handlers.push_str(crate::spa_signed::REACH_KERNELS);
    }
    if !signed.ticks.is_empty() {
        handlers.push_str(crate::spa_signed::TICK_KERNELS);
    }
    // Signed values (§30): the check and answer entry lists of the signed
    // fields, one top-level function per distinct list (see
    // [`intern_trust_list`]). Arms that carry the same fields (every
    // whole-model arm) share one, so the backend grows with arms plus fields,
    // not arms times fields.
    let mut trust_lists: HashMap<String, String> = HashMap::new();
    for (name, io) in server {
        let handler = format!("{}Handler", lower_first(name));
        let route_handler = scoped(&returned_scroll_route(&handler, returned_scrolls), false);
        if name == INIT_RPC {
            // `init`'s command, run on the server (see `plan_init_rpc`): the
            // client `init` asks once, the backend runs `init ()`'s command
            // (every server perform leaf) and answers the follow-up Msgs as
            // JSON, which the client dispatches through `update` in order.
            let handler_body_name = if session_proj.is_empty() {
                handler.clone()
            } else {
                handlers.push_str(&format!(
                    "{handler} : SpaServer_.Handler\n{handler} req =\n    spaWithSession_ req ({handler}Inner_ req)\n\n\n"
                ));
                format!("{handler}Inner_")
            };
            let init_json = if trust {
                "spaEncodeFollows_ spaFollows_"
            } else {
                "spaEncodeFollows_ (spaFollowUps_ spaInitCmd_)"
            };
            let init_json = if returned_scrolls {
                format!("spaInitScrollResponse_ spaInitCmd_ ({init_json})")
            } else {
                init_json.to_string()
            };
            let answer = if trust {
                // Signed values: the init RPC starts a page with no server
                // render (or checks the render's token) and tags what the
                // client's arms will store from its Msgs.
                let tags = if follow_tags {
                    "spaFollowTags_ spaFollows_"
                } else {
                    "[]"
                };
                format!("SpaTask_.succeed (spaTrustIssue_ spaTrustCtx_ ({tags}) (SpaServer_.json (SpaCodec_.toJson SpaCodec_.string ({init_json}))))")
            } else {
                format!("SpaTask_.succeed (SpaServer_.json (SpaCodec_.toJson SpaCodec_.string ({init_json})))")
            };
            let answer = if push_mode {
                format!(
                    "spaInterpretPublish spaBroker spaInitCmd_\n\
                     \x20       |> SpaTask_.andThen (\\_ -> {answer})"
                )
            } else {
                answer.to_string()
            };
            if trust {
                let answer = answer.replace('\n', "\n        ");
                handlers.push_str(&format!(
                    "-- Generated endpoint for `init`'s command: the client `init` cannot run\n\
                     -- it (it reaches server-only bindings), so the backend runs it here and\n\
                     -- answers the follow-up Msgs for the client to dispatch through `update`.\n\
                     {handler_body_name} : SpaServer_.Handler\n\
                     {handler_body_name} req =\n\
                     \x20   case spaTrustCheck_ req [] of\n\
                     \x20       Err spaRefused_ ->\n\
                     \x20           SpaTask_.succeed spaRefused_\n\n\
                     \x20       Ok spaTrustCtx_ ->\n\
                     \x20           let\n\
                     \x20               ( _, spaInitCmd_ ) =\n\
                     \x20                   init ()\n\n\
                     \x20               spaFollows_ =\n\
                     \x20                   spaFollowUps_ spaInitCmd_\n\
                     \x20           in\n\
                     \x20           {answer}\n\n\n"
                ));
            } else {
                handlers.push_str(&format!(
                    "-- Generated endpoint for `init`'s command: the client `init` cannot run\n\
                     -- it (it reaches server-only bindings), so the backend runs it here and\n\
                     -- answers the follow-up Msgs for the client to dispatch through `update`.\n\
                     {handler_body_name} : SpaServer_.Handler\n\
                     {handler_body_name} _ =\n\
                     \x20   let\n\
                     \x20       ( _, spaInitCmd_ ) =\n\
                     \x20           init ()\n\
                     \x20   in\n\
                     \x20   {answer}\n\n\n"
                ));
            }
            routes.push(rpc_route_line(name, &route_handler, None));
            continue;
        }
        let req_codec = format!("{}ReqCodec", lower_first(name));
        let resp_codec = format!("{}RespCodec", lower_first(name));
        // Response field NAMES = the write-set (or the whole model). Codecs live
        // in Shared; the backend only needs the names to read `m2.<field>`.
        let mut resp_field_names: Vec<String> = if io.writes_whole_model {
            model_fields.iter().map(|f| f.name.clone()).collect()
        } else {
            io.write_fields.clone()
        };
        // D6: a follow-up branch answers its follow-ups' writes too (a legacy
        // request settles them here). The wire carries them after the branch's
        // own write-set (`build_follow_ctx`).
        if let Some(extra) = follow.and_then(|(fc, _)| fc.legacy_writes.get(name)) {
            resp_field_names.extend(extra.iter().cloned());
        }

        // The model the branch runs against — the shared server-leg reconstruct
        // (also emitted by the phase-2 differential fuzzer). Session / withRequest
        // / guard overrides are layered on below.
        let mut run_setup = emit_reconstruct(io, model_fields);
        // Fix 5 (Judge finding 5): re-apply the `App.withRequest` hook
        // (`spaOnRequest_`) to the model server-side BEFORE the guard and update
        // run. `m` above is built from the wire payload `p`, which the wasm
        // client can FORGE — so a guard or an update that reads an identity /
        // session field off `m` would trust client-supplied data. `spaOnRequest_
        // req m` overwrites those fields from the REAL request (cookies /
        // headers / the server session), exactly as Sky.Live derives them from
        // server session state. Only when the app declared `withRequest`; the
        // model the guard + update see is `guard_model`.
        let mut guard_model = if has_synth_on_request {
            run_setup.push_str(
                "\n                ( mReq, _ ) =\n                    spaOnRequest_ req m\n",
            );
            "mReq".to_string()
        } else {
            "m".to_string()
        };
        // STATELESS SIGNED SESSION read path: override every identity field on the
        // model the guard + update see with the VERIFIED-cookie value, seeded from
        // `init ()` when there is no valid cookie. This runs UNCONDITIONALLY (not
        // gated on withRequest), so a forged wire `session` is discarded on every
        // handler. Under reads_whole_model (`m = p`) the record update overrides
        // ONLY the identity field(s), leaving the client's app state (cart, page)
        // intact. `base` (the init value) is bound by `run_setup` in the read-set
        // shapes but NOT in the reads_whole_model shapes, so bind it here for those.
        if !session_proj.is_empty() {
            if io.request_whole_model() {
                run_setup
                    .push_str("\n                ( base, _ ) =\n                    init ()\n");
            }
            let sets = session_proj
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    let sep = if i == 0 { "" } else { ", " };
                    format!(
                        "{sep}{0} = {1} req base.{0}",
                        p.name,
                        session_verify_name(&p.name)
                    )
                })
                .collect::<String>();
            run_setup.push_str(&format!(
                "\n                mAuth =\n                    {{ {guard_model} | {sets} }}\n"
            ));
            guard_model = "mAuth".to_string();
        }
        // The Msg constructor to run (args come from the wire payload). Shared
        // server-leg msg reconstruct (also emitted by the phase-2 fuzzer).
        // v0.33.0 P3: a tick time argument is the server's clock, never the
        // client's (auto-split §30).
        let tick = signed.ticks.iter().find(|t| &t.ctor == name);
        let ctor_app = emit_ctor_app_clock(
            name,
            io,
            model_fields,
            tick.map(|t| t.clock_binders.as_slice()).unwrap_or(&[]),
        );
        // The Msg `update` runs on: through the forge arm marker when the arm
        // reaches a guarded family (the guard still sees the bare Msg).
        let update_arg = match forge_arms.get(name.as_str()) {
            Some(families) => format!("(spaForgeArm_ \"{name}\" \"{families}\" {ctor_app})"),
            None => ctor_app.clone(),
        };
        // Server-internal effect chaining: this branch returns a `Cmd.perform`
        // chain that the analysis proved is settle-able server-side. Bind the
        // returned command (not `_`), settle it to a fixpoint via
        // `spaChainSettle_`, and encode the write-set from the FINAL model —
        // which already carries the UNION over every server-internal continuation
        // arm (spa_partition::compute_server_chaining). Without this the returned
        // `Cmd.perform` would run nowhere and its write silently dropped.
        let is_chaining = chaining.contains(name);
        // PATTERN-2 (client-result perform): this branch RUNS its server task and
        // answers with the task RESULT (`result = spaRunPerform_ cmd`); the client
        // dispatches `ResultMsg result`. The response is the single `result` field
        // (the write-set is applied by the result Msg's own client arm), so the
        // write-set model-read below is skipped.
        let is_client_result = client_result.contains_key(name);
        // SPA-3: a follow-up branch RUNS its returned command — the server
        // performs run here and the follow-up Msgs ride the response.
        let is_follow = !is_chaining
            && !is_client_result
            && follow
                .map(|(fc, _)| fc.branches.contains_key(name))
                .unwrap_or(false);
        // The model the response reads from: the chain's final model when
        // chaining, else the branch's own updated model.
        let result_model = if is_chaining {
            "mFinal"
        } else if is_follow {
            "m3_"
        } else {
            "m2"
        };
        // A whole-model answer with extra fields carries the Model as ONE
        // embedded record (`spaWholeModel_ = m2`), not one `f = m2.f` per field
        // (see `embeds_whole_model_response`; `generate_inner` decides the
        // `Resp` type with the same predicate).
        let model_names: Vec<String> = model_fields.iter().map(|f| f.name.clone()).collect();
        let resp_field_names: Vec<String> = if embeds_whole_model_response(
            io,
            &model_names,
            returned_scrolls || is_follow,
            is_client_result,
        ) {
            std::iter::once(WHOLE_MODEL_FIELD.to_string())
                .chain(resp_field_names.iter().skip(model_names.len()).cloned())
                .collect()
        } else {
            resp_field_names
        };
        // The response value.
        let resp_val = if is_client_result {
            if returned_scrolls {
                "{ result = result, spaScroll_ = scrolls_ }".to_string()
            } else {
                "{ result = result }".to_string()
            }
        } else if is_follow {
            let mut parts: Vec<String> = resp_field_names
                .iter()
                .map(|f| {
                    if f == WHOLE_MODEL_FIELD {
                        format!("{f} = {result_model}")
                    } else {
                        format!("{f} = {result_model}.{f}")
                    }
                })
                .collect();
            parts.push("spaFollow_ = follow_".to_string());
            if returned_scrolls {
                parts.push("spaScroll_ = scrolls_".to_string());
            }
            format!("{{ {} }}", parts.join(", "))
        } else {
            // Shared server-leg write-set encode (also emitted by the phase-2 fuzzer).
            if returned_scrolls {
                returned_scroll_response(io, &resp_field_names, result_model)
            } else {
                emit_write_set_encode(io, &resp_field_names, result_model)
            }
        };
        // STATELESS SIGNED SESSION write path: when this branch ESTABLISHES an
        // identity field (its write-set intersects the projection), wrap the JSON
        // response in `signedResponse_ req <model>`, which re-issues the signed
        // `sky_sid` cookie from the model the branch produced. Only such a branch
        // emits a Set-Cookie; a branch that touches no identity field answers
        // plain. The wrap is applied at the single `Server.json` site so every
        // answer variant (plain / push / chaining / client-result) carries it.
        let establishes_session = !session_proj.is_empty()
            && (io.writes_whole_model
                || io
                    .write_fields
                    .iter()
                    .any(|f| session_proj.iter().any(|p| &p.name == f)));
        let json_resp = if establishes_session {
            format!(
                "signedResponse_ req {result_model} (SpaServer_.json (SpaCodec_.toJson {resp_codec} {resp_val}))"
            )
        } else {
            format!("SpaServer_.json (SpaCodec_.toJson {resp_codec} {resp_val})")
        };
        // Signed values (§30): the answer tags each signed value it gives the
        // client (its write set, and what the client's arms will store from
        // its follow-ups or its task's result), outside the session cookie
        // wrap so a sign-in is seen.
        // The answer changes a tracked source: it tags a value (its write
        // set, or what the client's arms store from its follow-ups or its
        // task's result). Such a route claims its request id (P3).
        let mut tracked_answer = false;
        let json_resp = if trust {
            let mut issue: Vec<String> = Vec::new();
            if !is_client_result {
                let answered: Vec<String> = if io.writes_whole_model {
                    model_fields.iter().map(|f| f.name.clone()).collect()
                } else {
                    let mut v = io.write_fields.clone();
                    if let Some(extra) = follow.and_then(|(fc, _)| fc.legacy_writes.get(name)) {
                        v.extend(extra.iter().cloned());
                    }
                    v
                };
                for f in model_fields {
                    if let Some(id) = signed.id(&f.name) {
                        if answered.contains(&f.name) {
                            issue.push(crate::spa_signed::entry(
                                id,
                                &format!("{result_model}.{}", f.name),
                            ));
                        }
                    }
                }
            }
            tracked_answer = !issue.is_empty() || (follow_tags && (is_follow || is_client_result));
            let list = match model_anno {
                Some(anno) if issue.len() >= TRUST_LIST_SHARED_MIN => {
                    let f = intern_trust_list(
                        &mut trust_lists,
                        &mut handlers,
                        "spaTrustIssues",
                        &format!("{anno} -> List String"),
                        result_model,
                        &issue,
                    );
                    format!("{f} {result_model}")
                }
                _ => format!("[ {} ]", issue.join(", ")),
            };
            let list = if follow_tags && is_follow {
                format!("{list} ++ spaFollowTags_ spaFollows_")
            } else if follow_tags && is_client_result {
                let rm = client_result
                    .get(name.as_str())
                    .map(|i| i.result_msg.clone())
                    .unwrap_or_default();
                format!("{list} ++ spaFollowTags_ (SpaList_.map {rm} result)")
            } else {
                list
            };
            format!("spaTrustIssue_ spaTrustCtx_ ({list}) ({json_resp})")
        } else {
            json_resp
        };
        // In push mode the returned Cmd is fed to the broker (a Cmd.publish fans
        // out to SSE subscribers) BEFORE the RPC answers; a chaining branch OR a
        // client-result branch binds `cmd` (settle server-side / run the task);
        // otherwise it is discarded (`_`).
        // A chaining branch publishes what the settled chain left (its
        // residual command holds every publish of every continuation arm); any
        // other branch publishes its own returned command, whose perform leaves
        // the broker ignores (a client-result branch runs them itself).
        let publish_cmd = if is_chaining {
            if returned_scrolls {
                "cmdScroll_"
            } else {
                "cmdPush_"
            }
        } else {
            "cmd"
        };
        let (cmd_binder, answer) = if push_mode {
            (
                "cmd",
                format!(
                    "spaInterpretPublish spaBroker {publish_cmd}\n\
                     \x20                       |> SpaTask_.andThen (\\_ -> SpaTask_.succeed ({json_resp}))"
                ),
            )
        } else if is_chaining || is_client_result || is_follow || returned_scrolls {
            ("cmd", format!("SpaTask_.succeed ({json_resp})"))
        } else {
            ("_", format!("SpaTask_.succeed ({json_resp})"))
        };
        // The extra binding threaded between the `update` call and the answer, at
        // the guard / no-guard variant's own indentation: `( mFinal, _ ) =
        // spaChainSettle_ …` for a chaining branch, or `result = spaRunPerform_
        // cmd` for a client-result branch.
        let extra_bind = |indent: &str| -> String {
            let mut extra = if is_chaining {
                format!(
                    "\n{indent}( mFinal, {} ) =\n{indent}    spaChainSettle_ m2 cmd update\n",
                    if returned_scrolls {
                        "cmdScroll_"
                    } else if push_mode {
                        "cmdPush_"
                    } else {
                        "_"
                    }
                )
            } else if is_client_result {
                format!("\n{indent}result =\n{indent}    spaRunPerform_ cmd\n")
            } else if is_follow {
                // E-4: a request from a pre-v0.27 page (no `X-Sky-Wire`) runs the
                // server-runnable follow-ups inline, as v0.26.1 did, and answers
                // only what is left, so nothing runs twice.
                if trust {
                    format!(
                        "\n{indent}( m3_, cmd3_ ) =\n{indent}    spaLegacySettle_ req m2 cmd\n\
                         \n{indent}spaFollows_ =\n{indent}    spaFollowUps_ cmd3_\n\
                         \n{indent}follow_ =\n{indent}    spaEncodeFollows_ spaFollows_\n"
                    )
                } else {
                    format!(
                        "\n{indent}( m3_, cmd3_ ) =\n{indent}    spaLegacySettle_ req m2 cmd\n\
                         \n{indent}follow_ =\n{indent}    spaEncodeFollows_ (spaFollowUps_ cmd3_)\n"
                    )
                }
            } else {
                String::new()
            };
            if returned_scrolls {
                let scroll_cmd = if is_chaining {
                    "cmdScroll_"
                } else if is_follow {
                    "cmd3_"
                } else {
                    "cmd"
                };
                extra.push_str(&format!(
                    "\n{indent}scrolls_ =\n{indent}    spaCollectScrolls_ {scroll_cmd}\n"
                ));
            }
            extra
        };
        // Fix 5: enforce the server-side guard BEFORE `update` runs. `spaGuard_
        // <msg> m` returns `Err` to reject the message — the handler answers 403
        // and NEVER runs the effect. This is the trusted authorisation point: the
        // wasm client can forge any `/_rpc` call, so the guard cannot live only on
        // the client. When the app declares no guard, the update runs directly as
        // before. `Result.` is imported via `Sky.Core.Prelude` in the entry, and
        // the guard body is threaded verbatim from `App.withGuard`.
        // v0.33.0 P3 at-most-once (auto-split §30): a route whose answer
        // changes a tracked source claims the request id in the page's
        // version record after the guard and before `update` runs, so its
        // effect runs at most once for that id on every replica that shares
        // the store. A retry of a done id gets the saved answer and runs
        // nothing. A route that changes no tracked source claims nothing (the
        // process replay cache is its guard).
        let claims = trust && tracked_answer;
        let answer = if claims {
            answer.replace("spaTrustIssue_ spaTrustCtx_", "spaTrustIssue_ spaClaimCtx_")
        } else {
            answer
        };
        // The `let ( m2, cmd ) = update … in answer` block at `col`, wrapped
        // in the claim when the route claims.
        let core = |col: usize| -> String {
            let ind = " ".repeat(col);
            let inner_col = if claims { col + 8 } else { col };
            let i2 = " ".repeat(inner_col);
            let block = format!(
                "{i2}let\n\
                 {i2}    ( m2, {cmd_binder} ) =\n\
                 {i2}        update {update_arg} {guard_model}\n\
                 {}\
                 {i2}in\n\
                 {i2}{}\n",
                extra_bind(&" ".repeat(inner_col + 4)),
                if claims {
                    answer.replace('\n', "\n        ")
                } else {
                    answer.clone()
                }
            );
            if claims {
                format!(
                    "{ind}case spaTrustClaim_ spaTrustCtx_ of\n\
                     {ind}    Err spaReplay_ ->\n\
                     {ind}        SpaTask_.succeed spaReplay_\n\n\
                     {ind}    Ok spaClaimCtx_ ->\n\
                     {block}"
                )
            } else {
                block
            }
        };
        let run_and_answer = if has_synth_guard {
            format!(
                "\x20           case spaGuard_ {ctor_app} {guard_model} of\n\
                 \x20               Err ge ->\n\
                 \x20                   SpaTask_.succeed (forbidden (SpaError_.toString (SpaError_.redactForClient ge)))\n\n\
                 \x20               Ok _ ->\n\
                 {}",
                core(20)
            )
        } else {
            core(12)
        };
        // v0.33.0 P2: a Msg argument the view builds from a part of its
        // type's literals only: any other value is refused before the guard
        // and `update` run (Sky.Live never runs a handler it did not render).
        let lit_checks: Vec<String> = signed
            .literal_sets
            .iter()
            .filter(|l| &l.ctor == name && io.msg_args.contains(&l.binder))
            .map(|l| {
                let collides = model_fields.iter().any(|f| f.name == l.binder);
                format!(
                    "spaTrustLiteral_ \"{name}\" (SpaList_.member p.{} [ {} ])",
                    msg_arg_wire_name(&l.binder, collides),
                    l.values.join(", ")
                )
            })
            .collect();
        let run_and_answer = if lit_checks.is_empty() {
            run_and_answer
        } else {
            let inner: String = run_and_answer
                .split('\n')
                .map(|l| {
                    if l.is_empty() {
                        String::new()
                    } else {
                        format!("    {l}")
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            format!(
                "\x20           if {} then\n\
                 {inner}\n\
                 \x20           else\n\
                 \x20               SpaTask_.succeed (badRequest \"this value is not sent by the page\")\n",
                lit_checks.join(" && ")
            )
        };
        // Signed values (§30): check the page token and every signed value the
        // request carries BEFORE the guard and `update` see the model. The
        // values are read off `m`, the request as decoded.
        let (run_setup, run_and_answer) = if trust {
            let carried: Vec<String> = if io.request_whole_model() {
                model_fields.iter().map(|f| f.name.clone()).collect()
            } else {
                io.request_fields()
            };
            let field_checks: Vec<String> = model_fields
                .iter()
                .filter(|f| carried.contains(&f.name))
                .filter_map(|f| {
                    signed.id(&f.name).map(|id| {
                        crate::spa_signed::check_entry(
                            id,
                            &format!("m.{}", f.name),
                            &format!("spaInitM_.{}", f.name),
                        )
                    })
                })
                .collect();
            let interned_checks = match model_anno {
                Some(anno) if field_checks.len() >= TRUST_LIST_SHARED_MIN => {
                    Some(intern_trust_list(
                        &mut trust_lists,
                        &mut handlers,
                        "spaTrustChecks",
                        &format!("{anno} -> {anno} -> List String"),
                        "m spaInitM_",
                        &field_checks,
                    ))
                }
                _ => None,
            };
            let mut checks: Vec<String> = if interned_checks.is_some() {
                Vec::new()
            } else {
                field_checks
            };
            // v0.33.0 P2: each Msg argument the view copies out of a signed
            // list comes with a membership witness; its root is checked
            // against the list's tag like any signed value.
            for mb in signed.members.iter().filter(|mb| &mb.ctor == name) {
                if !io.msg_args.contains(&mb.binder) {
                    continue;
                }
                let collides = model_fields.iter().any(|f| f.name == mb.binder);
                let arg = format!("p.{}", msg_arg_wire_name(&mb.binder, collides));
                checks.push(crate::spa_signed::witness_entry(
                    mb,
                    &arg,
                    &format!("spaInitM_.{}", mb.field),
                ));
            }
            let mut trust_lines = String::new();
            if !checks.is_empty() || interned_checks.is_some() {
                trust_lines.push_str(
                    "\n                ( spaInitM_, _ ) =\n                    init ()\n",
                );
            }
            let check_list = match (&interned_checks, checks.is_empty()) {
                (Some(f), true) => format!("({f} m spaInitM_)"),
                (Some(f), false) => format!("({f} m spaInitM_ ++ [ {} ])", checks.join(", ")),
                (None, _) => format!("[ {} ]", checks.join(", ")),
            };
            trust_lines.push_str(&format!(
                "\n                spaTrust_ =\n                    spaTrustCheck_ req {check_list}\n"
            ));
            // The check reads the page's version record and the sign-out
            // record in one store round trip; bound before the session
            // check (`mAuth`), which then takes that answer instead of a
            // second read (spa_session_revocation.go, v0.33.0 P2).
            let setup = match run_setup.find("\n                mAuth =\n") {
                Some(at) => format!("{}{trust_lines}{}", &run_setup[..at], &run_setup[at..]),
                None => format!("{run_setup}{trust_lines}"),
            };
            let inner: String = run_and_answer
                .split('\n')
                .map(|l| {
                    if l.is_empty() {
                        String::new()
                    } else {
                        format!("        {l}")
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            (
                setup,
                format!(
                    "\x20           case spaTrust_ of\n\
                     \x20               Err spaRefused_ ->\n\
                     \x20                   SpaTask_.succeed spaRefused_\n\n\
                     \x20               Ok spaTrustCtx_ ->\n\
                     {inner}"
                ),
            )
        } else {
            (run_setup, run_and_answer)
        };
        // A-2b/E-3: with a session projection every answer passes through
        // `spaWithSession_`, which moves a legacy `sky_sid` to `sky_spa`.
        let handler_body_name = if session_proj.is_empty() {
            handler.clone()
        } else {
            handlers.push_str(&format!(
                "{handler} : SpaServer_.Handler\n{handler} req =\n    spaWithSession_ req ({handler}Inner_ req)\n\n\n"
            ));
            format!("{handler}Inner_")
        };
        // The inner handler is annotated too: unannotated, its `req` is only
        // read through `req.body` before it reaches `spaWithSession_`, and the
        // lowering would type it from that one field (v0.27.1: a user alias
        // `{ body : String }` captured it and the request lost its cookies).
        let handler_sig = format!("{handler_body_name} : SpaServer_.Handler\n");
        handlers.push_str(&format!(
            "-- Generated endpoint for the SERVER branch `{name}`: decode the read-set,\n\
             -- reuse the app's own init + update to run the REAL effect, encode the write-set.\n\
             {handler_sig}\
             {handler_body_name} req =\n\
             \x20   case SpaCodec_.fromJson {req_codec} req.body of\n\
             \x20       Ok p ->\n\
             \x20           let\n\
             {run_setup}\n\
             \x20           in\n\
             {run_and_answer}\n\
             \x20       Err e ->\n\
             \x20           SpaTask_.succeed (badRequest (SpaError_.toString e))\n\n\n"
        ));
        // v0.33.0 P2: a server Msg nothing in the app builds is never sent by
        // the page, as Sky.Live never runs a handler it did not render. The
        // route answers 400 and runs no arm.
        let route_handler = if signed.unrendered.contains(name.as_str()) {
            "spaUnrendered_".to_string()
        } else if let Some(t) = tick {
            // v0.33.0 P3: a Msg only a tick sends is limited in spacing per
            // page before anything else runs (429 with Retry-After).
            let wrapper = format!("{}Tick_", lower_first(name));
            handlers.push_str(&format!(
                "{wrapper} : SpaServer_.Handler\n\
                 {wrapper} req =\n\
                 \x20   case spaTrustTick_ req \"{name}\" {ms} of\n\
                 \x20       Err spaTooSoon_ ->\n\
                 \x20           SpaTask_.succeed spaTooSoon_\n\n\
                 \x20       Ok _ ->\n\
                 \x20           {route_handler} req\n\n\n",
                ms = t.spacing_ms,
            ));
            wrapper
        } else {
            route_handler
        };
        routes.push(rpc_route_line(
            name,
            &route_handler,
            upload_msgs
                .contains(name.as_str())
                .then_some(upload_limit.as_str()),
        ));
    }
    if server
        .iter()
        .any(|(n, _)| signed.unrendered.contains(n.as_str()))
    {
        handlers.push_str(
            "-- A server Msg nothing in the app builds (docs/skyspa/auto-split.md §30):\n\
             -- the page never sends it, so the backend refuses it and runs no arm.\n\
             spaUnrendered_ : SpaServer_.Handler\n\
             spaUnrendered_ req =\n\
             \x20   SpaTask_.succeed (spaTrustUnsent_ req.path)\n\n\n",
        );
    }
    // STATELESS SIGNED SESSION: the framework sign-out endpoint clears `sky_sid`.
    // Registered only when the projection is non-empty (its handler is emitted
    // under the same guard above), so an app with no server-trusted session gains
    // no extra route.
    if !session_proj.is_empty() {
        routes.push(rpc_route_line(
            "__spaSignOut",
            &scoped("spaSignOutHandler", false),
            None,
        ));
    }
    // Signed values across a full load (§30): the boot request that carries
    // the stored values to the new page. It decodes them with the model's
    // codec, so it needs the model's type by name; without it a full load
    // takes the seed.
    if trust && model_anno.is_some() {
        routes.push(rpc_route_line(
            crate::spa_signed::CARRY_RPC,
            &scoped("spaCarryHandler_", false),
            None,
        ));
    }
    if push_mode {
        // The SSE push endpoint (topic from the query string, authorised against
        // the app's own `subscriptions` for the verified session — subHandler).
        routes.push("        , SpaServer_.api \"GET /_sky/sub\" subHandler".to_string());
    }

    // SSR first paint (design §4.1/§4.4). Emitted only for a backend that carries
    // `view`/`init` (≥1 server branch, or push) — a static-only backend has no
    // app decls and is skipped (P2). The route renders the ROOT `/` server-side
    // so a crawler sees real content + a per-route `<head>` instead of the empty
    // `#app` static shell; asset GETs fall through to `Server.static`.
    if emit_ssr {
        handlers.push_str(
            "-- SSR render kernels (design §4.1) — thin `Ffi.kernel` aliases over the\n\
             -- backend render half (runtime-go/rt/spa_ssr_notjs.go). Referencing them\n\
             -- here keeps renderAppHead / HtmlRenderWithHandlers LIVE in the backend\n\
             -- binary (link-time DCE drops them until an SSR route calls them).\n\
             spaSsrRenderHead : any -> model -> String\n\
             spaSsrRenderHead =\n\
             \x20   SpaFfi_.kernel \"Spa_ssrRenderHead\"\n\n\n\
             spaSsrRenderBody : any -> String\n\
             spaSsrRenderBody =\n\
             \x20   SpaFfi_.kernel \"Spa_ssrRenderBody\"\n\n\n\
             -- The page's `<html>` attributes from `App.withDocument`\n\
             -- (runtime-go/rt/document_attrs.go): checked, HTML-escaped, and\n\
             -- `lang=\"en\"` when the app sets no lang.\n\
             spaSsrWithDocument : any -> model -> String -> String\n\
             spaSsrWithDocument =\n\
             \x20   SpaFfi_.kernel \"Spa_ssrWithDocument\"\n\n\n\
             -- A page route (runtime-go/rt/spa_ssr_notjs.go, Spa_pageRoute): a GET\n\
             -- that takes the CSRF middleware, so the page's POST forms carry the\n\
             -- `__sky_csrf` field, and a native form POST to the page answers 303\n\
             -- to the same URL instead of a 403.\n\
             spaPageRoute_ : String -> (SpaServer_.Request -> Task Error SpaServer_.Response) -> SpaServer_.Route\n\
             spaPageRoute_ =\n\
             \x20   SpaFfi_.kernel \"Spa_pageRoute\"\n\n\n\
             -- The page kernel also stamps `data-sky-settled` on #app: the two\n\
             -- Bools say whether init's command and the route's onNavigate command\n\
             -- ran to the end here, so the client skips exactly those (SPA-10).\n\
             -- The list is `data-sky-seed-fields`: the model fields those finished\n\
             -- commands wrote. On a full load the client takes only these (and the\n\
             -- session / request fields) from the seed and restores the rest (R2).\n\
             spaSsrPageSeeded : String -> String -> String -> String -> Bool -> Bool -> List String -> String\n\
             spaSsrPageSeeded =\n\
             \x20   SpaFfi_.kernel \"Spa_ssrPageSeeded\"\n\n\n\
             spaSsrCmdIsNone : any -> Bool\n\
             spaSsrCmdIsNone =\n\
             \x20   SpaFfi_.kernel \"Spa_ssrCmdIsNone\"\n\n\n\
             spaSsrWasmNameBuilt : String -> String -> String\n\
             spaSsrWasmNameBuilt =\n\
             \x20   SpaFfi_.kernel \"Spa_ssrWasmNameBuilt\"\n\n\n\
             -- The frontend's content-hashed wasm filename. `sky build` writes it\n\
             -- into spaBuiltWasmName_ after the frontend leg, before the backend\n\
             -- leg, so the page does not depend on reaching the dist at run time.\n\
             -- Empty (a split generated without --build) → scan the dist once (a\n\
             -- memoised CAF).\n",
        );
        handlers.push_str(SPA_BUILT_WASM_NAME_EMPTY);
        // Std.Ai.Device: the `sky-ai-engine` meta the frontend leg staged
        // (the content-hashed engine names), baked the same way. Without it
        // the server-rendered page names no engine and the client offers no
        // device backend.
        handlers.push_str(
            "\n\n\n\
             -- The browser engines' `sky-ai-engine` meta content, written by\n\
             -- `sky build` after the frontend leg (empty: the app has none).\n",
        );
        handlers.push_str(SPA_BUILT_AI_ENGINE_EMPTY);
        handlers.push_str(
            "\n\n\n\
             spaAiEngineMeta_ : String\n\
             spaAiEngineMeta_ =\n\
             \x20   if spaBuiltAiEngine_ == \"\" then\n\
             \x20       \"\"\n\n\
             \x20   else\n\
             \x20       \"<meta name=\\\"sky-ai-engine\\\" content=\\\"\" ++ spaBuiltAiEngine_ ++ \"\\\">\"\n",
        );
        handlers.push_str(
            "\n\n\n\
             spaWasmName : String\n\
             spaWasmName =\n\
             \x20   spaSsrWasmNameBuilt spaBuiltWasmName_ \"../frontend/dist\"\n\n\n",
        );
        handlers.push_str(&render_settle_tables(settle));
        // Per-route resolver alias — resolves the request path to the route's
        // page + model server-side (design §4.1). Emitted only when the app has
        // routes; a route-less app renders the root.
        if has_synth_routes {
            handlers.push_str(
                "-- Per-route SSR: resolve the request path to the route's page + model\n\
                 -- exactly as the client does at boot (Spa_ssrResolveModel).\n\
                 spaSsrResolveModel : any -> any -> model -> String -> model\n\
                 spaSsrResolveModel =\n\
                 \x20   SpaFfi_.kernel \"Spa_ssrResolveModel\"\n\n\n\
                 -- The page's HTTP status: 404 when the path matches no route and the\n\
                 -- NotFound page renders, else 200 (Spa_ssrStatus).\n\
                 spaSsrStatus : any -> any -> String -> Int\n\
                 spaSsrStatus =\n\
                 \x20   SpaFfi_.kernel \"Spa_ssrStatus\"\n\n\n",
            );
        }
        // Settle decisions (fix 2). `settle_init` settles init's GET-safe read
        // (design §4.2, unchanged gate). `settle_nav` fires the app's
        // `onNavigate page` for the resolved route and settles ITS reads, so
        // per-route data (not only init's path-independent read) reaches the
        // embedded `#sky-model`. `seed_req` seeds init's model from the real
        // request via `withRequest`. All three settle through `Spa_ssrSettle`,
        // which runs under the goroutine-local SSR-safe guard — a destructive
        // effect in any folded command self-suppresses (a GET never mutates),
        // so `settle_nav`/`seed_req` need no static allowlist proof.
        let settle_init = init_get_safe;
        let settle_nav = nav_ssr;
        let seed_req = has_synth_on_request;
        let ssr_guard = has_synth_guard && nav_ssr;
        if seed_req {
            handlers.push_str(
                "-- Data-resolved SSR (design §4.2): settle a GET-safe read to a\n\
                 -- data-bearing model server-side so the first paint carries REAL\n\
                 -- content a crawler sees. Runs under the SSR-safe guard\n\
                 -- (runtime-go/rt/spa_ssr_safe.go): a destructive effect in the\n\
                 -- folded command self-suppresses — a GET never mutates.\n\
                 spaSsrSettle : model -> any -> any -> model\n\
                 spaSsrSettle =\n\
                 \x20   SpaFfi_.kernel \"Spa_ssrSettle\"\n\n\n",
            );
        }
        if settle_init || settle_nav {
            handlers.push_str(
                "-- The same settle, which also reports whether it FINISHED the\n\
                 -- command (every leaf ran, no un-chased follow-up, no suppressed\n\
                 -- write). The page marks a finished command so the client, booting\n\
                 -- from the seed, does not run it a second time (SPA-10).\n\
                 spaSsrSettleFull : model -> any -> any -> ( model, Bool )\n\
                 spaSsrSettleFull =\n\
                 \x20   SpaFfi_.kernel \"Spa_ssrSettleFull\"\n\n\n",
            );
        }
        // The request param is needed for route resolution (`req.path`), the
        // `withRequest` seed (`req`), AND the STATELESS SIGNED SESSION cookie read.
        let req_param = if has_synth_routes || seed_req || !session_proj.is_empty() || trust {
            "req"
        } else {
            "_"
        };
        // Build the let-binding block. Bindings sit at 8 spaces, `in` at 4, body
        // at 4. init's read settles first (`spaSsrSettleFull`, which also reports
        // whether it finished the command), then the request-seed's read NESTS
        // over it (`spaSsrSettle`), then the route's onNavigate settles.
        //
        // SPA-10: the page carries `data-sky-settled` naming the commands the
        // server FINISHED (`initDone_`, `navDone_`). The client boots from the
        // seed and skips exactly those; an unfinished one (a follow-up the
        // one-round settle did not chase, a suppressed write, an init command
        // that is not GET-safe) still runs once on the client.
        let mut lets = String::new();
        lets.push_str("        ( model0, cmd0 ) =\n            init ()\n\n");
        // STATELESS SIGNED SESSION SSR seed: apply the SAME verified-cookie
        // override to the seed model BEFORE route resolution, so the first paint
        // reflects the verified identity (not the empty `init` value). The rest of
        // the SSR chain starts from `modelAuth0_` instead of `model0`.
        let ssr_start = if session_proj.is_empty() {
            "model0".to_string()
        } else {
            let sets = session_proj
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    let sep = if i == 0 { "" } else { ", " };
                    format!(
                        "{sep}{0} = {1} req model0.{0}",
                        p.name,
                        session_verify_name(&p.name)
                    )
                })
                .collect::<String>();
            lets.push_str(&format!(
                "        modelAuth0_ =\n            {{ model0 | {sets} }}\n\n"
            ));
            "modelAuth0_".to_string()
        };
        // withRequest: refine init's model from the real request (path / query /
        // cookies / headers), exactly as Sky.Live seeds a session at start. Fixes
        // the seed to `()`, so `init` stays portable while the request arrives
        // through this web-only channel.
        let seed_base = if seed_req {
            lets.push_str(&format!(
                "        ( modelSeeded_, cmdSeed_ ) =\n            spaOnRequest_ req {ssr_start}\n\n"
            ));
            "modelSeeded_".to_string()
        } else {
            ssr_start.clone()
        };
        // Resolve the request path to the route's page (sets model.page).
        let route_base = if has_synth_routes {
            lets.push_str(&format!(
                "        routed =\n            spaSsrResolveModel spaRoutes_ spaNotFound_ {seed_base} req.path\n\n"
            ));
            // The status the page is sent with: an unmatched path renders the
            // NotFound page with 404, not 200 (a soft 404 reads as a real page
            // to a crawler and as healthy to a probe).
            lets.push_str(
                "        ssrStatus_ =\n            spaSsrStatus spaRoutes_ spaNotFound_ req.path\n\n",
            );
            "routed".to_string()
        } else {
            seed_base.to_string()
        };
        let ssr_page = if returned_scrolls {
            "spaSsrPageScrolls_"
        } else {
            "spaSsrPageSeeded"
        };
        let ssr_scroll_arg = if returned_scrolls {
            " (spaJoinScrolls_ [ initScrolls_, requestScrolls_, if navDone_ then navScrolls_ else \"\" ])"
        } else {
            ""
        };
        // The settle chain over the routed model: settle init's read, then the
        // request-seed's read (each runs under the SSR-safe guard). An init
        // command that is not GET-safe is NOT run here; it counts as finished
        // only when it is empty.
        let mut chain = route_base.clone();
        if settle_init {
            lets.push_str(&if returned_scrolls {
                format!("        ( initSettled_, initDone_, initScrolls_ ) =\n            spaSsrScrollSettle_ {chain} cmd0 update\n\n")
            } else {
                format!("        ( initSettled_, initDone_ ) =\n            spaSsrSettleFull {chain} cmd0 update\n\n")
            });
            chain = "initSettled_".to_string();
        } else {
            lets.push_str("        initDone_ =\n            spaSsrCmdIsNone cmd0\n\n");
        }
        if returned_scrolls && !settle_init {
            lets.push_str("        initScrolls_ =\n            \"\"\n\n");
        }
        if seed_req {
            if returned_scrolls {
                lets.push_str(&format!("        ( requestSettled_, _, requestScrolls_ ) =\n            spaSsrScrollSettle_ {chain} cmdSeed_ update\n\n"));
                chain = "requestSettled_".into();
            } else {
                chain = format!("spaSsrSettle {chain} cmdSeed_ update");
            }
        } else if returned_scrolls {
            lets.push_str("        requestScrolls_ =\n            \"\"\n\n");
        }
        // onNavigate: fire `onNavigate page` for the resolved route, run it
        // through `update` to a (model, cmd), and settle that command — the
        // per-route data load. When a guard is present it authorises the
        // navigation FIRST: a denied navigation renders the pre-nav model with NO
        // protected data settled (never a server-side data leak) and never runs
        // the load. The guard is the TRUSTED server-side check (fix 5). A denied
        // navigation is not finished: the client fires it (and its guard
        // rejects it there too).
        if settle_nav {
            lets.push_str(&format!("        preNav_ =\n            {chain}\n\n"));
            lets.push_str(
                "        navMsg_ =\n            spaOnNavigate_ preNav_.page\n\n\
                 \x20       ( navModel_, navCmd_ ) =\n            update navMsg_ preNav_\n\n",
            );
            let settle_expr = if returned_scrolls {
                "spaSsrScrollSettle_ navModel_ navCmd_ update"
            } else {
                "spaSsrSettleFull navModel_ navCmd_ update"
            };
            let nav_pattern = if returned_scrolls {
                "( resolved, navRan_, navScrolls_ )"
            } else {
                "( resolved, navRan_ )"
            };
            let denied = if returned_scrolls {
                "( preNav_, False, \"\" )"
            } else {
                "( preNav_, False )"
            };
            if ssr_guard {
                lets.push_str(&format!(
                    "        {nav_pattern} =\n            case spaGuard_ navMsg_ preNav_ of\n\
                     \x20               Err _ ->\n                    {denied}\n\n\
                     \x20               Ok _ ->\n                    {settle_expr}\n\n"
                ));
            } else {
                lets.push_str(&format!(
                    "        {nav_pattern} =\n            {settle_expr}\n\n"
                ));
            }
            if settle.nav.is_empty() {
                lets.push_str("        navDone_ =\n            False\n\n        navFields_ =\n            []\n\n");
            } else {
                lets.push_str(
                    "        ( navDone_, navFields_ ) =\n            case spaNavSeedFields_ navMsg_ of\n\
                     \x20               Just fs_ ->\n                    if navRan_ then\n                        ( True, fs_ )\n\n\
                     \x20                   else\n                        ( False, [] )\n\n\
                     \x20               Nothing ->\n                    ( False, [] )\n\n",
                );
            }
        } else {
            lets.push_str(&format!("        resolved =\n            {chain}\n\n"));
            lets.push_str(
                "        navDone_ =\n            False\n\n        navFields_ =\n            []\n\n",
            );
        }
        if returned_scrolls && !settle_nav {
            lets.push_str("        navScrolls_ =\n            \"\"\n\n");
        }
        lets.push_str(
            "        initFields_ =\n            if initDone_ then\n                spaInitSeedFields_\n\n            else\n                []\n\n",
        );
        // `withClientCrypto`: the device-only key fields are embedded as `Nothing`.
        // The encoder is a top-level function annotated with the model's
        // declared type when the entry can name it: `init`'s value alone leaves
        // a field that nothing constrains (`hs = Nothing` that `update` never
        // sets) a free `Maybe a`, and `Codec.auto` cannot derive a codec for
        // that element ([E2009]); the declared type pins it (`Maybe
        // Noise.Handshake`, always written `Nothing` here).
        match model_anno {
            Some(anno) => {
                let cleared = clear_device_only("m_", device_only);
                let body = if device_only.is_empty() {
                    format!("SpaCodec_.toJson (SpaCodec_.auto m_) ({SPA_REDACT_ALL} ({cleared}))")
                } else {
                    handlers.push_str(DEVICE_MODEL_TO_JSON);
                    format!("spaModelToJson_ ({SPA_REDACT_ALL} ({cleared}))")
                };
                handlers.push_str(&format!(
                    "-- The first-paint model as JSON (device-held keys written `Nothing`).\n\
                     spaSsrModelJson_ : {anno} -> String\n\
                     spaSsrModelJson_ m_ =\n    \
                     {body}\n\n\n"
                ));
                lets.push_str("        modelJson =\n            spaSsrModelJson_ resolved\n");
            }
            None => {
                let embedded = clear_device_only("resolved", device_only);
                let body = if device_only.is_empty() {
                    format!(
                        "SpaCodec_.toJson (SpaCodec_.auto resolved) ({SPA_REDACT_ALL} ({embedded}))"
                    )
                } else {
                    handlers.push_str(DEVICE_MODEL_TO_JSON);
                    format!("spaModelToJson_ ({SPA_REDACT_ALL} ({embedded}))")
                };
                lets.push_str(&format!("        modelJson =\n            {body}\n"));
            }
        }
        // Signed values (§30): the page token and the tags of the first
        // paint's signed values, at version 0 (a GET writes nothing).
        // v0.33.0 P2: the client's per-route tag table (see
        // `spa_signed::tag_routes`), beside the wire hash.
        let tag_routes_meta = if trust {
            let t = crate::spa_signed::tag_routes(
                signed,
                server,
                &model_fields
                    .iter()
                    .map(|f| f.name.clone())
                    .collect::<Vec<_>>(),
            );
            if t.is_empty() {
                String::new()
            } else {
                format!("<meta name=\\\"sky-tag-routes\\\" content=\\\"{t}\\\">")
            }
        } else {
            String::new()
        };
        let trust_meta = if trust {
            let seeds: Vec<String> = model_fields
                .iter()
                .filter_map(|f| {
                    signed
                        .id(&f.name)
                        .map(|id| crate::spa_signed::entry(id, &format!("resolved.{}", f.name)))
                })
                .collect();
            lets.push_str(&format!(
                "\n        spaTrustMeta_ =\n            spaTrustSeed_ req [ {} ]\n",
                seeds.join(", ")
            ));
            " ++ spaTrustMeta_"
        } else {
            ""
        };
        // A-2b/E-3: with a session projection the page answer passes through
        // `spaWithSession_` too (the legacy cookie moves to `sky_spa`).
        let (ssr_head_decl, ssr_name) = if session_proj.is_empty() {
            (
                "ssrHandler : SpaServer_.Handler\n".to_string(),
                "ssrHandler",
            )
        } else {
            ("ssrInner_ : SpaServer_.Handler\n".to_string(), "ssrInner_")
        };
        if !session_proj.is_empty() {
            handlers.push_str(
                "ssrHandler : SpaServer_.Handler\nssrHandler req =\n    spaWithSession_ req (ssrInner_ req)\n\n\n",
            );
        }
        // A routed app sends its NotFound page with 404 (`ssrStatus_` above).
        let with_status = if has_synth_routes {
            "SpaServer_.withStatus ssrStatus_ <| "
        } else {
            ""
        };
        // `App.withDocument`: write the route's `<html>` attributes on the page.
        let with_document = if has_synth_document {
            "spaSsrWithDocument spaDocument_ resolved <| "
        } else {
            ""
        };
        handlers.push_str(&format!(
            "-- Server-render the REQUESTED route's first paint (design §4.1/§4.2):\n\
             -- run init, seed it from the request (withRequest), resolve the path to\n\
             -- this route's page, settle init's read AND the route's onNavigate read\n\
             -- to a data-bearing model so a crawler sees REAL per-route content;\n\
             -- render head + body inside a `data-sky-ssr`-marked #app; embed the\n\
             -- resolved model as JSON (design §4.5) so the client boots from it\n\
             -- instead of re-running the effectful init. `Codec.auto` derives the\n\
             -- model codec from the value — it compiles for ANY model (an\n\
             -- unencodable field degrades the blob at runtime, never breaks the build).\n\
             -- `data-sky-settled` names the commands finished here (SPA-10).\n\
             {ssr_head_decl}\
             {ssr_name} {req_param} =\n\
             \x20   let\n\
             {lets}\
             \x20   in\n\
             \x20   SpaTask_.succeed\n\
             \x20       ({with_status}SpaServer_.html\n\
             \x20           ({with_document}{ssr_page}\n\
             \x20               (\"<meta name=\\\"sky-wire\\\" content=\\\"{wire_hash}\\\">{tag_routes_meta}\"{trust_meta} ++ spaAiEngineMeta_ ++ spaSsrRenderHead spaHead_ resolved)\n\
             \x20               (spaSsrRenderBody (spaView_ resolved))\n\
             \x20               spaWasmName\n\
             \x20               modelJson\n\
             \x20               initDone_\n\
             \x20               navDone_\n\
             \x20               (initFields_ ++ navFields_){ssr_scroll_arg}\n\
             \x20           )\n\
             \x20       )\n\n\n"
        ));
        // Register one SSR GET per LITERAL route pattern plus the exact root
        // `GET /{$}` (Go 1.22). Each literal pattern is a more-specific mux entry
        // than `Server.static "/"`, so app routes reach the SSR handler while
        // asset GETs (main.wasm, wasm_exec.js) fall through to the file server.
        //
        // A page is mounted with `spaPageRoute_` (`Spa_pageRoute`), not
        // `Server.api "GET …"`: an api route skips the CSRF middleware, so the
        // page got no CSRF cookie and its forms no `__sky_csrf` field, and a
        // form submitted before hydration ended on a 403 JSON page (v0.29.1).
        // The runtime also answers a native POST to the page with 303, and
        // leaves the POST to any app route on the same path (serverRouteMux).
        routes.push(format!(
            "        , spaPageRoute_ \"/{{$}}\" {}",
            scoped("ssrHandler", true)
        ));
        if has_synth_routes {
            // Per-route SSR registration. The patterns are collected by the
            // caller across EVERY project module (spa_split::generate), so a
            // route table factored into a sibling (`App.withRoutes
            // Routes.routes`, its literals in `Routes.sky`) is covered — not
            // only literals inline in the synthesised `spaRoutes_` binding.
            // Each `GET <pat>` is a more-specific mux entry than
            // `Server.static "/"`, so asset GETs still fall through; a `:param`
            // segment is translated to Go's `{param}` by the runtime's
            // `colonToMuxPattern`, so a `routeParam "/blog/:slug"` resolves.
            for pat in ssr_route_patterns {
                routes.push(format!(
                    "        , spaPageRoute_ \"{pat}\" {}",
                    scoped("ssrHandler", true)
                ));
            }
        }
    }

    // The static-asset route is always the LAST element of the listen list.
    // Pushing it into `routes` (rather than hard-coding it after the block)
    // keeps the leading-comma→`[` rewrite below uniform: a client-only app has
    // no RPC/push routes, so without this the list would open `[ , Server.static`
    // — a leading comma the parser rejects. With it, `routes` is never empty and
    // the first `        ,` always becomes the opening `        [`.
    //
    // When the backend SSRs (≥1 server branch) AND has a route table (so a
    // `spaNotFound_` page exists), the static catch-all becomes
    // `Server.staticNotFound … ssrHandler`: a genuinely-unmatched cold path
    // (no such asset) falls through to the SSR handler, which resolves the
    // unmatched path to the NotFound page (Spa_ssrResolveModel) and renders the
    // shell — exactly as Sky.Live does — instead of a bare file-server 404. A
    // request that maps to a REAL asset still serves the file, so wasm_exec.js /
    // main.<hash>.wasm are never shadowed.
    // The app's LIVE static dir (transparent carry of `App.web { static }`). A
    // Sky.Live app serves its static dir from disk at request time, so an image
    // an admin uploads at runtime (`File.writeFile "public/products/<uuid>"`) is
    // served immediately at `/static/products/<uuid>`. The SPA backend otherwise
    // serves only the build-time `../frontend/dist` snapshot, which cannot hold a
    // runtime write, so the upload 404s. Mount the app's own dir (relative to the
    // backend's cwd, where its runtime writes land — the same cwd `File.writeFile`
    // resolves against) at its own prefix, BEFORE the `/` catch-all. The Go 1.22
    // mux matches the more-specific `/<prefix>/` ahead of `/`, so dist assets
    // (main.wasm, wasm_exec.js) are never shadowed. The declared static dir's
    // committed seed assets are staged into `backend/<dir>` at build
    // (`stage_declared_static_into_backend`), so seed + runtime uploads serve from
    // one place. Guarded: an empty prefix (the app mounts static at `/`) would
    // register a SECOND `/` handler and panic the mux, so it is skipped — the
    // dist catch-all already serves the root there.
    if let Some((dir, prefix)) = static_mount {
        if !prefix.is_empty() {
            routes.push(format!(
                "        , SpaServer_.static \"/{prefix}\" \"{dir}\""
            ));
        }
    }
    // Signed values (§30) on a page with no server render: the shell the
    // backend serves at `/` carries the page token and the tags of `init`'s
    // values, as a server render does. Without them the page's first RPC that
    // carried a signed value got 409 reload, and so did the page it loaded
    // again (v0.33.0 P2).
    if trust && !emit_ssr {
        let mut seeds: Vec<(u16, &String)> = signed.fields.iter().map(|(f, id)| (*id, f)).collect();
        seeds.sort();
        let entries: Vec<String> = seeds
            .iter()
            .map(|(id, f)| crate::spa_signed::entry(*id, &format!("spaInitM_.{f}")))
            .collect();
        handlers.push_str(&format!(
            "-- Signed values (docs/skyspa/auto-split.md §30): a page with no server\n\
             -- render takes its page token and the tags of `init`'s values from the\n\
             -- shell it loads.\n\
             spaShellRoute_ : String -> (SpaServer_.Request -> Task Error SpaServer_.Response) -> SpaServer_.Route\n\
             spaShellRoute_ =\n\
             \x20   SpaFfi_.kernel \"Spa_pageRoute\"\n\n\n\
             spaShellHandler_ : SpaServer_.Handler\n\
             spaShellHandler_ req =\n\
             \x20   let\n\
             \x20       ( spaInitM_, _ ) =\n\
             \x20           init ()\n\n\
             \x20       spaMeta_ =\n\
             \x20           spaTrustSeed_ req [ {} ]\n\
             \x20   in\n\
             \x20   SpaFile_.readFile \"../frontend/dist/index.html\"\n\
             \x20       |> SpaTask_.map (\\html_ -> SpaServer_.html (SpaString_.replace \"<meta charset=\\\"utf-8\\\" />\" (\"<meta charset=\\\"utf-8\\\" />\" ++ spaMeta_) html_))\n\
             \x20       |> SpaTask_.onError (\\_ -> SpaTask_.succeed (SpaServer_.withStatus 404 (SpaServer_.text \"404 page not found\")))\n\n\n",
            entries.join(", ")
        ));
        routes.push(format!(
            "        , spaShellRoute_ \"/{{$}}\" {}",
            scoped("spaShellHandler_", true)
        ));
    }
    if emit_ssr && has_synth_routes {
        routes.push(format!(
            "        , SpaServer_.staticNotFound \"/\" \"../frontend/dist\" {}",
            scoped("ssrHandler", true)
        ));
    } else if !has_synth_routes && has_synth_view && has_synth_head {
        // F8 (v0.30.0): a route-less Std.App app shows its view for every
        // path, as Sky.Live does, so an unknown path is the page `/` serves
        // (the server render, else the dist shell) with 404, never the file
        // server's plain 404. A missing asset stays a plain 404: Sky-owned
        // names never reach this fallback (runtime_assets.go skyAssetGuard).
        handlers.push_str(&routeless_not_found_handler(emit_ssr));
        routes.push(format!(
            "        , SpaServer_.staticNotFound \"/\" \"../frontend/dist\" {}",
            scoped("spaRoutelessNotFound_", true)
        ));
    } else {
        routes.push("        , SpaServer_.static \"/\" \"../frontend/dist\"".to_string());
    }

    // serverPort + main.
    let route_block = {
        let mut rs = routes.join("\n");
        // routes always has at least the Server.static entry, so this rewrite
        // of the first element's leading comma into `[` always fires.
        rs = rs.replacen("        ,", "        [", 1);
        rs
    };
    // Default port 8951 — MUST match the port the generated desktop/iOS/Android
    // shells load (`sky/src/main.rs`, "default 8951"). The mobile shells bake
    // `http://localhost:8951/` (iOS) / `http://10.0.2.2:8951/` (Android), so a
    // user who starts the backend bare (`./app`, no PORT) and launches the shell
    // must land on the same port. An explicit PORT still overrides both.
    handlers.push_str(
        "serverPort : Int\nserverPort =\n    case SpaString_.toInt (SpaSystem_.getenvOr \"PORT\" \"8951\") of\n        Just p ->\n            p\n\n        Nothing ->\n            8951\n\n\n",
    );
    // GAP-1: mount the app's `App.api` server endpoints. `spaApiRoutes_` (the
    // synthesis' api route source) is lowered to `List Server.Route` by
    // `App.apiServerRoute` and appended to the static list literal via `++`, so
    // the api endpoints (OAuth callbacks, /healthz, webhooks) are served — the Go
    // 1.22 mux matches the more-specific `GET /path` ahead of the `/` static
    // catch-all regardless of registration order. Page routes are handled by the
    // per-route SSR GETs above; only api endpoints flow through here (a page route
    // yields `[]` from `apiServerRoute`).
    let listen_arg = if has_synth_api_routes {
        // Inside the grouping parens, layout is free, so the list literal keeps its
        // own indentation and the `++` appends the api mounts.
        let api = if session_state {
            // #374: every `App.api` handler runs in the session state scope.
            "SpaServer_.use (spaStateScope_ False) (SpaList_.concatMap SpaApp_.apiServerRoute spaApiRoutes_)"
        } else {
            "SpaList_.concatMap SpaApp_.apiServerRoute spaApiRoutes_"
        };
        format!("        (\n{route_block}\n        ]\n            ++ {api}\n        )")
    } else {
        format!("{route_block}\n        ]")
    };
    // The captured boot setup runs BEFORE `Server.listen` when the synthesis
    // emitted a `spaBootSetup_` binding AND it reached the backend body (a
    // static-only backend copies no decls — line above — so it has no
    // `spaBootSetup_` to reference, and it does no server work that would need
    // the setup). It is the first task of the boot sequence below, so its Err
    // stops start-up as the original `main`'s chain did.
    //
    // The console gate is registered with a `_ =` let forcing: `_ = Server.setConsoleAuth
    // spaConsoleGate_` stores the app's check before the listener mounts
    // `/_sky/console`. A console-auth backend is never static-only (see
    // `static_only_backend`), so its binding is always in the body.
    //
    // The app's check takes `req model`. The model is the visitor's SIGNED-IN
    // model, composed exactly as an RPC handler composes it: `init ()`, seeded
    // by `withRequest` when the app has it, with every session field replaced
    // by its value from the verified `sky_sid` cookie (never from the request
    // body). No valid cookie leaves `init`'s value there: signed out.
    if has_synth_console_auth {
        handlers.push_str(&verified_model_decl(
            "spaConsoleModel_",
            "The signed-in model the app's console check sees (SKY_CONSOLE_AUTH=app).",
            has_synth_on_request,
            session_proj,
        ));
        handlers.push_str(
            "spaConsoleGate_ req_ =\n\
             \x20   spaConsoleAuth_ req_ (spaConsoleModel_ req_)\n\n\n",
        );
    }
    let mut startup: Vec<&str> = Vec::new();
    if has_synth_console_auth {
        startup.push("SpaServer_.setConsoleAuth spaConsoleGate_");
    }
    // Boot tasks that run, in order, before the server listens; an Err stops
    // start-up. E-4: record the wire hash.
    // A-6: with a session projection, open the sign-out store; without one,
    // report that the backend keeps no server-side session (so a configured
    // `[live] store` is not used, and the log says so rather than leaving the
    // inline console's own memory store as the only store line).
    let mut boot: Vec<String> = Vec::new();
    // The app's carried setup first, as on `--target web` (it runs before
    // `App.run`): a boot TASK, so a failed setup (a schema step, a seed, the
    // chained form `setup |> Task.andThen (\_ -> App.run app)`) stops start-up
    // with its error and the backend never listens. A `_ = spaBootSetup_`
    // let forcing dropped that Err, and the backend served on a broken
    // database (v0.29.2 sixth Judge). The `let _ =` prefix INSIDE the
    // binding still ignores its own Errs, exactly as it does on `web`.
    if has_synth_boot_setup && !static_only_backend {
        boot.push("spaBootSetup_".to_string());
    }
    // The app's code configuration next: a boot TASK in the sequence (a
    // `_ =` let only evaluates it), so the store, TTL, log and database are in
    // place before the session store opens and the server listens.
    // A static-only backend carries none of the entry's bindings (it serves
    // the client and keeps no session, database or store), so there is
    // nothing for the configuration to reach.
    if has_synth_server_config && !static_only_backend {
        boot.push("spaServerConfig_".to_string());
    }
    boot.push(format!("spaSetWireHash_ \"{wire_hash}\""));
    // #374: with session state the store is needed even without a signed
    // session projection, so the boot opens it (`True`) and then turns the
    // state on (`Spa_sessionStateBoot`: refuses a per-replica memory store in
    // production).
    boot.push(format!(
        "spaSessionBoot_ {}",
        if session_proj.is_empty() && !session_state {
            "False"
        } else {
            "True"
        }
    ));
    if session_state {
        boot.push("spaSessionStateBoot_ ()".to_string());
    }
    // Signed values (§30): the keys, the build id (wire hash + source
    // table) and whether the app signs a session. After the wire hash.
    if trust {
        boot.push(format!(
            "spaTrustBoot_ {} {}",
            sky_string_literal(&signed.table()),
            if session_proj.is_empty() {
                "False"
            } else {
                "True"
            }
        ));
    }
    handlers.push_str(
        "-- A-6: `True` (the app has a signed session) opens the sign-out store at\n\
         -- boot; an Err (production, no store, an unwritable data dir) stops start-up\n\
         -- with the message. `False` reports that this backend keeps no server-side\n\
         -- session (runtime-go/rt/spa_session_revocation.go).\n\
         spaSessionBoot_ : Bool -> Task Error ()\n\
         spaSessionBoot_ =\n\
         \x20   SpaFfi_.kernel \"Spa_sessionBoot\"\n\n\n",
    );
    handlers.push_str(
        "-- E-4: the wire-schema hash this backend answers for; a request from a\n\
         -- page built for another hash gets 409 + `X-Sky-Status: reload`\n\
         -- (runtime-go/rt/spa_wire.go).\n\
         spaSetWireHash_ : String -> Task Error ()\n\
         spaSetWireHash_ =\n\
         \x20   SpaFfi_.kernel \"Spa_setWireHash\"\n\n\n",
    );
    handlers.push_str(&format!(
        "spaListen_ : Task Error ()\nspaListen_ =\n    SpaServer_.listen\n        serverPort\n{listen_arg}\n\n\n"
    ));
    let boot_expr = format!(
        "SpaTask_.sequence [ {} ]\n        |> SpaTask_.andThen (\\_ -> spaListen_)",
        boot.join(", ")
    );
    let main_decl = if startup.is_empty() {
        format!("main : Task Error ()\nmain =\n    {boot_expr}\n")
    } else {
        let lets: String = startup
            .iter()
            .map(|task| format!("        _ =\n            {task}\n"))
            .collect();
        format!("main : Task Error ()\nmain =\n    let\n{lets}    in\n    {boot_expr}\n")
    };
    handlers.push_str(&main_decl);

    Ok(format!(
        "module Main exposing (main)\n\n-- Native Sky.Http.Server BACKEND generated by `sky spa-split`. Runs the effectful\n-- branches behind generated RPC endpoints (the app's init + update, reused\n-- verbatim server-side) and serves the wasm client's static assets.\n\n{}\n\n\n{}{}",
        import_lines.join("\n"),
        body,
        handlers
    ))
}

// ---------------------------------------------------------------------------
// Frontend generation — pure branches verbatim, server branches → RPC.
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn gen_frontend(
    file: &SourceFile,
    src: &str,
    imports: &[ImportInfo],
    server: &[(String, BranchIo)],
    _client_names: &[String],
    tainted: &[String],
    copied: &CopiedNames<'_>,
    entry_name: &str,
    // The `import Shared exposing (…)` clause for the entry (see gen_backend).
    shared_expose: &str,
    msg_param: &str,
    model_param: &str,
    update_anno: &str,
    model_ty: &str,
    backend_only: &HashSet<String>,
    // GAP-2: the init-command strip decision is resolved by the caller from
    // init's DECLARING module (entry or sibling). `init_strip` is the strip
    // decision, `init_in_entry` whether `init` is declared in the entry (only
    // then does gen_frontend strip it here — a sibling init is stripped in its
    // own module copy), and `init_pure_model` is init's pure model expr for the
    // client SSR model decoder (Some iff `init_strip`).
    init_strip: bool,
    init_in_entry: bool,
    init_pure_model: Option<&str>,
    // GAP-1: `update` is regenerated HERE (into the entry's frontend copy) only
    // when `update` is DECLARED in the entry. When it is factored into a sibling
    // module, its partitioned copy is regenerated in that module's own frontend
    // subset (render_module_client_subset) and the entry keeps its `import …
    // exposing (update)`, so gen_frontend must NOT append a second `update`.
    regen_update: bool,
    // Whether the app declared `App.withRpcError` (resolved from the entry).
    has_rpc_error: bool,
    // SERVER-INTERNAL Msgs — dropped from the `Msg` union + the client `update`.
    server_internal: &HashSet<String>,
    // Every Model field name (for the whole-model+Msg-arg request record).
    model_field_names: &[String],
    // PATTERN-2 (client-result perform): `root → info`. The root's `Applied<root>`
    // apply arm dispatches `info.result_msg resp.result` into `update`.
    client_result: &HashMap<String, ClientResultInfo>,
    // P2 client persistence: the SESSION projection field NAMES. On boot the
    // runtime keeps these fields from the server-verified SSR seed, never from
    // localStorage (the signed-cookie precedence rule). Empty for a client-only /
    // no-auth app — the whole stored model is then restored as-is.
    session_fields: &[String],
    // K5: the fields ONLY server branches write — kept from the SSR seed on a
    // reload (see `server_only_written_fields`).
    seed_fields: &[String],
    // SPA-3: the follow-up context seen from the entry.
    follow: Option<FollowHere<'_>>,
    // A wholly PURE `update` with no `case msg of` (SA-12): it runs in the
    // client as written, so it is copied verbatim instead of regenerated.
    keep_update_verbatim: bool,
    // `withClientCrypto`: the `Maybe` key fields the saved model writes as
    // `Nothing` (see [`device_only_fields`]).
    device_only: &[String],
    // Per-arm routing of `update`'s case (see [`ArmRoutes`]).
    arm_routes: &ArmRoutes,
    // v0.29.0: the `(hold, input)` pairs whose input Msg may run while that
    // hold RPC is in flight (`spa_partition::hold_free_table`).
    hold_free: &spa_partition::HoldFreeTable,
) -> Result<String, String> {
    // Imports: drop any backend-only project module (the security spine — an
    // effectful module never reaches the client), add Error + Shared. A
    // server-only stdlib module's import (`Std.Db`, …) stays here and goes
    // through the usage gate (`drop_dangling_sibling_imports`) on the finished
    // client source: it is dropped unless a client def still uses a name it
    // binds (a pure view building `SqlString "x"` through `exposing
    // (SqlValue(..))`). Dropping it unconditionally left such a def with
    // `Undefined name: SqlString`.
    let mut import_lines: Vec<String> = imports
        .iter()
        .filter(|i| !backend_only.contains(&i.module_path))
        // Same as the backend: a copied type/codec comes from `import Shared`, so
        // drop it from any kept import to avoid an ambiguous double-import.
        .map(|i| strip_names_from_import_exposing(&i.text, &copied.from_module(&i.module_path)))
        .collect();
    import_lines.push(shared_expose.to_string());

    let server_ctors: Vec<&str> = server.iter().map(|(n, _)| n.as_str()).collect();

    // Client `init` command strip (design §4.4/§4.5, blocker #3). When `init`'s
    // command is a curated GET-safe read (settled server-side + embedded in
    // `#sky-model`) AND that command references a server-tainted binding the
    // frontend drops (a `db` `Task.run` CAF), keeping `init` verbatim leaves an
    // `Undefined name` in the wasm client. Strip the command to `Cmd.none`: the
    // client boots from the embedded model and never runs `cmd0`, so the read
    // stays server-owned and the client tree compiles without `db`. Gated on BOTH
    // conditions so a portable-kernel init (`File.readFile "lit"`, referencing no
    // tainted binding) is left verbatim — no behaviour change for that case.
    // The ENTRY init decl is stripped HERE only when `init` is declared in the
    // entry; a sibling-module init is stripped in its own module copy (the caller's
    // sibling-copy loop), so gen_frontend must not also try to strip a non-existent
    // entry `init` decl. The strip decision itself (`init_strip`) is the caller's,
    // computed from init's DECLARING module.
    let strip_entry_init = init_strip && init_in_entry;

    // Client model DECODER (design §4.5, blocker #1/#2). When `init`'s command is
    // stripped, the client boots from the SSR-embedded `#sky-model` blob instead
    // of re-running `init` — so it needs a `String -> Result Error model` decoder
    // symmetric with the backend's `Codec.toJson (Codec.auto model)` embed. Derive
    // it CLIENT-SIDE from `init`'s PURE model expression (which references no `db`,
    // so it is not server-tainted): `Codec.fromJson (Codec.auto <model>) json`.
    // Emitted into the frontend + wired onto the config's `main` here (not in the
    // App→Spa synthesis) so the decoder is never seen by the taint analysis as
    // reaching `db`. The pure model expr comes from init's DECLARING module (entry
    // or sibling), resolved by the caller, so a sibling init gets a decoder too.
    // SPA-8: the model codec is emitted for EVERY app with a derivable pure init
    // model — persistence is not tied to the SSR-settled init any more. SPA-10:
    // every such app boots from the SSR seed (`withModelDecoder`); the page's
    // `data-sky-settled` marker decides whether init's command and onNavigate
    // still run on the client.
    let decoder_blank = init_pure_model.map(|s| s.to_string());
    let follow_here = regen_update
        && follow
            .as_ref()
            .map(|f| server.iter().any(|(n, _)| f.ctx.branches.contains_key(n)))
            .unwrap_or(false);
    // Hygiene is independent of the HIR proof: never collide with a user's
    // otherwise valid binding/import alias. Generated trust is not eligibility.
    let fresh = |base: &str| {
        let mut name = base.to_string();
        while src.contains(&name) {
            name.push('_');
        }
        name
    };
    let generated_encoder_setter = fresh("spaWithGeneratedModelEncoder_");
    let prepared_setter = fresh("spaWithPreparedModelEncoder_");
    let prepared_prepare = fresh("spaPrepareModelEncoder_");
    let prepared_finish = fresh("spaFinishModelEncoder_");
    // Existing injection adds Full after this prefix. Kernel argument order is
    // Prepare, Finish, Full, cfg; all helper bindings are private and hygienic.
    let encoder_setter_application = if device_only.is_empty() {
        format!("{prepared_setter} {prepared_prepare} {prepared_finish}")
    } else {
        generated_encoder_setter.clone()
    };
    if follow_here {
        if let Some(f) = &follow {
            if !f.q.is_empty() {
                import_lines.push(format!("import {} as SpaMsgMod_", f.ctx.msg_module_name));
            }
        }
    }

    // Decls: handle by name/kind.
    let mut body = String::new();
    for d in file.decls() {
        let name = decl_name(&d);
        let name = name.as_deref();
        // Skip server-tainted bindings (both annotation + value) — the security spine.
        if let Some(n) = name {
            if tainted.iter().any(|t| t == n) {
                continue;
            }
            // The console gate is server-only whatever its body does: the
            // backend mounts the console and registers it. A pure check (one
            // that only reads a cookie) is not tainted, so drop it by name.
            if n == "spaConsoleAuth_" {
                continue;
            }
            // `spaSubscriptions_` exists only for the backend's `/_sky/sub`
            // authorisation; the client keeps the config's own `subscriptions`.
            if n == "spaSubscriptions_" {
                continue;
            }
            // Skip types/codecs copied into Shared — they arrive via `import
            // Shared exposing (..)`; re-declaring them would be a duplicate.
            if copied.declared_in(entry_name, n) {
                continue;
            }
        }
        match (name, decl_kind(&d)) {
            (Some("main"), _) => {
                // Keep `main = Spa.app …` verbatim — but when a client model
                // decoder is emitted, wire it onto the config builder chain so the
                // driver can boot from `#sky-model` (design §4.5).
                let main_text = slice(src, d.syntax());
                let main_text = if decoder_blank.is_some() {
                    inject_model_decoder_into_main(
                        main_text,
                        session_fields,
                        seed_fields,
                        &encoder_setter_application,
                    )
                } else {
                    main_text.to_string()
                };
                // SPA-4: the client runs `App.withGuard` before `update` for
                // every Msg, exactly like Sky.Live (the backend still re-checks
                // every server branch — the trusted check). Only when the
                // synthesised `spaGuard_` survives into the client (it is not
                // server-tainted); a tainted guard is reported by `generate`.
                let has_client_guard = file
                    .decls()
                    .any(|g| decl_name(&g).as_deref() == Some("spaGuard_"))
                    && !tainted.iter().any(|t| t == "spaGuard_");
                let main_text = if has_client_guard {
                    inject_config_builder_into_main(
                        &main_text,
                        "Spa.withGuard",
                        "            |> SpaLib_.withGuard spaGuard_\n",
                    )
                } else {
                    main_text
                };
                // v0.29.0: the input Msgs that may run during a given hold
                // (spa_partition::hold_free_table). Absent, every Msg waits.
                // The table is the split's alone: a `Spa.withHoldFree` already
                // in the source is refused ([E1011] in the checker; refused
                // here too, so a hand-written list is never kept or merged).
                if main_text.contains("Spa.withHoldFree") {
                    return Err(
                        "[E1011] `Spa.withHoldFree` is not exposed to application code. Only \
                         the Sky.Spa split writes it (it lists the input Msgs it proves may \
                         run during a hold). Remove the call from `main`."
                            .to_string(),
                    );
                }
                let main_text = if hold_free.is_empty() {
                    main_text
                } else {
                    // The first pair only: the whole table is written into
                    // the file as the split writes it (`expand_hold_free`,
                    // #350 C7).
                    inject_config_builder_into_main(
                        &main_text,
                        "Spa.withHoldFree",
                        &hold_free_line(hold_free, false),
                    )
                };
                body.push_str(main_text.trim_end());
                body.push_str("\n\n\n");
            }
            (Some("update"), _) if !keep_update_verbatim => {
                // Regenerated below; skip both annotation + value.
            }
            (Some("init"), DeclKind::Value) if strip_entry_init => {
                // Strip `init`'s command to `Cmd.none` so the client tree compiles
                // without the dropped `db` CAF (design §4.4/§4.5). The `init`
                // annotation is unaffected and is copied verbatim by the catch-all.
                match frontend_init_value_without_cmd(src, &d) {
                    Some(rewritten) => {
                        body.push_str(rewritten.trim_end());
                        body.push_str("\n\n\n");
                    }
                    None => {
                        // Unexpected shape — keep verbatim so a real mismatch
                        // surfaces as a normal compile error, never a silent strip.
                        body.push_str(slice(src, d.syntax()).trim_end());
                        body.push_str("\n\n\n");
                    }
                }
            }
            (Some("Msg"), DeclKind::Union) => {
                // Msg union: drop the SERVER-INTERNAL variants (their client arms
                // go too), then append the generated Applied<Msg> variants.
                body.push_str(&union_text_without_variants(src, &d, server_internal));
                for (m, _) in server {
                    body.push_str(&applied_variant_line(m));
                }
                body.push_str("\n\n\n");
            }
            (Some("view"), DeclKind::TypeAnno) => {
                // The wasm client wants `view : Model -> any`.
                body.push_str(&format!("view : {model_ty} -> any\n\n\n"));
            }
            _ => {
                body.push_str(slice(src, d.syntax()).trim_end());
                body.push_str("\n\n\n");
            }
        }
    }

    // The client model decoder (design §4.5) — symmetric with the backend embed.
    // `Codec.auto` derives the codec from the model's TYPE, so a blank with empty
    // collections / a default ADT ctor decodes populated JSON correctly (verified
    // host-side); an unencodable field degrades the decode to Err at runtime (the
    // driver then falls back to `init`), it never breaks the build.
    //
    // The blank MUST be an explicitly-annotated top-level binding, not an inline
    // `Codec.auto ({..})` literal. In the heavily-constrained split-frontend module
    // an inline model literal type-checks to a STRUCTURAL row whose empty
    // collections / `Nothing` fields lower with their element type erased to
    // `[]any` / `Maybe any`; `Codec.auto` then reflects `kind interface`, which
    // `rt` cannot decode, so `fromJson` returns `Err` and the driver silently falls
    // back to `init` — dropping every nested-record collection on hydration with no
    // error (the SSR embed, derived from the runtime-typed model, carried the data
    // fine, so this is a silent SSR/client divergence). Pinning the blank to the
    // nominal `{model_ty}` via a top-level annotation makes codegen coerce those
    // fields to their declared element types, so the decoder's `Codec.auto` matches
    // the encoder's byte-for-byte and hydration is lossless.
    if let Some(model) = &decoder_blank {
        body.push_str(&format!(
            "{generated_encoder_setter} : (model -> String) -> SpaLib_.AppConfig model msg -> SpaLib_.AppConfig model msg\n\
             {generated_encoder_setter} =\n    \
             SpaFfi_.kernel \"Spa_withGeneratedModelEncoder\"\n\n\n",
        ));
        if device_only.is_empty() {
            body.push_str(&format!(
                "{prepared_setter} : (() -> SpaCodec_.Codec model) -> (SpaCodec_.Codec model -> model -> String) -> (model -> String) -> SpaLib_.AppConfig model msg -> SpaLib_.AppConfig model msg\n\
                 {prepared_setter} =\n    \
                 SpaFfi_.kernel \"Spa_withPreparedModelEncoder\"\n\n\n\
                 {prepared_prepare} : () -> SpaCodec_.Codec {model_ty}\n\
                 {prepared_prepare} unit_ =\n    \
                 SpaCodec_.auto spaModelBlank_\n\n\n\
                 {prepared_finish} : SpaCodec_.Codec {model_ty} -> {model_ty} -> String\n\
                 {prepared_finish} codec_ model_ =\n    \
                 SpaCodec_.toJson codec_ model_\n\n\n"
            ));
        }
        // `withClientCrypto`: a device-only key field is `Nothing` whatever the
        // page or localStorage holds, so no key can be planted from outside.
        let (decode, decoded) = if device_only.is_empty() {
            (
                "SpaCodec_.fromJson (SpaCodec_.auto spaModelBlank_) jsonStr_",
                String::new(),
            )
        } else {
            body.push_str(DEVICE_MODEL_TO_JSON);
            body.push_str(DEVICE_MODEL_FROM_JSON);
            (
                "spaModelFromJson_ spaModelBlank_ jsonStr_",
                format!(
                    "\n        |> SpaResult_.map (\\m_ -> {})",
                    clear_device_only("m_", device_only)
                ),
            )
        };
        body.push_str(&format!(
            "spaModelBlank_ : {model_ty}\n\
             spaModelBlank_ =\n    \
             {model}\n\n\n\
             spaModelDecoder_ : String -> Result Error {model_ty}\n\
             spaModelDecoder_ jsonStr_ =\n    \
             {decode}{decoded}\n\n\n"
        ));
        // P2: the SYMMETRIC encoder — byte-compatible with the decoder (the SAME
        // `Codec.auto spaModelBlank_`). The wasm client applies it to the WHOLE
        // model after each update to persist to localStorage, and once at boot to
        // compare prev/next for the sign-out check. Emitted only when the decoder
        // is (SSR-hydration path), so persistence rides the same GET-safe seed.
        // `withClientCrypto`: the device-only key fields are saved as `Nothing`.
        let saved = clear_device_only("m_", device_only);
        let encode = if device_only.is_empty() {
            format!("SpaCodec_.toJson (SpaCodec_.auto spaModelBlank_) {saved}")
        } else {
            format!("spaModelToJson_ ({saved})")
        };
        body.push_str(&format!(
            "spaModelEncoder_ : {model_ty} -> String\n\
             spaModelEncoder_ m_ =\n    \
             {encode}\n\n\n"
        ));
    }

    // The regenerated update — ONLY when `update` is declared in the entry. A
    // sibling `update` is regenerated in its own module's frontend subset; the
    // entry keeps `import <Sibling> exposing (update)` and appends nothing.
    if regen_update {
        let update_src = gen_frontend_update(
            file,
            src,
            server,
            &server_ctors,
            msg_param,
            model_param,
            update_anno,
            has_rpc_error,
            server_internal,
            model_field_names,
            client_result,
            follow,
            arm_routes,
        )?;
        body.push_str(&update_src);
        body.push_str("\n");
    }

    Ok(format!(
        "module Main exposing (main)\n\n-- Sky.Spa wasm CLIENT generated by `sky spa-split`. Pure branches run\n-- client-local (zero round-trip); each server branch goes through the explicit\n-- typed RPC boundary (Spa.postJson) using the SHARED codecs. Effectful\n-- (server-tainted) values/functions are NOT present in this source.\n\n{}\n\n\n{}",
        import_lines.join("\n"),
        body
    ))
}

/// Is `n` a synthesised App->Spa builder wrapper (`spaView_` / `spaHead_` /
/// `spaOnNavigate_` / …)? These are the names the `synthesize_spa_source` pass
/// (`sky/src/main.rs`) emits for the structural client entries when it derives a
/// `Spa.app` entry from an `App.app` / `App.web` value.
fn is_spa_builder_wrapper(n: &str) -> bool {
    n.len() > 4 && n.starts_with("spa") && n.ends_with('_')
}

/// Enforce the client-builder invariant on the generated frontend entry: EVERY
/// synthesised `spa*_` wrapper referenced in the client `Spa.config` / builder
/// chain MUST be defined in the frontend. A server-tainted wrapper is dropped by
/// `gen_frontend` (the security spine keeps effect-reaching code off the client),
/// which used to leave a DANGLING reference in the copied `main` -> the wasm build
/// failed with a bare `E1001 Undefined name: spaView_` pointing at generated code
/// the user never wrote. Resolve it by KIND:
///
///   * an OPTIONAL builder step (`|> Spa.with<Step> spaX_`) whose wrapper is
///     server-tainted is REMOVED from the client chain (the client loses that
///     step — e.g. a per-route `<head>` that reads `System.getenvOr` for a
///     canonical URL; the SSR backend still renders it), and
///   * the MANDATORY `view = spaView_` field cannot be dropped: a `--target
///     web:app` client view runs in the wasm client, which has no server
///     environment, so it must be PURE. A server-tainted view FAILS with an
///     actionable diagnostic naming the taint, never a dangling `spaView_`.
///
/// `taint_reason` maps a dropped wrapper to the report's taint reason (for the
/// view diagnostic). Stripped optional steps are appended to `notes`.
fn enforce_client_builder_invariant(
    frontend_src: &str,
    taint_reason: &HashMap<String, String>,
    notes: &mut Vec<String>,
) -> Result<String, String> {
    // Top-level `spa*_` wrappers that ARE defined in the frontend entry (a decl
    // head starts at column 0; the wrapper name is its first token).
    let mut defined: HashSet<String> = HashSet::new();
    for line in frontend_src.lines() {
        if line.starts_with(|c: char| c.is_whitespace()) || line.is_empty() {
            continue;
        }
        let tok = line
            .split(|c: char| c.is_whitespace() || c == '=')
            .next()
            .unwrap_or("");
        if is_spa_builder_wrapper(tok) {
            defined.insert(tok.to_string());
        }
    }

    let mut out = String::with_capacity(frontend_src.len());
    let mut stripped: Vec<String> = Vec::new();
    for line in frontend_src.lines() {
        let t = line.trim_start();
        // An optional builder step: `|> Spa.with<Step> <arg>`.
        if let Some(rest) = t.strip_prefix("|> Spa.") {
            let mut it = rest.split_whitespace();
            let step = it.next().unwrap_or("");
            let arg = it.next().unwrap_or("");
            if is_spa_builder_wrapper(arg) && !defined.contains(arg) {
                // Drop the step: its wrapper is server-tainted and was not carried
                // into the frontend. Never leave the dangling reference.
                stripped.push(format!("Spa.{step} (server-tainted `{arg}`)"));
                continue;
            }
        }
        // The mandatory `view` field: `, view = <arg>` (or `view = <arg>`).
        let view_ref = t
            .strip_prefix(", view =")
            .or_else(|| t.strip_prefix("view ="));
        if let Some(rest) = view_ref {
            let arg = rest.trim();
            if is_spa_builder_wrapper(arg) && !defined.contains(arg) {
                let reason = taint_reason
                    .get(arg)
                    .map(|r| format!(" ({r})"))
                    .unwrap_or_default();
                return Err(format!(
                    "the client SPA `view` is server-tainted: `{arg}`{reason}. \
A `--target web:app` client view runs in the wasm client, which has no server \
environment, so it must be PURE (no `System.getenvOr`, `Db`, `File`, `Http`, `Auth`, \
or other server effect). Move the environment/effect read out of the view into \
`init`/`update` (server-side), embed the value in the Model, and read it from the \
model in `view`."
                ));
            }
        }
        out.push_str(line);
        out.push('\n');
    }

    if !stripped.is_empty() {
        notes.push(format!(
            "client SPA: dropped server-tainted optional builder step(s) [{}] from the wasm client entry — the SSR backend still renders them, but they cannot run client-side (a client SPA head/step must be pure).",
            stripped.join(", ")
        ));
    }
    Ok(out)
}

/// Which arm of `update`'s `case msg of` runs where, for the regenerated
/// client `update`. Built from the partition's per-arm verdicts; empty when the
/// report carries no arm positions (then the head constructor decides).
#[derive(Default)]
pub(crate) struct ArmRoutes {
    /// Actual reachable scroll constructors opt in to response sideband v1.
    returned_scrolls: bool,
    scroll_heads: HashSet<String>,
    /// Server arm index → the positional pattern to write (a positional
    /// route), or `None` to keep the source pattern.
    server: HashMap<usize, Option<String>>,
    /// Client arm indices.
    client: HashSet<usize>,
    /// Server constructors whose RPC is ASYNC (`Spa.rpc`): the arm's own model
    /// write is empty or runs in the client, so the RPC holds nothing and its
    /// result arrives as a Msg. Every other server constructor is a HOLD RPC
    /// (`Spa.rpcHold`): its own write needs the server (or its continuation
    /// chain settles there), so later Msgs wait for it, as they wait on a
    /// Sky.Live session during a synchronous update (runtime-go
    /// spa_rpcqueue.go). Empty (every server constructor holds, the sound
    /// default) when the report carries no per-arm verdicts.
    async_heads: HashSet<String>,
    /// The async constructors whose server arms write the model: each arm keeps
    /// its model half in the client (it reads no server data), and only its
    /// command goes over the wire. Their `Applied<Msg>` arm then applies no
    /// write-set: the client already made that write, and Msgs that ran since
    /// must not be overwritten.
    client_model: HashSet<String>,
    /// Std.Nav (v0.27.0): the server arms (by index) whose branch reaches a
    /// navigation, and, for a verdict with no arm position, its constructor.
    /// The client runs such an arm's navigation when it sends the RPC (the
    /// residual), as Sky.Live runs it when the update returns; the backend's
    /// copy of the leaf is then already applied (runtime-go
    /// spa_followups_notjs.go).
    nav_arms: HashSet<usize>,
    nav_heads: HashSet<String>,
    /// How the module that declares `update` names Std.Nav, and its
    /// server-only names (a residual may not use them).
    nav_names: NavNames,
    nav_tainted: HashSet<String>,
    /// The server arms (by index) whose client [`spa_partition::ClientModelPlan`]
    /// is not a direct tuple, as the report gives them. [`ArmRoutes::finalize_plans`]
    /// turns each into a body in `plan_bodies`, or drops it.
    plans: HashMap<usize, spa_partition::ClientModelPlan>,
    /// The client body of each planned arm of an async constructor: the arm as
    /// written with each splice applied (`spaRpc_` for a command that needs the
    /// server, a helper's client copy for a helper call), and the source column
    /// its first line sits at. The emitter binds `spaRpc_` above it.
    plan_bodies: HashMap<usize, (String, usize)>,
    /// The client copies of the helpers on planned arms' paths, by the module
    /// that declares them: (copy name, declaration text). Emitted once each.
    helper_copies: BTreeMap<String, Vec<(String, String)>>,
    /// The constructors that run from a planned body (not a direct tuple).
    /// The frontend type check is the oracle for them (see [`generate`]).
    plan_heads: BTreeSet<String>,
    /// The constructors that WOULD run from a planned body if the plan policy
    /// allowed it (the oracle's candidates).
    plan_candidates: BTreeSet<String>,
    /// v0.33.0 P2: per server constructor, the arguments the client proves
    /// members of a signed list (spa_signed::Member). Its RPC URL carries a
    /// witness per argument.
    witnesses: HashMap<String, Vec<crate::spa_signed::Member>>,
}

/// Which constructors may run from a planned client body (see [`generate`]):
/// the oracle turns a plan off when the frontend it produces does not compile.
#[derive(Default, Clone)]
pub(crate) struct PlanPolicy {
    /// v0.33.0 P2: the client arms promoted to the server (Msg constructor to
    /// the server-read field it computes; see [`SPA_PROMOTE`]).
    promote: BTreeMap<String, String>,
    /// Every planned body is off (the arms hold as before v0.27.9).
    all_off: bool,
    /// These constructors' planned bodies are off.
    off: HashSet<String>,
    /// Why each constructor in `off` is off (for its build note).
    why: HashMap<String, String>,
}

impl PlanPolicy {
    fn allows(&self, head: &str) -> bool {
        !self.all_off && !self.off.contains(head)
    }
}

/// What [`ArmRoutes::finalize_plans`] reads beside the report.
pub(crate) struct PlanInputs<'a> {
    pub(crate) db: &'a dyn hir::SkyDb,
    /// The module that declares `update`: its CST, source and name.
    pub(crate) upd_file: &'a SourceFile,
    pub(crate) upd_src: &'a str,
    pub(crate) upd_module: &'a str,
    /// Modules that have a frontend copy in which a helper copy can live: the
    /// module that declares `update` and every module with a client subset.
    pub(crate) copy_modules: &'a HashSet<String>,
    /// The signed-session identity fields (their trusted value lives on the
    /// server, never on the wire).
    pub(crate) identity: &'a [String],
    /// `App.withGuard`'s guard reads an identity field (or the whole model).
    pub(crate) guard_reads_identity: bool,
    pub(crate) policy: &'a PlanPolicy,
}

/// How one module names the Std.Nav commands: the qualifier of `import
/// Std.Nav` (its alias, else `Std.Nav`) and the names it exposes unqualified.
#[derive(Default, Clone)]
pub(crate) struct NavNames {
    qualifier: Option<String>,
    bare: Vec<String>,
}

impl NavNames {
    /// Read from a module's `import Std.Nav …` line (empty when it has none).
    fn of_module(file: &SourceFile, src: &str) -> NavNames {
        const ALL: [&str; 3] = ["pushUrl", "replaceUrl", "clearFragment"];
        let mut out = NavNames::default();
        for i in collect_imports(file, src) {
            if i.module_path != "Std.Nav" {
                continue;
            }
            let t = flatten_expr_text(&i.text);
            let alias = t
                .split_whitespace()
                .skip_while(|w| *w != "as")
                .nth(1)
                .map(str::to_string);
            out.qualifier = Some(alias.unwrap_or_else(|| "Std.Nav".to_string()));
            if let Some(open) = t.find("exposing") {
                let list = &t[open + "exposing".len()..];
                let inner = list.trim().trim_start_matches('(').trim_end_matches(')');
                if inner.trim() == ".." {
                    out.bare = ALL.iter().map(|s| s.to_string()).collect();
                } else {
                    out.bare = inner
                        .split(',')
                        .map(|n| n.trim().to_string())
                        .filter(|n| ALL.contains(&n.as_str()))
                        .collect();
                }
            }
        }
        out
    }

    /// Whether the text of a command leaf names a Std.Nav command.
    fn names_nav(&self, text: &str) -> bool {
        // Match identifier/dot tokens, never comments or id string contents.
        let tokens: Vec<_> = syntax::lex(text)
            .into_iter()
            .filter(|t| {
                !matches!(
                    t.kind,
                    SyntaxKind::Whitespace
                        | SyntaxKind::Newline
                        | SyntaxKind::LineComment
                        | SyntaxKind::BlockComment
                )
            })
            .collect();
        let token_text = |t: &syntax::LexToken| &text[t.start as usize..t.end as usize];
        let mut names = self.bare.clone();
        if let Some(q) = &self.qualifier {
            names.extend(
                ["pushUrl", "replaceUrl", "clearFragment"]
                    .iter()
                    .map(|n| format!("{q}.{n}")),
            );
        }
        names.iter().any(|name| {
            let wanted: Vec<_> = syntax::lex(name).into_iter().collect();
            !wanted.is_empty()
                && tokens.windows(wanted.len()).any(|window| {
                    window.iter().zip(&wanted).all(|(a, b)| {
                        a.kind == b.kind && token_text(a) == &name[b.start as usize..b.end as usize]
                    })
                })
        })
    }
}

impl ArmRoutes {
    fn from_report(
        branches: &[spa_partition::BranchVerdict],
        routes: &[spa_partition::ServerRoute],
        chaining: &[String],
    ) -> ArmRoutes {
        let mut out = ArmRoutes::default();
        for r in routes {
            let head = &r.ctor;
            if chaining.contains(head) {
                continue; // the chain settles on the server from the request: hold.
            }
            let arms: Vec<&spa_partition::BranchVerdict> = branches
                .iter()
                .filter(|b| b.server && ctor_name(&b.msg) == head.as_str())
                .collect();
            let writes = arms.iter().any(|b| {
                b.io.as_ref()
                    .is_none_or(|io| io.writes_whole_model || !io.write_fields.is_empty())
            });
            if !writes {
                out.async_heads.insert(head.clone());
            } else if !arms.is_empty() && arms.iter().all(|b| b.own_model_client) {
                out.async_heads.insert(head.clone());
                out.client_model.insert(head.clone());
            }
            for b in &arms {
                if let (Some(a), Ok(plan)) = (&b.arm, &b.client_model) {
                    if !plan.direct {
                        out.plans.insert(a.index, plan.clone());
                    }
                }
            }
        }
        for r in routes {
            for a in &r.arms {
                if let (Some(i), true) = (a.index, a.server) {
                    out.server.insert(i, r.positional.then(|| a.pat.clone()));
                }
            }
        }
        for b in branches {
            if let Some(a) = &b.arm {
                if !out.server.contains_key(&a.index) {
                    out.client.insert(a.index);
                }
            }
        }
        for b in branches {
            if !b.server || !b.effect_families.iter().any(|f| f == "Nav") {
                continue;
            }
            match &b.arm {
                Some(a) => {
                    out.nav_arms.insert(a.index);
                }
                None => {
                    out.nav_heads.insert(ctor_name(&b.msg).to_string());
                }
            }
        }
        out
    }

    /// Turn the report's client plans into client bodies and helper copies,
    /// and decide which constructors stay async. A constructor that writes the
    /// model is async only when every server arm of it has a plan that holds up
    /// here; a constructor that writes nothing stays async either way and uses
    /// a plan only where one holds up (its `Cmd.none` leaves then send nothing).
    /// Returns one build note for every server arm that holds.
    fn finalize_plans(
        &mut self,
        branches: &[spa_partition::BranchVerdict],
        routes: &[spa_partition::ServerRoute],
        chaining: &[String],
        inp: &PlanInputs<'_>,
    ) -> Vec<String> {
        let arm_nodes: Vec<syntax::ast::MatchArm> = inp
            .upd_file
            .decls()
            .find(|d| decl_name(d).as_deref() == Some("update") && is_value_decl(d))
            .and_then(|d| {
                d.syntax()
                    .descendants()
                    .find(|n| n.kind() == SyntaxKind::CaseExpr)
                    .and_then(syntax::ast::CaseExpr::cast)
            })
            .map(|c| c.arms().collect())
            .unwrap_or_default();
        // Why each arm cannot use its plan (by arm index).
        let mut failed: HashMap<usize, (String, String)> = HashMap::new();
        let mut copies: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
        let mut bodies: HashMap<usize, (String, usize)> = HashMap::new();
        for r in routes {
            let head = &r.ctor;
            let arms: Vec<&spa_partition::BranchVerdict> = branches
                .iter()
                .filter(|b| b.server && ctor_name(&b.msg) == head.as_str())
                .collect();
            for b in &arms {
                let (Some(a), Ok(plan)) = (&b.arm, &b.client_model) else {
                    continue;
                };
                if inp.guard_reads_identity && !inp.identity.is_empty() {
                    failed.insert(
                        a.index,
                        (
                            "the app's `App.withGuard` reads the signed identity, which only the \
                             server holds, so the client cannot tell whether the guard lets the \
                             write happen"
                                .to_string(),
                            "make the guard read only fields the client holds, or accept that \
                             this Msg waits for the server"
                                .to_string(),
                        ),
                    );
                    continue;
                }
                if let Some(f) = identity_touch(b, inp.identity) {
                    failed.insert(
                        a.index,
                        (
                            format!(
                                "it reads or writes `{f}`, the signed identity, whose trusted \
                                 value lives on the server, never in the client's model"
                            ),
                            format!(
                                "keep `{f}` out of the arm's conditions and model write (read it \
                                 in the server task instead)"
                            ),
                        ),
                    );
                    continue;
                }
                if plan.direct {
                    continue;
                }
                if b.effect_families
                    .iter()
                    .any(|f| f == "Nav" || f == "Native")
                {
                    failed.insert(
                        a.index,
                        (
                            "its command runs a Std.Nav or Std.Native client effect, which the \
                             client runs when it sends the request"
                                .to_string(),
                            "return the `( model, cmd )` tuple directly from the arm".to_string(),
                        ),
                    );
                    continue;
                }
                let built = arm_nodes
                    .get(a.index)
                    .ok_or_else(|| mismatch("the arm is not in the source"))
                    .and_then(|arm| plan_arm_body(arm, inp, plan))
                    .and_then(|body| {
                        let mut mine = Vec::new();
                        for h in plan.helpers.values() {
                            mine.push((h.module_name.clone(), helper_copy(inp, plan, h)?));
                        }
                        Ok((body, mine))
                    });
                match built {
                    Ok(_) if !inp.policy.allows(head) => {
                        self.plan_candidates.insert(head.clone());
                        let why = inp.policy.why.get(head).cloned().unwrap_or_default();
                        let why = if why.is_empty() {
                            "planned client arms are off for this build".to_string()
                        } else {
                            format!("its client copy did not compile ({why})")
                        };
                        failed.insert(
                            a.index,
                            (
                                why,
                                "write the arm's tuples in `update` itself, and please report \
                                 this as a Sky bug"
                                    .to_string(),
                            ),
                        );
                    }
                    Ok((body, mine)) => {
                        bodies.insert(a.index, body);
                        for (m, (name, text)) in mine {
                            copies.entry(m).or_default().insert(name, text);
                        }
                    }
                    Err(hold) => {
                        failed.insert(a.index, hold);
                    }
                }
            }
            let all_planned = !arms.is_empty()
                && arms.iter().all(|b| {
                    b.client_model.is_ok()
                        && b.arm
                            .as_ref()
                            .is_some_and(|a| !failed.contains_key(&a.index))
                });
            if self.client_model.contains(head) && !all_planned {
                self.client_model.remove(head);
                self.async_heads.remove(head);
            }
        }
        // Keep the bodies (and the helper copies they call) of the async
        // constructors only.
        let mut used_helpers: HashSet<(String, String)> = HashSet::new();
        for (idx, body) in bodies {
            let Some(b) = branches
                .iter()
                .find(|b| b.server && b.arm.as_ref().is_some_and(|a| a.index == idx))
            else {
                continue;
            };
            let head = ctor_name(&b.msg).to_string();
            self.plan_candidates.insert(head.clone());
            if !self.async_heads.contains(&head) || !inp.policy.allows(&head) {
                continue;
            }
            if let Ok(plan) = &b.client_model {
                for h in plan.helpers.values() {
                    used_helpers.insert((h.module_name.clone(), copy_name(&h.name)));
                }
            }
            self.plan_heads.insert(head);
            self.plan_bodies.insert(idx, body);
        }
        for (m, cs) in copies {
            let kept: Vec<(String, String)> = cs
                .into_iter()
                .filter(|(n, _)| used_helpers.contains(&(m.clone(), n.clone())))
                .collect();
            if !kept.is_empty() {
                self.helper_copies.insert(m, kept);
            }
        }
        // A note for every server arm that holds.
        let mut notes = Vec::new();
        for r in routes {
            let head = &r.ctor;
            if self.async_heads.contains(head) {
                continue;
            }
            let arms: Vec<&spa_partition::BranchVerdict> = branches
                .iter()
                .filter(|b| b.server && ctor_name(&b.msg) == head.as_str())
                .collect();
            for b in &arms {
                let pat = b
                    .arm
                    .as_ref()
                    .map(|a| a.pat_src.clone())
                    .unwrap_or_else(|| b.msg.clone());
                let (reason, suggestion) = if chaining.contains(head) {
                    (
                        "its command's follow-up Msg runs on the server in the same request (a \
                         server-internal chain), so later Msgs must see its result"
                            .to_string(),
                        "if the follow-up Msg's own arm needs no server, it runs in the client and \
                         this chain ends there"
                            .to_string(),
                    )
                } else if let Some(f) = b.arm.as_ref().and_then(|a| failed.get(&a.index)) {
                    f.clone()
                } else {
                    match &b.client_model {
                        Err(h) => (h.reason.clone(), h.suggestion.clone()),
                        Ok(_) => (
                            format!("another arm of `{head}` holds"),
                            format!("make every arm of `{head}` async (see its note)"),
                        ),
                    }
                };
                if suggestion.is_empty() {
                    notes.push(format!(
                        "Sky.Spa: `{pat}` holds later Msgs while its request runs: {reason}."
                    ));
                } else {
                    notes.push(format!(
                        "Sky.Spa: `{pat}` holds later Msgs while its request runs: {reason}. To \
                         run it async, as Sky.Live does: {suggestion}."
                    ));
                }
            }
        }
        notes
    }

    /// Whether server arm `index` (of constructor `head`) reaches a Std.Nav
    /// navigation.
    fn arm_navigates(&self, index: usize, head: &str) -> bool {
        self.nav_arms.contains(&index) || self.nav_heads.contains(head)
    }

    fn is_empty(&self) -> bool {
        self.server.is_empty() && self.client.is_empty()
    }
}

/// The client body of a server arm whose model half runs in the client: the
/// arm's own `( model, cmd )` tuple, verbatim, with the command half replaced by
/// `call` (the RPC). `None` when the arm body is not a direct tuple (through
/// parentheses) of two elements.
fn client_model_arm_body(arm: &syntax::ast::MatchArm, src: &str, call: &str) -> Option<String> {
    use syntax::ast::Expr as E;
    let mut e = arm.body()?;
    while let E::Paren(p) = &e {
        e = p.syntax().children().find_map(E::cast)?;
    }
    let E::Tuple(t) = &e else {
        return None;
    };
    let xs: Vec<E> = t.syntax().children().filter_map(E::cast).collect();
    if xs.len() != 2 {
        return None;
    }
    let body = e.syntax().text_range();
    let cmd = xs[1].syntax().text_range();
    let start: usize = body.start().into();
    let cmd_start: usize = cmd.start().into();
    let cmd_end: usize = cmd.end().into();
    let end: usize = body.end().into();
    Some(format!(
        "{}{}{}",
        &src[start..cmd_start],
        call,
        &src[cmd_end..end]
    ))
}

/// A source `case` arm's text, to be written with its pattern at column 8 (the
/// generated `update`'s arm column). An arm that sits left of column 8 (an
/// `update` laid out with two-space indentation: pattern at 4, body at 6) moves
/// right as a block, so its body stays right of its pattern; written as it
/// stands, the body would sit left of the new pattern column and the arms
/// would re-parse as one. An arm holding a multi-line string is not moved (the
/// string's lines would change).
fn arm_at_column_8(arm: &syntax::SyntaxNode, src: &str) -> String {
    let text = slice(src, arm).trim();
    let r = arm.text_range();
    let raw = slice(src, arm);
    let start = usize::from(r.start()) + (raw.len() - raw.trim_start().len());
    let col = start - src[..start].rfind('\n').map_or(0, |i| i + 1);
    if col >= 8 || text.contains("\"\"\"") {
        return text.to_string();
    }
    let shift = " ".repeat(8 - col);
    text.replace('\n', &format!("\n{shift}"))
}

/// The name of a helper's client copy (see [`helper_copy`]).
fn copy_name(name: &str) -> String {
    format!("{name}SpaClient_")
}

/// The identity field a server arm reads or writes, if any (the whole model
/// counts as every field).
fn identity_touch(b: &spa_partition::BranchVerdict, identity: &[String]) -> Option<String> {
    let first = identity.first()?;
    let Some(io) = &b.io else {
        return Some(first.clone());
    };
    if io.reads_whole_model || io.writes_whole_model {
        return Some(first.clone());
    }
    identity
        .iter()
        .find(|f| io.read_fields.contains(f) || io.write_fields.contains(f))
        .cloned()
}

/// Why a plan could not be applied, and what change would let it: the two
/// halves of the arm's build note.
type PlanHold = (String, String);

/// A plan that does not fit the source it was made from.
fn mismatch(what: &str) -> PlanHold {
    (
        what.to_string(),
        "rebuild; if it persists, please report it as a Sky bug".to_string(),
    )
}

/// The text that replaces one plan splice in module `here`.
fn splice_text(
    sp: &spa_partition::PlanSplice,
    here: &str,
    plan: &spa_partition::ClientModelPlan,
) -> Result<String, PlanHold> {
    match &sp.kind {
        spa_partition::PlanSpliceKind::Rpc => Ok("spaRpc_".to_string()),
        spa_partition::PlanSpliceKind::Callee(d) => {
            let h = plan
                .helpers
                .get(d)
                .ok_or_else(|| mismatch(&format!("the helper `{}` has no client copy", sp.text)))?;
            let copy = copy_name(&h.name);
            match sp.text.rfind('.') {
                Some(i) => Ok(format!("({}.{copy} spaRpc_)", &sp.text[..i])),
                None if h.module_name == here => Ok(format!("({copy} spaRpc_)")),
                None => Err((
                    format!(
                        "the helper `{}.{}` is called unqualified from module `{here}`",
                        h.module_name, h.name
                    ),
                    format!("call it qualified (`{}.{}`)", h.module_name, h.name),
                )),
            }
        }
    }
}

/// `text[start..end]` of `src` with each splice replaced, in module `here`.
/// Fails closed: every splice must lie inside the range, in order, without
/// overlap, over the text the plan recorded.
fn apply_plan_splices(
    src: &str,
    (start, end): (usize, usize),
    splices: &[spa_partition::PlanSplice],
    here: &str,
    plan: &spa_partition::ClientModelPlan,
) -> Result<String, PlanHold> {
    let mut out = String::new();
    let mut at = start;
    for sp in splices {
        let (a, b) = (sp.span.0 as usize, sp.span.1 as usize);
        if a < at || b > end || src.get(a..b) != Some(sp.text.as_str()) {
            return Err(mismatch(&format!(
                "the source of `{}` no longer matches the analysis",
                sp.text
            )));
        }
        out.push_str(
            src.get(at..a)
                .ok_or_else(|| mismatch("a span is not on a character boundary"))?,
        );
        out.push_str(&splice_text(sp, here, plan)?);
        at = b;
    }
    out.push_str(
        src.get(at..end)
            .ok_or_else(|| mismatch("a span is not on a character boundary"))?,
    );
    Ok(out)
}

/// The client body of a planned server arm (see [`ArmRoutes::plan_bodies`]):
/// the arm body as written, with each splice applied, and the column its first
/// line sits at. Continuation lines keep their columns; a body at or left of
/// the generated pattern's column (8) is moved right as a block. A leading
/// line comment is dropped. `Err` (the arm then holds) when the plan does not
/// fit the source.
fn plan_arm_body(
    arm: &syntax::ast::MatchArm,
    inp: &PlanInputs<'_>,
    plan: &spa_partition::ClientModelPlan,
) -> Result<(String, usize), PlanHold> {
    let src = inp.upd_src;
    let range = arm
        .body()
        .ok_or_else(|| mismatch("the arm has no body"))?
        .syntax()
        .text_range();
    let (bs, be): (usize, usize) = (range.start().into(), range.end().into());
    let text = src
        .get(bs..be)
        .ok_or_else(|| mismatch("the arm is not in the source"))?;
    let bs = bs + (text.len() - text.trim_start().len());
    let be = be - (text.len() - text.trim_end().len());
    let (ps, pe) = (plan.arm_span.0 as usize, plan.arm_span.1 as usize);
    if ps < bs || pe != be {
        return Err((
            "its body's source range differs from the analysed expression".to_string(),
            "write the arm's body without wrapping parentheses".to_string(),
        ));
    }
    // Drop leading line comments: the body proper starts after them.
    let mut start = ps;
    loop {
        let rest = &src[start..pe];
        if rest.starts_with("--") {
            let nl = rest
                .find('\n')
                .ok_or_else(|| mismatch("the arm is only a comment"))?;
            let after = &rest[nl + 1..];
            start += nl + 1 + (after.len() - after.trim_start().len());
        } else if rest.starts_with("{-") {
            return Err((
                "a block comment opens the arm's body".to_string(),
                "use a `--` line comment there, or move the comment above the arm".to_string(),
            ));
        } else {
            break;
        }
    }
    if plan.splices.iter().any(|sp| (sp.span.0 as usize) < start) {
        return Err(mismatch("a command sits in the arm's leading comment"));
    }
    let body = apply_plan_splices(src, (start, pe), &plan.splices, inp.upd_module, plan)?;
    let col = start - src[..start].rfind('\n').map_or(0, |i| i + 1);
    if col > 8 {
        return Ok((body, col));
    }
    if body.contains("\"\"\"") {
        return Err((
            "the arm's body sits at or left of column 8 and holds a multi-line string".to_string(),
            "indent the arm's body further, or bind the string to a top-level name".to_string(),
        ));
    }
    let shift = " ".repeat(12 - col);
    Ok((body.replace('\n', &format!("\n{shift}")), 12))
}

/// The top-level `->` segments of a type (arrows inside parentheses,
/// brackets or braces belong to their segment).
fn arrow_segments(ty: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    let cs: Vec<char> = ty.chars().collect();
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            _ => {}
        }
        if depth == 0 && c == '-' && cs.get(i + 1) == Some(&'>') {
            out.push(cur.trim().to_string());
            cur.clear();
            i += 2;
            continue;
        }
        cur.push(c);
        i += 1;
    }
    out.push(cur.trim().to_string());
    out
}

/// The `Cmd …` type of a `( model, Cmd … )` result type, if it is written as
/// a tuple.
fn tuple_cmd_type(result: &str) -> Option<String> {
    let inner = result.trim().strip_prefix('(')?.strip_suffix(')')?;
    let mut depth = 0i32;
    let mut parts: Vec<String> = vec![String::new()];
    for c in inner.chars() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(String::new());
                continue;
            }
            _ => {}
        }
        parts.last_mut().unwrap().push(c);
    }
    match parts.as_slice() {
        [_, c] if c.trim().starts_with("Cmd ") || c.trim() == "Cmd" => Some(c.trim().to_string()),
        _ => None,
    }
}

/// The client copy of a helper on a planned arm's path: `<name>SpaClient_`,
/// which takes the RPC (`spaRpc_`) before the helper's own parameters, with
/// each splice applied. Its annotation gains `Cmd … ->` (the helper's own
/// command type) when the result is written as a `( model, Cmd … )` tuple, and
/// is left out otherwise (an alias result). `Err` when the helper's module has
/// no client copy to hold it, or the plan does not fit the source.
fn helper_copy(
    inp: &PlanInputs<'_>,
    plan: &spa_partition::ClientModelPlan,
    h: &spa_partition::HelperPlan,
) -> Result<(String, String), PlanHold> {
    if h.module_name != inp.upd_module && !inp.copy_modules.contains(&h.module_name) {
        return Err((
            format!(
                "the helper `{}.{}` lives in module `{}`, which keeps no client copy",
                h.module_name, h.name, h.module_name
            ),
            format!(
                "move `{}` into the module that declares `update`, or into a module the \
                 client already uses",
                h.name
            ),
        ));
    }
    let parse = inp.db.module_parse(h.module);
    let msrc = parse.syntax().text().to_string();
    let file = parse.tree();
    let value = file
        .decls()
        .find(|d| decl_name(d).as_deref() == Some(h.name.as_str()) && is_value_decl(d))
        .ok_or_else(|| {
            mismatch(&format!(
                "the helper `{}` is not in its module's source",
                h.name
            ))
        })?;
    let r = value.syntax().text_range();
    let (vs, ve): (usize, usize) = (r.start().into(), r.end().into());
    let vtext = &msrc[vs..ve];
    let vs = vs + (vtext.len() - vtext.trim_start().len());
    let ve = ve - (vtext.len() - vtext.trim_end().len());
    let text = apply_plan_splices(&msrc, (vs, ve), &h.splices, &h.module_name, plan)?;
    let copy = copy_name(&h.name);
    let rest = text
        .strip_prefix(h.name.as_str())
        .filter(|r| r.starts_with(char::is_whitespace))
        .ok_or_else(|| {
            (
                format!(
                    "the helper `{}` is not defined as `{} <params> = …`",
                    h.name, h.name
                ),
                format!("define `{}` with its parameters before `=`", h.name),
            )
        })?;
    let value_text = format!("{copy} spaRpc_{rest}");
    let anno = file
        .decls()
        .find(|d| {
            decl_name(d).as_deref() == Some(h.name.as_str()) && decl_kind(d) == DeclKind::TypeAnno
        })
        .and_then(|d| {
            let t = flatten_expr_text(slice(&msrc, d.syntax()));
            let ty = t
                .trim()
                .strip_prefix(h.name.as_str())?
                .trim_start()
                .strip_prefix(':')?;
            let segs = arrow_segments(ty);
            let cmd = tuple_cmd_type(segs.last()?)?;
            Some(format!("{copy} : {cmd} -> {}\n", ty.trim()))
        })
        .unwrap_or_default();
    Ok((copy, format!("{anno}{value_text}")))
}

/// Which client body a server arm gets (see [`client_arm_body`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ClientArmKind {
    /// The arm as written through `let` / `if` / `case` / helpers, the RPC
    /// bound once above it (a planned arm, v0.27.9).
    Planned,
    /// The arm's direct `( model, cmd )` tuple, the command replaced by the
    /// RPC.
    DirectTuple,
    /// `( model, rpc )`: the server makes the write (a hold RPC), or the arm
    /// writes nothing.
    Rpc,
}

/// The client body of one server arm, laid out to follow a pattern written at
/// column 8.
pub(crate) struct ClientArmBody {
    pub(crate) text: String,
    pub(crate) kind: ClientArmKind,
}

/// The client body of server arm `arm_index` (constructor `m`), with `call`
/// the RPC built from the model and Msg the arm runs on. The split and the
/// differential fuzzer's client leg both take the body from here.
///
///   * A PLANNED arm of an async constructor (its tail runs through `let` /
///     `if` / `case` / helpers): the client runs it as written, with each
///     command that needs the server replaced by the RPC, bound once above it,
///     and each `Cmd.none` leaf kept, so it sends nothing where Sky.Live
///     performs nothing (spa_partition `client_model_plan`).
///   * An async constructor whose arm writes the model as a direct tuple: the
///     tuple as it stands, with only its command half replaced by the RPC. The
///     model half reads no server data, so it runs here once, when the Msg
///     runs, exactly as on Sky.Live.
///   * Otherwise `( model, rpc )`: the server makes the write, or the arm
///     writes nothing (a client-result root then answers "no task ran" on a
///     `Cmd.none` leaf, and the client dispatches nothing).
#[allow(clippy::too_many_arguments)]
pub(crate) fn client_arm_body(
    arm: &syntax::ast::MatchArm,
    arm_index: usize,
    m: &str,
    src: &str,
    call: &str,
    model_param: &str,
    arm_routes: &ArmRoutes,
) -> Result<ClientArmBody, String> {
    let hold = !arm_routes.async_heads.contains(m);
    if !hold {
        if let Some((body, col)) = arm_routes.plan_bodies.get(&arm_index) {
            let ind = " ".repeat(*col);
            // The arm as written, every model write kept.
            let planned_arm: &str = body;
            return Ok(ClientArmBody {
                text: format!(
                    "{ind}let\n{ind}    spaRpc_ =\n{ind}        {call}\n{ind}in\n{ind}{planned_arm}"
                ),
                kind: ClientArmKind::Planned,
            });
        }
    }
    if arm_routes.client_model.contains(m) {
        let body = client_model_arm_body(arm, src, call).ok_or_else(|| {
            format!(
                "sky.spa: server branch `{m}`: the analysis read a direct `( model, cmd )` \
                 tuple, but the split could not find it in the source"
            )
        })?;
        return Ok(ClientArmBody {
            text: format!("            {body}"),
            kind: ClientArmKind::DirectTuple,
        });
    }
    Ok(ClientArmBody {
        text: format!("            ( {model_param}\n            , {call}\n            )"),
        kind: ClientArmKind::Rpc,
    })
}

fn gen_frontend_update(
    // The module that DECLARES `update` — the ENTRY, or a SIBLING module (GAP-1).
    // `update` is read + rewritten from THIS file/src.
    file: &SourceFile,
    src: &str,
    server: &[(String, BranchIo)],
    server_ctors: &[&str],
    msg_param: &str,
    model_param: &str,
    update_anno: &str,
    // Whether the app declared `App.withRpcError` — resolved by the caller from
    // the ENTRY (the synthesised `spaRpcError_` binding lives in the entry, so
    // the lookup stays against it even when `update` lives in a sibling module).
    has_rpc_error: bool,
    // SERVER-INTERNAL Msgs — their client `update` arms are DROPPED (the whole
    // chain settles server-side in the triggering branch's RPC).
    server_internal: &HashSet<String>,
    // Every Model field NAME, in declaration order. Needed to build an explicit
    // whole-model request record for a `reads_whole_model` branch that ALSO binds
    // Msg args: bare `model` misses those args (the backend `Req` carries them),
    // so such a branch must send `{ f1 = model.f1, …, arg = arg }` instead.
    model_field_names: &[String],
    // PATTERN-2 (client-result perform): `root → info`. The root's `Applied<root>`
    // apply arm dispatches `info.result_msg resp.result` into `update` instead of
    // applying a write-set.
    client_result: &HashMap<String, ClientResultInfo>,
    // SPA-3: the follow-up context, for THIS module (Msg qualifier + its
    // `Std.Native` import alias) + the server-tainted names (a client residual
    // may not use them).
    follow: Option<FollowHere<'_>>,
    // Per-arm routing (server arm → positional pattern); empty → head rule.
    arm_routes: &ArmRoutes,
) -> Result<String, String> {
    // Find update's ValueDecl → its `case msg of`.
    let update_val = file
        .decls()
        .find(|d| decl_name(d).as_deref() == Some("update") && is_value_decl(d))
        .ok_or_else(|| "no `update` value definition found".to_string())?;
    let case_node = update_val
        .syntax()
        .descendants()
        .find(|n| n.kind() == SyntaxKind::CaseExpr)
        .ok_or_else(|| "`update` has no `case … of` to rewrite".to_string())?;
    let case = syntax::ast::CaseExpr::cast(case_node).unwrap();

    // Item 4: when the app declared `App.withRpcError` (carried by the App→Spa
    // synthesis into a `spaRpcError_ : Error -> Msg` binding), route a failed RPC
    // INTO `update` via that constructor, so the app's own view can show the
    // error — parity with Sky.Live's `Cmd.perform task ToMsg` error arm. Absent
    // the hook, keep the model and report loudly (`Spa.reportRpcFailure`). The
    // presence flag is resolved by the caller against the ENTRY (see the param).
    let mut arms_out = String::new();
    let mut emitted_arms = 0usize;
    let arm_count = case.arms().count();
    if !arm_routes.is_empty() && arm_routes.server.len() + arm_routes.client.len() != arm_count {
        return Err(format!(
            "sky.spa: `update`'s `case` has {arm_count} arms but the analysis classified {}; \
             the split cannot tell which arm runs where",
            arm_routes.server.len() + arm_routes.client.len()
        ));
    }
    for (arm_index, arm) in case.arms().enumerate() {
        let pat = arm.pattern().map(|p| p.syntax().clone());
        let head = pat.as_ref().and_then(first_upper);
        // SERVER-INTERNAL arm: dispatched only server-side (its ctor was pruned
        // from the frontend Msg union), so drop its client arm entirely.
        if head
            .as_ref()
            .map(|h| server_internal.contains(h))
            .unwrap_or(false)
        {
            continue;
        }
        let head_is_server = head
            .as_ref()
            .map(|h| server_ctors.contains(&h.as_str()))
            .unwrap_or(false);
        let is_server = if arm_routes.is_empty() {
            head_is_server
        } else {
            arm_routes.server.contains_key(&arm_index)
        };
        if is_server && !head_is_server {
            return Err(format!(
                "sky.spa: arm {arm_index} of `update` is a server arm, but its pattern names no \
                 server constructor"
            ));
        }
        if is_server {
            let m = head.unwrap();
            let io = &server.iter().find(|(n, _)| *n == m).unwrap().1;
            let positional = arm_routes.server.get(&arm_index).cloned().flatten();
            let pat_text = positional.unwrap_or_else(|| {
                // The pattern node can carry its leading trivia (the newline
                // and the source indent): the generated arm sets its own column.
                pat.map(|p| slice(src, &p).trim().to_string())
                    .unwrap_or_else(|| m.clone())
            });
            let req_codec = format!("{}ReqCodec", lower_first(&m));
            let resp_codec = format!("{}RespCodec", lower_first(&m));
            // Request payload — the shared client-leg build-req (also emitted by
            // the phase-2 differential fuzzer). The inverse of the backend's
            // reconstruct: what is sent is what is reconstructed.
            //
            // The payload is built from the model this Msg runs on, as Sky.Live
            // runs the server `update` on the model current at dispatch. The
            // request is sent at once (runtime-go spa_rpcqueue.go). A HOLD
            // constructor (`Spa.rpcHold`) holds later Msgs until it answers, so
            // a second `Inc` runs, and reads, after the first one's result; an
            // ASYNC one (`Spa.rpc`) lets them run meanwhile, and its result
            // arrives as its own Msg.
            let payload = emit_build_req(io, model_param, model_field_names);
            let hold = !arm_routes.async_heads.contains(&m);
            let rpc_fn = if arm_routes.scroll_heads.contains(&m) {
                "SpaLib_.rpcScrollHold"
            } else if hold {
                "SpaLib_.rpcHold"
            } else {
                "SpaLib_.rpc"
            };
            // SPA-3: a follow-up branch whose command holds a `Std.Native`
            // client effect sends it with `Spa.rpcWith`: the client runs that
            // residual from the send-time snapshot (bound to the arm's model
            // name), the server runs the rest.
            let native = follow
                .as_ref()
                .and_then(|f| f.ctx.branches.get(&m).copied())
                .unwrap_or(false);
            // The residual runs in the client when the request is sent, on
            // the model this Msg runs on.
            let mut residual: Vec<String> = Vec::new();
            if native {
                let f = follow.as_ref().expect("native implies follow");
                let alias = f.native_alias.ok_or_else(|| {
                    format!("sky.spa: server branch `{m}` returns a Std.Native client effect, but its module does not import Std.Native")
                })?;
                residual.push(native_residual(arm.syntax(), src, alias, f.tainted, &m)?);
            }
            // Std.Nav: the navigation moves the browser, so the client runs it,
            // as Sky.Live runs it when the update returns. With returned
            // browser commands (always, once `update` reaches a navigation) the
            // server evaluates the outcome's actual command and the answer
            // carries the navigation back; no source is copied to the client.
            if !arm_routes.returned_scrolls && arm_routes.arm_navigates(arm_index, &m) {
                residual.push(nav_residual(
                    arm.syntax(),
                    src,
                    &arm_routes.nav_names,
                    &arm_routes.nav_tainted,
                    &m,
                )?);
            }
            // v0.33.0 P2: an argument copied out of a signed list carries
            // its membership witness in the URL's fragment (spa_witness.go
            // moves it into the body; the browser never sends a fragment).
            let wits: Vec<String> = arm_routes
                .witnesses
                .get(&m)
                .into_iter()
                .flatten()
                .filter(|mb| io.msg_args.contains(&mb.binder))
                .map(|mb| crate::spa_signed::witness_url_part(mb, model_param, &mb.binder))
                .collect();
            let url = if wits.is_empty() {
                format!("\"/_rpc/{m}\"")
            } else {
                format!("(\"/_rpc/{m}#sky-w=\" ++ {})", wits.join(" ++ \";\" ++ "))
            };
            let call = if residual.is_empty() {
                format!("{rpc_fn} {req_codec} {resp_codec} {url} {payload} Applied{m}")
            } else {
                format!(
                    "SpaCmd_.batch [ {}, {rpc_fn} {req_codec} {resp_codec} {url} {payload} Applied{m} ]",
                    residual.join(", ")
                )
            };
            let call = if !residual.is_empty() && arm_routes.scroll_heads.contains(&m) {
                format!("SpaLib_.scrollRpcScope ({call})")
            } else {
                call
            };
            // The arm's client body: as written (a planned or direct-tuple arm
            // of an async constructor), or `( model, rpc )`.
            let body = client_arm_body(&arm, arm_index, &m, src, &call, model_param, arm_routes)?;
            emitted_arms += 1;
            arms_out.push_str(&format!("        {pat_text} ->\n{}\n\n", body.text));
        } else {
            emitted_arms += 1;
            // Pure client-local branch — verbatim, laid out at column 8.
            arms_out.push_str("        ");
            arms_out.push_str(&arm_at_column_8(arm.syntax(), src));
            arms_out.push_str("\n\n");
        }
    }
    // Generated Applied<Msg> apply arms.
    for (m, io) in server {
        if m == INIT_RPC {
            // `init`'s command ran on the server: dispatch its follow-up Msgs.
            // A follow-up the client cannot decode, and a failed RPC, are
            // reported (App.withRpcError, else the console), never dropped.
            let (decode_err, rpc_err) = if has_rpc_error {
                (
                    format!("update (spaRpcError_ e_) {model_param}"),
                    format!("update (spaRpcError_ e) {model_param}"),
                )
            } else {
                (
                    format!("( {model_param}, SpaLib_.reportError e_ )"),
                    format!("( {model_param}, SpaLib_.reportRpcFailure e )"),
                )
            };
            let init_apply = if arm_routes.returned_scrolls {
                format!("            case SpaLib_.readInitScrolls spaInitJson_ of\n                Ok ( spaFollowJson_, spaScrollJson_ ) ->\n                    case spaDecodeFollows_ spaFollowJson_ of\n                        Ok spaFollows_ ->\n                            ( {model_param}, SpaCmd_.batch [ SpaLib_.returnedScrolls spaScrollJson_, SpaLib_.followUps spaFollows_ ] )\n\n                        Err e_ ->\n                            {decode_err}\n\n                Err e_ ->\n                    {decode_err}\n")
            } else {
                format!("            case spaDecodeFollows_ spaInitJson_ of\n                Ok spaFollows_ ->\n                    ( {model_param}, SpaLib_.followUps spaFollows_ )\n\n                Err e_ ->\n                    {decode_err}\n")
            };
            arms_out.push_str(&format!(
                "        Applied{m} (Ok spaInitJson_) ->\n{init_apply}\n\
                 \x20       Applied{m} (Err e) ->\n\
                 \x20           {rpc_err}\n\n"
            ));
            continue;
        }
        // The write-set the Applied arm folds back: none when the client already
        // made the arm's own write (an async constructor with a client model
        // half); the server's write-set otherwise.
        let client_made_write = arm_routes.client_model.contains(m);
        // A whole-model answer with extra fields embeds the Model as ONE record
        // (`resp.spaWholeModel_`, see `embeds_whole_model_response`): the arm
        // takes it whole instead of folding back one field at a time.
        let is_follow_branch = follow
            .as_ref()
            .map(|f| f.ctx.branches.contains_key(m))
            .unwrap_or(false);
        let embedded_resp = embeds_whole_model_response(
            io,
            model_field_names,
            arm_routes.returned_scrolls || is_follow_branch,
            client_result.contains_key(m),
        );
        let apply_delta =
            if arm_routes.returned_scrolls && io.writes_whole_model && !client_made_write {
                if embedded_resp {
                    format!("( resp.{WHOLE_MODEL_FIELD}, SpaCmd_.none )")
                } else {
                    returned_scroll_model_apply(model_param, model_field_names)
                }
            } else if client_made_write {
                format!("            ( {model_param}, SpaCmd_.none )")
            } else {
                emit_apply_delta(io, model_param)
            };
        // PATTERN-2 (client-result perform): the RPC answered with the task
        // RESULT (`resp.result : List (Result Error T)`, one element when a task
        // ran). DISPATCH the client result Msg with the WHOLE result value into
        // `update`, so its client arm runs in the wasm client — never decompose
        // the `Result` into Ok/Err binders.
        let apply = if let Some(cr) = client_result.get(m) {
            // An empty `result` means the branch's command ran no server task
            // (a `Cmd.none` leaf): as on Sky.Live, nothing is dispatched.
            format!(
                "            case resp.result of\n\
                 \x20               [ spaResult_ ] ->\n\
                 \x20                   update ({} spaResult_) {model_param}\n\n\
                 \x20               _ ->\n\
                 \x20                   ( {model_param}, SpaCmd_.none )",
                cr.result_msg
            )
        } else if is_follow_branch {
            // SPA-3: apply the write-set, then dispatch the follow-up Msgs the
            // server branch's command produced, in order. A follow-up that cannot
            // be decoded is reported (App.withRpcError, else the console) — never
            // silently dropped.
            // The write-set applies FIRST, whatever the follow-ups hold: a
            // follow-up the client cannot decode is reported, and never takes
            // the branch's own write with it.
            // A branch that writes the WHOLE model answers the model's fields
            // plus `spaFollow_`, so the response is not a `Model` and cannot be
            // applied as one: fold its model fields back instead (M-1; the
            // plain whole-model answer IS the model, see `emit_apply_delta`).
            let inner = if io.writes_whole_model && !client_made_write {
                if embedded_resp {
                    format!("( resp.{WHOLE_MODEL_FIELD}, SpaCmd_.none )")
                } else if model_field_names == [spa_partition::BOXED_MODEL_FIELD] {
                    format!(
                        "( resp.{}, SpaCmd_.none )",
                        spa_partition::BOXED_MODEL_FIELD
                    )
                } else {
                    let sets = model_field_names
                        .iter()
                        .map(|f| format!("{f} = resp.{f}"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!("( {{ {model_param} | {sets} }}, SpaCmd_.none )")
                }
            } else {
                apply_delta.trim().to_string()
            };
            let err_body = if has_rpc_error {
                "let\n\
                 \x20                       ( spaM2_, spaC2_ ) =\n\
                 \x20                           update (spaRpcError_ e_) spaM1_\n\
                 \x20                   in\n\
                 \x20                   ( spaM2_, SpaCmd_.batch [ spaC1_, spaC2_ ] )"
                    .to_string()
            } else {
                "( spaM1_, SpaCmd_.batch [ spaC1_, SpaLib_.reportError e_ ] )".to_string()
            };
            format!(
                "            let\n\
                 \x20               ( spaM1_, spaC1_ ) =\n\
                 \x20                   {inner}\n\
                 \x20           in\n\
                 \x20           case spaDecodeFollows_ resp.spaFollow_ of\n\
                 \x20               Ok spaFollows_ ->\n\
                 \x20                   ( spaM1_, SpaCmd_.batch [ spaC1_, SpaLib_.followUps spaFollows_ ] )\n\n\
                 \x20               Err e_ ->\n\
                 \x20                   {err_body}"
            )
        } else {
            // Shared client-leg apply-delta (also emitted by the phase-2 fuzzer).
            apply_delta
        };
        let apply = if arm_routes.returned_scrolls {
            format!("            let\n                ( spaScrollModel_, spaScrollCmd_ ) =\n{}\n            in\n                ( spaScrollModel_, SpaCmd_.batch [ SpaLib_.returnedScrolls resp.spaScroll_, spaScrollCmd_ ] )", indent_scroll_apply(&apply, 20))
        } else {
            apply
        };
        // The Err arm. When the app declared `App.withRpcError`, route the error
        // INTO `update` via `spaRpcError_ e` so the app's own view can show it
        // (item 4 — parity with Sky.Live's `Cmd.perform task ToMsg` error arm).
        // Otherwise keep the model (the write-set never applied) and return
        // `Spa.reportRpcFailure e`: the loud console line lives HERE, the one
        // place where "no app-level handler" is true (runtime-go spa_perform.go).
        // The runtime's delivery logs nothing, so a client-local perform's Err
        // and a handled RPC Err are never reported as unhandled failures. A
        // network Err arms the retry overlay and the report skips it.
        let err_arm = if has_rpc_error {
            format!(
                "        Applied{m} (Err e) ->\n            -- item 4: route the failed RPC into the app's own update.\n            update (spaRpcError_ e) {model_param}\n\n"
            )
        } else {
            format!(
                "        Applied{m} (Err e) ->\n            -- no App.withRpcError: keep the model (the write-set did not\n            -- apply) and report the failure loudly on the console.\n            ( {model_param}, SpaLib_.reportRpcFailure e )\n\n"
            )
        };
        arms_out.push_str(&format!(
            "        Applied{m} (Ok resp) ->\n{apply}\n\n{err_arm}"
        ));
    }

    // SPA-3: the follow-up decoder, next to the `update` that uses it.
    let follow_decls = match &follow {
        Some(f) if server.iter().any(|(n, _)| f.ctx.branches.contains_key(n)) => {
            format!("\n\n\n{}", render_follow_frontend(f.ctx, f.q).trim_end())
        }
        _ => String::new(),
    };
    // The model parameter as `update` binds it: the generated arms name the
    // model `model_param`, so a wildcard (`update msg _ =`) or a pattern
    // (`update msg { n } =`) keeps its bindings under an `as`.
    let raw_model = value_params(&update_val)
        .get(1)
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let model_binder = if raw_model.is_empty() || raw_model == model_param {
        model_param.to_string()
    } else if raw_model == "_" {
        model_param.to_string()
    } else {
        format!("({raw_model} as {model_param})")
    };
    let out = format!(
        "{update_anno}\nupdate {msg_param} {model_binder} =\n    case {msg_param} of\n{}{follow_decls}",
        arms_out.trim_end()
    );
    // A planned arm is re-laid out from its source: re-parse the generated
    // `update` and check it still has every arm, so a layout the parser reads
    // differently fails here (and the arm holds) instead of shipping.
    if !arm_routes.plan_bodies.is_empty() {
        // Every server constructor (and `init`'s RPC) adds an `Ok` and an
        // `Err` `Applied<Msg>` arm.
        let expect = emitted_arms + server.len() * 2;
        let probe = format!("module SpaProbe_ exposing (..)\n\n\n{out}\n");
        let parse = syntax::parse(&probe, base::FileId(0));
        let got = parse
            .tree()
            .decls()
            .find(|d| decl_name(d).as_deref() == Some("update") && is_value_decl(d))
            .and_then(|d| {
                d.syntax()
                    .descendants()
                    .find(|n| n.kind() == SyntaxKind::CaseExpr)
                    .and_then(syntax::ast::CaseExpr::cast)
            })
            .map(|c| c.arms().count());
        if !parse.errors().is_empty() || got != Some(expect) {
            return Err(format!(
                "{PLAN_REPARSE}: the regenerated `update` re-parses with {} arm(s), expected {expect}",
                got.map_or("no".to_string(), |g| g.to_string())
            ));
        }
    }
    Ok(out)
}

/// The marker of a generation failure the planned arms caused (the caller
/// then holds them).
const PLAN_REPARSE: &str = "sky.spa: planned client arms";

/// A parameter usable as an expression: a plain lower-case name.
fn is_plain_param(p: &str) -> bool {
    let p = p.trim();
    p.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// SPA-3: the [`FollowCtx`] seen from ONE module — its Msg qualifier, its
/// `Std.Native` import alias, and the server-tainted names.
#[derive(Clone, Copy)]
pub(crate) struct FollowHere<'a> {
    ctx: &'a FollowCtx,
    q: &'a str,
    native_alias: Option<&'a str>,
    tainted: &'a HashSet<String>,
}

/// GAP-1 + GAP-2: render a tainted (MIXED) module's FRONTEND subset — every
/// NON-tainted (client-safe) decl kept, every server-tainted decl DROPPED, and,
/// when this is the module that declares `update` / the `Msg` union, the
/// partitioned `update` regenerated + the `Applied<Msg>` RPC variants injected.
/// The backend keeps the FULL module; this renders the wasm-client half. Sound
/// by construction: taint propagates upward (a non-tainted def only ever
/// references other non-tainted defs), so the dropped set is closed under the
/// call graph and the emitted subset can never reach a server effect.
#[allow(clippy::too_many_arguments)]
fn render_module_client_subset(
    mfile: &SourceFile,
    msrc: &str,
    // The server-tainted binding names in THIS module (dropped from the subset).
    tainted_here: &HashSet<String>,
    // Types/codecs COPIED into `Shared` (dropped from the subset — they arrive
    // via `import Shared exposing (..)`; re-declaring them would be a duplicate /
    // an ambiguous double-import with `Shared`).
    copied_names: &HashSet<String>,
    // A copied value `Shared` declares under a name of this module (#352:
    // `sessionCodec` → `sessionCodec_Data`): its forwarder names that.
    forward_to: &HashMap<String, String>,
    server: &[(String, BranchIo)],
    server_ctors: &[&str],
    // This module declares `update` (regenerate its partitioned copy here).
    regen_update: bool,
    // This module declares the `Msg` union (inject the Applied<Msg> variants).
    inject_msg: bool,
    // The `import Shared exposing (…)` clause this subset needs (generated wire
    // names + any copied name it stripped from its own decls, minus names it
    // still reads from a surviving `exposing (..)` origin; plus `Name(..)` for a
    // referenced moved union `Shared` owns).
    shared_expose: &str,
    // The moved unions `Shared` owns (type name → words: type + constructors).
    // A subset that references one must import it from `Shared`, even when it
    // neither regenerates `update` nor strips a copied decl.
    moved_unions: &BTreeMap<String, Vec<String>>,
    msg_param: &str,
    model_param: &str,
    update_anno: &str,
    // Project modules with NO frontend copy — an import of one is dropped (it
    // would be `E1001` in the frontend tree).
    no_frontend: &HashSet<String>,
    // Whether the app declared `App.withRpcError` (resolved from the entry).
    has_rpc_error: bool,
    // SERVER-INTERNAL Msgs — dropped from the `Msg` union + the client `update`.
    server_internal: &HashSet<String>,
    // Every Model field name (for the whole-model+Msg-arg request record).
    model_field_names: &[String],
    // PATTERN-2 (client-result perform): `root → info` (threaded to the sibling
    // module's regenerated `update`).
    client_result: &HashMap<String, ClientResultInfo>,
    // SPA-3: the follow-up context seen from THIS module.
    follow: Option<FollowHere<'_>>,
    // Per-arm routing of `update`'s case (see [`ArmRoutes`]).
    arm_routes: &ArmRoutes,
    // The constructors that identify the `Msg` union (see `msg_marks`).
    msg_marks: &HashSet<String>,
) -> Result<String, String> {
    let want: HashSet<&str> = msg_marks.iter().map(|n| n.as_str()).collect();

    let mut body = String::new();
    let mut stripped_copied = false;
    let mut forwarded: BTreeSet<String> = BTreeSet::new();
    for d in mfile.decls() {
        let name = decl_name(&d);
        let n = name.as_deref();
        // Drop server-tainted VALUE decls (both annotation + value) — the spine.
        if let Some(n) = n {
            if tainted_here.contains(n) {
                continue;
            }
            // Drop types/codecs copied into `Shared` FROM THIS MODULE — they
            // arrive via `import Shared exposing (..)`; keeping them here would
            // be a duplicate. A same-named decl of this module that was not the
            // copy's source (a local alias shadowing an imported wire type) stays.
            if copied_names.contains(n) {
                stripped_copied = true;
                // A copied VALUE stays in this client copy as a forwarder to
                // its one definition in `Shared`, so every module that names it
                // through this module (bare through `exposing (..)`,
                // qualified, or with a field access) still finds it, by the
                // compiler's own scoping. Its annotation is dropped (the
                // forwarder's type is inferred from `Shared`'s).
                if n.starts_with(|c: char| c.is_ascii_lowercase())
                    && decl_kind(&d) == DeclKind::Value
                    && forwarded.insert(n.to_string())
                {
                    let to = forward_to.get(n).map(|s| s.as_str()).unwrap_or(n);
                    body.push_str(&format!("{n} =\n    Shared.{to}\n\n\n"));
                }
                continue;
            }
        }
        match (n, decl_kind(&d)) {
            (Some("update"), _) if regen_update => {
                // Regenerated below (both its annotation + value are dropped here).
            }
            (_, DeclKind::Union)
                if inject_msg
                    && union_variant_names(&d)
                        .iter()
                        .any(|v| want.contains(v.as_str())) =>
            {
                // GAP-A: splice the Applied<Msg> RPC-response variants into the
                // Msg union whose variants ARE the app's server branches. Drop
                // the SERVER-INTERNAL variants first (their client arms go too).
                body.push_str(&union_text_without_variants(msrc, &d, server_internal));
                for (m, _) in server {
                    body.push_str(&applied_variant_line(m));
                }
                body.push_str("\n\n\n");
            }
            _ => {
                body.push_str(slice(msrc, d.syntax()).trim_end());
                body.push_str("\n\n\n");
            }
        }
    }
    if regen_update {
        let update_src = gen_frontend_update(
            mfile,
            msrc,
            server,
            server_ctors,
            msg_param,
            model_param,
            update_anno,
            has_rpc_error,
            server_internal,
            model_field_names,
            client_result,
            follow,
            arm_routes,
        )?;
        body.push_str(&update_src);
        body.push_str("\n");
    }

    // Reassemble: the module header + top comments + original imports (kept from
    // the prefix, everything before the first decl), then the client-safe body.
    // `drop_dangling_sibling_imports` then removes the imports the drop left
    // dangling — a project module with no frontend copy (E1001), and any
    // server-only module no longer referenced after the tainted decls went — and
    // the `Std.Spa` / `Shared` / `Error` imports the regenerated `update` +
    // injected variants reference are ensured.
    let first_decl_start = mfile
        .decls()
        .next()
        .map(|d| usize::from(d.syntax().text_range().start()))
        .unwrap_or(msrc.len());
    let prefix = msrc[..first_decl_start].trim_end();
    let mut out = String::with_capacity(prefix.len() + body.len() + 8);
    out.push_str(prefix);
    out.push_str("\n\n\n");
    out.push_str(&body);

    let out = drop_dangling_sibling_imports(&out, no_frontend, None);
    // SPA-3: the follow-up decoder next to a regenerated sibling `update` needs
    // the codec + error modules, and the Msg module under its fixed alias.
    let out = match &follow {
        Some(f) if regen_update && server.iter().any(|(n, _)| f.ctx.branches.contains_key(n)) => {
            match f.ctx.import_for_q(f.q) {
                Some(line) => ensure_import_line(&out, &line),
                None => out,
            }
        }
        _ => out,
    };
    // The subset needs `import Shared` when it references the wire codecs (a
    // regenerated `update` / injected `Applied<Msg>` variants) OR when a copied
    // type/codec was stripped from it (its surviving defs now read that name from
    // `Shared`) OR when it references a moved union `Shared` owns (its origin no
    // longer declares it).
    let references_moved = moved_unions
        .values()
        .any(|words| words.iter().any(|w| module_mentions_word(&out, w)));
    // A forwarded value is declared here: it is named `Shared.x`, never
    // exposed from `Shared` too (that would be two definitions of one name).
    let forwarded_set: HashSet<String> = forwarded.iter().cloned().collect();
    let shared_expose = strip_names_from_import_exposing(shared_expose, &forwarded_set);
    let shared_expose = shared_expose.as_str();
    let out = if regen_update || inject_msg || stripped_copied || references_moved {
        ensure_import_present(&out, "Shared", shared_expose)
    } else {
        out
    };
    let out = if inject_msg {
        ensure_import_present(
            &out,
            "Sky.Core.Error",
            "import Sky.Core.Error exposing (Error)",
        )
    } else {
        out
    };
    // The dropped tainted / copied decls must leave the header too (`[E1015]`).
    Ok(prune_own_exposing(&out))
}

// ---------------------------------------------------------------------------
// CST decl helpers.
// ---------------------------------------------------------------------------

#[derive(PartialEq, Clone, Copy)]
enum DeclKind {
    Value,
    TypeAnno,
    Union,
    Alias,
}

fn decl_kind(d: &syntax::ast::Decl) -> DeclKind {
    use syntax::ast::Decl;
    match d {
        Decl::Value(_) => DeclKind::Value,
        Decl::TypeAnno(_) => DeclKind::TypeAnno,
        Decl::Union(_) => DeclKind::Union,
        Decl::Alias(_) => DeclKind::Alias,
    }
}

fn is_value_decl(d: &syntax::ast::Decl) -> bool {
    matches!(d, syntax::ast::Decl::Value(_))
}

fn decl_name(d: &syntax::ast::Decl) -> Option<String> {
    use syntax::ast::Decl;
    match d {
        Decl::Value(v) => v.name().map(|t| t.text().to_string()),
        Decl::TypeAnno(t) => t.name().map(|n| n.text().to_string()),
        Decl::Union(u) => u.name().map(|n| n.text().to_string()),
        Decl::Alias(a) => a.name().map(|n| n.text().to_string()),
    }
}

/// The constructor names of a `type X = A | B | …` union decl (empty for a
/// non-union decl). Used to identify the RIGHT `Msg` union (the one whose
/// variants are the app's branches) when several modules declare a same-named
/// type.
fn union_variant_names(d: &syntax::ast::Decl) -> Vec<String> {
    if let syntax::ast::Decl::Union(u) = d {
        u.variants()
            .into_iter()
            .filter_map(|v| v.name().map(|t| t.text().to_string()))
            .collect()
    } else {
        Vec::new()
    }
}

/// The declared argument types of a named union variant (`Saved (Result Error
/// String)` → `[Result Error String]`), or `None` when `d` is not a union or has
/// no variant named `name`.
/// How many arguments constructor `name` of union declaration `d` takes.
fn union_variant_arity(d: &syntax::ast::Decl, name: &str) -> Option<usize> {
    if let syntax::ast::Decl::Union(u) = d {
        for v in u.variants() {
            if v.name().map(|t| t.text() == name).unwrap_or(false) {
                return Some(ty::variant_arg_types(v.syntax()).len());
            }
        }
    }
    None
}

/// The argument types of constructor `name` of union declaration `d` (declared
/// in module `m`), each RESOLVED in `m`'s scope to its module-qualified
/// identity (`Std.Crypto.Cpace.Pending`, never the bare `Pending` a
/// same-named type of the app would capture). `None` when `d` is not a union
/// with that constructor.
fn union_variant_arg_types(
    db: &SkyDatabase,
    m: ModuleId,
    d: &syntax::ast::Decl,
    name: &str,
) -> Option<Vec<ty::Ty>> {
    use ty::TyDb;
    if let syntax::ast::Decl::Union(u) = d {
        for v in u.variants() {
            if v.name().map(|t| t.text() == name).unwrap_or(false) {
                return Some(
                    db.type_world()
                        .variant_arg_types_resolved(db, m, v.syntax()),
                );
            }
        }
    }
    None
}

/// PATTERN-2: build the `root → ClientResultInfo` map from the partition report's
/// `(root, result_msg)` pairs. The result type is the result Msg's single
/// union-variant argument (`Result Error T`), read from whichever project module
/// declares the `Msg` union. A pair whose type cannot be recovered is DROPPED
/// (fail closed): the root then stays a plain wire branch everywhere, because
/// every split-side consumer reads THIS map.
/// The partition of a project as the split builds it: [`spa_partition::analyze`]
/// plus the rule of [`analyze_for_split`] for continuations whose argument has
/// no wire codec. `sky spa-partition` and the `sky doc --diagram` slices report
/// this one, so they describe the split that `sky build --target <client>`
/// generates.
pub fn analyze_project(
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
    analyze_for_split(&db, entry, &check_ids, project, None, &BTreeMap::new())
        .map(|(report, _)| report)
}

/// The partition the split generates from. A continuation whose arm is client
/// runs in the client when its task's result arrives, so its argument crosses
/// the wire. One whose argument has no wire codec settles on the server instead
/// (a server chain, a hold RPC), as every such continuation did before v0.27.0,
/// rather than failing the build; the returned note says so.
fn analyze_for_split(
    db: &SkyDatabase,
    entry: ModuleId,
    check_ids: &[ModuleId],
    project: String,
    // `spa_partition::check_program(db, check_ids)` when the caller has it
    // already (the build's own front half, over this same db).
    checked: Option<ty::CheckOutput>,
    // v0.33.0 P2: the client arms promoted to the server.
    promote: &BTreeMap<String, String>,
) -> Result<(SpaPartitionReport, Vec<String>), String> {
    // One check serves both analyses: the db is not written between them, so
    // a second `check_modules` over the same modules returns the same value.
    let check_phase = crate::timings::phase("split typecheck");
    let mut checked = match checked {
        Some(c) => c,
        None => spa_partition::check_program(db, check_ids),
    };
    check_phase.end();
    // The analyses read the verdict and diagnostics, never per-def report types.
    // Explicitly drop their allocation; a partial struct update leaves the
    // omitted original field live until the end of this scope.
    crate::build::release_checker_report_types(&mut checked);
    let _partition_phase = crate::timings::phase("split analysis");
    let none = BTreeSet::new();
    let report = spa_partition::analyze_checked_promoting(
        db,
        entry,
        check_ids,
        project.clone(),
        &none,
        &checked,
        promote,
    )?;
    // v0.33.0 P2: promote the client arms that compute a value a server arm
    // reads, here, over the one checked program (the gate's own check is the
    // backstop, see `SPA_PROMOTE`).
    let mut promote = promote.clone();
    let mut report = report;
    for _ in 0..8 {
        let more: Vec<(String, String)> = early_promotions(db, entry, check_ids, &report)
            .into_iter()
            .filter(|(c, _)| !promote.contains_key(c))
            .collect();
        if more.is_empty() {
            break;
        }
        promote.extend(more);
        report = spa_partition::analyze_checked_promoting(
            db,
            entry,
            check_ids,
            project.clone(),
            &none,
            &checked,
            &promote,
        )?;
    }
    let promote = &promote;
    let keep_on_server = unwireable_continuations(db, check_ids, &report);
    if keep_on_server.is_empty() {
        return Ok((report, Vec::new()));
    }
    let report = spa_partition::analyze_checked_promoting(
        db,
        entry,
        check_ids,
        project,
        &keep_on_server,
        &checked,
        promote,
    )?;
    let note = format!(
        "continuation(s) {:?} run on the server inside the RPC that performs them: their argument has no wire codec, so they cannot run in the client. That RPC holds later Msgs until it answers; declare a `Codec` for the argument to run them in the client.",
        keep_on_server.iter().collect::<Vec<_>>()
    );
    Ok((report, vec![note]))
}

/// The continuation Msgs whose client arm would run in the client (a
/// client-result or follow-up Msg) but whose argument has no wire codec: they
/// must settle on the server (see [`spa_partition::analyze_loaded_keeping`]).
fn unwireable_continuations(
    db: &SkyDatabase,
    check_ids: &[ModuleId],
    report: &SpaPartitionReport,
) -> BTreeSet<String> {
    let Some(&first) = check_ids.first() else {
        return BTreeSet::new();
    };
    let registry = build_codec_registry(db, check_ids, first);
    let shapes = build_project_shapes(
        db,
        check_ids,
        &shape_modules(db, check_ids),
        db.module_name(first),
    );
    let mut resolver = CodecResolver::new(&registry, &shapes);
    resolver.device_keys = report.client_crypto;
    resolver.session_state = report.session_state.as_ref().map(|d| d.ty.clone());
    let arg_tys = |name: &str| -> Option<Vec<ty::Ty>> {
        for m in check_ids {
            for d in db.module_parse(*m).tree().decls() {
                if let Some(args) = union_variant_arg_types(db, *m, &d, name) {
                    return Some(args);
                }
            }
        }
        None
    };
    let mut candidates: BTreeSet<String> = report
        .client_result
        .iter()
        .map(|(_, rm)| rm.clone())
        .collect();
    for fu in &report.follow_up {
        if let Some(ctors) = &fu.ctors {
            candidates.extend(ctors.iter().cloned());
        }
    }
    candidates
        .into_iter()
        .filter(|c| match arg_tys(c) {
            Some(tys) => tys.iter().any(|t| resolver.resolve(t).is_err()),
            None => false,
        })
        .collect()
}

fn build_client_result_map(
    db: &SkyDatabase,
    check_ids: &[ModuleId],
    pairs: &[(String, String)],
) -> HashMap<String, ClientResultInfo> {
    let mut out: HashMap<String, ClientResultInfo> = HashMap::new();
    for (root, result_msg) in pairs {
        let mut result_ty: Option<ty::Ty> = None;
        'mods: for m in check_ids {
            let parse = db.module_parse(*m);
            for d in parse.tree().decls() {
                if let Some(args) = union_variant_arg_types(db, *m, &d, result_msg) {
                    result_ty = args.into_iter().next();
                    break 'mods;
                }
            }
        }
        if let Some(result_ty) = result_ty {
            out.insert(
                root.clone(),
                ClientResultInfo {
                    result_msg: result_msg.clone(),
                    result_ty,
                },
            );
        }
    }
    out
}

/// Render a union declaration's source with the named `drop` variants REMOVED,
/// rebuilding the `= v1 | v2 | …` list so the result is still a well-formed
/// union (the first kept variant takes the `=`). Used to prune the
/// SERVER-INTERNAL Msgs from the frontend's `Msg` union (their client arms are
/// dropped too, so keeping the variant would leave the `case` non-exhaustive).
/// Returns the union verbatim when nothing is dropped or every variant would be
/// removed (fail-safe — never emits an empty union).
fn union_text_without_variants(src: &str, d: &syntax::ast::Decl, drop: &HashSet<String>) -> String {
    let syntax::ast::Decl::Union(u) = d else {
        return slice(src, d.syntax()).trim_end().to_string();
    };
    let verbatim = || slice(src, d.syntax()).trim_end().to_string();
    let variants = u.variants();
    if variants.is_empty() {
        return verbatim();
    }
    let kept: Vec<String> = variants
        .iter()
        .filter(|v| v.name().map(|t| !drop.contains(t.text())).unwrap_or(true))
        .map(|v| slice(src, v.syntax()).trim().to_string())
        .collect();
    if kept.is_empty() || kept.len() == variants.len() {
        // Nothing to drop, or dropping all — keep verbatim (fail-safe).
        return verbatim();
    }
    // Header = the source from the decl start up to the first variant, minus the
    // trailing `=` and whitespace (`type Msg`, `type Foo a b`).
    let decl_start = usize::from(d.syntax().text_range().start());
    let first_var_start = usize::from(variants[0].syntax().text_range().start());
    let header = src[decl_start..first_var_start]
        .trim_end()
        .trim_end_matches('=')
        .trim_end();
    format!("{header}\n    = {}", kept.join("\n    | "))
}

/// Splice the generated `Applied<Msg>` RPC-response variants into the `Msg` union
/// of a sibling module's source (GAP-A), returning the module source with the
/// variants appended to the union, any MOVED UNION declaration stripped (`Shared`
/// owns its single definition), and the `Shared` (wire types) + `Error` imports
/// ensured. Returns the source unchanged when there are no server branches or the
/// named union is absent (fail-safe — never a corrupting edit).
///
/// The module is rebuilt from its decls (a moved union is dropped, the `Msg`
/// union gains the `Applied<Msg>` variants, every other decl is kept verbatim) —
/// a reassembly, not an in-place splice, so a dropped decl anywhere in the module
/// is removed cleanly regardless of its position relative to `Msg`.
fn inject_applied_variants_into_module(
    mfile: &SourceFile,
    msrc: &str,
    server: &[(String, BranchIo)],
    // The `import Shared exposing (…)` clause this module needs — the generated
    // `Applied<Msg>` payload types PLUS `Name(..)` for any moved union it
    // references. The module KEEPS its own STRUCTURAL wire decls (its `exposing
    // (..)` consumers read them here), so those copied names are not re-imported.
    shared_expose: &str,
    // The moved unions `Shared` owns (type name → words). A declaration of one is
    // stripped from this copy; a reference to one is served by `shared_expose`.
    moved_unions: &BTreeMap<String, Vec<String>>,
    // SERVER-INTERNAL Msgs — pruned from the `Msg` union (their client arms go too).
    server_internal: &HashSet<String>,
    // The constructors that identify the `Msg` union (see `msg_marks`).
    msg_marks: &HashSet<String>,
) -> String {
    if server.is_empty() {
        return msrc.to_string();
    }
    // The `Msg` union is the one whose variants include the server branch ctors
    // (matched the same way the module was selected) — robust to the type's name.
    let want: HashSet<&str> = msg_marks.iter().map(|n| n.as_str()).collect();
    let has_msg_union = mfile.decls().any(|d| {
        matches!(decl_kind(&d), DeclKind::Union)
            && union_variant_names(&d)
                .iter()
                .any(|v| want.contains(v.as_str()))
    });
    if !has_msg_union {
        return msrc.to_string();
    }
    let first_decl_start = mfile
        .decls()
        .next()
        .map(|d| usize::from(d.syntax().text_range().start()))
        .unwrap_or(msrc.len());
    let prefix = msrc[..first_decl_start].trim_end();
    let mut body = String::new();
    for d in mfile.decls() {
        // Strip a moved union — `Shared` owns the single definition; keeping a
        // second copy here would be a distinct nominal type that never unifies.
        if let Some(n) = decl_name(&d) {
            if moved_unions.contains_key(&n) {
                continue;
            }
        }
        if matches!(decl_kind(&d), DeclKind::Union)
            && union_variant_names(&d)
                .iter()
                .any(|v| want.contains(v.as_str()))
        {
            body.push_str(&union_text_without_variants(msrc, &d, server_internal));
            for (m, _) in server {
                body.push_str(&applied_variant_line(m));
            }
            body.push_str("\n\n\n");
        } else {
            body.push_str(slice(msrc, d.syntax()).trim_end());
            body.push_str("\n\n\n");
        }
    }
    let mut out = String::with_capacity(prefix.len() + body.len() + 8);
    out.push_str(prefix);
    out.push_str("\n\n\n");
    out.push_str(&body);
    let out = ensure_import_present(&out, "Shared", shared_expose);
    ensure_import_present(
        &out,
        "Sky.Core.Error",
        "import Sky.Core.Error exposing (Error)",
    )
}

/// Ensure `import_line` is present in `src` (idempotent — no-op if `module_path`
/// is already imported under any alias/exposing form), inserting it after the
/// last existing `import …` line (else after the module declaration).
fn ensure_import_present(src: &str, module_path: &str, import_line: &str) -> String {
    let lines: Vec<&str> = src.lines().collect();
    let mut last_import: Option<usize> = None;
    for (i, l) in lines.iter().enumerate() {
        let t = l.trim_start();
        if let Some(rest) = t.strip_prefix("import ") {
            last_import = Some(i);
            if rest.trim_start().split_whitespace().next() == Some(module_path) {
                return src.to_string();
            }
        }
    }
    let mut out = String::with_capacity(src.len() + import_line.len() + 1);
    match last_import {
        Some(li) => {
            for (i, l) in lines.iter().enumerate() {
                out.push_str(l);
                out.push('\n');
                if i == li {
                    out.push_str(import_line);
                    out.push('\n');
                }
            }
        }
        None => {
            out.push_str(import_line);
            out.push('\n');
            out.push_str(src);
        }
    }
    out
}

fn value_params(d: &syntax::ast::Decl) -> Vec<String> {
    if let syntax::ast::Decl::Value(v) = d {
        if let Some(pl) = v.params() {
            return pl.params().map(|p| p.syntax().text().to_string()).collect();
        }
    }
    Vec::new()
}

fn decl_text_by(file: &SourceFile, _src: &str, name: &str, kind: DeclKind) -> Option<String> {
    file.decls()
        .find(|d| decl_name(d).as_deref() == Some(name) && decl_kind(d) == kind)
        .map(|d| significant_text(d.syntax()))
}

/// The text of `node` without its comments, each whitespace run one space. A
/// declaration node holds the comments above it: slicing the source gave
/// `-- | The codec for a preset: …\npresetCodec : Codec Preset`, and the
/// annotation readers split at the FIRST `:`, inside the comment. The codec
/// surface was then lost (`List any` in the generated wire), and an `update`
/// annotation's Msg / Model names read from the comment.
fn significant_text(node: &syntax::SyntaxNode) -> String {
    let mut out = String::new();
    let mut gap = false;
    for t in node
        .descendants_with_tokens()
        .filter_map(|e| e.into_token())
    {
        match t.kind() {
            syntax::SyntaxKind::LineComment | syntax::SyntaxKind::BlockComment => gap = true,
            k if k.is_trivia() => gap = true,
            _ => {
                if gap && !out.is_empty() {
                    out.push(' ');
                }
                gap = false;
                out.push_str(t.text());
            }
        }
    }
    out
}

/// The model type name = the parameter type of `view`'s annotation
/// (`view : Model -> …` → `Model`). Falls back to the `update` annotation.
fn model_type_name(file: &SourceFile, src: &str) -> Option<String> {
    // `view : <Model> -> …` — the model is the FIRST parameter.
    if let Some(anno) = decl_text_by(file, src, "view", DeclKind::TypeAnno) {
        if let Some(m) = nth_arrow_segment(&anno, 0) {
            return Some(m);
        }
    }
    // `update : Msg -> <Model> -> ( Model, Cmd Msg )` — the model is the SECOND
    // parameter (the first is the `Msg`). Taking the first segment here — as the
    // old code did for both annotations — wrongly yielded `Msg` when the app had
    // no `view` type annotation, so `spaModelBlank_`/`spaModelDecoder_` were
    // annotated `Msg` and the frontend leg failed to type-check.
    if let Some(anno) = decl_text_by(file, src, "update", DeclKind::TypeAnno) {
        if let Some(m) = nth_arrow_segment(&anno, 1) {
            return Some(m);
        }
    }
    None
}

/// The `Shared` type alias of a signed model field's type (`gen_shared`).
fn signed_field_ty_alias(field: &str) -> String {
    format!("SpaFieldTy_{field}_")
}

/// The shortest entry list [`intern_trust_list`] shares. Each shared function
/// is annotated with the model type, and checking that annotation costs the
/// model's size, so a short list stays inline (it costs less than the
/// annotation) and only a long one (a whole-model arm's) is shared.
const TRUST_LIST_SHARED_MIN: usize = 16;

/// Signed values (§30): one top-level function per distinct entry list of the
/// generated backend, `<prefix><n>_ : <sig>` with parameters `params` whose
/// body is `[ entries ]`. Returns its name; a list met before returns the
/// same name and writes nothing. A whole-model arm lists every signed field,
/// so inline lists made the backend grow as arms times fields (a 1400-field
/// app's backend did not `go build` in 600 s).
fn intern_trust_list(
    lists: &mut HashMap<String, String>,
    handlers: &mut String,
    prefix: &str,
    sig: &str,
    params: &str,
    entries: &[String],
) -> String {
    let body = format!("[ {} ]", entries.join("\n    , "));
    let key = format!("{prefix}|{sig}|{params}|{body}");
    if let Some(name) = lists.get(&key) {
        return name.clone();
    }
    let name = format!("{prefix}{}_", lists.len() + 1);
    handlers.push_str(&format!(
        "-- Signed values (docs/skyspa/auto-split.md §30): entries of the signed\n\
         -- fields, shared by every arm with the same list.\n\
         {name} : {sig}\n\
         {name} {params} =\n    \
         {body}\n\n\n"
    ));
    lists.insert(key, name.clone());
    name
}

/// The model's type as the ENTRY can name it, for annotating generated code:
/// the type the entry's own `view` / `update` annotation names, else `Model`
/// when the entry declares a `type alias Model`. `None` when neither holds
/// (the generated code then stays unannotated, as before).
fn ssr_model_anno(file: &SourceFile, src: &str) -> Option<String> {
    model_type_name(file, src).or_else(|| {
        file.decls()
            .any(|d| {
                matches!(&d, syntax::ast::Decl::Alias(a) if a.name().is_some_and(|n| n.text() == "Model"))
            })
            .then(|| "Model".to_string())
    })
}

/// The `n`th top-level (paren-aware) `->` segment of a type annotation, trimmed.
/// `nth_arrow_segment("view : Model -> Html Msg", 0)` = `Some("Model")`;
/// `nth_arrow_segment("update : Msg -> Model -> ( Model, Cmd Msg )", 1)` =
/// `Some("Model")`. Splits only at arrows OUTSIDE brackets, so a function-typed
/// parameter (`(a -> b) -> …`) does not mis-segment. Returns `None` for an empty
/// or absent segment.
fn nth_arrow_segment(anno: &str, n: usize) -> Option<String> {
    let rhs = anno.split_once(':')?.1;
    let mut segments: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut depth: i32 = 0;
    let bytes = rhs.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i] as char;
        match c {
            '(' | '[' | '{' => {
                depth += 1;
                cur.push(c);
            }
            ')' | ']' | '}' => {
                depth -= 1;
                cur.push(c);
            }
            '-' if depth == 0 && i + 1 < bytes.len() && bytes[i + 1] == b'>' => {
                segments.push(cur.trim().to_string());
                cur.clear();
                i += 2;
                continue;
            }
            _ => cur.push(c),
        }
        i += 1;
    }
    segments.push(cur.trim().to_string());
    let seg = segments.get(n)?.trim().to_string();
    if seg.is_empty() {
        None
    } else {
        Some(seg)
    }
}

#[cfg(test)]
mod fix7_tests {
    use super::*;

    /// #374: the session state type is in the one never-on-wire set with the
    /// device keys: refused at the top, inside a container, a record and a
    /// union of the program's own; a plain state type refuses only the handle.
    #[test]
    fn the_session_state_is_never_on_the_wire() {
        let s = |n: &str| ty::Ty::App(base::Name::new(n), vec![]);
        let basket = ty::Ty::Record(
            vec![
                (
                    base::Name::new("items"),
                    ty::Ty::App(base::Name::new("List"), vec![s("String")]),
                ),
                (base::Name::new("coupon"), s("String")),
            ],
            None,
        );
        let mut unions: UnionPayloads = HashMap::new();
        unions.insert("Main.Wrapped".into(), vec![basket.clone()]);
        let maybe = ty::Ty::App(base::Name::new("Maybe"), vec![basket.clone()]);
        let wrapped = s("Main.Wrapped");
        let handle = ty::Ty::App(base::Name::new("Std.Session.State"), vec![basket.clone()]);
        for t in [&basket, &maybe, &wrapped, &handle] {
            let r = never_on_wire_in(t, &unions, false, Some(&basket))
                .expect("the state must be refused");
            assert!(matches!(r, WireRefusal::SessionState(_)));
            assert!(
                r.wire_error().contains("App.withSessionState"),
                "{}",
                r.wire_error()
            );
        }
        // Without the builder nothing is refused.
        assert!(never_on_wire_in(&basket, &unions, false, None).is_none());
        // A plain `Int` state: an `Int` field is fine, the handle is not.
        let int = s("Int");
        assert!(never_on_wire_in(&int, &unions, false, Some(&int)).is_none());
        let int_handle = ty::Ty::App(base::Name::new("Std.Session.State"), vec![int.clone()]);
        assert!(never_on_wire_in(&int_handle, &unions, false, Some(&int)).is_some());
        // The device keys are still in the set.
        let key = s(DEVICE_KEY_TYPES[0]);
        assert!(matches!(
            never_on_wire_in(&key, &unions, true, Some(&basket)),
            Some(WireRefusal::DeviceKey(_))
        ));
        assert_eq!(
            device_key_in(&key, &unions).as_deref(),
            Some(DEVICE_KEY_TYPES[0])
        );
    }

    /// C-10: the no-codec hint suggests a binding that parses. An applied type
    /// is parenthesised (`Codec (Set String)`); a bare name is not.
    #[test]
    fn the_no_codec_hint_parenthesises_an_applied_type() {
        let m = no_codec_msg("Set String");
        assert!(m.contains("`Codec (Set String)` binding"), "{m}");
        let m = no_codec_msg("Widget");
        assert!(m.contains("`Codec Widget` binding"), "{m}");
    }

    #[test]
    fn the_built_wasm_name_is_baked_into_the_backend_once() {
        // v0.25.20: the SSR page must name the frontend's wasm without the
        // backend reaching ../frontend/dist at run time.
        let src = format!("module Main\n\n{SPA_BUILT_WASM_NAME_EMPTY}\n\n\nx = 1\n");
        assert!(needs_built_wasm_name(&src));
        let baked = bake_built_wasm_name(&src, "main.0123456789ab.wasm").expect("bakes");
        assert!(baked.contains("spaBuiltWasmName_ =\n    \"main.0123456789ab.wasm\""));
        assert!(!needs_built_wasm_name(&baked));
        assert!(bake_built_wasm_name(&baked, "main.feedfacecafe.wasm").is_none());
        // Only a plain wasm file name is written into source.
        assert!(bake_built_wasm_name(&src, "main.\"x\".wasm").is_none());
        assert!(bake_built_wasm_name(&src, "../main.ab.wasm").is_none());
        assert_eq!(
            bake_built_wasm_name(&src, "main.wasm").map(|s| s.contains("\"main.wasm\"")),
            Some(true)
        );
    }

    #[test]
    fn the_ai_engine_meta_is_baked_into_the_backend_once() {
        // v0.28.0: the server-rendered page names the browser engines the
        // frontend leg staged; before, it named none and a device was never
        // offered on a page with routes (examples/75-ai-everywhere).
        let src = format!("module Main\n\n{SPA_BUILT_AI_ENGINE_EMPTY}\n\n\nx = 1\n");
        let content =
            "{&quot;cpu&quot;:{&quot;mjs&quot;:&quot;/sky-ai-cpu.0123456789ab.mjs&quot;}}";
        let baked = bake_built_ai_engine(&src, content).expect("bakes");
        assert!(baked.contains(&format!("spaBuiltAiEngine_ =\n    \"{content}\"")));
        assert!(bake_built_ai_engine(&baked, content).is_none());
        // Nothing but the engine-name alphabet reaches source.
        assert!(bake_built_ai_engine(&src, "\" ++ x").is_none());
        assert!(bake_built_ai_engine(&src, "<script>").is_none());
        assert!(bake_built_ai_engine(&src, "").is_none());
        let dir = std::env::temp_dir().join(format!("sky-ai-engine-meta-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("index.html"),
            format!("<head>\n    <meta name=\"sky-ai-engine\" content=\"{content}\" />\n</head>"),
        )
        .unwrap();
        assert_eq!(built_ai_engine(&dir).as_deref(), Some(content));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_own_exposing_drops_values_the_module_no_longer_defines() {
        // v0.25.19: the split dropped a server-tainted `head` from the client
        // copy of `View` but kept `head` in its header, a dangling export that
        // `[E1015]` rejects. Types stay (an imported type may be re-exposed).
        let src = "module View exposing (view, head, Page(..))\n\nimport Types exposing (Page(..))\n\n\nview m =\n    m\n";
        let out = prune_own_exposing(src);
        assert!(
            out.starts_with("module View exposing (view, Page(..))\n"),
            "{out}"
        );
        // Nothing to drop: byte-identical.
        let same = "module View exposing (view)\n\n\nview m =\n    m\n";
        assert_eq!(prune_own_exposing(same), same);
        // Everything dropped: `exposing ()` does not parse, so `(..)`.
        let none = "module View exposing (head)\n\n\nview m =\n    m\n";
        assert!(prune_own_exposing(none).starts_with("module View exposing (..)\n"));
    }

    // Bug #3: injecting `import Shared …` after a copied module whose LAST import
    // carries a bracket-balanced MULTI-LINE `exposing ( … )` list must land the new
    // import AFTER the whole list, never inside it. The old injector inserted after
    // the first physical line of the last import, splitting the list and breaking it.
    #[test]
    fn inject_harness_imports_lands_after_a_multiline_exposing_list() {
        let src = "module Domain exposing (..)\n\
                   import Sky.Core.Prelude exposing (..)\n\
                   import Sky.Core.List as List\n\
                   import Data.Todo\n    exposing\n        ( Todo\n        , newTodo\n        )\n\n\n\
                   greet x =\n    x\n";
        let existing = vec![
            ImportInfo {
                module_path: "Sky.Core.Prelude".into(),
                text: String::new(),
            },
            ImportInfo {
                module_path: "Sky.Core.List".into(),
                text: String::new(),
            },
            ImportInfo {
                module_path: "Data.Todo".into(),
                text: String::new(),
            },
        ];
        let out = inject_harness_imports(
            &src,
            &existing,
            &["import Shared exposing (..)".to_string()],
        );
        // The multi-line exposing list stays intact and contiguous.
        assert!(
            out.contains("        ( Todo\n        , newTodo\n        )"),
            "the multi-line exposing list must not be split:\n{out}"
        );
        // The injected import sits AFTER the closing paren of that list, before the
        // first declaration, not inside the list.
        let inject_at = out
            .find("import Shared exposing (..)")
            .expect("import injected");
        let list_close = out.find("        )").expect("list close present");
        let greet_at = out.find("greet x").expect("decl present");
        assert!(
            list_close < inject_at && inject_at < greet_at,
            "the injected import must sit after the exposing list and before the decls:\n{out}"
        );
    }

    // A single-line last import (the common case) is unaffected: the injected
    // import still lands on the next line.
    #[test]
    fn inject_harness_imports_single_line_last_import_unchanged() {
        let src = "module Domain exposing (..)\n\
                   import Sky.Core.List as List\n\n\
                   greet x =\n    x\n";
        let existing = vec![ImportInfo {
            module_path: "Sky.Core.List".into(),
            text: String::new(),
        }];
        let out = inject_harness_imports(
            &src,
            &existing,
            &["import Shared exposing (..)".to_string()],
        );
        assert!(
            out.contains("import Sky.Core.List as List\nimport Shared exposing (..)"),
            "{out}"
        );
    }

    // `model_type_name` derives the Model type for `spaModelBlank_ : <Model>` from
    // the `view`/`update` annotation. It used to take the FIRST `->` segment of
    // whichever it found, which is the Model for `view : Model -> …` but the `Msg`
    // for `update : Msg -> Model -> …`. An app with no `view` type annotation fell
    // to `update` and got `Msg` — `spaModelBlank_ : Msg` failed to type-check.
    #[test]
    fn nth_arrow_segment_picks_the_right_parameter() {
        // view: model is the first param.
        assert_eq!(
            nth_arrow_segment("view : Model -> Html Msg", 0).as_deref(),
            Some("Model")
        );
        // update: model is the SECOND param (the first is Msg).
        assert_eq!(
            nth_arrow_segment("update : Msg -> Model -> ( Model, Cmd Msg )", 1).as_deref(),
            Some("Model")
        );
        // A function-typed first parameter must not mis-segment the arrows.
        assert_eq!(
            nth_arrow_segment("update : Msg -> AppModel -> ( AppModel, Cmd Msg )", 1).as_deref(),
            Some("AppModel")
        );
        assert_eq!(
            nth_arrow_segment("fold : (a -> b -> a) -> a -> List b -> a", 1).as_deref(),
            Some("a")
        );
        // Out-of-range / empty segment yields None.
        assert_eq!(nth_arrow_segment("x : Int", 1), None);
    }

    fn field(name: &str, ty_name: &str, ty: Option<ty::Ty>) -> ModelFieldTy {
        ModelFieldTy {
            name: name.to_string(),
            ty_name: ty_name.to_string(),
            codec: None,
            ty: ty.map(std::sync::Arc::new),
        }
    }

    // Fix 7 — the SSR model embed round-trips the whole model through
    // `Codec.auto`. A `Secret` provably cannot survive it and MUST be flagged at
    // build time, ANYWHERE in a field's type (top level or nested): rt.Secret
    // redacts itself in every JSON path. Types the runtime codec DOES round-trip
    // (Int / String / List / Maybe / Money / Decimal / Dict, per
    // codec_auto_test.go, and Set since v0.33.0, per codec_auto_set_test.go)
    // must NOT be flagged — that would be a false positive on a working app.
    //
    // RED before the fix: the detector matched only a TOP-LEVEL `Secret` tail, so
    // a nested `Secret` (`Maybe Secret`, a record field) slipped through and
    // degraded silently at runtime.
    #[test]
    fn secret_is_flagged_set_and_others_are_not() {
        let flagged = |f: &ModelFieldTy| codec_auto_unencodable(f, None).is_some();
        let reason = |f: &ModelFieldTy| {
            codec_auto_unencodable(f, None)
                .map(|(_, why)| why)
                .unwrap_or_default()
        };

        // Secret — resolved folded name, bare name, and surface fallback.
        assert!(flagged(&field(
            "token",
            "Secret",
            Some(ty::Ty::app("Sky.Core.Secret.Secret", vec![]))
        )));
        assert!(flagged(&field(
            "token",
            "Secret",
            Some(ty::Ty::app("Secret", vec![]))
        )));
        assert!(flagged(&field("token", "Secret", None)));

        // Set — round-trips since v0.33.0 (the declared type names the
        // element, codec_auto_set.go): not flagged, resolved or by surface.
        let set = field(
            "tags",
            "Set String",
            Some(ty::Ty::app("Set", vec![ty::Ty::app("String", vec![])])),
        );
        assert!(!flagged(&set), "a Set round-trips: {}", reason(&set));
        assert!(!flagged(&field("tags", "Set String", None)));

        // Nested Secret — inside Maybe, inside List, inside a record field.
        assert!(flagged(&field(
            "t",
            "Maybe Secret",
            Some(ty::Ty::app("Maybe", vec![ty::Ty::app("Secret", vec![])]))
        )));
        assert!(flagged(&field(
            "t",
            "List Secret",
            Some(ty::Ty::app("List", vec![ty::Ty::app("Secret", vec![])]))
        )));
        assert!(flagged(&field(
            "cfg",
            "{ key : Secret }",
            Some(ty::Ty::Record(
                vec![(base::Name::new("key"), ty::Ty::app("Secret", vec![]))],
                None
            )),
        )));

        // Std.Crypto secret keys and protocol states (v0.27.0) redact
        // themselves like a Secret, so they are flagged the same way —
        // resolved, surface-qualified, and nested.
        for (label, name) in [
            ("Sign.SecretKey", "Std.Crypto.Sign.SecretKey"),
            ("Kx.SecretKey", "Std.Crypto.Kx.SecretKey"),
            ("Noise.Handshake", "Std.Crypto.Noise.Handshake"),
            ("Noise.Transport", "Std.Crypto.Noise.Transport"),
            ("Cpace.Pending", "Std.Crypto.Cpace.Pending"),
        ] {
            let f = field("k", label, Some(ty::Ty::app(name, vec![])));
            assert!(flagged(&f), "{name} must be flagged");
            assert!(reason(&f).contains("secret"), "{}", reason(&f));
            assert!(flagged(&field("k", label, None)), "{label} surface");
            assert!(flagged(&field(
                "k",
                "Maybe x",
                Some(ty::Ty::app("Maybe", vec![ty::Ty::app(name, vec![])]))
            )));
        }
        // A user's own `Transport` / `Pending` / `Handshake` is not a crypto
        // state: not flagged.
        for name in ["Main.Transport", "Pending", "Handshake"] {
            assert!(
                !flagged(&field("k", name, Some(ty::Ty::app(name, vec![])))),
                "{name} is not a Std.Crypto type"
            );
        }
        // Public keys round-trip as base64 and are not secret: not flagged.
        assert!(!flagged(&field(
            "k",
            "Sign.PublicKey",
            Some(ty::Ty::app("Std.Crypto.Sign.PublicKey", vec![]))
        )));

        // Nested Set — inside Maybe: round-trips too.
        assert!(!flagged(&field(
            "m",
            "Maybe (Set Int)",
            Some(ty::Ty::app(
                "Maybe",
                vec![ty::Ty::app("Set", vec![ty::Ty::app("Int", vec![])])]
            ))
        )));

        // Types the runtime codec round-trips must NOT be flagged.
        for (ty_name, t) in [
            ("Int", ty::Ty::app("Int", vec![])),
            ("String", ty::Ty::app("String", vec![])),
            ("Money", ty::Ty::app("Std.Money.Money", vec![])),
            ("Decimal", ty::Ty::app("Std.Decimal.Decimal", vec![])),
            (
                "List Todo",
                ty::Ty::app("List", vec![ty::Ty::app("Todo", vec![])]),
            ),
            (
                "Maybe Int",
                ty::Ty::app("Maybe", vec![ty::Ty::app("Int", vec![])]),
            ),
            (
                "Dict String Int",
                ty::Ty::app(
                    "Dict",
                    vec![ty::Ty::app("String", vec![]), ty::Ty::app("Int", vec![])],
                ),
            ),
        ] {
            let f = field("f", ty_name, Some(t));
            assert!(
                !flagged(&f),
                "{ty_name} round-trips via Codec.auto and must not be flagged"
            );
        }
    }

    // Item 4 — the fast per-commit leg for the failed-RPC routing (the full
    // `sky build --target web:app` flow tests in crates/sky/tests/spa_target_flow.rs
    // are #[ignore]d for the T1 budget). With a `spaRpcError_` binding present,
    // the generated frontend `Applied<Msg> (Err e)` arm routes into `update`;
    // without it, it keeps the model and reports loudly
    // (`( model, Spa.reportRpcFailure e )`).
    //
    // RED before item 4: the Err arm was ALWAYS `( model, Cmd.none )`.
    fn gen_update_for(with_rpc_error: bool) -> String {
        let rpc = if with_rpc_error {
            "\n\nspaRpcError_ =\n    (\\e -> RpcFailed e)\n"
        } else {
            "\n"
        };
        let src = format!(
            "module Main exposing (main)\n\nupdate msg model =\n    case msg of\n        Increment ->\n            ( {{ model | count = model.count + 1 }}, Cmd.none )\n\n        Save ->\n            ( saved model, Cmd.none )\n{rpc}"
        );
        let leaked: &'static str = Box::leak(src.into_boxed_str());
        let file = syntax::parse(leaked, base::FileId(0)).tree();
        let server = vec![(
            "Save".to_string(),
            BranchIo {
                reads_whole_model: false,
                read_fields: vec![],
                msg_args: vec![],
                writes_whole_model: false,
                write_fields: vec![],
                always_written: vec![],
                fresh_response: false,
            },
        )];
        gen_frontend_update(
            &file,
            leaked,
            &server,
            &["Save"],
            "msg",
            "model",
            "update : Msg -> Model -> ( Model, Cmd Msg )",
            with_rpc_error,
            &HashSet::new(),
            &[],
            &HashMap::new(),
            None,
            &ArmRoutes::default(),
        )
        .expect("gen_frontend_update")
    }

    #[test]
    fn rpc_error_arm_routes_into_update() {
        let with = gen_update_for(true);
        assert!(
            with.contains("update (spaRpcError_ e) model"),
            "item 4: with withRpcError the Err arm must route into update:\n{with}"
        );
        assert!(
            !with.contains("AppliedSave (Err _) ->") && with.contains("AppliedSave (Err e) ->"),
            "item 4: with the handler the swallow floor must be gone:\n{with}"
        );

        let without = gen_update_for(false);
        assert!(
            without.contains("AppliedSave (Err e) ->")
                && without.contains("( model, SpaLib_.reportRpcFailure e )"),
            "item 4: without withRpcError the Err arm keeps the model and reports loudly:\n{without}"
        );
        // v0.27.0: the loud report lives only in the no-handler arm. With the
        // handler the failure is the app's, and nothing reports it as unhandled.
        assert!(
            !with.contains("reportRpcFailure"),
            "with withRpcError the Err arm must not report the failure as unhandled:\n{with}"
        );
        assert!(
            !without.contains("spaRpcError_"),
            "item 4: no handler means no spaRpcError_ reference:\n{without}"
        );
    }

    // The console gate and the `/_sky/sub` authorisation both rebuild the
    // visitor's model from the request alone. Every session field must come
    // from the VERIFIED cookie helper, seeded from `init`'s value, never from
    // anything the request body or query string carries.
    #[test]
    fn verified_model_takes_session_fields_from_the_cookie() {
        let proj = vec![SessionProjField {
            name: "session".into(),
            codec: "c".into(),
            surface: "Maybe Session".into(),
        }];
        let plain = verified_model_decl("spaSubModel_", "Doc.", false, &proj);
        assert_eq!(
            plain,
            "-- Doc.\nspaSubModel_ req_ =\n    let\n        ( base, _ ) =\n            init ()\n    in\n    { base | session = verifiedSession_ req_ base.session }\n\n\n"
        );
        let seeded = verified_model_decl("spaSubModel_", "Doc.", true, &proj);
        assert!(
            seeded.contains("( seeded, _ ) =\n            spaOnRequest_ req_ base\n")
                && seeded.contains("{ seeded | session = verifiedSession_ req_ base.session }"),
            "withRequest seeds the model, the cookie still wins:\n{seeded}"
        );
        let anon = verified_model_decl("spaSubModel_", "Doc.", false, &[]);
        assert!(
            anon.ends_with("    in\n    base\n\n\n"),
            "no session projection: init's model:\n{anon}"
        );
    }
}

#[cfg(test)]
mod type_identity_tests {
    use super::*;

    fn app(n: &str) -> ty::Ty {
        ty::Ty::App(base::Name::new(n), Vec::new())
    }

    fn shapes() -> ProjectShapes {
        let mut records = HashMap::new();
        records.insert(
            "Main.Pending".to_string(),
            vec![("id".to_string(), FieldKind::Int)],
        );
        records.insert(
            "Geo.Shape.Point".to_string(),
            vec![
                ("x".to_string(), FieldKind::Int),
                ("y".to_string(), FieldKind::Int),
            ],
        );
        let mut unions = HashMap::new();
        unions.insert(
            "Geo.Shape.Kind".to_string(),
            vec![("Round".to_string(), true)],
        );
        let mut by_bare: HashMap<String, Vec<String>> = HashMap::new();
        by_bare.insert("Pending".into(), vec!["Main.Pending".into()]);
        by_bare.insert("Point".into(), vec!["Geo.Shape.Point".into()]);
        by_bare.insert("Kind".into(), vec!["Geo.Shape.Kind".into()]);
        ProjectShapes {
            records,
            record_by_fields: HashMap::new(),
            record_field_tys: HashMap::new(),
            ctor_arg_records: HashMap::new(),
            unions,
            union_payloads: HashMap::new(),
            by_bare,
            external_modules: HashSet::from(["Geo.Shape".to_string()]),
            project_modules: HashSet::from(["Main".to_string()]),
            generic_records: HashMap::new(),
            entry_module: "Main".to_string(),
        }
    }

    /// A qualified name names exactly one declaration: the stdlib's
    /// `Std.Crypto.Cpace.Pending` is not the app's `Main.Pending`.
    #[test]
    fn a_qualified_name_never_resolves_to_a_same_named_type_of_another_module() {
        let s = shapes();
        assert_eq!(
            s.record_key("Main.Pending").as_deref(),
            Some("Main.Pending")
        );
        assert_eq!(s.record_key("Std.Crypto.Cpace.Pending"), None);
        assert_eq!(s.union_key("Std.Crypto.Cpace.Pending"), None);
        // A bare name (module unknown) resolves only when one declaration has it.
        assert_eq!(s.record_key("Pending").as_deref(), Some("Main.Pending"));
    }

    /// A dependency type is named through the generated import alias, and its
    /// codec identifiers are module-mangled; a project type keeps its bare name.
    #[test]
    fn a_dependency_type_is_named_by_its_module() {
        let s = shapes();
        assert_eq!(s.type_ref("Geo.Shape.Point"), "SpaTy_Geo_Shape_.Point");
        assert_eq!(s.ident("Geo.Shape.Point"), "Geo_Shape_Point");
        assert_eq!(
            s.ctor_ref("Geo.Shape.Kind", "Round"),
            "SpaTy_Geo_Shape_.Round"
        );
        assert_eq!(s.type_ref("Main.Pending"), "Pending");
        assert_eq!(s.ident("Main.Pending"), "Pending");
    }

    /// A type of a project module other than the entry is named through its
    /// module too (D3, v0.30.0): `Shared` imports that module qualified, so
    /// `P1.Matched` and `P2.Matched` never meet. Two declarations with one
    /// bare name get module-mangled codec names.
    #[test]
    fn a_non_entry_project_type_is_named_by_its_module() {
        let mut s = shapes();
        s.project_modules.insert("P1".into());
        s.project_modules.insert("P2".into());
        s.unions
            .insert("P1.Status".into(), vec![("Matched".into(), true)]);
        s.unions
            .insert("P2.Verdict".into(), vec![("Matched".into(), true)]);
        s.records.insert("P1.Refusal".into(), Vec::new());
        s.records.insert("P2.Refusal".into(), Vec::new());
        s.by_bare.insert(
            "Refusal".into(),
            vec!["P1.Refusal".into(), "P2.Refusal".into()],
        );
        s.by_bare.insert("Status".into(), vec!["P1.Status".into()]);
        assert_eq!(s.type_ref("P1.Refusal"), "SpaTy_P1_.Refusal");
        assert_eq!(s.ctor_ref("P1.Status", "Matched"), "SpaTy_P1_.Matched");
        assert_eq!(s.ctor_ref("P2.Verdict", "Matched"), "SpaTy_P2_.Matched");
        assert_eq!(s.ident("P1.Refusal"), "P1_Refusal");
        assert_eq!(s.ident("P2.Refusal"), "P2_Refusal");
        assert_eq!(s.ident("P1.Status"), "Status");
        assert_eq!(s.display("P1.Refusal"), "Refusal");
    }

    /// The `SpaTy_` helpers: a copied module's qualifier is removed, every
    /// other alias is found (and only as a qualifier), and an import lands
    /// after a multi-line `exposing` list.
    #[test]
    fn spaty_qualifiers_are_found_stripped_and_imported() {
        let text = "x : SpaTy_P1_.Card\ny = SpaTy_Geo_Shape_.origin\nz = MySpaTy_X_.a\n";
        let found: Vec<String> = spaty_aliases_in(text).into_iter().collect();
        assert_eq!(found, vec!["SpaTy_Geo_Shape_", "SpaTy_P1_"]);
        let stripped = strip_owned_qualifiers(text, &["SpaTy_P1_".to_string()]);
        assert!(stripped.contains("x : Card") && stripped.contains("SpaTy_Geo_Shape_.origin"));
        let src =
            "module M exposing (..)\n\nimport A exposing\n    ( b\n    , c\n    )\n\n\nv = 1\n";
        let out = add_import_lines(src, &["import P1 as SpaTy_P1_".to_string()]);
        assert!(
            out.contains("    )\nimport P1 as SpaTy_P1_\n"),
            "the import lands after the whole exposing list:\n{out}"
        );
        assert_eq!(
            add_import_lines(&out, &["import P1 as SpaTy_P1_".to_string()]),
            out
        );
    }

    /// A user `Codec` binding matches a wire type by nominal identity, so the
    /// app's `pendingCodec : Codec Pending` is never used for the stdlib's key.
    #[test]
    fn a_codec_binding_matches_by_module() {
        assert!(!ty_matches(
            &app("Main.Pending"),
            &app("Std.Crypto.Cpace.Pending")
        ));
        assert!(ty_matches(&app("Main.Pending"), &app("Main.Pending")));
        // A bare name is "module unknown" and still matches (`ty::nominal`).
        assert!(ty_matches(&app("Pending"), &app("Main.Pending")));
    }

    /// The first-paint check applies the checker's shared `Encodable` rule
    /// (`ty::encodable::check`) when it has the type world: a function-typed
    /// model field cannot be embedded either, and the message carries the
    /// migration link. RED before: the split's own scan knew only `Secret`,
    /// the crypto keys and `Set`.
    #[test]
    fn the_first_paint_check_uses_the_shared_encodable_rule() {
        let db = hir::SourceDb::new();
        let int = || ty::Ty::app("Int", vec![]);
        let f = ModelFieldTy {
            name: "onSave".into(),
            ty_name: "Int -> Int".into(),
            codec: None,
            ty: Some(std::sync::Arc::new(ty::Ty::Fun(
                Box::new(int()),
                Box::new(int()),
            ))),
        };
        let (_, why) = codec_auto_unencodable(&f, Some(&db)).expect("a function is unencodable");
        assert!(why.contains("encodable-bound"), "{why}");
        let ok = ModelFieldTy {
            name: "n".into(),
            ty_name: "Int".into(),
            codec: None,
            ty: Some(std::sync::Arc::new(int())),
        };
        assert!(codec_auto_unencodable(&ok, Some(&db)).is_none());
    }

    /// The first-paint check reads a resolved type by its module: the app's
    /// own `SecretKey` / `Secret` is not the stdlib's, the stdlib's still is.
    #[test]
    fn the_first_paint_secret_check_reads_the_module() {
        let field = |t: &str| ModelFieldTy {
            name: "k".into(),
            ty_name: tail_seg(t).into(),
            codec: None,
            ty: Some(std::sync::Arc::new(app(t))),
        };
        for own in ["Main.SecretKey", "Main.Secret", "Main.Pending"] {
            assert!(codec_auto_unencodable(&field(own), None).is_none(), "{own}");
        }
        for key in [
            "Std.Crypto.Kx.SecretKey",
            "Std.Crypto.Cpace.Pending",
            "Sky.Core.Secret.Secret",
        ] {
            assert!(codec_auto_unencodable(&field(key), None).is_some(), "{key}");
        }
    }

    /// The type-copy seed never takes a stdlib or dependency type for a
    /// project type of the same bare name.
    #[test]
    fn the_copy_seed_collects_project_types_only() {
        let s = shapes();
        let mut out = BTreeSet::new();
        collect_ty_names(
            &ty::Ty::App(
                base::Name::new("List"),
                vec![
                    app("Std.Crypto.Cpace.Pending"),
                    app("Geo.Shape.Point"),
                    app("Main.Pending"),
                ],
            ),
            &s,
            &mut out,
        );
        assert_eq!(
            out,
            BTreeSet::from(["List".to_string(), "Pending".to_string()])
        );
        let mut only_key = BTreeSet::new();
        collect_ty_names(&app("Std.Crypto.Cpace.Pending"), &s, &mut only_key);
        assert!(only_key.is_empty(), "{only_key:?}");
    }
}

#[cfg(test)]
mod live_store_section_tests {
    use super::emit_live_store_section;

    fn project(toml: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "sky-spa-live-store-{}-{}",
            std::process::id(),
            toml.len()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("sky.toml"), toml).unwrap();
        dir
    }

    /// The split backend records sign-outs in the app's session store, so it
    /// must carry `[live] store` / `storePath` (and nothing else from `[live]`).
    #[test]
    fn backend_manifest_carries_only_the_live_store_keys() {
        let dir = project(
            "name = \"x\"\n\n[live]\nport = 8000\nstore = \"postgres\"   # shared\nstorePath = \"postgres://db/app\"\nstatic = \"public\"\n\n[source]\nroot = \"src\"\nstore = \"not-live\"\n",
        );
        let got = emit_live_store_section(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            got,
            "\n[live]\nstore = \"postgres\"   # shared\nstorePath = \"postgres://db/app\"\n"
        );
    }

    /// Regression (v0.27.9, a database-backed app under `--target
    /// web:app`): the backend lost `[database]`, so every database read
    /// answered "no path given". It now carries the runtime tables verbatim.
    #[test]
    fn backend_manifest_carries_the_runtime_tables() {
        let dir = project(
            "name = \"z\"\n\n[source]\nroot = \"src\"\n\n# the app's store\n[database]\ndriver = \"sqlite\"\npath = \"desk.db\"\n\n[log]\nlevel = \"debug\"\n\n[live]\nport = 8000\n\n[env]\nprefix = \"DESK\"\n",
        );
        let got = super::emit_backend_runtime_sections(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            got,
            "\n[database]\ndriver = \"sqlite\"\npath = \"desk.db\"\n\n[log]\nlevel = \"debug\"\n\n[env]\nprefix = \"DESK\"\n"
        );
    }

    #[test]
    fn no_live_store_emits_nothing() {
        let dir = project("name = \"y\"\n\n[live]\nport = 8000\n");
        let got = emit_live_store_section(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(got, "");
    }
}

#[cfg(test)]
mod plan_tests {
    use super::*;
    use std::cell::RefCell;

    fn report() -> SpaSplitReport {
        SpaSplitReport {
            out_dir: String::new(),
            files: Vec::new(),
            server_branches: Vec::new(),
            client_branches: Vec::new(),
            excluded: Vec::new(),
            notes: Vec::new(),
            warnings: Vec::new(),
            server_needs: Vec::new(),
        }
    }

    fn set(xs: &[&str]) -> BTreeSet<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }

    /// The frontend build is the oracle: a planned constructor whose client
    /// copy does not compile holds (with the reason), the others stay async.
    #[test]
    fn the_oracle_holds_only_the_constructor_whose_copy_does_not_compile() {
        let used_now: RefCell<BTreeSet<String>> = RefCell::new(BTreeSet::new());
        let policies: RefCell<Vec<(bool, BTreeSet<String>)>> = RefCell::new(Vec::new());
        let cands = set(&["Good", "Bad"]);
        let out = generate_checked(
            Path::new("/nonexistent"),
            |p| {
                policies
                    .borrow_mut()
                    .push((p.all_off, p.off.iter().cloned().collect()));
                let used: BTreeSet<String> =
                    cands.iter().filter(|c| p.allows(c)).cloned().collect();
                *used_now.borrow_mut() = used.clone();
                Ok((report(), used, cands.clone()))
            },
            |_| {
                if used_now.borrow().contains("Bad") {
                    vec!["Type mismatch in badSpaClient_".to_string()]
                } else {
                    Vec::new()
                }
            },
        );
        assert!(out.is_ok());
        let last = policies.borrow().last().cloned().unwrap();
        assert_eq!(last, (false, set(&["Bad"])), "{:?}", policies.borrow());
    }

    /// A frontend that fails with every plan off too is not the plans'
    /// failure: the plans stay (the build reports the error as before).
    #[test]
    fn the_oracle_keeps_the_plans_when_the_failure_is_not_theirs() {
        let policies: RefCell<Vec<bool>> = RefCell::new(Vec::new());
        let out = generate_checked(
            Path::new("/nonexistent"),
            |p| {
                policies.borrow_mut().push(p.all_off || !p.off.is_empty());
                let used = if p.all_off {
                    BTreeSet::new()
                } else {
                    set(&["A"])
                };
                Ok((report(), used, set(&["A"])))
            },
            |_| vec!["Undefined name: appDef".to_string()],
        );
        assert!(out.is_ok());
        assert_eq!(policies.borrow().last(), Some(&false));
    }

    /// A generation error that persists with every plan off is returned.
    #[test]
    fn the_oracle_returns_an_error_that_is_not_the_plans() {
        let out = generate_checked(
            Path::new("/nonexistent"),
            |_| Err("cannot auto-split: no case".to_string()),
            |_| Vec::new(),
        );
        assert_eq!(out.err().as_deref(), Some("cannot auto-split: no case"));
    }

    #[test]
    fn helper_annotations_take_the_helpers_own_command_type() {
        assert_eq!(
            arrow_segments("(a -> b) -> Model -> ( Model, Cmd msg )"),
            vec!["(a -> b)", "Model", "( Model, Cmd msg )"]
        );
        assert_eq!(
            tuple_cmd_type("( Model, Cmd Msg )").as_deref(),
            Some("Cmd Msg")
        );
        assert_eq!(tuple_cmd_type("Step"), None);
        assert_eq!(tuple_cmd_type("( Model, Int )"), None);
    }

    #[test]
    fn a_client_arm_left_of_column_8_moves_right_as_a_block() {
        let src = "update msg model =\n  case msg of\n    A ->\n      ( model, Cmd.none )\n";
        let parse = syntax::parse(src, base::FileId(0));
        let arm = parse
            .syntax()
            .descendants()
            .find(|n| n.kind() == SyntaxKind::MatchArm)
            .expect("an arm");
        assert_eq!(
            arm_at_column_8(&arm, src),
            "A ->\n          ( model, Cmd.none )"
        );
    }

    /// A plan whose recorded text no longer matches the source holds the arm
    /// (fail closed), with a build note naming it.
    /// v0.33.0 P2: the analyses outside the build (`sky doc --diagram`, the
    /// differential fuzzer) read [`analyze_project`], which promotes the same
    /// client arms the split runs on the server. In `spa-sibling-rpcerror`,
    /// `Saved` writes the literal `"saved"` into `note`, which the server arm
    /// `Save` reads (the view sends `Save`; an unsent reader promotes
    /// nothing): it is a server arm in the report they draw from.
    #[test]
    fn the_analyses_outside_the_build_see_a_promoted_arm() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let fx = repo.join("rust/crates/sky/tests/fixtures/spa-sibling-rpcerror");
        let report = analyze_project(&repo, &fx, None).expect("analyse");
        assert_eq!(
            report.promoted.get("Saved").map(String::as_str),
            Some("note"),
            "{:?}",
            report.promoted
        );
        assert!(
            report
                .branches
                .iter()
                .any(|b| b.server && ctor_tail(ctor_name(&b.msg)) == "Saved"),
            "`Saved` runs on the server"
        );
        // A client write to the signed session (`SignOutHere` clears
        // `session`) promotes nothing: the backend takes the session from the
        // cookie. The early promotion reads the same session as the gate.
        let fx = repo.join("rust/crates/sky/tests/fixtures/spa-session-revocation");
        let report = analyze_project(&repo, &fx, None).expect("analyse");
        assert!(report.promoted.is_empty(), "{:?}", report.promoted);
    }

    #[test]
    fn a_stale_plan_span_holds_the_arm_with_a_note() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let fx = repo.join("rust/crates/sky/tests/fixtures/spa-async-leaves");
        let (db, entry, check_ids) =
            crate::build::load_source_db(&repo, &fx, None).expect("load fixture");
        let (mut report, _) =
            analyze_for_split(&db, entry, &check_ids, "fx".into(), None, &BTreeMap::new())
                .expect("analyse");
        for b in report.branches.iter_mut() {
            if ctor_name(&b.msg) == "IfWrap" {
                if let Ok(plan) = &mut b.client_model {
                    plan.splices[0].text = "Cmd.perform somethingElse Got".into();
                }
            }
        }
        let internal: HashSet<String> = report.server_internal.iter().cloned().collect();
        let routes = spa_partition::server_routes(&report.branches, &internal).unwrap();
        let mut ar = ArmRoutes::from_report(&report.branches, &routes, &report.chaining_branches);
        let parse = db.module_parse(entry);
        let src = parse.syntax().text().to_string();
        let file = parse.tree();
        let copy_modules: HashSet<String> =
            ["Main", "Remote"].iter().map(|s| s.to_string()).collect();
        let notes = ar.finalize_plans(
            &report.branches,
            &routes,
            &report.chaining_branches,
            &PlanInputs {
                db: &db,
                upd_file: &file,
                upd_src: &src,
                upd_module: "Main",
                copy_modules: &copy_modules,
                identity: &[],
                guard_reads_identity: false,
                policy: &PlanPolicy::default(),
            },
        );
        assert!(!ar.async_heads.contains("IfWrap"));
        assert!(ar.async_heads.contains("CaseWrap"));
        assert!(
            notes.iter().any(|n| n.contains("`IfWrap` holds later Msgs") && n.contains("no longer matches")),
            "{notes:#?}"
        );
    }
}

#[cfg(test)]
mod open_wire_type_tests {
    use super::{codec_arg_surface, decl_text_by, open_type_word, DeclKind};

    /// A doc comment above a codec annotation is not part of the annotation.
    /// The reader used to slice the declaration with its comments and split at
    /// the first `:`, which was inside the comment, so the codec's surface was
    /// lost and the split wrote `List any` for `List Preset`.
    #[test]
    fn a_codec_annotation_under_a_comment_with_a_colon_keeps_its_type() {
        let src = "module Data exposing (presetCodec)\n\n\n\
                   -- | The wire codec for a preset: code and weight.\n\
                   presetCodec : Codec Preset\n\
                   presetCodec =\n    Codec.object Preset\n\n\n\
                   {- a block: comment -}\n\
                   listCodec : Codec.Codec (List Preset)\n\
                   listCodec =\n    Codec.list presetCodec\n\n\n\
                   forCodec : CodecFor Preset\n\
                   forCodec =\n    presetCodec\n";
        let parse = syntax::parse(src, base::FileId(0));
        let file = parse.tree();
        let surface = |name: &str| {
            decl_text_by(&file, src, name, DeclKind::TypeAnno).and_then(|a| codec_arg_surface(&a))
        };
        assert_eq!(surface("presetCodec").as_deref(), Some("Preset"));
        assert_eq!(surface("listCodec").as_deref(), Some("List Preset"));
        assert_eq!(surface("forCodec"), None, "`CodecFor` is not `Codec`");
    }

    /// The guard in `build_wire`: a generated wire type may not hold `any` or a
    /// type variable; a record field label is not a type variable.
    #[test]
    fn a_generated_wire_type_with_any_or_a_type_variable_is_open() {
        for closed in [
            "List Product",
            "Paged Item",
            "Maybe (Paged (List Item))",
            "{ status : Int, body : String, headers : Dict String String }",
            "( Int, String )",
            "SpaTy_Geo_Shape_.Point",
            "Result Error ()",
        ] {
            assert_eq!(open_type_word(closed), None, "`{closed}` is closed");
        }
        for (open, word) in [
            ("List any", "any"),
            ("Maybe a", "a"),
            ("{ items : List a, page : Int }", "a"),
            ("Dict String (List msg)", "msg"),
        ] {
            assert_eq!(
                open_type_word(open).as_deref(),
                Some(word),
                "`{open}` leaves `{word}` open"
            );
        }
    }
}

#[cfg(test)]
mod follow_codec_parse_tests {
    use super::*;

    /// A follow-up context over `n` wire constructors (arities 0, 1 and 2 in
    /// turn) and `outside` constructors without a wire codec, in a union of
    /// `extra` more constructors than those.
    fn ctx(n: usize, outside: usize, extra: usize) -> FollowCtx {
        FollowCtx {
            branches: HashMap::from([("Send".to_string(), false)]),
            ctors: (0..n).map(|i| (format!("Pick{i}"), i % 3)).collect(),
            outside_wire: (0..outside).map(|i| (format!("Raw{i}"), 1)).collect(),
            all_ctors: n + outside + extra,
            msg_ty: "Msg".to_string(),
            msg_module: ModuleId(0),
            msg_module_name: "Main".to_string(),
            native_alias: HashMap::new(),
            legacy_writes: HashMap::new(),
        }
    }

    /// The generated follow-up codec parses for EVERY fallback shape, at every
    /// size. When a server branch's command cannot be read, every `Msg`
    /// constructor joins the wire, so the decoder must parse for a `Msg` of any
    /// size. Before the fix it was an `else if` chain, one level of nesting per
    /// constructor, and a `Msg` of a few hundred constructors passed the
    /// parser's nesting limit: the frontend failed with hundreds of parse errors
    /// in `spaDecodeFollow_`. Each half is checked with the q-qualified form too
    /// (the codec emitted into a module that does not declare `Msg`).
    #[test]
    fn the_follow_up_codec_parses_for_every_fallback_shape() {
        for n in [0usize, 1, 2, 3, 50, 300, 1000] {
            for outside in [0usize, 1, 5] {
                for extra in [0usize, 1] {
                    let fc = ctx(n, outside, extra);
                    for q in ["", "SpaMsgMod_."] {
                        let src = format!(
                            "module Gen exposing (..)\n\n\n{}\n\n{}",
                            render_follow_frontend(&fc, q),
                            render_follow_backend(&fc, q)
                        );
                        let rel = format!("n{n}-o{outside}-e{extra}{q}.sky");
                        if let Err(e) = generated_source_parses(&rel, &src) {
                            panic!("{e}");
                        }
                    }
                }
            }
        }
    }

    /// The check itself: generated source that does not parse stops the split
    /// with one message naming the file, instead of a downstream build failing
    /// on hundreds of parse errors in code the author never wrote.
    #[test]
    fn generated_source_that_does_not_parse_is_refused_by_name() {
        let deep = format!(
            "module Gen exposing (..)\n\n\nx =\n    {}1{}\n",
            "(".repeat(400),
            ")".repeat(400)
        );
        let e = generated_source_parses("frontend/src/Main.sky", &deep)
            .expect_err("a too-deep expression does not parse");
        assert!(
            e.contains("`frontend/src/Main.sky`") && e.contains("defect in the split generator"),
            "{e}"
        );
        assert!(
            generated_source_parses("ok.sky", "module Ok exposing (x)\n\n\nx =\n    1\n").is_ok()
        );
    }
}

#[cfg(test)]
mod hold_free_line_tests {
    use super::*;

    /// #350 C7 and C8: the frontend entry carries the first entry until it
    /// is written, then every entry: holds with the same inputs share one
    /// (the bitset is read across its 64-bit words).
    #[test]
    fn the_whole_hold_free_table_goes_in_as_the_file_is_written() {
        let heads: Vec<String> = (0..70).map(|i| format!("M{i}")).collect();
        let heads: Vec<&str> = heads.iter().map(|h| h.as_str()).collect();
        let table = spa_partition::HoldFreeTable::from_rows(
            &heads,
            &[(3, &[1, 64, 69]), (65, &[2]), (66, &[1, 64, 69])],
        );
        assert_eq!(
            hold_free_line(&table, false),
            "            |> SpaLib_.withHoldFree [ \"M3 M66 | M1 M64 M69\" ]\n"
        );
        let full =
            "            |> SpaLib_.withHoldFree [ \"M3 M66 | M1 M64 M69\", \"M65 | M2\" ]\n";
        assert_eq!(hold_free_line(&table, true), full);
        let src = format!(
            "main =\n    app\n{}\n\nx =\n    1\n",
            hold_free_line(&table, false)
        );
        assert_eq!(
            expand_hold_free(&src, &table),
            Ok(Some(format!("main =\n    app\n{full}\n\nx =\n    1\n")))
        );
        assert_eq!(expand_hold_free("main =\n    app\n", &table), Ok(None));
        let twice = format!("{0}{0}", hold_free_line(&table, false));
        assert_eq!(expand_hold_free(&twice, &table), Err(()));
        let pairs: std::collections::BTreeSet<(String, String)> = table
            .pairs()
            .map(|(h, c)| (h.to_string(), c.to_string()))
            .collect();
        assert_eq!(spa_partition::hold_free_allowed(&table.entries()), pairs);
    }

    /// The client's reading of a `Spa.withHoldFree` list
    /// (`spa_partition::hold_free_allowed`, the rules of
    /// `spaSched.setHoldFree`; `TestSetHoldFreeEntries` in
    /// runtime-go/rt/spa_typing_test.go checks the same cases in Go).
    #[test]
    fn the_client_reads_grouped_and_pair_entries() {
        let read = |entries: &[&str]| -> Vec<(String, String)> {
            let e: Vec<String> = entries.iter().map(|s| s.to_string()).collect();
            spa_partition::hold_free_allowed(&e).into_iter().collect()
        };
        let p = |h: &str, c: &str| (h.to_string(), c.to_string());
        assert_eq!(
            read(&["A B | X Y"]),
            vec![p("A", "X"), p("A", "Y"), p("B", "X"), p("B", "Y")]
        );
        assert_eq!(read(&["A X", "B | Y"]), vec![p("A", "X"), p("B", "Y")]);
        assert_eq!(
            read(&["", "A", "A X Y", "| X", "A |", "A | X | Y", " | "]),
            Vec::<(String, String)>::new()
        );
        assert_eq!(read(&["A|X"]), vec![p("A", "X")]);
    }
}

#[cfg(test)]
mod import_gate_tests {
    use super::*;

    fn exposed() -> ExposedNames {
        let mut ex = ExposedNames::default();
        ex.ctors.insert(
            ("Std.Db".to_string(), "SqlValue".to_string()),
            vec!["SqlString".to_string(), "SqlInt".to_string()],
        );
        ex.all.insert(
            "Std.Db".to_string(),
            vec![
                "SqlValue".to_string(),
                "SqlString".to_string(),
                "SqlInt".to_string(),
                "open".to_string(),
            ],
        );
        ex
    }

    fn gated(src: &str) -> String {
        drop_dangling_sibling_imports(src, &HashSet::new(), Some(&exposed()))
    }

    /// An import whose only use is a constructor that `T(..)` brings in stays.
    /// The gate used to read only the spelled names (`Db`, `SqlValue`) and drop
    /// it, leaving `Undefined name: SqlString` in the client copy.
    #[test]
    fn a_constructor_exposed_by_t_dot_dot_keeps_the_import() {
        let src = "module M exposing (k)\n\nimport Std.Db as Db exposing (SqlValue(..))\n\n\nk =\n    SqlString \"x\"\n";
        assert_eq!(gated(src), src);
    }

    /// The same through `exposing (..)`: every export counts as used.
    #[test]
    fn a_name_exposed_by_dot_dot_keeps_the_import() {
        let src = "module M exposing (k)\n\nimport Std.Db exposing (..)\n\n\nk =\n    SqlInt 1\n";
        assert_eq!(gated(src), src);
    }

    /// An unused server-only import still goes, whole, even across lines.
    #[test]
    fn an_unused_multi_line_import_goes_whole() {
        let src = "module M exposing (k)\n\nimport Std.Db as Db\n    exposing\n        ( SqlValue(..)\n        )\nimport Sky.Core.Prelude exposing (..)\n\n\nk =\n    1\n";
        let out = gated(src);
        assert!(
            !out.contains("Std.Db") && !out.contains("SqlValue"),
            "{out}"
        );
        assert!(
            out.contains("import Sky.Core.Prelude exposing (..)\n"),
            "{out}"
        );
        assert!(
            syntax::parse(&out, base::FileId(0)).errors().is_empty(),
            "{out}"
        );
    }

    /// Two adjacent unused imports both go. The newline skipped after the
    /// first is the first byte of the second import's node; slicing from it
    /// panicked (`byte range starts at N but ends at N-1`).
    #[test]
    fn two_adjacent_unused_imports_both_go() {
        let src = "module M exposing (k)\n\nimport Std.Db as Db\nimport Std.Db.Something as File\nimport Sky.Core.Prelude exposing (..)\n\n\nk =\n    1\n";
        let out = drop_dangling_sibling_imports(
            src,
            &HashSet::from(["Std.Db.Something".to_string()]),
            Some(&exposed()),
        );
        assert!(!out.contains("Std.Db"), "{out}");
        assert!(
            out.contains("import Sky.Core.Prelude exposing (..)\n"),
            "{out}"
        );
        assert!(
            syntax::parse(&out, base::FileId(0)).errors().is_empty(),
            "{out}"
        );
    }

    /// Dropping an import between two kept ones keeps them on their own
    /// lines. The dropped node owned the newline before it; removing the node
    /// and the newline after it joined its neighbours into one line
    /// (`import A as Aimport C as C`), which does not parse.
    #[test]
    fn a_dropped_import_between_two_kept_ones_keeps_their_lines() {
        let src = "module M exposing (k)\n\nimport Sky.Core.Result as Result\nimport Std.Db as Db\nimport Sky.Core.String as String\n\n\nk =\n    String.length (Result.withDefault \"\" (Ok \"x\"))\n";
        let out = gated(src);
        assert!(
            out.contains("import Sky.Core.Result as Result\nimport Sky.Core.String as String\n"),
            "{out}"
        );
        assert!(
            syntax::parse(&out, base::FileId(0)).errors().is_empty(),
            "{out}"
        );
    }

    /// A step that more client code follows (`None`) keeps every server-only
    /// import: the gate decides on the finished file.
    #[test]
    fn an_intermediate_step_keeps_server_only_imports() {
        let src = "module M exposing (k)\n\nimport Std.Db as Db exposing (SqlValue(..))\n\n\nk =\n    1\n";
        assert_eq!(
            drop_dangling_sibling_imports(src, &HashSet::new(), None),
            src
        );
        assert!(!gated(src).contains("Std.Db"));
    }
}

#[cfg(test)]
mod returned_scroll_tests {
    use super::*;
    #[test]
    fn url_residual_does_not_capture_scrolls_or_id_text() {
        let names = NavNames {
            qualifier: Some("N".into()),
            bare: vec!["pushUrl".into(), "clearFragment".into()],
        };
        for source in [
            "N.scrollToTop",
            "N.scrollIntoView \"N.pushUrl\"",
            "N.scrollIntoView \"pushUrl\"",
            "N.scrollIntoView \"id\" -- N.replaceUrl\n",
        ] {
            assert!(
                !names.names_nav(source),
                "scroll/id text became send-time URL effect: {source}"
            );
        }
        for source in [
            "N.pushUrl \"/x\"",
            "N.replaceUrl \"#\"",
            "pushUrl \"/x\"",
            "clearFragment",
        ] {
            assert!(names.names_nav(source));
        }
        assert!(!names.names_nav("N.pushUrlSuffix \"/x\""));
    }
    #[test]
    fn returned_response_retains_order_whole_empty_and_boxed_shapes() {
        for whole in [false, true] {
            let io = BranchIo {
                writes_whole_model: whole,
                ..Default::default()
            };
            assert_eq!(
                returned_scroll_response(&io, &[], "m2"),
                "{ spaScroll_ = scrolls_ }"
            );
            assert_eq!(
                returned_scroll_response(&io, &["b".into(), "a".into()], "m2"),
                "{ b = m2.b, a = m2.a, spaScroll_ = scrolls_ }"
            );
            assert_eq!(
                returned_scroll_response(&io, &[spa_partition::BOXED_MODEL_FIELD.into()], "m2"),
                format!(
                    "{{ {} = m2, spaScroll_ = scrolls_ }}",
                    spa_partition::BOXED_MODEL_FIELD
                )
            );
        }
        assert_eq!(
            returned_scroll_model_apply("model", &[]),
            "( model, SpaCmd_.none )"
        );
        assert_eq!(
            returned_scroll_model_apply("model", &["b".into(), "a".into()]),
            "( { model | b = resp.b, a = resp.a }, SpaCmd_.none )"
        );
        assert_eq!(
            returned_scroll_model_apply("model", &[spa_partition::BOXED_MODEL_FIELD.into()]),
            format!(
                "( resp.{}, SpaCmd_.none )",
                spa_partition::BOXED_MODEL_FIELD
            )
        );
    }
    #[test]
    fn init_only_inner_protocol_and_boot_data_change_existing_wire_hash() {
        let routes = vec![(INIT_RPC.into(), BranchIo::default())];
        let before = "module Shared exposing (..)\n";
        let mut after = before.to_string();
        after.push_str(RETURNED_SCROLL_PROTOCOL_MARKER);
        assert_ne!(
            wire_schema_hash(before, &routes),
            wire_schema_hash(&after, &routes)
        );
        assert_eq!(
            wire_schema_hash(before, &routes),
            wire_schema_hash(before, &routes)
        );
    }
    #[test]
    fn scroll_routes_guard_legacy_before_handler_without_changing_old_apps() {
        assert_eq!(returned_scroll_route("handler", false), "handler");
        assert_eq!(
            returned_scroll_route("handler", true),
            "(spaScrollWireGuard_ handler)"
        );
    }
    #[test]
    fn wrapping_apply_preserves_nested_sky_layout() {
        let original="            case resp.result of\n                [ result ] ->\n                    update (Got result) model\n\n                _ ->\n                    ( model, Cmd.none )";
        let indented = indent_scroll_apply(original, 20);
        assert!(indented.starts_with("                    case resp.result of\n                        [ result ] ->\n                            update"));
        let source=format!("module Main exposing (..)\nupdate msg model =\n    case msg of\n        Applied (Ok resp) ->\n            let\n                ( m, c ) =\n{indented}\n            in\n                ( m, Cmd.batch [ Spa.returnedScrolls resp.spaScroll_, c ] )\n");
        let parsed = syntax::parse(&source, base::FileId(0));
        assert!(
            parsed.errors().is_empty(),
            "generated apply layout: {:?}",
            parsed.errors()
        );
    }
}

#[cfg(test)]
mod let_binder_tests {
    use super::*;

    /// The names an arm's `let` binds come from the syntax, not from a text
    /// split at `=` (docs/design/let-bind-lines.md §6): a bind line
    /// `p <- e` binds `p` (it has no `=`), a continuation line `a == b` binds
    /// nothing, an annotation's type variables are not values, and a
    /// destructure binds every name in its pattern.
    #[test]
    fn let_binders_are_read_from_the_syntax() {
        let src = "module Main exposing (main)\n\nmain =\n    let\n        step : a -> a\n        step x =\n            x\n        ( first, { second } ) = pair\n        row <- Db.connect ()\n        same =\n            limit\n                == other\n    in\n    row\n";
        let parse = syntax::parse(src, base::FileId(0));
        assert!(parse.errors().is_empty(), "{:?}", parse.errors());
        let le = parse
            .syntax()
            .descendants()
            .find(|n| n.kind() == SyntaxKind::LetExpr)
            .unwrap();
        let mut names = HashSet::new();
        crate::cst_names::let_binder_names(&le, true, &mut names);
        let mut names: Vec<_> = names.into_iter().collect();
        names.sort();
        assert_eq!(names, ["first", "row", "same", "second", "step", "x"]);
    }
}

/// The session store the app names in code (`Sky.Config.withSessions`), as
/// far as the build can read it: `memory`, `sqlite`, `postgres` or `redis`.
/// Otherwise the run time chooses it (`SKY_LIVE_STORE`; unset, the Sky.Spa
/// backend opens `spa-sessions.db` in its data dir, spa_session_revocation.go).
fn session_store_kind(db: &SkyDatabase, check_ids: &[ModuleId]) -> String {
    for m in check_ids {
        let src = db.module_parse(*m).syntax().text().to_string();
        let Some(at) = src.find("withSessions") else {
            continue;
        };
        let rest = src[at + "withSessions".len()..].trim_start();
        let rest = rest.trim_start_matches('(').trim_start();
        let word: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '_')
            .collect();
        let kind = match word.rsplit('.').next().unwrap_or("") {
            "Memory" => "memory",
            "SessionsSqlite" => "sqlite",
            "SharedWithDatabase" => "postgres",
            "Redis" => "redis",
            _ => continue,
        };
        return kind.to_string();
    }
    "set at run time (SKY_LIVE_STORE; a SQLite file in the data dir when unset)".to_string()
}

/// The v0.33.0 trust gates (`crate::spa_trust`, docs/skyspa/auto-split.md §7):
/// collect the facts the split derived, run the authorisation and taint
/// gates, and write `sky-out/spa-trust.txt` beside the app's own project. An
/// error lists every violation.
#[allow(clippy::too_many_arguments)]
/// v0.33.0 P3: the constructor and union names the entry module can write
/// unqualified: its own unions, and each union an import exposes with
/// `T(..)` or `exposing (..)` (the module must be one of the app's).
fn entry_ctor_scope(db: &SkyDatabase, entry: ModuleId) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut add_unions = |m: ModuleId, only: Option<&BTreeSet<String>>| {
        for d in db.module_parse(m).tree().decls() {
            if !matches!(decl_kind(&d), DeclKind::Union) {
                continue;
            }
            let Some(name) = decl_name(&d) else {
                continue;
            };
            if only.is_some_and(|o| !o.contains(&name)) {
                continue;
            }
            out.insert(name);
            out.extend(union_variant_names(&d));
        }
    };
    add_unions(entry, None);
    let parse = db.module_parse(entry);
    let src = parse.syntax().text().to_string();
    for imp in collect_imports(&parse.tree(), &src) {
        let Some(m) = db.module_by_name(&imp.module_path) else {
            continue;
        };
        let Some((_, list)) = imp.text.split_once("exposing") else {
            continue;
        };
        let list = list.trim();
        let inner = list
            .strip_prefix('(')
            .and_then(|l| l.strip_suffix(')'))
            .unwrap_or("");
        if inner.trim() == ".." {
            add_unions(m, None);
            continue;
        }
        let open: BTreeSet<String> = inner
            .split(',')
            .filter_map(|item| {
                item.trim()
                    .strip_suffix("(..)")
                    .map(|n| n.trim().to_string())
            })
            .collect();
        if !open.is_empty() {
            add_unions(m, Some(&open));
        }
    }
    out
}

fn spa_trust_gate(
    db: &SkyDatabase,
    entry: ModuleId,
    check_ids: &[ModuleId],
    update_module: ModuleId,
    upd_name: &str,
    project_dir: &Path,
    report: &SpaPartitionReport,
    routes: &[spa_partition::ServerRoute],
    shapes: &ProjectShapes,
    signed: &[String],
    warnings: &mut Vec<String>,
) -> Result<crate::spa_signed::SignedPlan, String> {
    use crate::spa_trust::{self, TrustArm, TrustGuard, TrustInput, TrustWriter};
    let file = db.module_parse(entry).tree();
    let synthesised = file
        .decls()
        .any(|d| decl_name(&d).as_deref() == Some("spaView_"));
    let mut scratch_notes = Vec::new();
    let session = session_field_names(
        db,
        entry,
        update_module,
        upd_name,
        report,
        shapes,
        &mut scratch_notes,
    )?;
    // The declared session's own solved type (`user : Maybe User`). Compared
    // as a whole type: the display name renders an expanded record as `any`,
    // so `Maybe Product` and `Maybe User` would both read `Maybe any`.
    let session_ty: Vec<&ty::Ty> = report
        .model_fields
        .iter()
        .filter(|f| session.contains(&f.name))
        .filter_map(|f| f.ty.as_deref())
        .collect();
    let identity_fields: BTreeSet<String> = report
        .model_fields
        .iter()
        .filter(|f| {
            f.ty.as_ref().is_some_and(|t| {
                is_session_identity_ty(t, shapes) || session_ty.iter().any(|s| **s == **t)
            })
        })
        .map(|f| f.name.clone())
        .collect();
    // A session field is read from the signed cookie only when the build
    // signs it, which needs a server arm that writes it (`session_projection`
    // above). A declared session that only client arms write rides every
    // request like any other field, so it is not trusted here: its reads are
    // checked as identity reads, and the declaration itself is an error
    // (found by `sky fuzz --forge`, v0.33.0 P15b: the guard read a forged
    // `user` from the request while the report said "signed cookie").
    let declared = declared_session_field(db, entry)?;
    let unsigned: Vec<String> = session
        .iter()
        .filter(|f| !signed.contains(f) && declared.as_deref() == Some(f.as_str()))
        .cloned()
        .collect();
    let session: Vec<String> = session.into_iter().filter(|f| signed.contains(f)).collect();
    let guard = match spa_partition::guard_readset(db, entry) {
        spa_partition::GuardReads::NoGuard => TrustGuard::None,
        spa_partition::GuardReads::Whole => TrustGuard::Whole,
        spa_partition::GuardReads::Fields(f) => TrustGuard::Fields(f),
    };
    let arms: Vec<TrustArm> = routes
        .iter()
        .filter(|r| r.ctor != INIT_RPC)
        .map(|r| TrustArm {
            ctor: r.ctor.clone(),
            reads_whole: r.io.reads_whole_model,
            reads: r.io.read_fields.clone(),
            msg_args: r.io.msg_args.clone(),
            writes_whole: r.io.writes_whole_model,
            writes: r.io.write_fields.clone(),
            effects: r.effect_families.clone(),
            session_state: r.session_state,
        })
        .collect();
    let server_writers: Vec<TrustWriter> = report
        .branches
        .iter()
        .filter(|b| b.server)
        .filter_map(|b| {
            b.io.as_ref().map(|io| TrustWriter {
                ctor: ctor_name(&b.msg).to_string(),
                writes_whole: io.writes_whole_model,
                writes: io.write_fields.clone(),
                stores: None,
            })
        })
        .collect();
    // v0.33.0 P0 (gap 3): a CLIENT arm that stores a server value writes
    // server data as surely as a server arm: the result arm of a server task
    // (§19), a follow-up (§20), a continuation of the init RPC or of the SSR
    // settle, and a push handler (§16). Before, only server branches counted,
    // so a field loaded through a result arm and read back by a server arm
    // passed the taint gate with a forged value.
    let storers = trust_storers(report);
    let mut writers = server_writers.clone();
    // v0.33.1: the backend runs the `App.withRequest` hook on the request
    // before every server arm (`spaOnRequest_ req m` in the RPC handler),
    // so a field the hook writes holds the server's value, never the one the
    // client sent. Only the hook's own model write counts: its command is
    // dropped there. An unknown write set (`None`) adds nothing, so the
    // warning stays.
    if let Some(fields) = &report.settle.request_writes {
        if report.settle.has_request_hook && !fields.is_empty() {
            writers.push(TrustWriter {
                ctor: "the request hook (withRequest)".to_string(),
                writes_whole: false,
                writes: fields.clone(),
                stores: None,
            });
        }
    }
    for b in report.branches.iter().filter(|b| !b.server) {
        let ctor = ctor_tail(ctor_name(&b.msg));
        let Some(why) = storers.get(&ctor) else {
            continue;
        };
        // A client arm whose write set is unknown writes any field.
        let (writes_whole, writes) = match &b.client_io {
            Some(io) => (io.writes_whole_model, io.write_fields.clone()),
            None => (true, Vec::new()),
        };
        writers.push(TrustWriter {
            ctor,
            writes_whole,
            writes,
            stores: Some(why.clone()),
        });
    }
    // Only a session the server reads is a hole: a declaration nothing on
    // the server reads keeps the existing warning.
    let unsigned: Vec<String> = unsigned
        .into_iter()
        .filter(|f| {
            arms.iter()
                .any(|a| a.reads_whole || a.reads.iter().any(|r| r == f))
                || match &guard {
                    TrustGuard::None => false,
                    TrustGuard::Whole => true,
                    TrustGuard::Fields(g) => g.contains(f),
                }
        })
        .collect();
    let mut class_input =
        trust_class_input(report, &arms, &guard, &session, &server_writers, &storers);
    class_input.promoted_now = report.promoted.clone();
    // v0.33.1: in a routed app the client's router writes `page` from the URL
    // on every navigation. Signing it made the next RPC after a link click a
    // `spa_forge` (the client's page did not match the server's tag).
    let routed = file
        .decls()
        .any(|d| decl_name(&d).as_deref() == Some("spaRoutes_"))
        || db
            .module_parse(entry)
            .syntax()
            .text()
            .to_string()
            .contains("withRoutes");
    if routed && report.model_fields.iter().any(|f| f.name == "page") {
        class_input.routed_page = Some("page".to_string());
    }
    // v0.33.0 P2: a server Msg nothing in the app builds is refused, and a
    // client arm nothing builds never runs (so it is never promoted).
    let built = spa_partition::constructed_anywhere(db, check_ids);
    class_input.built = Some(built.keys().cloned().collect());
    let promote = &report.promoted;
    let outcome = spa_trust::check(&TrustInput {
        synthesised,
        arms,
        writers,
        model_fields: report.model_fields.iter().map(|f| f.name.clone()).collect(),
        session,
        identity_fields,
        guard,
        session_state: report
            .session_state
            .as_ref()
            .map(|d| spa_trust::TrustSessionState {
                type_name: d.type_name.clone(),
                store: session_store_kind(db, check_ids),
            }),
        client_reads: report.client_model_use.as_ref().map(|u| u.reads.clone()),
        client_writes: report.client_model_use.as_ref().map(|u| u.writes.clone()),
    });
    // The report goes to the app's own `sky-out/`: a synthesised entry is
    // staged under `<app>/.skyapp/<target>/`.
    let comps: Vec<_> = project_dir.components().collect();
    let app_root = match comps
        .iter()
        .rposition(|c| c.as_os_str() == std::ffi::OsStr::new(".skyapp"))
    {
        Some(i) => comps[..i].iter().collect::<std::path::PathBuf>(),
        None => project_dir.to_path_buf(),
    };
    let sky_out = app_root.join("sky-out");
    // v0.33.0 P0: the design v2 input classes.
    let classes = spa_trust::classify(&class_input);
    // v0.33.0 P2: a client arm that computes a value a server arm reads runs
    // on the server. One the server cannot run (it reaches a client effect)
    // stays, and its value is checked as the request carries it.
    let fresh: Vec<(String, String)> = classes
        .promoted
        .iter()
        .filter(|(c, _)| !promote.contains_key(c))
        .filter(|(c, _)| {
            report.branches.iter().any(|b| {
                !b.server && ctor_tail(ctor_name(&b.msg)) == *c && !b.reason.starts_with("client —")
            })
        })
        .cloned()
        .collect();
    if !fresh.is_empty() {
        return Err(format!(
            "{SPA_PROMOTE}{}",
            fresh
                .iter()
                .map(|(c, f)| format!("{c}={f}"))
                .collect::<Vec<_>>()
                .join(";")
        ));
    }
    // v0.33.0 P1: the Signed fields the backend enforces (spa_signed.rs).
    let off_wire: BTreeSet<String> = report
        .model_fields
        .iter()
        .filter(|f| field_holds_secret(f))
        .map(|f| f.name.clone())
        .collect();
    let entry_ctors = entry_ctor_scope(db, entry);
    let mut signed_plan = crate::spa_signed::plan(
        report,
        &classes,
        &crate::spa_signed::PlanFacts {
            session: &class_input.session,
            update_in_entry: update_module == entry,
            off_wire: &off_wire,
            entry_ctors: &entry_ctors,
        },
    );
    signed_plan.unrendered = routes
        .iter()
        .filter(|r| r.ctor != INIT_RPC && !built.contains_key(&r.ctor))
        .map(|r| r.ctor.clone())
        .collect();
    // v0.33.0 P2: the Msg arguments a membership witness checks.
    signed_plan.members = crate::spa_signed::members(report, &classes, &signed_plan, &built);
    signed_plan.literal_sets = crate::spa_signed::literal_sets(
        report,
        &classes,
        &built,
        &db.module_name(entry).to_string(),
    );
    // v0.33.0 P3: the server Msgs only a tick builds.
    signed_plan.ticks = crate::spa_signed::ticks(report, &classes, &built);
    if std::fs::create_dir_all(&sky_out).is_ok() {
        let mut text = outcome.report.clone();
        text.push_str(&spa_trust::render_classes(&class_input, &classes));
        text.push_str(&signed_plan.render());
        let _ = std::fs::write(sky_out.join("spa-trust.txt"), text);
        let json = spa_trust::classes_json(&class_input, &classes);
        if let Ok(s) = serde_json::to_string_pretty(&json) {
            let _ = std::fs::write(sky_out.join("spa-trust.json"), s + "\n");
        }
    }
    let mut outcome = outcome;
    warnings.append(&mut outcome.warnings);
    if synthesised {
        for f in &unsigned {
            warnings.push(format!(
                "[W1104] `App.withSession \"{f}\"` names the session, but no server arm writes \
                 `{f}`, so no signed cookie carries it and the server cannot vouch for it. The \
                 server reads it as a value the user chose. Write `{f}` in a server arm (a \
                 sign-in Msg that checks the user with the database or Std.Auth)"
            ));
        }
    }
    // A Msg argument the backend checks (a membership witness, a literal
    // set), or one of a Msg the page never sends: the backend refuses that
    // route with 400 (`[W1106]`), so it never accepts the value as sent.
    let checked_args: BTreeSet<(String, usize)> = signed_plan
        .members
        .iter()
        .map(|m| (m.ctor.clone(), m.pos))
        .chain(
            signed_plan
                .literal_sets
                .iter()
                .map(|l| (l.ctor.clone(), l.pos)),
        )
        .chain(
            classes
                .args
                .iter()
                .filter(|a| signed_plan.unrendered.contains(&a.ctor))
                .map(|a| (a.ctor.clone(), a.pos)),
        )
        .collect();
    warnings.extend(spa_trust::class_warnings(
        &class_input,
        &classes,
        &checked_args,
    ));
    warnings.extend(signed_plan.warnings());
    Ok(signed_plan)
}

/// v0.33.0 P2: the client arms the trust classes promote, read from the
/// analysis alone (the session is the declared one that a server arm writes).
/// The gate computes the same classes with the full session projection; a
/// promotion it finds that this missed restarts the generation
/// (`SPA_PROMOTE`).
fn early_promotions(
    db: &SkyDatabase,
    entry: ModuleId,
    check_ids: &[ModuleId],
    report: &SpaPartitionReport,
) -> Vec<(String, String)> {
    use crate::spa_trust::{TrustArm, TrustGuard, TrustWriter};
    let internal: HashSet<String> = report.server_internal.iter().cloned().collect();
    let Ok(routes) = spa_partition::server_routes(&report.branches, &internal) else {
        return Vec::new();
    };
    let arms: Vec<TrustArm> = routes
        .iter()
        .filter(|r| r.ctor != INIT_RPC)
        .map(|r| TrustArm {
            ctor: r.ctor.clone(),
            reads_whole: r.io.reads_whole_model,
            reads: r.io.read_fields.clone(),
            msg_args: r.io.msg_args.clone(),
            writes_whole: r.io.writes_whole_model,
            writes: r.io.write_fields.clone(),
            effects: r.effect_families.clone(),
            session_state: r.session_state,
        })
        .collect();
    let server_writers: Vec<TrustWriter> = report
        .branches
        .iter()
        .filter(|b| b.server)
        .filter_map(|b| {
            b.io.as_ref().map(|io| TrustWriter {
                ctor: ctor_name(&b.msg).to_string(),
                writes_whole: io.writes_whole_model,
                writes: io.write_fields.clone(),
                stores: None,
            })
        })
        .collect();
    // The session the gate reads (`App.withSession`, else the model field of
    // the declared type `Session`), so the two promote the same arms: a write
    // to the session is never trusted (the backend takes it from the signed
    // cookie), so it promotes nothing.
    let upd_name = report
        .update_name
        .clone()
        .unwrap_or_else(|| "update".to_string());
    let update_module: ModuleId = report
        .update_module_name
        .as_deref()
        .and_then(|n| db.module_by_name(n))
        .filter(|m| check_ids.contains(m))
        .unwrap_or(entry);
    let shapes = build_project_shapes(
        db,
        check_ids,
        &shape_modules(db, check_ids),
        db.module_name(entry),
    );
    let session: Vec<String> = session_field_names(
        db,
        entry,
        update_module,
        &upd_name,
        report,
        &shapes,
        &mut Vec::new(),
    )
    .unwrap_or_default()
    .into_iter()
    // Signed into the cookie only when a server arm writes it (the gate's
    // `signed` projection).
    .filter(|f| {
        server_writers
            .iter()
            .any(|w| w.writes_whole || w.writes.contains(f))
    })
    .collect();
    let guard = match spa_partition::guard_readset(db, entry) {
        spa_partition::GuardReads::NoGuard => TrustGuard::None,
        spa_partition::GuardReads::Whole => TrustGuard::Whole,
        spa_partition::GuardReads::Fields(f) => TrustGuard::Fields(f),
    };
    let storers = trust_storers(report);
    let mut input = trust_class_input(report, &arms, &guard, &session, &server_writers, &storers);
    input.built = Some(
        spa_partition::constructed_anywhere(db, check_ids)
            .into_keys()
            .collect(),
    );
    crate::spa_trust::classify(&input)
        .promoted
        .into_iter()
        .filter(|(c, _)| {
            report.branches.iter().any(|b| {
                !b.server && ctor_tail(ctor_name(&b.msg)) == *c && !b.reason.starts_with("client —")
            })
        })
        .collect()
}

/// The last segment of a constructor name (`Msg.Saved` → `Saved`).
fn ctor_tail(name: &str) -> String {
    name.rsplit('.').next().unwrap_or(name).to_string()
}

/// v0.33.0 P0 (gap 3): the Msg constructors whose arguments are server values
/// the runtime hands to the client, each with why. A client arm of one of
/// them stores server data (see [`spa_trust::TrustWriter::stores`]).
///
/// * the result Msg of a server task (§19, `client_result`);
/// * a follow-up Msg of a server arm (§20, `follow_up`), and any Msg a server
///   arm's command dispatches (`settle.continuations`);
/// * a Msg `init`'s command dispatches (the init RPC) or the `withRequest`
///   hook dispatches (the SSR settle);
/// * a Msg a topic push builds (§16, `Sub.subscribeTopic`'s handler).
///
/// A follow-up whose constructors the analysis could not read makes every
/// client arm a storer (fail closed: it may be any Msg).
fn trust_storers(report: &SpaPartitionReport) -> BTreeMap<String, String> {
    let mut out: BTreeMap<String, String> = BTreeMap::new();
    let mut add = |c: &str, why: String| {
        out.entry(ctor_tail(c)).or_insert(why);
    };
    for (root, rm) in &report.client_result {
        add(
            rm,
            format!("receives the result of the server task of `{root}`"),
        );
    }
    let server_heads: BTreeSet<String> = report
        .branches
        .iter()
        .filter(|b| b.server)
        .map(|b| ctor_tail(ctor_name(&b.msg)))
        .collect();
    let mut unknown_follow: Vec<String> = Vec::new();
    for fu in &report.follow_up {
        match &fu.ctors {
            Some(cs) => {
                for c in cs {
                    add(
                        c,
                        format!("is a follow-up of the server arm `{}`", fu.branch),
                    );
                }
            }
            None => unknown_follow.push(fu.branch.clone()),
        }
    }
    for (head, conts) in &report.settle.continuations {
        if !server_heads.contains(&ctor_tail(head)) {
            continue;
        }
        for c in conts.iter().flatten() {
            add(
                c,
                format!("is dispatched by the server arm `{head}`'s command"),
            );
        }
    }
    for c in report.settle.init_continuations.iter().flatten() {
        add(c, "is dispatched by `init`'s command (the init RPC)".into());
    }
    for c in report.settle.request_continuations.iter().flatten() {
        add(
            c,
            "is dispatched by the `withRequest` hook (the SSR settle)".into(),
        );
    }
    for (c, sites) in &report.provenance.sites {
        let pushed = sites.iter().flatten().any(|v| {
            v.roots.contains(&crate::spa_trust::Root::Event(
                crate::spa_trust::EventKind::Push,
            ))
        });
        if pushed {
            add(c, "receives a value a server pushed on a topic".into());
        }
    }
    for branch in unknown_follow {
        // The follow-up Msgs could not be read: every Msg the arm's body
        // builds may be one. If the pass could not read the arm, any Msg may.
        let built: Option<BTreeSet<String>> = report
            .provenance
            .arms
            .iter()
            .filter(|a| a.server && a.ctor == ctor_tail(&branch))
            .map(|a| Some(a.built.clone()))
            .reduce(|x, y| match (x, y) {
                (Some(mut x), Some(y)) => {
                    x.extend(y);
                    Some(x)
                }
                _ => None,
            })
            .flatten();
        for b in report.branches.iter().filter(|b| !b.server) {
            let c = ctor_tail(ctor_name(&b.msg));
            if built.as_ref().is_none_or(|s| s.contains(&c)) {
                add(
                    &c,
                    format!(
                        "may be a follow-up of the server arm `{branch}` (its follow-up Msgs \
                         could not be read)"
                    ),
                );
            }
        }
    }
    out
}

/// v0.33.0 P0: the classifier input of the trust report's input classes.
fn trust_class_input(
    report: &SpaPartitionReport,
    routes: &[crate::spa_trust::TrustArm],
    guard: &crate::spa_trust::TrustGuard,
    session: &[String],
    server_writers: &[crate::spa_trust::TrustWriter],
    storers: &BTreeMap<String, String>,
) -> crate::spa_trust::ClassInput {
    let p = &report.provenance;
    let model_names: BTreeSet<String> =
        report.model_fields.iter().map(|f| f.name.clone()).collect();
    // v0.33.0 P2: a whole-model read narrows to the model fields the arm (and
    // the app helpers it calls) name, for the classes only: an arm that hands
    // `model` to a helper reads what the helper reads.
    let narrow = |names: Option<&BTreeSet<String>>| -> Option<Vec<String>> {
        names.map(|n| n.intersection(&model_names).cloned().collect())
    };
    let arms = p
        .arms
        .iter()
        .map(|a| {
            let io = report
                .branches
                .iter()
                .find(|b| b.arm.as_ref().is_some_and(|s| s.index == a.index))
                .and_then(|b| b.client_io.as_ref());
            let whole = io.is_none_or(|io| io.reads_whole_model);
            let (reads_whole, reads) = match (whole, narrow(a.names.as_ref())) {
                (true, Some(n)) => (false, n),
                _ => (
                    whole,
                    io.map(|io| io.read_fields.clone()).unwrap_or_default(),
                ),
            };
            crate::spa_trust::ClassArm {
                ctor: a.ctor.clone(),
                server: a.server,
                opaque: a.opaque.clone(),
                fields: a.fields.clone(),
                reads_whole,
                reads,
                arg_names: a.arg_names.clone(),
            }
        })
        .collect();
    let routes: Vec<crate::spa_trust::TrustArm> = routes
        .iter()
        .map(|r| {
            let mut r = r.clone();
            if r.reads_whole {
                let mut all: Option<BTreeSet<String>> = Some(BTreeSet::new());
                let mut any = false;
                for a in p.arms.iter().filter(|a| a.server && a.ctor == r.ctor) {
                    any = true;
                    match (&mut all, &a.names) {
                        (Some(acc), Some(n)) => acc.extend(n.iter().cloned()),
                        _ => all = None,
                    }
                }
                if let (true, Some(n)) = (any, narrow(all.as_ref())) {
                    r.reads_whole = false;
                    r.reads = n;
                }
            }
            r
        })
        .collect();
    let server_heads: BTreeSet<String> = report
        .branches
        .iter()
        .filter(|b| b.server)
        .map(|b| ctor_tail(ctor_name(&b.msg)))
        .collect();
    let mut client_effect: BTreeMap<String, String> = BTreeMap::new();
    for (head, conts) in &report.settle.continuations {
        if server_heads.contains(&ctor_tail(head)) {
            continue;
        }
        for c in conts.iter().flatten() {
            client_effect.insert(
                ctor_tail(c),
                format!("is the result of a client effect of `{head}`"),
            );
        }
    }
    let hold_today: BTreeSet<String> = report
        .branches
        .iter()
        .filter(|b| {
            b.server
                && (!b.own_model_client || report.chaining_branches.iter().any(|c| c == &b.msg))
        })
        .map(|b| ctor_tail(ctor_name(&b.msg)))
        .collect();
    crate::spa_trust::ClassInput {
        model_fields: report.model_fields.iter().map(|f| f.name.clone()).collect(),
        session: session.to_vec(),
        routes,
        guard: Some(guard.clone()),
        server_writers: server_writers.to_vec(),
        arms,
        sites: p.sites.clone(),
        arity: p.arity.clone(),
        covers: p.covers.clone(),
        storers: storers.clone(),
        promoted_now: BTreeMap::new(),
        nav: report
            .settle
            .nav_ctors
            .iter()
            .flatten()
            .map(|c| ctor_tail(c))
            .collect(),
        client_effect,
        hold_today,
        read: p.read,
        built: None,
        routed_page: None,
    }
}
