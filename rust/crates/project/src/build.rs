//! The `sky build` driver (doc 08 §"What codegen guarantees", doc 09 §A.1):
//! parse + resolve + typecheck + lower + emit → write `sky-out/main.go` + `go.mod`,
//! materialise a pruned copy of `runtime-go/rt` beside it, then run `go build`.
//! The runtime tree is copied wholesale, never regenerated (L10).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Default ceiling on a single `go build` invocation (CLAUDE.md §3 — every
/// long-running command MUST be timeout-bounded). A wedged Go toolchain (stuck
/// linker, hung module fetch) is killed rather than hanging the CLI. 600 s is
/// deliberately generous — the Stripe-SDK-scale example (13-skyshop) builds well
/// under a minute; anything past 10 min is usually a hang, not a slow build.
/// A slow machine (a small CI runner, a cold cache on an emulated target) can
/// raise it with `SKY_GO_BUILD_TIMEOUT` or `sky build --go-build-timeout`.
pub const DEFAULT_GO_BUILD_TIMEOUT: Duration = Duration::from_secs(600);

/// The override of [`DEFAULT_GO_BUILD_TIMEOUT`]: whole seconds (`900`), or a
/// number with an `s` / `m` / `h` unit (`15m`). `sky build --go-build-timeout
/// <value>` sets it for the build and every child build it starts.
pub const ENV_GO_BUILD_TIMEOUT: &str = "SKY_GO_BUILD_TIMEOUT";

/// Parse a `go build` time limit: whole seconds, or a whole number with an
/// `s`, `m` or `h` unit. Zero, a negative or a fractional value, and any
/// other unit, are refused with a message that names the accepted forms.
pub fn parse_go_build_timeout(raw: &str) -> Result<Duration, String> {
    let v = raw.trim();
    let (num, mult) = match v.char_indices().last() {
        Some((i, 's')) => (&v[..i], 1u64),
        Some((i, 'm')) => (&v[..i], 60),
        Some((i, 'h')) => (&v[..i], 3600),
        _ => (v, 1),
    };
    match num.parse::<u64>() {
        Ok(n) if n >= 1 => n
            .checked_mul(mult)
            .map(Duration::from_secs)
            .ok_or_else(|| format!("the go build time limit `{raw}` is too large")),
        _ => Err(format!(
            "the go build time limit `{raw}` is not valid: use whole seconds (`900`) or a whole \
             number with a unit (`900s`, `15m`, `1h`), at least 1 second"
        )),
    }
}

/// The `go build` time limit for this build: [`ENV_GO_BUILD_TIMEOUT`] when it
/// is set, else [`DEFAULT_GO_BUILD_TIMEOUT`]. A value that does not parse is
/// an error, never a silent fall back to the default.
pub fn go_build_timeout() -> Result<Duration, String> {
    match std::env::var(ENV_GO_BUILD_TIMEOUT) {
        Ok(v) if !v.trim().is_empty() => {
            parse_go_build_timeout(&v).map_err(|e| format!("{ENV_GO_BUILD_TIMEOUT}: {e}"))
        }
        _ => Ok(DEFAULT_GO_BUILD_TIMEOUT),
    }
}

/// Where a build writes + what to do after emission.
pub struct BuildOptions {
    pub repo_root: PathBuf,
    pub example_dir: PathBuf,
    /// Output dir name under the example (kept distinct from the oracle's
    /// `sky-out/` so a comparison harness can hold both).
    pub out_dir_name: String,
    /// When set, the build writes here VERBATIM instead of
    /// `example_dir.join(out_dir_name)`. This is how `sky test` (and any verb
    /// that synthesises a temporary entry) directs output to a scratch dir so
    /// it can NEVER clobber a project's real `sky-out/` (which, for the
    /// examples, holds their oracle binaries). `example_dir` still points at the
    /// real project so its `src/`, FFI surface, and go.mod version pins load
    /// correctly — only the *output* location moves.
    pub out_dir_abs: Option<PathBuf>,
    pub run: bool,
    /// stdin to feed the binary when `run` is set.
    pub stdin: Option<String>,
    /// The entry module name (from the entry file's `module <Name>` header).
    /// `None` falls back to the `Main`/`main` heuristic — so a renamed entry
    /// module (`module App`) still builds when the CLI derives + supplies it.
    pub entry_module: Option<String>,
    /// When true, emit the phased pipeline progress log (`-- Discovering
    /// modules` / `-- Parsing` / `-- Canonicalising` / `-- Type Checking` /
    /// `-- Generating Go` / `Sky lowering succeeded`) to stdout — the
    /// interactive `sky build`/`run`/`check` UX, mirroring the Haskell oracle.
    /// Batch gates + synthesised-entry verbs leave it `false` for quiet builds.
    pub progress: bool,
    /// `sky build --embed`: the PostgreSQL bundle archive to compile into the
    /// binary, already resolved and verified by the CLI (see
    /// `rust/crates/sky/src/db_embed.rs`). `None` — the ordinary build — links
    /// no bundle at all and actively REMOVES any archive a previous `--embed`
    /// build left in the out dir, so a binary never carries 25MB of PostgreSQL
    /// because of a flag someone passed yesterday.
    ///
    /// The path is resolved by the CLI rather than here because acquiring it can
    /// mean a network fetch and a checksum verification, and `project` is the
    /// library every gate and harness builds through — none of which should be
    /// able to reach the network as a side effect of compiling.
    pub embed_bundle: Option<PathBuf>,
    /// `sky build --wasm`: compile the emitted Go for `GOOS=js GOARCH=wasm`
    /// (a Sky.Spa client) instead of a native binary, and drop the matching
    /// `wasm_exec.js` beside it. The output is `<out>/main.wasm` +
    /// `<out>/wasm_exec.js` rather than the native `<out>/<bin>`. The native
    /// cgo-detection path is skipped: a wasm client links no system webview and
    /// must not flip to cgo.
    pub wasm: bool,
}

#[derive(Default)]
pub struct BuildReport {
    pub emitted: bool,
    pub go_build_ok: bool,
    pub go_build_stderr: String,
    pub warnings: Vec<String>,
    pub run_ok: Option<bool>,
    pub run_stdout: Option<String>,
    pub run_stderr: Option<String>,
    pub note: String,
    /// One-line note on which cgo mode `go build` used (Some when it's worth
    /// surfacing — the cgo-forced Sky.Webview path, or a successful cgo retry
    /// after the preferred static build failed). `None` for the common
    /// static-first success. The CLI prints it; batch gates ignore it.
    pub cgo_note: Option<String>,
    /// The legacy-`sky.toml` → `withX` migration LIST for this project, when its
    /// `sky.toml` still carries a runtime key that has moved into typed app
    /// config. `None` for a fully-migrated (or never-legacy) project — the
    /// self-extinguishing property (design §8.2). The CLI prints it on the same
    /// stderr channel as `warning:`, on both `sky build` and `sky run`.
    pub migration_hint: Option<String>,
    /// The front-half failure as structured diagnostics (parse, name, type,
    /// exhaustiveness, ABI, lowering, driver). `note` is their rendering, so
    /// the two never disagree. Empty on success and for a failure after the Go
    /// was emitted (that one is in `note` / `go_build_stderr`).
    pub errors: Vec<diagnostics::Reported>,
    /// The directory `go build` ran in, as a display path: relative to the
    /// project when it sits under it (`sky-out`), else absolute (the `sky test`
    /// scratch dir). The `file` of each `go`-sourced diagnostic is under it.
    pub go_dir: Option<String>,
    /// The lowering warnings resolved to a location, keyed by the exact text
    /// they carry in `warnings`. [`BuildReport::diagnostics`] uses the located
    /// form of a warning when there is one, the plain text otherwise.
    pub located_warnings: Vec<(String, diagnostics::Reported)>,
}

impl BuildReport {
    /// Every diagnostic this build produced, in the order the CLI's text mode
    /// prints them: warnings, the legacy-config migration hint (as `info`), then
    /// the failure (the Sky front half, or `go build`). The CLI's
    /// `--format json` mode prints exactly this list.
    pub fn diagnostics(&self) -> Vec<diagnostics::Reported> {
        use diagnostics::{Origin, Reported, Severity};
        let mut located: Vec<&(String, Reported)> = self.located_warnings.iter().collect();
        let mut out: Vec<Reported> = self
            .warnings
            .iter()
            .map(|w| match located.iter().position(|(m, _)| m == w) {
                // Each located form is used once, so two identical warnings
                // at two sites keep their two locations.
                Some(i) => located.remove(i).1.clone(),
                None => Reported::plain(Severity::Warning, Origin::Sky, w.clone()),
            })
            .collect();
        if let Some(h) = &self.migration_hint {
            out.push(Reported::plain(Severity::Info, Origin::Sky, h.clone()));
        }
        if !self.errors.is_empty() {
            out.extend(self.errors.iter().cloned());
        } else if !self.emitted && !self.note.is_empty() {
            out.push(Reported::plain(
                Severity::Error,
                Origin::Sky,
                self.note.clone(),
            ));
        }
        if self.emitted && !self.go_build_ok {
            out.extend(go_diagnostics(
                &self.go_build_stderr,
                self.go_dir.as_deref(),
            ));
        }
        out
    }
}

/// Parse `go build` stderr into structured diagnostics. Each
/// `path/file.go:LINE:COL: message` line becomes one error against the emitted
/// Go file (`go_dir` joined with the path `go` printed), with a 0-based range
/// of one character. The emitted Go carries no map back to the Sky source, so
/// these point at the generated file and say so with `source: "go"`. A
/// duplicate line (the static build and the cgo retry both failing the same
/// way) is reported once. Output with no such line (a toolchain failure) is one
/// unlocated error carrying the whole text.
pub fn go_diagnostics(stderr: &str, go_dir: Option<&str>) -> Vec<diagnostics::Reported> {
    use diagnostics::{LineCol, Origin, Reported, Severity, TextRange};
    let mut out: Vec<Reported> = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for line in stderr.lines() {
        let Some((loc, message)) = split_go_location(line) else {
            continue;
        };
        if !seen.insert(line.to_string()) {
            continue;
        }
        let (file, ln, col) = loc;
        let rel = file.trim_start_matches("./");
        // `go` prints paths relative to the directory it ran in; a file in a
        // local path dependency comes out as `../../dep/x.go`. Join and fold
        // the `..` so the path reads from the project root.
        let path = match go_dir {
            Some(d) if !Path::new(rel).is_absolute() => {
                crate::path_deps::normalise(&Path::new(d).join(rel))
                    .to_string_lossy()
                    .replace('\\', "/")
            }
            _ => rel.to_string(),
        };
        let start = LineCol {
            line: ln.saturating_sub(1),
            character: col.saturating_sub(1),
        };
        let end = LineCol {
            line: start.line,
            character: start.character + 1,
        };
        let mut d = Reported::plain(Severity::Error, Origin::Go, message.to_string());
        d.rendered = line.to_string();
        d.file = Some(path);
        d.range = Some(TextRange { start, end });
        out.push(d);
    }
    if out.is_empty() {
        let text = stderr.trim();
        let message = if text.is_empty() {
            "go build failed".to_string()
        } else {
            text.to_string()
        };
        out.push(Reported::plain(Severity::Error, Origin::Go, message));
    }
    out
}

/// `path.go:12:5: msg` → `(("path.go", 12, 5), "msg")`; `path.go:12: msg` →
/// column 1. `None` for any other line.
fn split_go_location(line: &str) -> Option<((&str, u32, u32), &str)> {
    let idx = line.find(".go:")?;
    let file = &line[..idx + 3];
    if file.contains(' ') {
        return None;
    }
    let rest = &line[idx + 4..];
    let mut parts = rest.splitn(3, ':');
    let ln: u32 = parts.next()?.trim().parse().ok()?;
    let second = parts.next()?;
    match second.trim().parse::<u32>() {
        Ok(col) => {
            let msg = parts.next()?.trim();
            Some(((file, ln, col), msg))
        }
        Err(_) => {
            // `path.go:12: msg` — no column; `second` is the message head.
            let msg = match parts.next() {
                Some(tail) => format!("{second}:{tail}"),
                None => second.to_string(),
            };
            let msg = msg.trim();
            // Return a borrowed slice of the original line for the message.
            let at = line.find(msg)?;
            Some(((file, ln, 1), &line[at..]))
        }
    }
}

/// The product of assembling the source db, lowering, and emitting Go — the
/// pure (no-IO-side-effect beyond reading source) front half of a build. Shared
/// by [`build_example`] (which then writes + `go build`s) and
/// [`emit_example_source`] (which only wants the emitted bytes, e.g. the
/// reproducibility gate).
struct Emitted {
    source: String,
    registry: ffi::FfiRegistry,
    ffi_used: std::collections::BTreeSet<String>,
    warnings: Vec<String>,
    /// The lowering warnings with their resolved locations (see
    /// [`BuildReport::located_warnings`]).
    located_warnings: Vec<(String, diagnostics::Reported)>,
    /// The legacy-`sky.toml` → `withX` migration LIST (design §8.2), or `None`
    /// when nothing present has moved. Derived from the project's `sky.toml`
    /// alone — deterministic, no environment read — so `emit_example_source`
    /// stays reproducible and this never reaches emitted bytes.
    migration_hint: Option<String>,
    /// True when the emitted `main.go` blank-imports `sky-app/rt/console_app`
    /// (Sky.Live / Sky.Http.Server app) — the driver must then materialise the
    /// `rt/console_app` subpackage so the import resolves at `go build`.
    console_needed: bool,
    /// A coverage build's map (`coverage::MAP_FILE`), as JSON. `None` for
    /// every other build.
    coverage_map: Option<String>,
}

// Split the existing check_modules forwarding pair for durable attribution.
// The same full world query runs once and its Arc moves into the same checker.
fn check_modules_profiled(db: &dyn ty::TyDb, modules: &[base::ModuleId]) -> ty::CheckOutput {
    let world_phase = crate::timings::phase("check world");
    let world = ty::TyDb::check_world(db);
    world_phase.end();
    ty::check_modules_with_world_without_report_types(db, world, modules)
}

/// Single-use CLI assembly owns its final output. Per-def Salsa memos still
/// serve lowering, while the complete source/config are not retained in a new
/// whole-program memo through later split/build work.
fn single_use_go_program(
    db: &skydb::SkyDatabase,
    entry: base::ModuleId,
    cfg: lower::LowerConfig,
) -> skydb::GoProgram {
    let result = skydb::compute_go_program(db, entry, &cfg);
    drop(cfg);
    result
}

/// Assemble the source db (stdlib + example src), lower, and emit the Go source.
/// Returns `Err(note)` for every non-emit outcome (no stdlib, no src, no entry,
/// no `main`) so callers surface the same diagnostics. Deterministic: no wall
/// clock, no environment reads reach the emitted bytes.
fn assemble_and_emit(repo_root: &Path, example_dir: &Path) -> Result<Emitted, BuildFailure> {
    assemble_and_emit_with(
        repo_root,
        example_dir,
        &[],
        None,
        false,
        AppScope::All,
        None,
    )
}

/// [`assemble_and_emit`] with two additive knobs used by `sky test`
/// (`testrunner`): `extra_dirs` are further source roots to load alongside
/// `src/` (e.g. the project's `tests/` tree holding the suite module), and
/// `entry_module` overrides the entry-detection heuristic with an explicit
/// module name (the synthesised `SkyTestEntry__`) so the entry is unambiguous
/// even when a real `Main` also exists under `src/`.
fn assemble_and_emit_with(
    repo_root: &Path,
    example_dir: &Path,
    extra_dirs: &[PathBuf],
    entry_module: Option<&str>,
    progress: bool,
    scope: AppScope,
    coverage: Option<crate::coverage::CoverageBuild>,
) -> Result<Emitted, BuildFailure> {
    assemble_and_emit_loaded(
        repo_root,
        example_dir,
        extra_dirs,
        entry_module,
        progress,
        scope,
        coverage,
        Until::Emit,
    )
    .map(|(emitted, loaded)| {
        // Free the db here, before the caller uses the emitted program, as
        // this function did when it owned the db.
        drop(loaded);
        emitted.expect("Until::Emit always emits")
    })
}

/// How far [`assemble_and_emit_loaded`] goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Until {
    /// Lower and emit the Go program (every build of a program), then drop
    /// the database: the lowering is one-shot (`LowerConfig::one_shot`, one
    /// type table for every def, #350 cause 5).
    Emit,
    /// Lower and emit, and keep the database for a Sky.Spa split that reads
    /// its `infer` memo afterwards ([`front_half_loaded`]): the lowering
    /// fills that memo.
    EmitKeep,
    /// Stop once the program is checked: after the name, type and
    /// exhaustiveness gates and the device-slot errors, before the lowering.
    /// A Sky.Spa build that splits does not build the program it checked,
    /// only the two legs the split generates, which lower themselves; the
    /// lowering of the unsplit app was work nothing used (#350, cause 6).
    Checked,
}

/// A program the front half of a build loaded and checked: the source db, and
/// what the Sky.Spa split needs to analyse the SAME db instead of loading and
/// type-checking the program a second time (see [`front_half_loaded`]).
///
/// `split_entry` and `split_check_ids` are chosen by exactly the rule
/// [`load_source_db`] applies (the project's own modules, in load order, the
/// LAST module named like the entry), so a split over this db sees the module
/// list a fresh [`load_source_db`] would hand it.
pub struct LoadedProgram {
    pub(crate) db: skydb::SkyDatabase,
    pub(crate) split_entry: Option<base::ModuleId>,
    pub(crate) split_check_ids: Vec<base::ModuleId>,
    /// `ty::check_modules(&db, &checked_ids)`, the front half's own check.
    pub(crate) checked: ty::CheckOutput,
    pub(crate) checked_ids: Vec<base::ModuleId>,
    /// False when the project has Sky dependencies (registry packages or path
    /// dependencies): [`load_source_db`] then builds its FFI trust and its
    /// dependency check over a different module list, so the split loads its
    /// own db.
    pub(crate) reusable_for_split: bool,
    /// The `[E2021]` warnings (a credential held as a `String`) of the
    /// project's own modules, located in the user's source. A Sky.Spa build
    /// checks the app here and builds only the generated legs, which the lint
    /// skips, so the caller prints these once (`sky check` / `sky build` on a
    /// `web:app` entry).
    pub(crate) credential_warnings: Vec<diagnostics::Reported>,
}

impl LoadedProgram {
    /// The `[E2021]` warnings of the project's own modules (see the field).
    pub fn credential_warnings(&self) -> &[diagnostics::Reported] {
        &self.credential_warnings
    }

    /// The db, entry and module list for the Sky.Spa split, and the front
    /// half's check when it is the check the split would run itself (the same
    /// module list over this same db). `None` when this db is not the one a
    /// fresh [`load_source_db`] builds.
    pub(crate) fn for_split(
        self,
    ) -> Option<(
        skydb::SkyDatabase,
        base::ModuleId,
        Vec<base::ModuleId>,
        Option<ty::CheckOutput>,
    )> {
        if !self.reusable_for_split {
            return None;
        }
        let entry = self.split_entry?;
        let checked = (self.checked_ids == self.split_check_ids).then_some(self.checked);
        Some((self.db, entry, self.split_check_ids, checked))
    }
}

/// These owned trees serve reporting, not the lowerer's independent type tables.
pub(crate) fn release_checker_report_types(checked: &mut ty::CheckOutput) {
    drop(std::mem::take(&mut checked.def_types));
}

/// The `[E2021]` warnings (`credential_lint.rs`) of `ids`, the project's own
/// modules, and a note per import of an experimental stdlib module (#292), as
/// (plain message, located warning) pairs. Never for a generated
/// Sky.Spa leg: its sources are the split's, not the user's, and the build
/// that split the app reports them from the app (`LoadedProgram`).
fn credential_warnings(
    db: &skydb::SkyDatabase,
    example_dir: &Path,
    ids: &[base::ModuleId],
    sources: &dyn diagnostics::SourceProvider,
) -> Vec<(String, diagnostics::Reported)> {
    if is_spa_generated_project(example_dir) {
        return Vec::new();
    }
    let roots: Vec<syntax::SyntaxNode> = ids
        .iter()
        .map(|m| skydb::parse(db, db.source_file(*m)).syntax())
        .collect();
    let mut out = Vec::new();
    for (m, found) in ids.iter().zip(crate::credential_lint::lint(&roots)) {
        for f in found {
            let d = lower::LowerDiag::new(
                f.message(),
                Some(base::Span {
                    file: base::FileId(m.index()),
                    range: f.range,
                }),
            );
            let located = locate_lowering(&d, diagnostics::Severity::Warning, sources);
            out.push((d.message, located));
        }
    }
    // An import of an experimental stdlib module (#292,
    // docs/policy/stability.md): one note per import, at the import line.
    let mut tiers: std::collections::HashMap<String, bool> = std::collections::HashMap::new();
    for (m, root) in ids.iter().zip(&roots) {
        let Some(file) = <syntax::ast::SourceFile as syntax::ast::AstNode>::cast(root.clone())
        else {
            continue;
        };
        for imp in file.imports() {
            let Some(name) = imp.name().map(|n| n.text()) else {
                continue;
            };
            let experimental = *tiers.entry(name.clone()).or_insert_with(|| {
                hir::SkyDb::module_by_name(db, &name)
                    .filter(|id| !ids.contains(id))
                    .is_some_and(|id| {
                        let text = skydb::parse(db, db.source_file(id)).syntax().to_string();
                        crate::doc::module_tier(&text) == Some(crate::doc::Tier::Experimental)
                    })
            });
            if !experimental {
                continue;
            }
            let r = syntax::ast::AstNode::syntax(&imp).text_range();
            let d = lower::LowerDiag::new(
                experimental_import_note(&name),
                Some(base::Span {
                    file: base::FileId(m.index()),
                    range: (r.start().into(), r.end().into()),
                }),
            );
            let located = locate_lowering(&d, diagnostics::Severity::Warning, sources);
            out.push((d.message, located));
        }
    }
    out
}

/// The one-line build note for an import of an experimental stdlib module.
pub(crate) fn experimental_import_note(module: &str) -> String {
    format!(
        "`{module}` is experimental: it can change in any release, and the semver \
         policy does not cover it (docs/policy/stability.md)"
    )
}

fn assemble_and_emit_loaded(
    repo_root: &Path,
    example_dir: &Path,
    extra_dirs: &[PathBuf],
    entry_module: Option<&str>,
    progress: bool,
    scope: AppScope,
    coverage: Option<crate::coverage::CoverageBuild>,
    until: Until,
) -> Result<(Option<Emitted>, LoadedProgram), BuildFailure> {
    timing_role(example_dir);
    // ---- assemble the source db (stdlib + example src) ----
    // Stage A/B (doc 01, doc 12): a salsa db holds the source set as `SourceFile`
    // inputs and the `parse` leaf query memoises each module's CST. Every parse
    // below flows through this input+query rather than an inline `syntax::parse`,
    // making the query DAG's leaf load-bearing on the build path. `next_id` mints
    // a distinct `file_id` per module in load order (no span/file-id reaches
    // emitted Go, so the routing is byte-identical to the prior inline parse).
    // The salsa db now holds the WHOLE module set (the resolve-stage port): each
    // module is a `SourceFile` input, `parse`/`module_exports` are tracked queries,
    // and `DefId`s are `#[salsa::interned]`. `load_dir` mints the inputs under a
    // shared `&db` borrow that closes before each `&mut db` registration.
    // A `bin` / `root` value the build cannot honour is refused, never
    // replaced by the default in silence.
    if let Some(problem) = sky_toml_path_key_problem(example_dir) {
        return Err(problem.into());
    }
    let t_load = crate::timings::phase("load sources (stdlib + app)");
    crate::timings::count_source_load();
    let mut db = skydb::SkyDatabase::with_kernel();
    let mut next_id: u32 = 0;
    let stdlib = load_dir(&db, &mut next_id, &repo_root.join("sky-stdlib"));
    if stdlib.is_empty() {
        return Err("no stdlib under sky-stdlib".into());
    }
    let stdlib_names: std::collections::BTreeSet<String> =
        stdlib.iter().map(|(n, _, _)| n.clone()).collect();
    // Keep source identities, not a module-name purity heuristic. A project
    // may shadow stdlib source; that disables auto-codec specialisation.
    let canonical_stdlib_sources: Vec<_> = stdlib
        .iter()
        .map(|(n, file, _)| (n.clone(), *file))
        .collect();
    // The stdlib is trusted (never type-checked again), but a stdlib module
    // that does not parse is still reported as the parse error it is, naming
    // the stdlib file. Before this, a recovered ERROR node in a stdlib module
    // (a partial section `(+ 1)` written while editing it) reached lowering
    // and stopped the build with an internal compiler error that named no
    // file. The `roundtrip` gate keeps the shipped stdlib free of them; this
    // is for the person editing it.
    let mut stdlib_parse: Vec<diagnostics::Diagnostic> = Vec::new();
    let mut stdlib_text: std::collections::HashMap<base::FileId, String> =
        std::collections::HashMap::new();
    let mut stdlib_paths: std::collections::HashMap<base::FileId, String> =
        std::collections::HashMap::new();
    for (n, file, p) in stdlib {
        let id = db.add_module(&n, file);
        let parse = skydb::parse(&db, file);
        if !parse.errors().is_empty() || parse.error_node_count() > 0 {
            let mut here: Vec<diagnostics::Diagnostic> = parse
                .errors()
                .iter()
                .filter(|d| d.severity == diagnostics::Severity::Error)
                .cloned()
                .collect();
            if here.is_empty() {
                here.push(diagnostics::Diagnostic::error(
                    "E0001",
                    format!("PARSE ERROR in stdlib module {n}: unstructured input (recovered ERROR node)"),
                ));
            }
            stdlib_parse.extend(cap_parse_errors(here));
            stdlib_text.insert(base::FileId(id.index()), file.text(&db).to_string());
            stdlib_paths.insert(base::FileId(id.index()), p.display().to_string());
        }
    }
    if !stdlib_parse.is_empty() {
        let sources = CliSources {
            text: &stdlib_text,
            paths: &stdlib_paths,
        };
        return Err(render_diags(&stdlib_parse, &sources));
    }
    // The Sky dependencies, loaded by the routines every loader shares
    // (`load_source_db` too, so the Sky.Spa split analyses the program the
    // build compiles).
    let (registry, notes) = load_registry_dependencies(&db, &mut next_id, example_dir, repo_root)?;
    for note in notes {
        eprintln!("  {note}");
    }
    //
    // Every dependency module is CHECKED like the project's own: parse-gated,
    // type-checked, and reported under its own path, registered before the
    // project's modules so a same-named local module still shadows it. That
    // holds for a path dependency (local source the user edits) and for a
    // fetched registry package alike: trusting either let a parse or type
    // error, or an `Ffi.kernel` binding, pass `sky check` and panic at run
    // time. Registry packages come first, then path dependencies. Neither
    // ever provides the entry.
    let registry_files: Vec<(String, skydb::SourceFile)> =
        registry.iter().map(|(n, f, _)| (n.clone(), *f)).collect();
    // The fetched packages' files: a diagnostic in one of them carries the
    // migration link for "registry packages are checked" (v0.27.0).
    let registry_paths: std::collections::HashSet<PathBuf> =
        registry.iter().map(|(_, _, p)| p.clone()).collect();
    let mut registry_mods: std::collections::HashSet<u32> = std::collections::HashSet::new();
    let (path_locals, mut dep_files) = load_path_dependency_sources(&db, &mut next_id, example_dir);
    dep_files.extend(registry.iter().map(|(_, _, p)| p.clone()));
    let mut dep_locals = registry;
    dep_locals.extend(path_locals);
    let has_sky_dependencies = !dep_locals.is_empty();

    let source_root = configured_source_root(&example_dir);
    let mut roots = vec![example_dir.join(&source_root)];
    roots.extend(extra_dirs.iter().cloned());
    if let Some(e) = unreadable_sources(example_dir, &roots) {
        return Err(e.into());
    }
    let mut locals = load_dir(&db, &mut next_id, &example_dir.join(&source_root));
    for dir in extra_dirs {
        locals.extend(load_dir(&db, &mut next_id, dir));
    }
    if locals.is_empty() {
        return Err(format!("no .sky under {source_root}/").into());
    }
    check_module_ownership(example_dir, &stdlib_names, &dep_locals, &locals)?;
    dep_locals.extend(locals);
    let mut locals = dep_locals;
    if let (AppScope::EntryClosure, Some(want)) = (scope, entry_module) {
        locals = entry_import_closure(&db, locals, want);
    }
    // `FileId → display path` for every APP module — feeds the Elm-style renderer
    // so each diagnostic header carries `src/Main.sky:line:col` (matching the
    // oracle) instead of a bare `line:col`. MUST be keyed by the module's
    // `ModuleId` — the id `db.add_module` returns and the id a diagnostic span's
    // `file` carries (`add_module` now also stamps it on the `SourceFile`, so a
    // parse error's span carries it too) — NOT by the load-order ordinal a file
    // was minted with by `next_id`. The two coincide for a project with no Sky
    // dependencies, but a `.skydeps` module that shares a name with a local one
    // (`add_module` returns the EXISTING id on re-add) — or kernel pre-population
    // — shifts them apart, and a span then resolves to the WRONG file's path
    // (e.g. `View/Common.sky` errors reported under `View/AppDetail.sky`). `path`
    // is captured in the per-module loop below where the real `ModuleId` is known;
    // this map is filled there, alongside `src_map`, so both key off the same id.
    let mut path_map: std::collections::HashMap<base::FileId, String> =
        std::collections::HashMap::new();
    // Where each loaded module comes from, for a coverage report (keyed like
    // `path_map`). A module in neither map is the stdlib.
    let mut source_kinds: std::collections::HashMap<base::FileId, crate::coverage::SourceKind> =
        std::collections::HashMap::new();
    t_load.end();
    let t_parse = crate::timings::phase("parse (app modules)");
    if progress {
        println!("-- Discovering modules");
        println!("   Found {} project module(s)", locals.len());
        println!("-- Parsing");
    }
    let mut entry = None;
    let mut check_ids: Vec<base::ModuleId> = Vec::new();
    // The entry and module list `load_source_db` picks (see `LoadedProgram`).
    let mut split_entry = None;
    let mut split_check_ids: Vec<base::ModuleId> = Vec::new();
    // Parse-error gate accumulator (`[E0001]` class). Collected HERE, in the
    // app-module loop, reading each app module's parse (from the tracked `parse`
    // query, keyed by its `SourceFile` input) BEFORE `&mut db` registration — the
    // `&db` borrow closes before `add_module`. Every module in this loop is
    // gated — the project's own, its path dependencies and its fetched
    // `.skydeps` packages. Only the stdlib is trusted (the `roundtrip` gate
    // asserts 0 ERROR nodes across it), exactly like the type/name/exhaustive
    // gates scope to `check_ids`.
    //
    // Keyed by `ModuleId`: a module reached twice (two source roots, or a
    // name declared twice) is checked once, against the file the db holds —
    // the LAST one registered — so its parse errors, its display path and its
    // source text (`src_map`, read from the db) all name that one file.
    let mut parse_diags: std::collections::BTreeMap<u32, Vec<diagnostics::Diagnostic>> =
        std::collections::BTreeMap::new();
    for (n, file, p) in locals {
        // Registered FIRST: `add_module` sets the file's `file_id` to its
        // `ModuleId`, so the parse below puts that id on every span — the id
        // `path_map` / `src_map` are keyed by. Parsed before registration, a
        // span carried the file's load-order ordinal, and when that differed
        // (a module outside `sky test`'s import closure sorted before this
        // one) the error was reported at the right offset in ANOTHER file.
        let id = db.add_module(&n, file);
        // A parser that RECOVERS from a syntax error (e.g. a bare operator
        // section `(+)`, which Sky has no grammar for) emits an `Expr::Error`
        // node that lowers to Go `nil` and panics at runtime — while `sky check`
        // otherwise reports success. The Haskell oracle rejects such a program
        // at exit 1 (`[E0001] PARSE ERROR`). Gate it here so `sky
        // check`/`build`/`run` all reject before lower/emit, upholding both
        // "at least compatible with the oracle" and `sky check ≡ sky build` →
        // "if it compiles it works".
        {
            let parse = skydb::parse(&db, file);
            let mut here = Vec::new();
            if !parse.errors().is_empty() || parse.error_node_count() > 0 {
                if parse.errors().is_empty() {
                    // Recovery produced a structural ERROR node without an attached
                    // diagnostic (defensive — the recovery paths always pair the two).
                    here.push(diagnostics::Diagnostic::error(
                        "E0001",
                        format!(
                            "PARSE ERROR in module {n}: unstructured input (recovered ERROR node)"
                        ),
                    ));
                } else {
                    for d in parse.errors() {
                        if d.severity == diagnostics::Severity::Error {
                            here.push(d.clone());
                        }
                    }
                    here = cap_parse_errors(here);
                }
            }
            parse_diags.insert(id.index(), here);
        }
        // Key the display-path map by the REAL `ModuleId` (`id.index()`) — the
        // same id `src_map` and diagnostic spans use — so a Sky-frontend error
        // always names the file the span actually points at (see the note where
        // `path_map` is declared). Overwritten on a second registration, like
        // the db's file.
        let shown = display_path(example_dir, &p);
        source_kinds.insert(
            base::FileId(id.index()),
            coverage_source_kind(&shown, dep_files.contains(&p)),
        );
        path_map.insert(base::FileId(id.index()), shown);
        if registry_paths.contains(&p) {
            registry_mods.insert(id.index());
        }
        if !dep_files.contains(&p) {
            split_check_ids.push(id);
            let named_entry = match entry_module {
                Some(want) => n == want,
                None => n == "Main" || n.ends_with(".Main") || n == "main",
            };
            if named_entry {
                split_entry = Some(id);
            }
        }
        // Every module in this loop (the project's own `src/`, any `extra_dirs`
        // like `tests/`, the path dependencies and the fetched `.skydeps`
        // packages) is type-checked. Only the stdlib is trusted signatures,
        // never re-checked here — mirrors the `xtask infer` gate, whose
        // zero-type-error accept-parity property this preserves. The stdlib
        // bodies are checked once per change instead, by the `stdlib-bodies`
        // gate and `cargo test -p ty --test stdlib_bodies`
        // (`ty::stdlib_bodies`). A module
        // reached through two source roots (`add_module` returns the existing
        // id) is checked once, so its diagnostics are not printed twice.
        if check_ids.contains(&id) {
            continue;
        }
        check_ids.push(id);
        let is_entry = !dep_files.contains(&p)
            && match entry_module {
                Some(want) => n == want,
                None => n == "Main" || n.ends_with(".Main") || n == "main",
            };
        if is_entry {
            entry = Some(id);
        }
    }
    let parse_diags: Vec<diagnostics::Diagnostic> = parse_diags.into_values().flatten().collect();
    // `FileId → source text` for every checked app module — feeds the Elm-style
    // renderer (`Diagnostic::render_cli`) so each Sky-frontend diagnostic shows
    // its offending source line + caret instead of a flat `[code] message`. A
    // diagnostic span's `file.index()` is the module's `ModuleId` index, so the
    // map keys straight off `check_ids`.
    t_parse.end();
    // The facade uses the same FileId mapping and paths for every renderer.
    let sources = assembly_sources(&db, &check_ids, &path_map);

    // Halt on any app-module parse error BEFORE entry detection, typecheck,
    // lower, and emit — a syntactically broken module can never be soundly
    // lowered, and reporting the parse error is more actionable than a
    // downstream "no entry module named Main" / type-clash message.
    if !parse_diags.is_empty() {
        return Err(render_diags(&parse_diags, &sources));
    }
    let Some(entry) = entry else {
        return Err(match entry_module {
            Some(want) => format!("no entry module named {want}"),
            None => "no entry module named Main".to_string(),
        }
        .into());
    };

    if progress {
        println!("-- Canonicalising");
        println!("   Names resolved");
        println!("-- Type Checking");
    }

    // ---- typecheck (accept/reject gate) ----
    // `sky check ≡ sky build` (CLAUDE.md §8): an ill-typed program the oracle
    // rejects MUST NOT reach lowering/emit. `ty::check_modules` was previously
    // wired only into the LSP + the `xtask infer/reject` gates, so the shipped
    // CLI pipeline accepted programs like `1 + "x"` and emitted Go that panics at
    // runtime. Gate on TYPE-ERROR diagnostics (the `[E2001]` unify-clash class —
    // proven zero across the accept corpus by `xtask infer`). A `Res::Foreign`
    // (Go-FFI) reference is typed from its pinned `skyType` — installed on the
    // db just below — so a program that uses an FFI `Result Error a` as its bare
    // payload is rejected here rather than crashing at run time.
    // Halt HERE — before `write_out` + `go build` — so the failure surfaces as a
    // check-time diagnostic. Name-resolution + exhaustiveness handling stays with
    // the existing lowering path; only the type-clash hole is closed here.
    // Load the pinned Go-FFI surface (doc 09) BEFORE type checking: the
    // checker types every Go-FFI reference from it (`SkyDb::ffi_fn`), and the
    // same registry feeds the lowering table below, so check and emit agree.
    // The committed `sky-ffi/` directory is preferred; the oracle's gitignored
    // `.skycache/` cache is the fallback so a project that hasn't yet migrated
    // to the committed layout still builds. Absent both → an empty table (no
    // FFI), and a Go-FFI reference then stays flexible in the checker while
    // lowering refuses it with a `sky install` hint.
    let registry = load_ffi_surface(example_dir);
    let mut surface = ffi_type_surface(&registry);
    let mut trust = ffi_trust(&db, repo_root, example_dir, &check_ids);
    trust.packages = registry_package_names(&db, &registry_files);
    surface.set_trust(trust);
    // No DB-backed text reference may span this input mutation. Recreate
    // the small diagnostic facade afterward against the same source handles.
    drop(sources);
    db.set_ffi_surface(std::sync::Arc::new(surface));
    let sources = assembly_sources(&db, &check_ids, &path_map);
    let t_check = crate::timings::phase("canonicalise + typecheck");
    let counters_start = ty::counters::snapshot();
    crate::timings::count_type_check();
    let mut checked = check_modules_profiled(&db, &check_ids);
    t_check.end();
    let counters_checked = ty::counters::snapshot();
    crate::timings::note(format!(
        "typecheck counters: {}",
        counters_checked.since(&counters_start)
    ));
    // Since v0.27.0 a fetched `.skydeps` package is checked like the project's
    // own code (it was trusted before). A diagnostic in one says so and links
    // the migration entry.
    for d in &mut checked.diagnostics {
        if d.labels
            .iter()
            .any(|l| registry_mods.contains(&l.span.file.index()))
        {
            let note = format!(
                "this file is a fetched package (`.skydeps`): since v0.27.0 a package is \
                 type-checked with your code and has no `Sky.Ffi`. Update the package, or ask \
                 its author for a v0.27.0 release. {}",
                crate::migration_see("registry-packages-are-checked")
            );
            d.suggestion = Some(match d.suggestion.take() {
                Some(s) => format!("{s}\n{note}"),
                None => note,
            });
        }
    }
    // Ambiguity (`[E1012]`) is reported BEFORE the type gate, because it is the
    // CAUSE and any type error under it is the consequence. When a bare name is
    // bound by two imports, the resolver still has to hand lowering one of them
    // so resolution stays total — and whichever it picks, the use site may then
    // fail to unify. Reporting that clash would tell the user their types are
    // wrong when the real defect is that the compiler could not tell which of two
    // `length`s they meant. Measured, not reasoned: `import Sky.Core.String
    // exposing (..)` + `import Sky.Core.List exposing (..)` with a bare `length`
    // printed `[E2001] type mismatch: List _ vs String` and never mentioned the
    // ambiguity. The other `[E1xxx]` name errors keep their existing position
    // after the type gate — only the cause/consequence inversion is fixed here.
    //
    // `[E1013]` (an `exposing (T(..))` on an OPAQUE type — the module publishes
    // the type but not its constructors) is hoisted for the SAME reason: the
    // resolver binds no constructor, so a bare `Custom`/`Foo` in the importer
    // falls through to an unrelated same-named constructor elsewhere in scope
    // (e.g. `Std.Ui`'s `Custom Int Int`), and the type error that follows is the
    // consequence. Reporting `Int -> Breakpoint vs Provider` would hide that the
    // real defect is asking for constructors the module keeps private.
    let causes: Vec<diagnostics::Diagnostic> = checked
        .diagnostics
        .iter()
        .filter(|d| {
            d.severity == diagnostics::Severity::Error
                && (d.code.0 == "E1012" || d.code.0 == "E1013" || d.code.0 == "E1017")
        })
        .cloned()
        .collect();
    if !causes.is_empty() {
        return Err(render_diags(&causes, &sources));
    }
    // `[E1015]` (a module exposes a name it does not define) is a CAUSE too: an
    // importer's reference to the dangling name no longer resolves, and any type
    // error around it is the consequence. Report the whole name-error band (the
    // `[E1015]` at the clause plus the `[E1001]`s at each use site) ahead of the
    // type gate.
    if checked
        .diagnostics
        .iter()
        .any(|d| d.severity == diagnostics::Severity::Error && d.code.0 == "E1015")
    {
        let ds: Vec<diagnostics::Diagnostic> = checked
            .diagnostics
            .iter()
            .filter(|d| d.severity == diagnostics::Severity::Error && d.code.0.starts_with("E1"))
            .cloned()
            .collect();
        return Err(render_diags(&ds, &sources));
    }
    // An unresolved TYPE reference (`[E1001]` in an annotation) is a CAUSE too.
    // The checker still needs a type at that site, and a name the resolver
    // could not bind falls back to a bare nominal, which the type world may
    // expand to an unrelated alias of the same name. Measured: `p0 :
    // Geo.Shape.Point` under a plain `import Geo.Shape` (the qualifier is
    // `Shape`) reported `[E2001] type mismatch: Int vs Float`, the stdlib
    // `Std.Ui.Canvas.Point`, and never the undefined name. Report the
    // unresolved type names ahead of the type gate.
    let unresolved_types: Vec<String> = check_ids
        .iter()
        .flat_map(|m| {
            hir::SkyDb::resolve(&db, *m)
                .class_a
                .iter()
                .filter(|c| c.kind == hir::RefKind::Type)
                .map(|c| match &c.qualifier {
                    Some(q) => format!("{q}.{}", c.name),
                    None => c.name.clone(),
                })
                .collect::<Vec<_>>()
        })
        .chain(
            // An unqualified type name declared nowhere (`ty::undefined_types`).
            ty::undefined_types(&db, &check_ids)
                .into_iter()
                .map(|(_, n, _)| n.as_str().to_string()),
        )
        .collect();
    if !unresolved_types.is_empty() {
        let ds: Vec<diagnostics::Diagnostic> = checked
            .diagnostics
            .iter()
            .filter(|d| {
                d.severity == diagnostics::Severity::Error
                    && d.code.0 == "E1001"
                    && unresolved_types.iter().any(|n| {
                        let m = format!("Undefined name: {n}");
                        d.message == m || d.message.starts_with(&format!("{m}. "))
                    })
            })
            .cloned()
            .collect();
        if !ds.is_empty() {
            return Err(render_diags(&ds, &sources));
        }
    }
    if checked.type_errors > 0 {
        // Select by the type-error BAND (`E2…`), not by an enumerated allowlist.
        // The allowlist that used to sit here (`E2001 || E2007`) was a
        // silent-failure generator: `type_errors > 0` decides that the build
        // FAILS, while this filter decides what the user is TOLD. The first new
        // code in the band — `[E2008]`, the unsupported-`Dict`-key check — made
        // `sky check` exit 1 with a completely EMPTY message. Measured, not
        // reasoned: that is exactly what it did before this line changed. Every
        // producer of `CheckOutput::type_errors` codes in the `E2…` band
        // (`ty::check`), so band membership is the honest predicate, and a
        // future `[E2009]` cannot reintroduce the hole.
        //
        // The name-error band (`E1…`) goes with it. A name the resolver could
        // not bind is a CAUSE: the type checker gives it a fresh type, and the
        // type error that follows (an `[E2015]` bind line that cannot choose
        // its `andThen`, a mismatch elsewhere in the module) is never a reason
        // to drop it. Before this, one unrelated `[E2001]` hid every
        // `[E1001] Undefined name` of the build (#342).
        let ds: Vec<diagnostics::Diagnostic> = checked
            .diagnostics
            .iter()
            .filter(|d| {
                d.severity == diagnostics::Severity::Error
                    && (d.code.0.starts_with("E1") || d.code.0.starts_with("E2"))
            })
            .cloned()
            .collect();
        return Err(render_diags(&ds, &sources));
    }
    // Name-resolution rejections (the `[E1xxx]` class over the checked app
    // modules): undefined names (`[E1001]`), duplicate top-level definitions
    // (`[E1002]`), non-linear patterns / duplicate binders (`[E1003]`), and
    // user ADTs/aliases shadowing a Prelude name (`[E1004]`). The oracle rejects
    // each (some only at `go build`: "x redeclared", "no new variables on left
    // side of :="; the shadow class at canonicalise time). Halt HERE — before
    // lower/emit — so a program Go would refuse, or that shadows the Prelude,
    // never reaches codegen (`sky check ≡ sky build`, CLAUDE.md §8). `check_ids`
    // is app-code only, so the canonical stdlib that legitimately defines
    // `Maybe`/`Result`/… is never gated. Undefined names are additionally
    // caught by the lowering `class_a` path (all modules), which stays intact.
    if checked.name_errors > 0 {
        let ds: Vec<diagnostics::Diagnostic> = checked
            .diagnostics
            .iter()
            .filter(|d| d.severity == diagnostics::Severity::Error && d.code.0.starts_with("E1"))
            .cloned()
            .collect();
        return Err(render_diags(&ds, &sources));
    }
    // Exhaustiveness gate (`[E3001]`): Sky treats a non-exhaustive `case` as a
    // HARD error (stronger than GHC-as-configured — self-host R1-D3, doc 06
    // §Exhaustiveness). The Haskell oracle rejects such a program at exit 1; the
    // Rust CLI must match, else a program that "compiles" panics at runtime the
    // moment the missing arm is hit (violates `sky check ≡ sky build` + "if it
    // compiles it works"). `exhaustive.rs` is conservative — it only forces
    // coverage on ADT/Bool heads and a wildcard/var/alias head suppresses — so
    // this gate cannot over-reject an exhaustive match. Gate on the E3001
    // diagnostics directly; the `exhaustiveness_warnings` counter (a separate
    // axis from `type_errors`, which the `infer` accept-parity gate counts) is
    // left untouched.
    let exhaustive_diags: Vec<diagnostics::Diagnostic> = checked
        .diagnostics
        .iter()
        .filter(|d| d.code.0 == "E3001")
        .map(as_build_error)
        .collect();
    if !exhaustive_diags.is_empty() {
        return Err(render_diags(&exhaustive_diags, &sources));
    }
    // Reporting-only owned type trees are not consumed by lowering or the
    // later split. Release them before configuration/GoIR allocations begin;
    // keep the check verdict and diagnostics for LoadedProgram unchanged.
    release_checker_report_types(&mut checked);
    if progress {
        println!("   Types OK ({} module(s))", check_ids.len());
        println!("-- Generating Go");
    }

    // ---- lower + emit ----
    let mut cfg = read_sky_toml_config(&example_dir.join("sky.toml"));
    // Captured before `cfg` is moved into the lowering config — used after the
    // emit to report a `[database] driver` that contradicts its DSN.
    let db_driver_diag = db_driver_conflict(cfg.db_driver.as_deref(), cfg.db_dsn.as_deref());
    // Captured for the same reason as `db_driver_diag`: `cfg` is moved into the
    // lowering config below, and these are reported after the emit.
    let unknown_keys = cfg.unknown_config_keys.clone();
    // A recognised key the build no longer honours (`[security] csrf`).
    let ignored_keys = ignored_config_key_warnings(&cfg.present_runtime_config_keys);
    // The legacy→`withX` migration LIST for this project (design §8.2): computed
    // from the runtime keys the parser actually saw, mapped through the ONE
    // migration table. Captured before `cfg` is moved. Self-extinguishing —
    // `None` once no migratable key remains, so a clean project prints nothing.
    let migration_hint = crate::config_migration::migration_hint(&cfg.present_runtime_config_keys);
    // The lowering half of the Go-FFI surface loaded before the type check.
    cfg.ffi = build_ffi_table(&registry);
    // Authoritative kernel arities, scanned from the runtime `rt.*` param counts
    // (`abi_guard::runtime_arities`, cached once per process). The lowerer uses
    // these to eta-expand partially-applied kernels correctly — the curried HM
    // type over-counts for function-returning kernels, so the runtime symbol's
    // actual parameter count is the only sound arity source.
    cfg.kernel_arity = crate::abi_guard::runtime_arities(repo_root).clone();
    // The subset of kernel symbols whose Go func is VARIADIC — the one case the
    // param scan above mis-counts. A kernel ALIAS backed by one of these takes
    // its currying arity from the declared Sky signature instead (see
    // `LowerConfig.variadic_kernels`); every non-variadic alias keeps the scan.
    cfg.variadic_kernels = crate::abi_guard::runtime_variadic_kernels(repo_root).clone();
    // Single-use CLI assembly runs the exact lower+emit computation directly.
    // Per-def/world/resolve queries remain memoised; incremental consumers keep
    // the Stage-E tracked go_program wrapper and its complete dependency DAG.
    // This CLI does not retain a second complete source/config in that memo.
    // The Std.Ai device slots (`Endpoint.withDevice`): rooted and registered
    // by the lowering (`LowerConfig.device_slots`). A misuse is a build error
    // (ai_slots::device_slots_for_entry). A generated Sky.Spa half is checked
    // without the cross-half rule, and only the server half registers slots:
    // the client half runs in the browser and holds none.
    {
        let generated = is_spa_generated_project(example_dir);
        let (device_slots, device_errors) = crate::ai_slots::device_slots_for_entry(
            example_dir,
            extra_dirs,
            entry_module.unwrap_or("Main"),
            !generated,
        );
        if !device_errors.is_empty() {
            return Err(device_errors.join("\n").into());
        }
        if !generated || spa_role(example_dir).as_deref() == Some("backend") {
            cfg.device_slots = device_slots
                .into_iter()
                .map(|d| (d.module, d.binding, d.slot))
                .collect();
        }
    }
    // The `Origin.fromEnv "<literal>"` variables `main` checks at start-up
    // (origin_env.rs), in the modules the entry reaches. Never in a client
    // half of a Sky.Spa split or a wasm build: a browser has no environment.
    {
        let generated = is_spa_generated_project(example_dir);
        if !generated || spa_role(example_dir).as_deref() == Some("backend") {
            let reached: std::collections::BTreeSet<String> = crate::ai_slots::reached_sources(
                example_dir,
                extra_dirs,
                entry_module.unwrap_or("Main"),
            )
            .into_iter()
            .map(|(name, _, _)| name)
            .collect();
            let modules: Vec<base::ModuleId> = check_ids
                .iter()
                .copied()
                .filter(|m| reached.contains(hir::SkyDb::module_name(&db, *m)))
                .collect();
            cfg.origin_envs = crate::origin_env::startup_names(&db, &check_ids, &modules);
        }
    }
    // The checked program, for a caller that does not build it (a Sky.Spa
    // split). Every gate above has run; the lowering below has not.
    if until == Until::Checked {
        drop(cfg);
        let credential_warnings = credential_warnings(&db, example_dir, &split_check_ids, &sources)
            .into_iter()
            .map(|(_, located)| located)
            .collect();
        drop(sources);
        let loaded = LoadedProgram {
            db,
            split_entry,
            split_check_ids,
            checked,
            checked_ids: check_ids,
            reusable_for_split: !has_sky_dependencies
                && extra_dirs.is_empty()
                && matches!(scope, AppScope::All),
            credential_warnings,
        };
        return Ok((None, loaded));
    }
    let t_lower = crate::timings::phase("lower + emit Go");
    if is_spa_generated_project(example_dir)
        && canonical_stdlib_sources.iter().all(|(name, source)| {
            hir::SkyDb::module_by_name(&db, name).is_some_and(|m| db.source_file(m) == *source)
        })
        && hir::SkyDb::module_ids(&db).iter().all(|m| {
            let name = hir::SkyDb::module_name(&db, *m);
            !(name.starts_with("Sky.") || name.starts_with("Std.")) || stdlib_names.contains(name)
        })
    {
        cfg.trusted_private_modules = canonical_stdlib_sources
            .iter()
            .filter_map(|(name, _)| hir::SkyDb::module_by_name(&db, name))
            .collect();
        // Same source-identity gate as codec capsules. Keep the grant as
        // resolved DefIDs, never a project setting or editable helper name.
        for (module_name, names) in [
            (
                "Std.Spa",
                &[
                    "app",
                    "config",
                    "withRoutes",
                    "withNotFound",
                    "withOnNavigate",
                    "withHead",
                    "withDocument",
                    "withModelDecoder",
                    "withModelEncoder",
                    "withPersistProtectedFields",
                    "withPersistDecoder",
                    "withPersistSeedFields",
                    "withPersistExcludeFields",
                    "withHoldFree",
                    "withLatestRpcNames",
                    "withGuard",
                ][..],
            ),
            (
                "Sky.Core.List",
                &[
                    "map",
                    "indexedMap",
                    "filter",
                    "filterMap",
                    "concatMap",
                    "any",
                    "all",
                    "foldl",
                    "foldr",
                    "length",
                    "isEmpty",
                    "reverse",
                    "take",
                    "drop",
                    "append",
                    "concat",
                ][..],
            ),
            ("Sky.Core.Maybe", &["map", "andThen", "withDefault"][..]),
            ("Sky.Core.Result", &["withDefault"][..]),
            (
                "Sky.Core.Char",
                &["isAlpha", "isDigit", "isAlphaNum", "toLower", "toUpper"][..],
            ),
            (
                "Sky.Core.Regex",
                &[
                    "fromString",
                    "never",
                    "contains",
                    "find",
                    "findMatch",
                    "replace",
                    "replaceWith",
                ][..],
            ),
            ("Std.Ui", &["onPseudo"][..]),
            (
                "Sky.Core.String",
                &[
                    "fromInt",
                    "fromFloat",
                    "length",
                    "isEmpty",
                    "join",
                    "split",
                    "replace",
                    "slice",
                    "toUpper",
                    "toLower",
                    "trim",
                    "trimStart",
                    "trimEnd",
                    "reverse",
                    "append",
                    "concat",
                    "contains",
                    "startsWith",
                    "endsWith",
                    "padLeft",
                    "padRight",
                    "left",
                    "right",
                    "dropLeft",
                    "dropRight",
                    "toInt",
                    "toFloat",
                    "toList",
                    "fromList",
                ][..],
            ),
            (
                "Sky.Core.Math",
                &["abs", "min", "max", "round", "floor", "ceil"][..],
            ),
        ] {
            if let Some(module) = hir::SkyDb::module_by_name(&db, module_name) {
                for name in names {
                    cfg.trusted_view_memo.push((
                        module_name.into(),
                        (*name).into(),
                        hir::SkyDb::intern_def(
                            &db,
                            module,
                            &base::Name::new(name),
                            hir::DefKind::Value,
                        ),
                    ));
                }
            }
        }
        if let Some(module) = hir::SkyDb::module_by_name(&db, "Std.Codec") {
            cfg.trusted_auto_codec = Some((
                hir::SkyDb::intern_def(
                    &db,
                    module,
                    &base::Name::new("toJson"),
                    hir::DefKind::Value,
                ),
                hir::SkyDb::intern_def(&db, module, &base::Name::new("auto"), hir::DefKind::Value),
            ));
        }
    }
    // Generated typed codecs (lower/auto_codec.rs) on every target: the roots
    // are the canonical Std.Codec.auto / autoCamel, granted only while the
    // canonical stdlib source namespace is intact (the same source-identity
    // test as the Sky.Spa capsules above). The runtime re-verifies every
    // registered shape against its own field plan.
    if canonical_stdlib_sources.iter().all(|(name, source)| {
        hir::SkyDb::module_by_name(&db, name).is_some_and(|m| db.source_file(m) == *source)
    }) && hir::SkyDb::module_ids(&db).iter().all(|m| {
        let name = hir::SkyDb::module_name(&db, *m);
        !(name.starts_with("Sky.") || name.starts_with("Std.")) || stdlib_names.contains(name)
    }) {
        if let Some(module) = hir::SkyDb::module_by_name(&db, "Std.Codec") {
            let def = |n: &str| {
                hir::SkyDb::intern_def(&db, module, &base::Name::new(n), hir::DefKind::Value)
            };
            cfg.auto_codec_roots = Some((def("auto"), def("autoCamel")));
        }
    }
    for (name, source) in &canonical_stdlib_sources {
        if matches!(name.as_str(), "Std.Decimal" | "Std.Money" | "Std.I18n") {
            if let Some(module) = hir::SkyDb::module_by_name(&db, name) {
                if db.source_file(module) == *source {
                    cfg.trusted_builtin_adt_modules.insert(module);
                }
            }
        }
    }
    cfg.coverage = coverage.is_some();
    cfg.coverage_hits = coverage.is_some_and(|c| c.hits);
    // A build that drops the db after this lowering keeps no per-def memo.
    cfg.one_shot = until == Until::Emit;
    let mut prog = single_use_go_program(&db, entry, cfg);
    if !prog.entry_ok {
        return Err("lowering found no entry `main`".into());
    }
    // Hard lowering errors (e.g. a call to a Go-FFI function with no callable
    // wrapper) mean the emitted Go would not build. Abort here — before writing
    // sky-out and invoking `go build` — so the failure surfaces as a check-time
    // diagnostic, upholding the `sky check ≡ sky build` invariant.
    if !prog.errors.is_empty() {
        // One diagnostic per lowering error. The rendered text joins them with
        // a newline, exactly as the single joined note did before.
        return Err(BuildFailure {
            diagnostics: prog
                .errors
                .iter()
                .map(|e| locate_lowering(e, diagnostics::Severity::Error, &sources))
                .collect(),
        });
    }
    // The owned result carries exactly the source that passed lowering.
    // Transfer its allocation into Emitted rather than cloning it again.
    let source = prog
        .source
        .take()
        .ok_or_else(|| "lowering produced no Go source".to_string())?;
    // ABI-symbol guard: reject any emitted `rt.X` the runtime does not export
    // BEFORE `go build`, so a codegen hole surfaces as a clean `[E4005]`
    // diagnostic instead of a confusing `undefined: rt.X` Go error. Upholds
    // `sky check ≡ sky build` and is the structural lock for codegen holes.
    let abi_diags =
        crate::abi_guard::check_abi_symbols(&source, crate::abi_guard::runtime_exports(repo_root));
    t_lower.end();
    crate::timings::note(format!(
        "lower counters: {}",
        ty::counters::snapshot().since(&counters_checked)
    ));
    if !abi_diags.is_empty() {
        return Err(render_diags(&abi_diags, &sources));
    }
    // A `[database] driver` that contradicts the DSN it sits beside is reported
    // here rather than silently ignored — the key was decorative before this
    // (nothing read the `DB_DRIVER` it used to emit), so `driver = "postgres"`
    // next to `./app.db` opened SQLite without a word.
    // Lowering warnings carry the span of the node being lowered; resolve them
    // now, while the sources are at hand. `warnings` keeps the plain messages
    // (every consumer of `BuildReport::warnings` reads text).
    let mut located_warnings: Vec<(String, diagnostics::Reported)> = prog
        .warnings
        .iter()
        .map(|w| {
            (
                w.message.clone(),
                locate_lowering(w, diagnostics::Severity::Warning, &sources),
            )
        })
        .collect();
    let mut warnings: Vec<String> = prog.warnings.iter().map(|w| w.message.clone()).collect();
    // A credential held as a `String` (`[E2021]`, `credential_lint.rs`): the
    // project's own modules only, never a generated Sky.Spa leg (its sources
    // are the split's, not the user's).
    for (message, located) in credential_warnings(&db, example_dir, &split_check_ids, &sources) {
        located_warnings.push((message.clone(), located));
        warnings.push(message);
    }
    if let Some(w) = db_driver_diag {
        warnings.push(w);
    }
    // Same principle, applied to every runtime config section: a key that is
    // honoured by nothing is reported, not dropped.
    warnings.extend(unknown_config_keys(&unknown_keys));
    warnings.extend(ignored_keys);
    // A path dependency that moved under us (module path changed, sources newer
    // than the generated FFI surface) is reported, not silently built stale.
    warnings.extend(crate::path_deps::drift_warnings(example_dir));
    // A surface generated by another sky (a different surface format) may be
    // wrong in ways the build cannot see; the build re-inspects only a local
    // path dependency whose API changed, so it names the surface and the verb
    // that regenerates it.
    warnings.extend(outdated_surface_warnings(example_dir));
    warnings.extend(undeclared_surface_warnings(example_dir));
    let coverage_map = coverage.map(|c| {
        coverage_map_json(
            &db,
            &prog.coverage_points,
            &prog.coverage_marks,
            &path_map,
            &source_kinds,
            c.go_cover,
        )
    });
    // The `[E2021]` warnings, for a caller that splits this program and
    // prints the app's warnings itself (`LoadedProgram::credential_warnings`).
    let credential_found: Vec<diagnostics::Reported> = located_warnings
        .iter()
        .filter(|(m, _)| m.starts_with("[E2021]"))
        .map(|(_, r)| r.clone())
        .collect();
    let emitted = Emitted {
        source,
        registry,
        ffi_used: prog.ffi_used,
        warnings,
        located_warnings,
        migration_hint,
        console_needed: prog.console_needed,
        coverage_map,
    };
    let loaded = LoadedProgram {
        db,
        split_entry,
        split_check_ids,
        // Reporting types were released before lowering; preserve the verdict
        // and diagnostics for the split over this same database.
        checked,
        checked_ids: check_ids,
        // Only the plain load (no extra source roots, the whole app) builds
        // the db `load_source_db` builds.
        reusable_for_split: !has_sky_dependencies
            && extra_dirs.is_empty()
            && matches!(scope, AppScope::All),
        credential_warnings: credential_found,
    };
    Ok((Some(emitted), loaded))
}

/// Where a project module comes from, for a coverage report, by its display
/// path: a Sky dependency, a test (under `tests/`, or outside the project like
/// the test runner's generated entry), else the app.
fn coverage_source_kind(shown: &str, dependency: bool) -> crate::coverage::SourceKind {
    if dependency {
        crate::coverage::SourceKind::Dependency
    } else if shown.starts_with("tests/")
        || shown.starts_with("..")
        || Path::new(shown).is_absolute()
    {
        crate::coverage::SourceKind::Test
    } else {
        crate::coverage::SourceKind::App
    }
}

/// The coverage map of a coverage build (`coverage::MAP_FILE`): each point
/// located at its Sky file and line. A project module is named by its display
/// path; a stdlib module by its module path (`Sky/Core/List.sky`).
fn coverage_map_json(
    db: &skydb::SkyDatabase,
    points: &[lower::coverage::CovPoint],
    marks: &[skydb::MarkPos],
    path_map: &std::collections::HashMap<base::FileId, String>,
    source_kinds: &std::collections::HashMap<base::FileId, crate::coverage::SourceKind>,
    go_cover: bool,
) -> String {
    let modules: std::collections::HashMap<u32, base::ModuleId> = hir::SkyDb::module_ids(db)
        .into_iter()
        .map(|m| (m.index(), m))
        .collect();
    let locate = |sp: base::Span| -> Option<crate::coverage::SkyLocation> {
        let m = *modules.get(&sp.file.index())?;
        let text = db.source_file(m).text(db);
        let bytes = text.as_bytes();
        // A span can start with the whitespace before its node.
        let mut at = (sp.range.0 as usize).min(bytes.len());
        let end = (sp.range.1 as usize).min(bytes.len());
        while at < end && bytes[at].is_ascii_whitespace() {
            at += 1;
        }
        let line = bytes[..at].iter().filter(|b| **b == b'\n').count() as u32 + 1;
        let (file, source) = match path_map.get(&sp.file) {
            Some(p) => (
                p.clone(),
                source_kinds
                    .get(&sp.file)
                    .copied()
                    .unwrap_or(crate::coverage::SourceKind::App),
            ),
            None => (
                format!("{}.sky", hir::SkyDb::module_name(db, m).replace('.', "/")),
                crate::coverage::SourceKind::Stdlib,
            ),
        };
        Some(crate::coverage::SkyLocation {
            file,
            line,
            offset: at as u32,
            source,
        })
    };
    let mut map = crate::coverage::build_map(points, marks, &locate);
    map.go_cover = go_cover;
    map.to_json()
}

/// Resolve a lowering diagnostic against the build's sources. A leading
/// `[E2007]`-style code becomes `code`; the span (the expression being lowered,
/// else the def's name) becomes `file` + `range` when it falls in an app
/// module. The human rendering is `path:line:col: message` when located, the
/// bare message otherwise, so the text mode shows where it happened too.
fn locate_lowering(
    d: &lower::LowerDiag,
    severity: diagnostics::Severity,
    sources: &dyn diagnostics::SourceProvider,
) -> diagnostics::Reported {
    let (code, message) = match d.message.strip_prefix('[').and_then(|r| r.split_once(']')) {
        Some((c, rest)) if c.starts_with('E') && c[1..].chars().all(|ch| ch.is_ascii_digit()) => {
            (Some(c.to_string()), rest.trim_start().to_string())
        }
        _ => (None, d.message.clone()),
    };
    let mut r = diagnostics::Reported::plain(severity, diagnostics::Origin::Sky, message.clone());
    r.code = code;
    if let Some(sp) = d.span {
        if let (Some(path), Some(text)) = (sources.path(sp.file), sources.text(sp.file)) {
            // An expression node's span can start with the whitespace before
            // it; the range starts at the expression itself.
            let mut sp = sp;
            let bytes = text.as_bytes();
            while sp.range.0 < sp.range.1
                && bytes
                    .get(sp.range.0 as usize)
                    .is_some_and(|b| b.is_ascii_whitespace())
            {
                sp.range.0 += 1;
            }
            let range = diagnostics::span_range(text, sp);
            r.rendered = format!(
                "{path}:{}:{}: {}",
                range.start.line + 1,
                range.start.character + 1,
                d.message
            );
            r.file = Some(path.to_string());
            r.range = Some(range);
            return r;
        }
    }
    r.rendered = d.message.clone();
    r
}

/// Emit the Go source for an example without writing anything or running
/// `go build`. Used by the reproducibility gate (`xtask repro`), which runs this
/// in a fresh process per sample so any `HashMap`/`HashSet` iteration that
/// reaches emitted output surfaces as a byte diff across runs (L4).
pub fn emit_example_source(repo_root: &Path, example_dir: &Path) -> Result<String, String> {
    assemble_and_emit(repo_root, example_dir)
        .map(|e| e.source)
        .map_err(|f| f.render())
}

/// The lowering WARNINGS for an example, without writing anything or running
/// `go build` — the same list [`build_example`] surfaces on `BuildReport`.
/// Lets a regression test pin a lint's exact firing surface (both that it does
/// fire on the shape it exists for, and that it does NOT on a shape it used to
/// cry wolf on) in seconds, without a Go toolchain.
pub fn emit_example_warnings(repo_root: &Path, example_dir: &Path) -> Result<Vec<String>, String> {
    assemble_and_emit(repo_root, example_dir)
        .map(|e| e.warnings)
        .map_err(|f| f.render())
}

/// The front half of a build (parse → resolve → type → lower → emit), with no
/// write and no `go build`: the error diagnostics it stops on, in the user's
/// own source coordinates, or empty when it passes. `sky build` runs it on a
/// Sky.Spa entry BEFORE the auto-split, so an error in the app is reported
/// against `src/…` rather than against the generated split projects.
pub fn front_half_errors(
    repo_root: &Path,
    example_dir: &Path,
    entry_module: Option<&str>,
) -> Vec<diagnostics::Reported> {
    match assemble_and_emit_with(
        repo_root,
        example_dir,
        &[],
        entry_module,
        false,
        AppScope::All,
        None,
    ) {
        Ok(_) => Vec::new(),
        Err(f) => f.diagnostics,
    }
}

/// [`front_half_errors`], keeping what it loaded: on success, the checked
/// program, which `spa_split::generate_with` analyses instead of loading and
/// type-checking the app again. The diagnostics on failure are the same values
/// [`front_half_errors`] returns.
pub fn front_half_loaded(
    repo_root: &Path,
    example_dir: &Path,
    entry_module: Option<&str>,
) -> Result<LoadedProgram, Vec<diagnostics::Reported>> {
    front_half_until(repo_root, example_dir, entry_module, Until::EmitKeep)
}

/// [`front_half_loaded`] without the lowering: parse, resolve, type check,
/// the exhaustiveness gate and the device-slot errors, then the checked
/// program. A Sky.Spa build calls it before the split, which generates the
/// two legs that each lower themselves (#350, cause 6). An error only the
/// lowering finds is then found by a leg; the build reruns
/// [`front_half_errors`] on the app before it reports a failed split or leg,
/// so such an error is still reported at the user's own line, as before.
pub fn front_half_checked(
    repo_root: &Path,
    example_dir: &Path,
    entry_module: Option<&str>,
) -> Result<LoadedProgram, Vec<diagnostics::Reported>> {
    front_half_until(repo_root, example_dir, entry_module, Until::Checked)
}

fn front_half_until(
    repo_root: &Path,
    example_dir: &Path,
    entry_module: Option<&str>,
    until: Until,
) -> Result<LoadedProgram, Vec<diagnostics::Reported>> {
    match assemble_and_emit_loaded(
        repo_root,
        example_dir,
        &[],
        entry_module,
        false,
        AppScope::All,
        None,
        until,
    ) {
        Ok((emitted, loaded)) => {
            drop(emitted);
            Ok(loaded)
        }
        Err(f) => Err(f.diagnostics),
    }
}

/// The syntax errors (`[E0001]`) of one source text, resolved for output under
/// `display_path`. `sky fmt` reads it: a file that does not parse is an error,
/// never "already formatted" (F-8). At most [`MAX_PARSE_ERRORS_PER_FILE`] are
/// returned, then one line counting the rest (F-15).
pub fn parse_errors(src: &str, display_path: &str) -> Vec<diagnostics::Reported> {
    let parsed = syntax::parse(src, base::FileId(0));
    let mut diags: Vec<diagnostics::Diagnostic> = parsed
        .errors()
        .iter()
        .filter(|d| d.severity == diagnostics::Severity::Error)
        .cloned()
        .collect();
    if diags.is_empty() && parsed.error_node_count() > 0 {
        diags.push(diagnostics::Diagnostic::error(
            "E0001",
            "PARSE ERROR: unstructured input (recovered ERROR node)".to_string(),
        ));
    }
    let diags = cap_parse_errors(diags);
    let text: std::collections::HashMap<base::FileId, String> =
        [(base::FileId(0), src.to_string())].into_iter().collect();
    let paths: std::collections::HashMap<base::FileId, String> =
        [(base::FileId(0), display_path.to_string())]
            .into_iter()
            .collect();
    let sources = CliSources {
        text: &text,
        paths: &paths,
    };
    diags
        .iter()
        .map(|d| diagnostics::Reported::from_diagnostic(d, &sources))
        .collect()
}

/// The most parse errors reported for one file. A parser recovering from one
/// deep mistake (a 20,000-deep expression) used to report every recovery,
/// 19,746 diagnostics for one file (F-15).
pub const MAX_PARSE_ERRORS_PER_FILE: usize = 50;

/// Keep the first [`MAX_PARSE_ERRORS_PER_FILE`] parse errors and add one that
/// counts the rest.
fn cap_parse_errors(mut diags: Vec<diagnostics::Diagnostic>) -> Vec<diagnostics::Diagnostic> {
    if diags.len() > MAX_PARSE_ERRORS_PER_FILE {
        let rest = diags.len() - MAX_PARSE_ERRORS_PER_FILE;
        diags.truncate(MAX_PARSE_ERRORS_PER_FILE);
        diags.push(diagnostics::Diagnostic::error(
            "E0001",
            format!("{rest} more parse error(s) in this file are not shown"),
        ));
    }
    diags
}

/// Build one example directory, returning a structured report (never panics).
pub fn build_example(opts: &BuildOptions) -> BuildReport {
    build_inner(opts, &[], opts.entry_module.as_deref(), AppScope::All, None)
}

/// Like [`build_example`], but with extra source roots (e.g. the project's
/// `tests/` tree) and an explicit entry-module override — the shape `sky test`
/// needs. Same write + `go build` + optional run tail as [`build_example`].
pub fn build_project(
    opts: &BuildOptions,
    extra_dirs: &[PathBuf],
    entry_module: Option<&str>,
) -> BuildReport {
    build_inner(opts, extra_dirs, entry_module, AppScope::All, None)
}

/// Which of the project's own modules a build loads and checks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AppScope {
    /// Every module under the source root and the extra roots — `sky build`
    /// and `sky check` (an unreachable module with a type error still fails).
    All,
    /// Only the entry module and the project modules it imports, transitively.
    /// `sky test <suite>`: one suite is built with its imports, so a type
    /// error in ANOTHER suite under `tests/` does not stop it.
    EntryClosure,
}

/// [`build_project`] with an explicit [`AppScope`].
pub fn build_project_scoped(
    opts: &BuildOptions,
    extra_dirs: &[PathBuf],
    entry_module: Option<&str>,
    scope: AppScope,
) -> BuildReport {
    build_inner(opts, extra_dirs, entry_module, scope, None)
}

/// [`build_project_scoped`] as a coverage build (`sky test --coverage`): the
/// Go-IR records a coverage point per top-level definition and per `case`
/// arm, the build writes [`crate::coverage::MAP_FILE`] beside `main.go`, and
/// `go build` adds [`crate::go_cmd::COVER_FLAGS`]. The emitted `main.go` is
/// byte-identical to the ordinary build's.
pub fn build_project_coverage(
    opts: &BuildOptions,
    extra_dirs: &[PathBuf],
    entry_module: Option<&str>,
    scope: AppScope,
) -> BuildReport {
    build_inner(
        opts,
        extra_dirs,
        entry_module,
        scope,
        Some(crate::coverage::CoverageBuild {
            go_cover: true,
            hits: false,
        }),
    )
}

/// A build with the coverage instrumentation `coverage` asks for: the map
/// always, `go build -cover` when `go_cover`, and in-process counters
/// (`rt.CovHit`) when `hits` (the guided `sky fuzz` harness). `None` is
/// [`build_project_scoped`].
pub fn build_project_instrumented(
    opts: &BuildOptions,
    extra_dirs: &[PathBuf],
    entry_module: Option<&str>,
    scope: AppScope,
    coverage: Option<crate::coverage::CoverageBuild>,
) -> BuildReport {
    build_inner(opts, extra_dirs, entry_module, scope, coverage)
}

/// The project modules `entry` reaches through `import`, itself included. An
/// import that names no project module (the stdlib, a Sky dependency, a Go
/// package) ends the walk there. A module name loaded from two roots keeps
/// both copies, exactly as an unscoped build would see them.
fn entry_import_closure(
    db: &skydb::SkyDatabase,
    locals: Vec<(String, skydb::SourceFile, PathBuf)>,
    entry: &str,
) -> Vec<(String, skydb::SourceFile, PathBuf)> {
    let mut by_name: std::collections::HashMap<&str, Vec<skydb::SourceFile>> =
        std::collections::HashMap::new();
    for (n, file, _) in &locals {
        by_name.entry(n.as_str()).or_default().push(*file);
    }
    let mut reached: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut stack: Vec<String> = vec![entry.to_string()];
    while let Some(name) = stack.pop() {
        let Some(files) = by_name.get(name.as_str()) else {
            continue;
        };
        if !reached.insert(name) {
            continue;
        }
        for file in files {
            let parse = skydb::parse(db, *file);
            for imp in parse.tree().imports() {
                if let Some(n) = imp.name().map(|n| n.text()) {
                    if !reached.contains(&n) {
                        stack.push(n);
                    }
                }
            }
        }
    }
    locals
        .into_iter()
        .filter(|(n, _, _)| reached.contains(n))
        .collect()
}

fn build_inner(
    opts: &BuildOptions,
    extra_dirs: &[PathBuf],
    entry_module: Option<&str>,
    scope: AppScope,
    coverage: Option<crate::coverage::CoverageBuild>,
) -> BuildReport {
    let mut report = BuildReport::default();
    let out_dir = opts
        .out_dir_abs
        .clone()
        .unwrap_or_else(|| opts.example_dir.join(&opts.out_dir_name));

    // A resumed image (`crate::go_phase`): the first image of this process
    // emitted the Go, wrote every file beside it and printed its warnings,
    // then handed the `go build` to this fresh image. Start there.
    if let Some(plan) = crate::go_phase::take_plan(&out_dir) {
        match plan {
            Ok(c) => {
                report.emitted = true;
                report.go_dir = c.go_dir;
                return go_build_phase(opts, &out_dir, report, c.force_cgo, &c.stamp);
            }
            // No usable plan (a missing, corrupt or foreign one, or another
            // compiler wrote it): build the whole program here instead. It
            // costs this process's memory, never the build.
            Err(e) => eprintln!("sky build: note: {e}; building the whole program in this process"),
        }
    }

    let (source, registry, ffi_used, console_needed, coverage_map) = match assemble_and_emit_with(
        &opts.repo_root,
        &opts.example_dir,
        extra_dirs,
        entry_module,
        opts.progress,
        scope,
        coverage,
    ) {
        Ok(e) => {
            report.warnings = e.warnings;
            report.located_warnings = e.located_warnings;
            report.migration_hint = e.migration_hint;
            (
                e.source,
                e.registry,
                e.ffi_used,
                e.console_needed,
                e.coverage_map,
            )
        }
        Err(failure) => {
            report.note = failure.render();
            report.errors = failure.diagnostics;
            return report;
        }
    };

    // ---- write sky-out + materialise runtime ----
    // An explicit absolute output dir (scratch dir for synthesised-entry verbs
    // like `sky test`) wins; otherwise the conventional `<project>/<name>`
    // (`out_dir`, above).
    report.go_dir = Some(
        out_dir
            .strip_prefix(&opts.example_dir)
            .map(Path::to_path_buf)
            .unwrap_or_else(|_| out_dir.clone())
            .to_string_lossy()
            .replace('\\', "/"),
    );
    let t_write = crate::timings::phase("write sky-out (Go + runtime + ffi)");
    if let Err(e) = write_out(&opts.repo_root, &out_dir, &source, console_needed) {
        report.note = format!("write failed: {e}");
        return report;
    }
    // The coverage map beside main.go. Its presence is what makes `go build`
    // instrument the program (`run_go_build_once`), so an ordinary build
    // removes one an earlier coverage build left.
    let map_path = out_dir.join(crate::coverage::MAP_FILE);
    let wrote_map = match &coverage_map {
        Some(json) => std::fs::write(&map_path, json),
        None => match std::fs::remove_file(&map_path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        },
    };
    if let Err(e) = wrote_map {
        report.note = format!("write {}: {e}", map_path.display());
        return report;
    }
    if opts.progress {
        // Match the oracle's audit §3.4 contract: `Sky lowering succeeded` prints
        // once the Go is written, BEFORE `go build` runs; the CLI only prints
        // `Compilation successful` after `go build` returns 0.
        println!("   Wrote {}/main.go", out_dir.display());
        println!("Sky lowering succeeded");
    }
    // Materialise the Go wrapper for every FFI package the program actually
    // calls into `sky-out/rt/` (package rt), so `rt.Go_<Pkg>_<fn>T` resolves.
    if let Err(e) = materialise_ffi_bindings(&registry, &ffi_used, &out_dir) {
        report.note = format!("ffi binding copy failed: {e}");
        return report;
    }
    // The base go.mod copied from `runtime-go` pins the stdlib's deps but NOT
    // project-specific FFI packages (`sky add github.com/gorilla/mux`). A
    // materialised binding that imports such a package fails `go build` until the
    // module is a `require` + present in go.sum — inject those now.
    // Local Go path dependencies: `require` + `replace` into the go.mod that
    // `write_out` just rewrote from the runtime's copy. Re-applied on EVERY
    // build from sky.toml, so the wiring can never be lost. A failure here is
    // a failed build: `go build` would only fail later with a worse message.
    // The module graph `sky install` prepared for this project (go_graph.rs):
    // the build starts from it, so it needs no module the install did not
    // fetch, and every leg of the project uses the same versions.
    let recorded_graph = crate::go_graph::apply(&opts.example_dir, &opts.repo_root, &out_dir);
    if let Err(e) = crate::path_deps::apply_go_path_deps(&opts.example_dir, &out_dir) {
        report.note = e;
        return report;
    }
    if let Err(e) = inject_ffi_deps(
        &registry,
        &ffi_used,
        &out_dir,
        &opts.example_dir,
        recorded_graph.as_deref(),
        &mut report.warnings,
    ) {
        report.warnings.push(format!("ffi go.mod injection: {e}"));
    }
    report.emitted = true;

    // Embed committed migrations (db/migrations/*.json) into the binary so a
    // deployed `SKY_DB_OP=migrate ./app` self-migrates with no source tree. Emits
    // a tiny generated `embedded_migrations.go` beside main.go; best-effort (a
    // failure warns, never fails the build).
    if let Err(e) = write_embedded_migrations(&opts.example_dir, &out_dir) {
        report.warnings.push(format!("embed migrations: {e}"));
    }

    // Std.I18n: check the `[i18n]` catalogues with the runtime's own checker,
    // embed them, and record the Go build tags (`sky_i18n`, `sky_cldr_<tag>`).
    // NOT best-effort: a catalogue problem (E5001-E5008) fails `sky check`
    // and `sky build` before `go build` runs (i18n.rs).
    match crate::i18n::prepare(&opts.example_dir, &out_dir) {
        Ok(p) => report.warnings.extend(p.notes),
        Err(e) => {
            report.emitted = false;
            report.note = e;
            return report;
        }
    }

    // The Std.Ai slots the source names (`Endpoint.endpoint "chat"`), for the
    // startup report: a generated `ai_slots_gen.go` beside main.go, removed
    // when the project declares none (ai_slots.rs). Best-effort like the
    // migrations: a failure warns.
    // Scoped to what the entry imports: a slot only the AI pipeline
    // (`src/Ai.sky`) names is not the app's (ai_slots::discover_for_entry).
    let (mut slots, slot_problems) = crate::ai_slots::discover_for_entry(
        &opts.example_dir,
        extra_dirs,
        entry_module.unwrap_or("Main"),
    );
    // The client half of a Sky.Spa split runs in the browser, where no slot
    // is resolved (the Std.Ai kernels are server-side): it declares none, so
    // a client that shares a module with a slot still builds for wasm.
    if opts.wasm
        || (is_spa_generated_project(&opts.example_dir)
            && spa_role(&opts.example_dir).as_deref() != Some("backend"))
    {
        slots.clear();
    }
    report.warnings.extend(slot_problems);
    if let Err(e) = crate::ai_slots::write_go(&out_dir, &slots) {
        report.warnings.push(format!("ai slots: {e}"));
    }

    // The build identity (/_sky/buildinfo, the Console header) as generated Go
    // source beside main.go, so ANY `go build` of this directory carries it — a
    // manual cross-compile, a Dockerfile, a custom CI. Resolved at the user's
    // project root (or pinned there by the parent `sky` for a generated split /
    // Std.App leg); stable across no-change rebuilds (build_stamp.rs).
    //
    // A wasm client links a constant stamp instead (build_stamp::client_stamp):
    // nothing under GOOS=js reads it, and a per-commit value would change the
    // wasm bytes, and so its content-hashed name, on every commit.
    let stamp = if opts.wasm {
        crate::build_stamp::client_stamp()
    } else {
        crate::build_stamp::resolve_build_stamp(&opts.example_dir)
    };
    // A Sky.Spa SSR backend keeps the wasm name its last build linked: until
    // the new one arrives when its parent hands one over (spa_wasm_handoff.rs),
    // so a build whose frontend did not change links nothing new, and for good
    // when it is built on its own (`cd .split/backend && sky build`).
    let linked_wasm = kept_spa_wasm_name(&out_dir);
    if let Err(e) =
        crate::build_stamp::write_go_stamp_with(&out_dir, &stamp, linked_wasm.as_deref())
    {
        report.emitted = false;
        report.note = format!("write {}: {e}", crate::build_stamp::STAMP_GO_FILE);
        return report;
    }

    // `sky build --embed`: stage the PostgreSQL bundle and the `go:embed` that
    // links it. NOT best-effort — a `--embed` build that quietly produced a
    // binary with no database in it is the one outcome this flag must never
    // have, so a failure here fails the build before `go build` runs.
    if let Err(e) = write_postgres_bundle(opts.embed_bundle.as_deref(), &out_dir) {
        // `emitted` is cleared as well as noted: the Go is on disk, but the
        // binary this build would have produced is not the one that was asked
        // for, and the CLI's "emitted" path goes on to report `go build`
        // results. A `--embed` build that cannot stage its bundle has failed.
        report.emitted = false;
        report.note = e;
        return report;
    }

    // ---- go build (two-phase cgo detection + bounded) ----
    // Prefer static binaries (CGO_ENABLED=0) so the common pure-Go app ships
    // without libSystem/CoreFoundation/Security dylib deps; retry with cgo when
    // the static build fails (an FFI package that needs cgo links on the retry).
    // A Sky.Webview program flips STRAIGHT to cgo on the first attempt — its
    // `webview_stub.go` compiles cleanly under CGO=0 and the app would silently
    // no-op at runtime, so the static-first probe must be skipped there. Matches
    // the oracle (`app/Main.hs`) + CLAUDE.md §"Sky.Webview" cgo-detect note.
    // Output binary name honours the sky.toml `bin` key (default `app`).
    t_write.end();
    // Sky.Webview: the stub (`webview_stub.go`, `!cgo || !darwin`) compiles fine
    // under CGO=0, producing a binary that silently no-ops on `Webview.app`,
    // so such a program builds with cgo first.
    let force_cgo = source.contains("rt.Webview_app")
        || source.contains("rt.Webview_url")
        || source.contains("rt.Webview_bundled");
    // The front end is done. Its memory is free but still held by the
    // allocator, so an armed `sky build` hands the `go build` to a fresh image
    // of itself and this one ends here (`crate::go_phase`, #350).
    drop((source, registry, ffi_used));
    let printed = crate::go_phase::hand_over(
        &out_dir,
        &report,
        crate::go_phase::Carried {
            go_dir: report.go_dir.clone(),
            force_cgo,
            stamp: stamp.clone(),
            front_peak: None,
            timings: None,
        },
    );
    if printed {
        report.warnings.clear();
        report.located_warnings.clear();
        report.migration_hint = None;
    }
    go_build_phase(opts, &out_dir, report, force_cgo, &stamp)
}

/// The `go build` of a build whose Go is written, and the run after it when
/// asked: the in-process tail of [`build_inner`], and the whole build of an
/// image resumed by `crate::go_phase`.
fn go_build_phase(
    opts: &BuildOptions,
    out_dir: &Path,
    mut report: BuildReport,
    force_cgo: bool,
    stamp: &crate::build_stamp::AppBuildStamp,
) -> BuildReport {
    let out_dir = out_dir.to_path_buf();
    let bin_name = configured_bin_name(&opts.example_dir);
    // Maintain Sky's isolated Go build cache before `go build`: bound its size.
    // Best-effort + Sky-owned-only; a user GOCACHE and any failure are left
    // untouched (go_cache.rs).
    let t_cache = crate::timings::phase("go cache maintain");
    crate::go_cache::maintain();
    t_cache.end();
    // `--wasm`: compile the client for the browser (GOOS=js GOARCH=wasm) and
    // drop the matching wasm_exec.js. The native cgo-detection path is skipped —
    // a Sky.Spa client imports `syscall/js` and must NOT native-build.
    // How many packages `go build` compiles at once, from this machine's
    // available memory and the project's measured Go peak (go_jobs.rs).
    let jobs = match crate::go_jobs::plan(&out_dir) {
        Ok(j) => j,
        Err(e) => {
            report.go_build_stderr = e;
            return report;
        }
    };
    crate::timings::note(format!("go build: {}", jobs.reason));
    let jobs_arg = jobs.arg();
    let jobs_arg = jobs_arg.as_deref();
    if opts.wasm {
        let _t = crate::timings::phase("go build (wasm, GOOS=js)");
        match run_wasm_build(&out_dir, jobs_arg) {
            Ok(()) => report.go_build_ok = true,
            Err(e) => report.go_build_stderr = e,
        }
        return report;
    }
    let t_go = crate::timings::phase("go build (native)");
    let go_result = match crate::spa_wasm_handoff::get() {
        // A Sky.Spa SSR backend leg built beside its frontend leg: build
        // first, then link the frontend's wasm name (spa_wasm_handoff.rs).
        Some(wait) => {
            build_awaiting_wasm_name(&out_dir, force_cgo, &bin_name, jobs_arg, stamp, wait)
        }
        None => run_go_build_detecting_cgo(&out_dir, force_cgo, &bin_name, jobs_arg),
    };
    match go_result {
        Ok(outcome) => {
            report.go_build_ok = outcome.ok;
            report.go_build_stderr = outcome.stderr;
            report.cgo_note = outcome.cgo_note;
        }
        Err(e) => {
            report.go_build_stderr = e;
            return report;
        }
    }
    t_go.end();

    // ---- run ----
    if opts.run && report.go_build_ok {
        use std::io::Write;
        // Run it the way `sky run` does: from the PROJECT folder, not the
        // output folder, so a project-relative path (`data/…`, `.env`, a
        // sqlite file) resolves for this run exactly as it does for a user.
        // Absolute program path, because a relative one combined with a
        // `current_dir` resolves platform-specifically.
        let bin = out_dir.join(&bin_name);
        let bin_abs = std::fs::canonicalize(&bin).unwrap_or(bin);
        let mut cmd = Command::new(bin_abs);
        cmd.current_dir(crate::driver::project_run_cwd(&opts.example_dir));
        cmd.stdin(std::process::Stdio::piped());
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());
        if let Ok(mut child) = cmd.spawn() {
            if let Some(input) = &opts.stdin {
                if let Some(si) = child.stdin.as_mut() {
                    let _ = si.write_all(input.as_bytes());
                }
            }
            drop(child.stdin.take());
            match child.wait_with_output() {
                Ok(o) => {
                    report.run_ok = Some(o.status.success());
                    report.run_stdout = Some(String::from_utf8_lossy(&o.stdout).to_string());
                    report.run_stderr = Some(String::from_utf8_lossy(&o.stderr).to_string());
                }
                Err(e) => report.note = format!("run failed: {e}"),
            }
        }
    }

    report
}

/// Result of the two-phase `go build` (never panics; `Err` is a spawn/timeout
/// failure that aborts the build entirely).
struct GoBuildOutcome {
    ok: bool,
    /// Combined stderr worth surfacing on failure (both attempts on the retry
    /// path so the user sees why static failed AND why cgo failed).
    stderr: String,
    /// See [`BuildReport::cgo_note`].
    cgo_note: Option<String>,
}

/// `sky build --wasm`: compile `out_dir` for `GOOS=js GOARCH=wasm` into
/// `out_dir/main.wasm`, then copy the toolchain's `wasm_exec.js` beside it — the
/// browser loader the emitted client is paired with (a loader from a different
/// toolchain, e.g. TinyGo, fails with a WebAssembly LinkError). Standard-Go wasm
/// has full reflect, so no de-reflection is needed; the bundle is larger but runs
/// in any browser / WKWebView / Android WebView.
fn run_wasm_build(out_dir: &Path, jobs: Option<&str>) -> Result<(), String> {
    // The one Go command builder (go_cmd.rs): `-trimpath`, Sky's GOFLAGS,
    // `-ldflags=-s -w`, GOOS=js GOARCH=wasm, and Sky's isolated, bounded build
    // cache. The wasm build is a SEPARATE cache namespace (GOOS=js/GOARCH=wasm).
    // `-debug-actiongraph` tells `go_jobs::record_peaks` which packages
    // compiled; it is not part of any cache key.
    let graph = crate::go_jobs::action_graph_flag(out_dir);
    // The Std.I18n build tags (i18n.rs): the client carries the same CLDR
    // data as the server, so both format alike.
    let tags = crate::i18n::tags_arg(out_dir);
    let mut extra: Vec<&str> = vec![graph.as_str()];
    if let Some(t) = &tags {
        extra.push(t.as_str());
    }
    let cmd = crate::go_cmd::GoBuild {
        dir: out_dir,
        target: crate::go_cmd::Target::Wasm,
        jobs,
        output: Some(std::ffi::OsStr::new("main.wasm")),
        packages: &["."],
        extra: &extra,
    }
    .command();
    // Hold the cache shared for the whole build: a concurrent clean waits.
    let _cache = crate::go_cache::hold_shared();
    let limit = go_build_timeout()?;
    let out = run_bounded(cmd, limit)
        .map_err(|e| format!("failed to run `go build` (GOOS=js GOARCH=wasm): {e}"))?;
    crate::go_jobs::record_peaks(out_dir, out.peak_rss);
    if out.timed_out {
        return Err(format!(
            "go build (GOOS=js GOARCH=wasm) exceeded {}s and was killed — the Go toolchain hung, or the build needs longer (raise the limit with `--go-build-timeout` or {ENV_GO_BUILD_TIMEOUT}). Partial stderr:\n{}",
            limit.as_secs(),
            out.stderr.trim_end()
        ));
    }
    if !out.status.is_some_and(|s| s.success()) {
        return Err(out.stderr);
    }
    let src = crate::go_tool_metadata::wasm_exec_using(std::ffi::OsStr::new("go"), out_dir)
        .map_err(str::to_owned)?;
    let dest = out_dir.join("wasm_exec.js");
    // The SDK source copy is read-only (0444); a prior build left a read-only dest,
    // so overwriting it would EPERM. Remove it first (best-effort).
    let _ = std::fs::remove_file(&dest);
    std::fs::copy(src, &dest)
        .map_err(|e| format!("copy wasm_exec.js -> {}: {e}", dest.display()))?;
    Ok(())
}

/// The frontend's wasm name an SSR backend's build writes into its stamp
/// package before any new name arrives: the one its last build linked. Kept
/// whether or not a parent hands a new one over, so a backend built on its
/// own (`cd .split/backend && sky build`) still names its frontend's wasm.
fn kept_spa_wasm_name(out_dir: &Path) -> Option<String> {
    crate::build_stamp::linked_spa_wasm_name(out_dir)
}

/// The native build of a Sky.Spa SSR backend leg that runs beside its frontend
/// leg (see `spa_wasm_handoff`). When the frontend's wasm name is not there
/// yet, a first `go build` without it compiles everything, `main` included,
/// while the frontend builds. Then it waits for the name, writes it into the
/// small `skybuildinfo` package, and builds again: that package and the link.
/// A failed first build is the result (the name cannot fix it). A frontend
/// that did not build delivers no name, and the backend's SSR page then scans
/// the dist, as when the frontend failed before.
fn build_awaiting_wasm_name(
    out_dir: &Path,
    force_cgo: bool,
    bin_name: &str,
    jobs: Option<&str>,
    stamp: &crate::build_stamp::AppBuildStamp,
    wait: &crate::spa_wasm_handoff::Await,
) -> Result<GoBuildOutcome, String> {
    use crate::spa_wasm_handoff::{self as handoff, Delivered};
    if handoff::ready(wait).is_none() {
        let t = crate::timings::phase("go build (native, before the frontend's wasm name)");
        let first = run_go_build_detecting_cgo(out_dir, force_cgo, bin_name, jobs)?;
        t.end();
        if !first.ok {
            return Ok(first);
        }
    }
    let t = crate::timings::phase("wait for the frontend's wasm name");
    let delivered = handoff::wait(wait, go_build_timeout()?)?;
    t.end();
    let name = match &delivered {
        Delivered::Name(n) => Some(n.as_str()),
        Delivered::Failed => None,
    };
    crate::build_stamp::write_go_stamp_with(out_dir, stamp, name).map_err(|e| {
        format!(
            "write {}/{}: {e}",
            crate::build_stamp::STAMP_PKG,
            crate::build_stamp::STAMP_PKG
        )
    })?;
    run_go_build_detecting_cgo(out_dir, force_cgo, bin_name, jobs)
}

/// Run `go build` with static-first cgo detection. `force_cgo` says the
/// emitted `main.go` references `rt.Webview_app`: the project links the system
/// webview and MUST build with cgo.
fn run_go_build_detecting_cgo(
    out_dir: &Path,
    force_cgo: bool,
    bin_name: &str,
    jobs: Option<&str>,
) -> Result<GoBuildOutcome, String> {
    // Sky.Webview: the stub (`webview_stub.go`, `!cgo || !darwin`) compiles fine
    // under CGO=0, producing a binary that silently no-ops on `Webview.app`.
    // Force cgo up front so the real WKWebView-backed `webview.go` links
    // (`force_cgo`, read from the emitted Go by `build_inner`).
    if force_cgo {
        let attempt = run_go_build_once(out_dir, "1", bin_name, jobs)?;
        return Ok(GoBuildOutcome {
            ok: attempt.status_ok,
            stderr: attempt.stderr,
            cgo_note: Some(
                "(built with cgo — Sky.Webview requires it; the static build would link the stub and no-op at runtime)"
                    .to_string(),
            ),
        });
    }

    // Preferred path: static, pure-Go binary.
    let static_attempt = run_go_build_once(out_dir, "0", bin_name, jobs)?;
    if static_attempt.status_ok {
        return Ok(GoBuildOutcome {
            ok: true,
            stderr: static_attempt.stderr,
            cgo_note: None,
        });
    }

    // The static build failed — an FFI package may require cgo. Retry with it.
    let cgo_attempt = run_go_build_once(out_dir, "1", bin_name, jobs)?;
    if cgo_attempt.status_ok {
        return Ok(GoBuildOutcome {
            ok: true,
            stderr: cgo_attempt.stderr,
            cgo_note: Some(
                "(built with cgo — the preferred static CGO_ENABLED=0 build failed; an FFI package requires cgo)"
                    .to_string(),
            ),
        });
    }

    // Both failed: surface both diagnostics so the root cause is visible.
    Ok(GoBuildOutcome {
        ok: false,
        stderr: format!(
            "static build (CGO_ENABLED=0) failed:\n{}\ncgo retry (CGO_ENABLED=1) also failed:\n{}",
            static_attempt.stderr.trim_end(),
            cgo_attempt.stderr.trim_end()
        ),
        cgo_note: None,
    })
}

/// Single bounded `go build -o app .` under an explicit `CGO_ENABLED`. `Err` is
/// a spawn failure or the timeout tripping (a hung toolchain — CLAUDE.md §3); a
/// non-zero Go exit is a normal `status_ok = false` outcome, not an `Err`.
struct GoBuildAttempt {
    status_ok: bool,
    stderr: String,
}

fn run_go_build_once(
    out_dir: &Path,
    cgo: &str,
    bin_name: &str,
    jobs: Option<&str>,
) -> Result<GoBuildAttempt, String> {
    // No `-ldflags` for the build identity: it is Go source (the `skybuildinfo` package,
    // build_stamp.rs), so a plain `go build` of sky-out carries it too.
    // The one Go command builder (go_cmd.rs): `-trimpath`, Sky's GOFLAGS (the
    // user's, plus `-mod=mod -buildvcs=false`), the explicit CGO_ENABLED, and
    // Sky's isolated, size-bounded build cache (~/.sky/go-build, honouring an
    // explicit user GOCACHE, with the unwritable-$HOME module-cache fallback).
    // `-debug-actiongraph` tells `go_jobs::record_peaks` which packages
    // compiled; it is not part of any cache key.
    let graph = crate::go_jobs::action_graph_flag(out_dir);
    // A coverage build whose map asks for `go build -cover` instruments the
    // program's own package only (`go_cmd::COVER_FLAGS`).
    let mut extra: Vec<&str> = vec![graph.as_str()];
    if crate::coverage::map_wants_go_cover(&out_dir.join(crate::coverage::MAP_FILE)) {
        extra.extend(crate::go_cmd::COVER_FLAGS);
    }
    // The Std.I18n build tags (i18n.rs), when the program uses the module.
    let tags = crate::i18n::tags_arg(out_dir);
    if let Some(t) = &tags {
        extra.push(t.as_str());
    }
    let cmd = crate::go_cmd::GoBuild {
        dir: out_dir,
        target: crate::go_cmd::Target::Native { cgo: cgo == "1" },
        jobs,
        output: Some(std::ffi::OsStr::new(bin_name)),
        packages: &["."],
        extra: &extra,
    }
    .command();
    // Hold the cache shared for the whole build: a concurrent clean waits.
    let _cache = crate::go_cache::hold_shared();
    let limit = go_build_timeout()?;
    let ran = run_bounded(cmd, limit);
    // Each `go build` records its own peak with its own action graph
    // (go_jobs::record_peaks): the cgo retry and a Sky.Spa SSR backend's
    // second build never inherit the first one's.
    crate::go_jobs::record_peaks(out_dir, ran.as_ref().ok().and_then(|b| b.peak_rss));
    match ran {
        Ok(b) if b.timed_out => Err(format!(
            "go build (CGO_ENABLED={cgo}) exceeded {}s and was killed — the Go toolchain hung (stuck linker / module fetch), or the build needs longer (raise the limit with `--go-build-timeout` or {ENV_GO_BUILD_TIMEOUT}). Partial stderr:\n{}",
            limit.as_secs(),
            b.stderr.trim_end()
        )),
        Ok(b) => Ok(GoBuildAttempt {
            status_ok: b.status.map(|s| s.success()).unwrap_or(false),
            stderr: b.stderr,
        }),
        Err(e) => Err(format!("go build (CGO_ENABLED={cgo}) spawn failed: {e}")),
    }
}

/// Outcome of a bounded child process (shared bounded-run helper — factored so
/// the same kill-on-deadline machinery `sky verify` uses covers `go build`).
pub(crate) struct BoundedOutcome {
    /// `None` when the child was killed on timeout.
    pub(crate) status: Option<std::process::ExitStatus>,
    pub(crate) stderr: String,
    pub(crate) timed_out: bool,
    /// The child's own peak resident set, its descendants included
    /// (`memory::wait_child`); `None` where the platform does not say.
    peak_rss: Option<u64>,
}

/// Spawn `cmd`, drain its stderr on a background thread, and wait up to
/// `timeout` — killing the child (and reaping it) if the deadline passes. stdout
/// is piped-and-dropped so a chatty child can't block on a full pipe. Returns
/// the exit status (or `timed_out`) plus captured stderr.
pub(crate) fn run_bounded(mut cmd: Command, timeout: Duration) -> std::io::Result<BoundedOutcome> {
    // No stdin: a Sky.Spa SSR backend leg reads its wasm-name handoff from its
    // own stdin (spa_wasm_handoff.rs), and no Go tool reads one.
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let out_h = spawn_pipe_reader(stdout);
    let err_h = spawn_pipe_reader(stderr);

    let deadline = Instant::now() + timeout;
    loop {
        match crate::memory::try_wait_child(&mut child)? {
            Some(exit) => {
                let _ = out_h.join();
                let mut stderr = err_h.join().unwrap_or_default();
                // A signal from outside (a memory watchdog) leaves Go no chance to
                // say anything: name it, so the failure is not a blank message.
                if let Some(line) = go_build_signal_line(&exit.status, &stderr) {
                    if !stderr.is_empty() && !stderr.ends_with('\n') {
                        stderr.push('\n');
                    }
                    stderr.push_str(&line);
                    stderr.push('\n');
                }
                return Ok(BoundedOutcome {
                    status: Some(exit.status),
                    stderr,
                    timed_out: false,
                    peak_rss: exit.peak_rss,
                });
            }
            None => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let peak_rss = crate::memory::wait_child(&mut child)
                        .ok()
                        .and_then(|e| e.peak_rss);
                    let _ = out_h.join();
                    let stderr = err_h.join().unwrap_or_default();
                    return Ok(BoundedOutcome {
                        status: None,
                        stderr,
                        timed_out: true,
                        peak_rss,
                    });
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

/// The line that names a signal which stopped a `go build`: `go build` itself
/// ended by one, or one of its compile / link steps (Go then exits 1 and prints
/// `signal: killed` / `signal: terminated` with nothing else). `None` for any
/// other outcome.
fn go_build_signal_line(status: &std::process::ExitStatus, stderr: &str) -> Option<String> {
    if let Some(line) = crate::child_exit::describe("go build", status) {
        return Some(line);
    }
    if status.success() {
        return None;
    }
    let sig = if stderr.contains("signal: killed") {
        9
    } else if stderr.contains("signal: terminated") {
        15
    } else {
        return None;
    };
    Some(crate::child_exit::describe_signal(
        "a go build compile step",
        sig,
    ))
}

/// Drain a child pipe to a String on its own thread so `run_bounded` never
/// blocks on a full OS pipe buffer while polling the deadline.
fn spawn_pipe_reader(
    pipe: Option<impl std::io::Read + Send + 'static>,
) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(mut p) = pipe {
            let _ = p.read_to_string(&mut s);
        }
        s
    })
}

/// Minimal `sky.toml` reader for the build-time `init()` defaults. Extracts
/// top-level `port`, the `[database]` `driver`/`path`, and the `[live]` runtime
/// keys — emitted as `rt.SetSkyDefault(<suffix>, value)` so the runtime honours
/// them WITHOUT the user setting the matching `SKY_*` env var. The suffix matches
/// the runtime's `skyGetenv`/env read (`store` → `LIVE_STORE`, read by
/// `chooseStore`; `static` → `LIVE_STATIC_DIR`; etc.). A full TOML parse isn't
/// warranted for these flat keys; unknown shapes are ignored.
/// Extract a scalar `sky.toml` value: drop an inline `# comment` after the value
/// and strip a surrounding pair of double quotes. A `#` INSIDE a quoted string is
/// preserved (`"a#b"` → `a#b`). Without this, a `store = "postgres"   # note`
/// line seeded `LIVE_STORE=postgres"   # note` — which never matches
/// `case "postgres"` in the runtime and silently fell back (e.g. sessions to the
/// in-memory store on a raw-binary deploy).
fn parse_toml_scalar(raw: &str) -> String {
    let s = raw.trim();
    if let Some(rest) = s.strip_prefix('"') {
        if let Some(end) = rest.find('"') {
            return rest[..end].to_string();
        }
    }
    // Unquoted: an inline comment ends the value; then trim + strip stray quotes.
    let body = match s.find('#') {
        Some(i) => &s[..i],
        None => s,
    };
    body.trim().trim_matches('"').to_string()
}

/// The driver the RUNTIME will actually use for a connection string — a mirror
/// of `rt.detectDriver` (`runtime-go/rt/db_auth.go`), which is the only thing
/// that decides this. Kept in lockstep with it: a `postgres://` / `postgresql://`
/// URL or a libpq keyword DSN is Postgres, everything else is SQLite.
pub fn driver_for_dsn(dsn: &str) -> &'static str {
    let low = dsn.trim().to_ascii_lowercase();
    if low.starts_with("postgres://")
        || low.starts_with("postgresql://")
        || (low.contains("host=") && low.contains("user="))
    {
        "pgx"
    } else {
        "sqlite"
    }
}

/// True when a declared `[database] driver` names the same engine the DSN will
/// actually open. `pgx` is the runtime's internal name for Postgres; users write
/// `postgres` / `postgresql`.
fn driver_names_match(declared: &str, actual: &str) -> bool {
    let d = declared.trim().to_ascii_lowercase();
    match actual {
        "pgx" => matches!(d.as_str(), "pgx" | "postgres" | "postgresql"),
        other => d == other,
    }
}

/// The diagnostic for a `[database] driver` that contradicts the DSN it sits
/// beside — `driver = "postgres"` next to `path = "./app.db"` opens SQLite.
///
/// This is what makes the key load-bearing instead of decorative. It reports
/// rather than overrides: the DSN remains the single source of truth (it is what
/// `rt.detectDriver` and every downstream dialect branch use), so a build is
/// never silently rerouted to a different engine by a config key.
///
/// Returns `None` when there is no declared driver, no declared DSN (the DSN may
/// legitimately arrive at runtime via `SKY_DB_PATH` / `DATABASE_URL`), or the two
/// agree.
pub fn db_driver_conflict(declared: Option<&str>, dsn: Option<&str>) -> Option<String> {
    let declared = declared?;
    let dsn = dsn?;
    let actual = driver_for_dsn(dsn);
    if driver_names_match(declared, actual) {
        return None;
    }
    let shown = if actual == "pgx" { "postgres" } else { actual };
    Some(format!(
        "[database] driver = \"{declared}\" contradicts path/url \"{dsn}\", which \
         opens {shown}. The driver is derived from the connection string's shape, \
         not from this key — either give a {shown} connection string or correct \
         the driver. (Set the DSN via SKY_DB_PATH / DATABASE_URL to choose at run \
         time.)"
    ))
}

/// The legacy-`sky.toml` → `withX` migration LIST for a project directory, or
/// `None` when its `sky.toml` carries no migratable runtime key (design §8.2).
///
/// This is the SAME derivation the build path uses — it parses `sky.toml`
/// through [`read_sky_toml_config`] (so section tracking, key recognition and
/// the `store_path` alias all match exactly what a build honours) and maps the
/// recognised keys through the ONE table in [`crate::config_migration`]. Exposed
/// so a fixture gate can pin the LIST without a Go toolchain, and so a future
/// `sky config` verb reuses one derivation rather than a second parser (§1.3).
pub fn migration_hint_for(project_dir: &Path) -> Option<String> {
    let cfg = read_sky_toml_config(&project_dir.join("sky.toml"));
    crate::config_migration::migration_hint(&cfg.present_runtime_config_keys)
}

/// How `sky test` / `sky fuzz` should give a project an OFFLINE database, so a
/// scenario or a fuzz run needs no live server and no network.
///
/// The engine matters, and treating every `[database]` the same is a bug. A
/// SQLite app is ALREADY offline — its DSN is a local file — so forcing an
/// ephemeral embedded Postgres onto it is wrong twice over: the compiled
/// `<PREFIX>_DB_PATH` and `SKY_EMBED_POSTGRES` are a conflict the runtime
/// refuses (`rt.embeddedDSNConflict`, `runtime-go/rt/pg_embed.go`), so the app
/// never boots and the run FAILS before doing any work. A SQLite app instead
/// needs only its path pointed at a throwaway file, so the run is ephemeral and
/// never touches the project's real database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OfflineDbPlan {
    /// No database, in `sky.toml` or in code — nothing to provision.
    None,
    /// SQLite (an explicit `sqlite` driver, or a file-shaped DSN): redirect the
    /// DB to a scratch file. The field is the env-var NAME to set
    /// (`<PREFIX>_DB_PATH`); set it BEFORE the app runs so it wins over the
    /// compiled `rt.SetSkyDefault("DB_PATH", …)` default.
    Sqlite { db_path_env: String },
    /// Postgres (an explicit `postgres` driver, a `postgres://` DSN, or a bare
    /// `[database]` whose DSN arrives at run time): provision an ephemeral
    /// embedded Postgres in a scratch data dir (`SKY_EMBED_POSTGRES` +
    /// `SKY_DATA_DIR`).
    Postgres,
}

/// Classify how a project's database should be provisioned for an offline
/// test / fuzz run. See [`OfflineDbPlan`]. Reads a legacy `sky.toml`
/// `[database]`, else the `Config.withDatabase` the code names
/// ([`code_database_engine`]) — no DB, no Go.
pub fn offline_db_plan(project_dir: &Path) -> OfflineDbPlan {
    let sky_toml = project_dir.join("sky.toml");
    let Ok(text) = std::fs::read_to_string(&sky_toml) else {
        return OfflineDbPlan::None;
    };
    // A `[database]` table with no recognised keys still DECLARES a database
    // (the DSN can arrive at run time), so test for the section itself, not for
    // a parsed key.
    let declares = text
        .lines()
        .map(str::trim)
        .any(|l| l == "[database]" || l.starts_with("[database]"));
    let cfg = read_sky_toml_config(&sky_toml);
    if !declares {
        // Configuration is code: a project that names its database with
        // `Sky.Config.withDatabase (Sqlite …)` / `(Postgres …)` declares it
        // there, and gets the same throwaway database as a `[database]` one.
        return match code_database_engine(project_dir) {
            Some("pgx") => OfflineDbPlan::Postgres,
            Some(_) => OfflineDbPlan::Sqlite {
                db_path_env: format!("{}_DB_PATH", env_prefix_of(&cfg)),
            },
            None => OfflineDbPlan::None,
        };
    }
    let db_path_env = format!("{}_DB_PATH", env_prefix_of(&cfg));
    // Decide the engine. An explicit `driver` wins; else infer from the DSN
    // shape; else a bare `[database]` (DSN supplied at run time) is the ephemeral
    // embedded Postgres, which is what the phase-3b proof (`dbdemo`) exercised.
    let engine = match cfg.db_driver.as_deref() {
        Some(d) => {
            let d = d.trim().to_ascii_lowercase();
            if matches!(d.as_str(), "postgres" | "postgresql" | "pgx") {
                "pgx"
            } else {
                "sqlite"
            }
        }
        None => match cfg.db_dsn.as_deref() {
            Some(dsn) => driver_for_dsn(dsn),
            None => "pgx",
        },
    };
    if engine == "sqlite" {
        OfflineDbPlan::Sqlite { db_path_env }
    } else {
        OfflineDbPlan::Postgres
    }
}

/// The `[env] prefix` every `SKY_*` read is renamed with (default `SKY`).
fn env_prefix_of(cfg: &lower::LowerConfig) -> String {
    cfg.env_prefix
        .as_deref()
        .map(|p| p.trim().trim_end_matches('_'))
        .filter(|p| !p.is_empty())
        .unwrap_or("SKY")
        .to_string()
}

/// The engine of a database the project's CODE names with
/// `Sky.Config.withDatabase (Sqlite …)` / `(Postgres …)`: `"pgx"` when any
/// names PostgreSQL, else `"sqlite"`, else `None` (no such call). A static
/// scan of the project's `.sky` sources, comments dropped: the constructor
/// that follows `withDatabase` decides.
pub fn code_database_engine(project_dir: &Path) -> Option<&'static str> {
    fn walk(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || matches!(name.as_str(), "sky-out" | "tests" | "target") {
                continue;
            }
            if p.is_dir() {
                walk(&p, out);
            } else if name.ends_with(".sky") {
                out.push(p);
            }
        }
    }
    let mut files = Vec::new();
    walk(
        &project_dir.join(configured_source_root(project_dir)),
        &mut files,
    );
    let mut found: Option<&'static str> = None;
    for f in files {
        let Ok(text) = std::fs::read_to_string(&f) else {
            continue;
        };
        let code: String = text
            .lines()
            .map(|l| match l.find("--") {
                Some(i) => &l[..i],
                None => l,
            })
            .collect::<Vec<_>>()
            .join(" ");
        let mut rest = code.as_str();
        while let Some(i) = rest.find("withDatabase") {
            let after = &rest[i + "withDatabase".len()..];
            let window: String = after.chars().take(80).collect();
            let pg = window.find("Postgres");
            let lite = window.find("Sqlite");
            match (pg, lite) {
                (Some(a), Some(b)) if a < b => return Some("pgx"),
                (Some(_), None) => return Some("pgx"),
                (_, Some(_)) => found = Some("sqlite"),
                (None, None) => {}
            }
            rest = after;
        }
    }
    found
}

pub(crate) fn read_sky_toml_config(path: &Path) -> lower::LowerConfig {
    let mut cfg = lower::LowerConfig::default();
    let Ok(text) = std::fs::read_to_string(path) else {
        return cfg;
    };
    let mut section = String::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // Section header — tolerate a trailing inline comment after `]`.
        if line.starts_with('[') {
            if let Some(end) = line.find(']') {
                // `[[a.b]]` (an array of tables) names section `a.b` too.
                section = line[1..end]
                    .trim_start_matches('[')
                    .trim()
                    .trim_matches('"')
                    .to_string();
                continue;
            }
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = parse_toml_scalar(v);
        // Record every key the migration LIST speaks to, for the legacy→`withX`
        // hint. Two sources, unioned: a key the runtime still HONOURS
        // (`accepted_config_keys` — the same set the match below arms on, so a
        // Moved/DefaultChanged key stays in lockstep with what is parsed), OR a
        // key the migration table names — which is how a REMOVED key survives
        // here after it is dropped from `accepted_config_keys`. `[auth]` is the
        // live case: it is no longer a runtime key (its parse arms and prologue
        // seeds are gone, so a residual `[auth]` key ALSO gets the standard
        // inert-key warning), yet its Removed migration rows must still fire the
        // "delete it, it does nothing" block. The table (`config_migration`)
        // classifies each into moved / changed / removed; a key in neither the
        // accepted set nor the table (pool knobs, `embedded`, `[env] prefix`)
        // produces no hint, so a legitimately sky.toml-only key never nags.
        if accepted_config_keys(&section).contains(&key)
            || crate::config_migration::lookup(&section, key).is_some()
        {
            cfg.present_runtime_config_keys
                .push((section.clone(), key.to_string(), val.clone()));
        }
        match (section.as_str(), key) {
            ("", "port") => cfg.port = Some(val),
            // `driver` is RECORDED, never emitted. Nothing in runtime-go reads
            // DB_DRIVER / SKY_DB_DRIVER; the driver comes from the DSN's shape.
            // Kept as a declared expectation and checked against the DSN below.
            ("database", "driver") => cfg.db_driver = Some(val),
            // `path` and `url` are aliases — both seed DB_PATH, which
            // `Db.connect ()` reads and `detectDriver` routes to sqlite or
            // postgres by DSN shape (`postgres://…` → pgx). `url` matches the
            // CLAUDE.md app-matrix wording; a bare `postgres://` DSN in either
            // key just works.
            ("database", "path" | "url") => {
                cfg.db_dsn = Some(val.clone());
                cfg.extra_defaults.push(("DB_PATH".into(), val))
            }
            // Connection-pool sizing + transaction isolation → the
            // suffixes db_pool.go reads. All four pool knobs are
            // PostgreSQL-only (SQLite is pinned to one connection by its
            // global writer lock and warns if these are set), and the
            // runtime's own deployment-aware defaults apply when they
            // are absent — these exist for the operator who knows their
            // server's max_connections budget.
            ("database", "maxOpenConns") => {
                cfg.extra_defaults.push(("DB_MAX_OPEN_CONNS".into(), val))
            }
            ("database", "maxIdleConns") => {
                cfg.extra_defaults.push(("DB_MAX_IDLE_CONNS".into(), val))
            }
            ("database", "connMaxLifetime") => cfg
                .extra_defaults
                .push(("DB_CONN_MAX_LIFETIME".into(), val)),
            ("database", "connMaxIdleTime") => cfg
                .extra_defaults
                .push(("DB_CONN_MAX_IDLE_TIME".into(), val)),
            // `isolation` raises the level Std.Db.transaction begins at.
            // Unset = the driver default (READ COMMITTED on PostgreSQL),
            // which is what shipped before this key existed and is not
            // changed by adding it. `txRetry` is the retry budget for a
            // 40001/40P01 conflict and is only safe when the transaction
            // body is REPLAYABLE — see resolveDbTxConfig in db_pool.go.
            ("database", "isolation") => cfg.extra_defaults.push(("DB_ISOLATION".into(), val)),
            ("database", "txRetry") => cfg.extra_defaults.push(("DB_TX_RETRY".into(), val)),
            // `embedded` opts the project into the `sky db start` cluster
            // supervisor (docs/skydb/embedded-postgres.md). It is a TOOLCHAIN
            // key, not a runtime one: `sky run` reads it, starts the cluster and
            // injects the DSN as `<PREFIX>_DB_PATH` into the app's environment.
            // The binary itself must never learn which tier provisioned its DSN,
            // so nothing is emitted for it here.
            //
            // It is matched rather than left to the fall-through arm because that
            // arm reports every unmatched key in a recognised section as
            // honoured-by-nothing — which is exactly what `embedded` would look
            // like, while being the one key that opts the project in.
            ("database", "embedded") => {}
            // `postgresVersion` is the pin `sky db provision --embed` records, so
            // a project states which PostgreSQL it is developed against and gets
            // that one back on another machine. Toolchain-only for the same
            // reason as `embedded`: the app binary must never learn which tier
            // provisioned its DSN, let alone which build of the server it is.
            ("database", "postgresVersion") => {}
            // `[analytics] dbPath` → the Std.Analytics store override
            // (SKY_ANALYTICS_DB_PATH). Unset → analytics reuses the console DB
            // (SKY_CONSOLE_DB_PATH). See analytics_store.go.
            ("analytics", "dbPath" | "dbpath") => {
                cfg.extra_defaults.push(("ANALYTICS_DB_PATH".into(), val))
            }
            // `[analytics] retention` (e.g. "90d" / "720h") → prune events older
            // than the window so the store stays bounded. Unset → keep all.
            ("analytics", "retention") => {
                cfg.extra_defaults.push(("ANALYTICS_RETENTION".into(), val))
            }
            ("live", "port") => cfg.port = Some(val),
            // `[live]` runtime keys → the suffixes the runtime reads (live.go /
            // live_store.go). Without these, only the `SKY_LIVE_*` env vars were
            // honoured and the sky.toml keys were silently ignored.
            ("live", "static") => cfg.extra_defaults.push(("LIVE_STATIC_DIR".into(), val)),
            ("live", "store") => cfg.extra_defaults.push(("LIVE_STORE".into(), val)),
            ("live", "storePath") => cfg.extra_defaults.push(("LIVE_STORE_PATH".into(), val)),
            ("live", "ttl") => cfg.extra_defaults.push(("LIVE_TTL".into(), val)),
            // `input` = when the JS driver reports an input's value: "debounce"
            // (default) or "blur". The runtime hardcoded "debounce" behind a
            // `// or "blur"` comment while two examples carried this key, so
            // the setting existed on both sides and connected in neither.
            ("live", "input") => cfg.extra_defaults.push(("LIVE_INPUT_MODE".into(), val)),
            ("live", "maxBodyBytes") => {
                cfg.extra_defaults.push(("LIVE_MAX_BODY_BYTES".into(), val))
            }
            // `[jobs]` runtime keys → the suffixes jobs_kernel.go reads
            // (`skyGetenv("JOBS_STORE")` / `JOBS_STORE_PATH`).
            //
            // These existed as a CONFIG SECTION IN NAME ONLY. Nothing parsed
            // `[jobs]`, so the `_ => {}` arm below swallowed it — while
            // jobs_kernel.go's own error text told the operator to "set sky.toml
            // [jobs] store_path", and the production path made that a HARD
            // startup failure. Following that instruction produced a file the
            // compiler ignored and an app that then refused to start, with the
            // error still pointing at the key that had just been set.
            //
            // `store_path` is accepted alongside `storePath` precisely because
            // the runtime message named the snake_case spelling; both map to the
            // same suffix rather than leaving one of them silently inert.
            ("jobs", "store") => cfg.extra_defaults.push(("JOBS_STORE".into(), val)),
            ("jobs", "storePath" | "store_path") => {
                cfg.extra_defaults.push(("JOBS_STORE_PATH".into(), val))
            }
            // `[auth]` is GONE. The block (driver/cookieName/tokenTtl) was
            // parsed, seeded into every prologue, and read by NOTHING for four
            // minor versions (config-architecture §1.11; config-surface counted
            // it `seeded_without_reader = 3`). Std.Auth is a library that takes
            // its secret + TTL as Sky arguments — there is no framework layer to
            // wire these into. So there is no parse arm: a residual `[auth]` key
            // falls through to the `_` arm and gets the standard inert-key
            // warning, while its Removed migration row (config_migration) prints
            // "delete it — it does nothing". `SKY_AUTH_TOKEN_SECRET`, the one
            // auth-related name that matters, is an env convention `sky doctor`
            // knows about, never a sky.toml key.
            // [log] → the suffixes Std.Log reads (skyGetenv LOG_FORMAT/LOG_LEVEL).
            ("log", "format") => cfg.extra_defaults.push(("LOG_FORMAT".into(), val)),
            ("log", "level") => cfg.extra_defaults.push(("LOG_LEVEL".into(), val)),
            // [env] prefix re-namespaces every runtime SKY_* read; the compiler
            // must emit `rt.SetEnvPrefix(...)` for it to take effect (the Rust
            // compiler previously emitted nothing, so it was silently ignored).
            ("env", "prefix") => cfg.env_prefix = Some(val),
            // [security] csrf = false → SKY_CSRF, the switch rt already honours
            // (runtime-go/rt/csrf_middleware.go). The runtime half of this has
            // been complete since CSRF shipped — SetCsrfEnabled, IsCsrfEnabled
            // and the SKY_CSRF read all exist and are tested — but the compiler
            // half was never written, so three separate runtime comments
            // described `[security] csrf = false` as the way to turn CSRF off
            // while the key did nothing at all.
            //
            // Deliberately NOT wired: `[security] env`. Which environment a
            // binary is RUNNING in is not a property of how it was BUILT — one
            // artefact gets promoted dev → staging → prod, and a compile-time
            // answer cannot be right for all three. It stays an env var
            // (`ENV`, or `<PREFIX>_ENV`), which is what productionFromEnv
            // reads and what docs/skylive/overview.md documents. The key warns,
            // with a hint naming the variable that works.
            //
            // `[security] csrf` is IGNORED since v0.33.0. Turning CSRF off is
            // code only (`Sky.Config.withCsrf False`): the runtime ignores an
            // off value from the environment or a seed (csrf_middleware.go
            // csrfOffInCode), so seeding it would only make a key look honoured
            // that is not. It stays an accepted key (its migration row moves
            // it into code, and `sky config migrate` writes `withCsrf False`),
            // and `ignored_config_key_warnings` warns on every build and check.
            ("security", "csrf") => {}
            // Everything else falls through and is RECORDED, not dropped — see
            // `unknown_config_keys`. The only silence is for sections consumed
            // by other tooling, where an unrecognised key is not evidence of a
            // mistake.
            _ => {
                if !is_externally_consumed_section(&section) {
                    cfg.unknown_config_keys
                        .push((section.clone(), key.to_string()));
                }
            }
        }
    }
    cfg
}

/// The sky.toml sections consumed by something OTHER than the runtime-config
/// parser — the project metadata Sky reads elsewhere, and the dependency tables
/// handed to cargo/go tooling. An unrecognised key in one of these is not
/// evidence of a mistake, so it stays silent.
///
/// # Why this is an exclusion list, and not the inclusion list it used to be
///
/// This function was `is_runtime_config_section`, naming the seven sections
/// whose keys were checked. Everything else — every section NOT on the list —
/// was dropped without a word, which meant the warning was structurally unable
/// to report the single most likely config mistake: **a wrong section name**.
///
/// `[security] env` and `[security] csrf` were the live instance. `[security]`
/// was on no list, so both keys vanished silently while
/// `runtime-go/rt/observability.go:228` served a 401 telling the locked-out
/// operator to "set [security] env" — instructing them to do a thing that could
/// not work. A typo'd `[databse] path` and the equally-unparsed
/// `[observability] enabled` (claimed in a comment at observability.go:255)
/// failed exactly the same way.
///
/// Inverting the list closes the class: a key is now reported unless its
/// section is known to be somebody else's. New runtime sections are covered the
/// day they are added rather than the day someone remembers to list them.
fn is_externally_consumed_section(section: &str) -> bool {
    // `[tool.<name>]` (and its sub-tables) belongs to another tool: a code
    // generator, a linter, a deploy script. Sky never reads it and never warns
    // about it (docs/sky-toml.md, "Tool sections").
    if section == "tool" || section.starts_with("tool.") {
        return true;
    }
    matches!(
        section,
        // Bare top-level keys (`port`, `bin`, `root`) — handled by the arms
        // above and by sky_toml_flag / configured_bin_name.
        ""
        | "project"
        | "source"
        | "dependencies"
        | "go.dependencies"
        | "lib"
        // Build-time markers, not runtime config: `[spa]` (`generated`, `role`)
        // is written by `sky spa-split` / the Std.App client synthesis into the
        // generated frontend/backend sky.toml as the recursion guard
        // (`is_generated_split_project`). It is consumed by the build, never the
        // runtime, so an inert-key warning about it is noise.
        | "spa"
        // `[app] target` is the project's PERSISTED build target (see
        // `parse_toml_app_target` in the CLI): a terminal-only App.cli/App.tui
        // project records `terminal:cli` / `terminal:tui` once so a bare
        // `sky build`/`run` picks its backend. Build-time, never runtime.
        | "app"
        // `[i18n]` (locales, default, catalogues) is read by the build
        // (`i18n.rs`, which refuses an unknown key itself with E5001): the
        // catalogues are checked and embedded, the locales pick the CLDR data.
        | "i18n"
    )
}

/// The keys each runtime config section actually honours — the same set the
/// `match` above arms on, kept adjacent so the two cannot drift apart silently.
fn accepted_config_keys(section: &str) -> &'static [&'static str] {
    match section {
        "live" => &[
            "port",
            "static",
            "store",
            "storePath",
            "ttl",
            "maxBodyBytes",
            "input",
        ],
        "database" => &[
            "driver",
            "path",
            "url",
            "maxOpenConns",
            "maxIdleConns",
            "connMaxLifetime",
            "connMaxIdleTime",
            "isolation",
            "txRetry",
            "embedded",
            "postgresVersion",
        ],
        // `auth` is deliberately absent — the inert `[auth]` block was removed
        // (config-architecture §1.11). A residual `[auth]` key is now reported by
        // `unknown_config_keys` (and its Removed migration row) rather than
        // silently seeded.
        "log" => &["format", "level"],
        "analytics" => &["dbPath", "retention"],
        "jobs" => &["store", "storePath", "store_path"],
        "env" => &["prefix"],
        // `env` is deliberately absent — see the parser arm. Deployment
        // environment is not a build-time constant.
        "security" => &["csrf"],
        _ => &[],
    }
}

/// A directed hint for a key that is inert but has a working equivalent, so the
/// warning can say what to do instead of only what not to do.
///
/// `[security] env` is the case that motivated this: the runtime's own 401 hint
/// pointed operators at it, and "this key does nothing" alone would leave them
/// exactly as stuck as before.
fn inert_key_hint(section: &str, key: &str) -> Option<&'static str> {
    match (section, key) {
        ("security", "env") => Some(
            "Set the `ENV` environment variable on the deployment instead \
             (`ENV=production`); Sky also accepts the namespaced `<PREFIX>_ENV`, \
             e.g. `SKY_ENV`. Which environment a binary runs in is a property of \
             the deployment, not of the build, so it is not a sky.toml key.",
        ),
        ("observability", "enabled") => Some(
            "There is no `[observability]` section. The console and metrics \
             endpoints gate on `ENV` (see \
             https://github.com/anzellai/sky/blob/main/docs/observability.md).",
        ),
        _ => None,
    }
}

/// A build warning per recognised sky.toml key that the build no longer
/// honours, naming the code that replaces it. `present` is the parser's
/// `present_runtime_config_keys`.
///
/// `[security] csrf` is the one member (v0.33.0): CSRF is turned off only in
/// code, so a `csrf = false` here leaves CSRF on. Silence would let a project
/// believe its sky.toml still turns it off.
pub fn ignored_config_key_warnings(present: &[(String, String, String)]) -> Vec<String> {
    present
        .iter()
        .filter(|(section, key, _)| section == "security" && key == "csrf")
        .map(|(_, _, value)| {
            format!(
                "sky.toml: `[security] csrf = {value}` is ignored since v0.33.0: CSRF protection \
                 is turned off only in code. To turn it off, write \
                 `config = Sky.Config.default |> Sky.Config.withCsrf False` in the entry module \
                 (or `csrf = False` in Std.App's `webDefaults`), then delete the key. \
                 (See https://github.com/anzellai/sky/blob/main/docs/sky-toml.md#security.)"
            )
        })
        .collect()
}

/// The runtime sections Sky reads, for the near-miss hint.
const RUNTIME_SECTIONS: &[&str] = &[
    "live",
    "database",
    "log",
    "analytics",
    "jobs",
    "env",
    "security",
];

/// Levenshtein distance, for the near-miss section hint (short ASCII names).
fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            let sub = prev[j] + usize::from(ca != *cb);
            cur.push(sub.min(prev[j + 1] + 1).min(cur[j] + 1));
        }
        prev = cur;
    }
    prev[b.len()]
}

/// A build warning per sky.toml key that sits in a runtime config section and is
/// honoured by nothing.
///
/// # Why this is a warning and not silence
///
/// Until now the parser's final arm was a bare `_ => {}`: any key it did not
/// recognise was dropped without a word. That is not a hypothetical hazard —
/// it shipped in the repository's own examples:
///
/// * `examples/08-notes-app` and `examples/12-skyvote` both set `[auth]`
///   `method`, `secret`, `session_ttl` and `email_verification`. Not one of the
///   four is parsed, and three of them are not keys at all. `session_ttl` is the
///   real setting `tokenTtl` under a spelling that does nothing, so both
///   examples advertise a 24-hour session and get the default.
/// * `[jobs]` was referenced by four comments in `runtime-go/rt/jobs_kernel.go`
///   and parsed by nobody, while the runtime's own error text instructed the
///   operator to "set sky.toml [jobs] store_path" — and, in production, made it
///   a hard startup failure. Doing as instructed changed nothing.
///
/// A silently-ignored key is the worst of both worlds: the config LOOKS set, so
/// nobody looks again, and the behaviour is the default. This mirrors
/// `db_driver_conflict`, which already refuses to let a `[database] driver`
/// contradict its DSN in silence.
///
/// Warning, not error: a project may legitimately carry keys a NEWER Sky honours
/// (downgrade), and failing the build over an inert key would be worse than the
/// key being inert. The message names the accepted keys so the fix is mechanical.
pub fn unknown_config_keys(keys: &[(String, String)]) -> Vec<String> {
    const SEE: &str = "(See https://github.com/anzellai/sky/blob/main/docs/sky-toml.md; \
                       keys are camelCase.)";
    let mut out = Vec::new();
    // Unknown SECTIONS, in first-seen order, each with its keys: ONE warning per
    // section, not one per key (a tool's own section used to print a warning
    // for every key on every build).
    let mut unknown_sections: Vec<(&str, Vec<&str>)> = Vec::new();
    for (section, key) in keys {
        let accepted = accepted_config_keys(section);
        if accepted.is_empty() {
            match unknown_sections
                .iter_mut()
                .find(|(s, _)| *s == section.as_str())
            {
                Some((_, ks)) => ks.push(key),
                None => unknown_sections.push((section, vec![key])),
            }
            continue;
        }
        let mut msg = format!(
            "sky.toml: `[{section}] {key}` is not a key Sky reads — it has no effect. \
             Accepted keys in `[{section}]`: {}. ",
            accepted.join(", ")
        );
        if let Some(hint) = inert_key_hint(section, key) {
            msg.push_str(hint);
            msg.push(' ');
        }
        msg.push_str(SEE);
        out.push(msg);
    }
    for (section, ks) in unknown_sections {
        // Unknown SECTION, not merely an unknown key in a known one. Naming the
        // real sections is the useful thing here: the likeliest cause is a typo
        // or an invented section, or a section another tool owns.
        let listed: Vec<String> = ks.iter().map(|k| format!("`{k}`")).collect();
        let mut msg = format!(
            "sky.toml: `[{section}]` is not a section Sky reads, so its key{} ({}) {} no \
             effect. Runtime sections are: `[live]`, `[database]`, `[log]`, `[analytics]`, \
             `[jobs]`, `[env]`, `[security]`. ",
            if ks.len() == 1 { "" } else { "s" },
            listed.join(", "),
            if ks.len() == 1 { "has" } else { "have" },
        );
        let hints: Vec<&str> = ks
            .iter()
            .filter_map(|k| inert_key_hint(section, k))
            .collect();
        for h in &hints {
            msg.push_str(h);
            msg.push(' ');
        }
        let migrated = crate::config_migration::MIGRATIONS
            .iter()
            .any(|e| e.from.is_some_and(|(s, _)| s == section));
        // A near miss of a Sky section (`[liv]`, `[databse]`) is a typo: name
        // the section it meant, not a `[tool.*]` home.
        let near = RUNTIME_SECTIONS
            .iter()
            .find(|s| edit_distance(s, section) <= if s.len() <= 4 { 1 } else { 2 });
        if let Some(s) = near {
            msg.push_str(&format!("Did you mean `[{s}]`? "));
        } else if hints.is_empty() && !migrated {
            msg.push_str(&format!(
                "If another tool reads this section, move it under `[tool.{section}]`: \
                 Sky never reads `[tool.*]` sections and does not warn about them. "
            ));
        }
        msg.push_str(SEE);
        out.push(msg);
    }
    out
}

/// The `bin` / `root` value a project set that [`sky_toml_project_key`] cannot
/// honour (a path, `..`, or empty), as a build error. The sanitiser falls back
/// to the default for such a value; without this check the fallback was silent
/// (`bin = "dist/fence"` built `sky-out/app` without a word). `sky check` and
/// `sky build` both refuse it, before any work.
pub fn sky_toml_path_key_problem(project_dir: &Path) -> Option<String> {
    for (key, what, fix) in [
        (
            "bin",
            "the output binary's FILE name: the build writes `<out dir>/<bin>` (default \
             `sky-out/app`)",
            "To put the binary in another directory, keep `bin` a name and pass \
             `sky build --out <dir>` (e.g. `bin = \"fence\"` with `--out dist` writes \
             `dist/fence`), or copy it after the build.",
        ),
        (
            "root",
            "the source root's directory NAME, under the project directory (default `src`)",
            "Use a single directory name such as `root = \"src\"`.",
        ),
    ] {
        let Some(val) = sky_toml_project_raw(project_dir, key) else {
            continue;
        };
        if val.is_empty() || val.contains('/') || val.contains('\\') || val.contains("..") {
            return Some(format!(
                "sky.toml: `{key} = \"{val}\"` cannot be used: `{key}` is {what}, so it \
                 must be one non-empty name with no `/`, `\\` or `..`. {fix}"
            ));
        }
    }
    None
}

/// The raw value of a `[project]`-scoped (or bare top-level, or `[source]`)
/// string key, unsanitised; `None` when absent.
fn sky_toml_project_raw(project_dir: &Path, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(project_dir.join("sky.toml")).ok()?;
    let mut section = String::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line
                .trim_matches(['[', ']'])
                .trim()
                .trim_matches('"')
                .to_string();
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let scoped = section.is_empty() || section == "project" || section == "source";
        if scoped && k.trim() == key {
            // Take the value up to an inline `#` comment. When the value is a
            // quoted string, the comment starts after the closing quote; when
            // bare, at the first `#`. Without this, `bin = "srv"  # out` parsed
            // as `srv"  # out` and produced a garbage output-binary name.
            let raw_val = v.trim();
            let val = if let Some(rest) = raw_val.strip_prefix('"') {
                rest.split('"').next().unwrap_or("")
            } else {
                raw_val.split('#').next().unwrap_or("").trim()
            };
            return Some(val.to_string());
        }
    }
    None
}

/// Read a `[project]`-scoped (or bare top-level, or `[source]`-table) string key
/// from a project's `sky.toml`, returning `default` when absent. The build
/// driver uses this for `bin` (output binary name) and `root` (source-root dir)
/// — both documented in docs/sky-toml.md as `[project]` keys, also accepted at
/// the top level. `root` additionally accepts the `[source]` table form.
///
/// The value is sanitised to a single path segment: a value containing a path
/// separator or `..`, or an empty value, falls back to `default` — so a stray
/// `bin = "../x"` can never redirect `go build -o` outside the out dir.
pub fn sky_toml_project_key(project_dir: &Path, key: &str, default: &str) -> String {
    match sky_toml_project_raw(project_dir, key) {
        Some(val)
            if !(val.is_empty()
                || val.contains('/')
                || val.contains('\\')
                || val.contains("..")) =>
        {
            val
        }
        // Absent, or a value the build refuses (`sky_toml_path_key_problem`).
        _ => default.to_string(),
    }
}

/// Read a scalar key out of a named `sky.toml` section — `[database] embedded`,
/// `[env] prefix`, and anything else a *toolchain* verb needs to see.
///
/// [`sky_toml_project_key`] cannot serve this: it only ever looks at the
/// top-level / `[project]` / `[source]` scope, and it sanitises the value to a
/// single path segment (a DSN would come back as the default). The parsing rules
/// here are the ones [`read_sky_toml_config`] already applies to every runtime
/// key — same section tracking, same [`parse_toml_scalar`] — so a value read by a
/// verb and a value seeded into the app's environment cannot disagree about what
/// the file says.
///
/// Returns `None` when the file, the section or the key is absent. A key present
/// with an empty value returns `Some("")`, which is a *set* key: callers that
/// treat "declared" as meaningful (the embedded/DSN ambiguity check) must be able
/// to tell it from "absent".
pub fn sky_toml_section_key(project_dir: &Path, section: &str, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(project_dir.join("sky.toml")).ok()?;
    let mut cur = String::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            if let Some(end) = line.find(']') {
                cur = line[1..end].trim().trim_matches('"').to_string();
                continue;
            }
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        if cur == section && k.trim() == key {
            return Some(parse_toml_scalar(v));
        }
    }
    None
}

/// A `sky.toml` boolean. TOML's own spelling is bare `true`/`false`; `"true"`
/// and `yes`/`on`/`1` are accepted because a config file is written by hand and
/// an opt-in that silently reads as "off" is the worst possible failure — the
/// project looks configured and behaves as if it were not.
pub fn sky_toml_flag(project_dir: &Path, section: &str, key: &str) -> bool {
    matches!(
        sky_toml_section_key(project_dir, section, key)
            .map(|v| v.trim().to_ascii_lowercase())
            .as_deref(),
        Some("true" | "yes" | "on" | "1")
    )
}

/// Output binary name (`bin` key, default `app`) — the file `go build -o`
/// produces under the out dir and every run path launches.
pub fn configured_bin_name(project_dir: &Path) -> String {
    sky_toml_project_key(project_dir, "bin", "app")
}

/// Source-root directory (`root` key, default `src`) — where module discovery
/// walks for the project's own `.sky` files.
pub fn configured_source_root(project_dir: &Path) -> String {
    sky_toml_project_key(project_dir, "root", "src")
}

// ---- FFI surface loading + binding materialisation (doc 09) --------------

/// One warning per `sky-ffi/` surface stamped with a surface format other than
/// the one this sky writes (see `ffi::gen::SURFACE_FORMAT`).
pub fn outdated_surface_warnings(example_dir: &Path) -> Vec<String> {
    let declared = declared_go_packages(example_dir);
    ffi::outdated_surfaces(&example_dir.join("sky-ffi"))
        .into_iter()
        // An undeclared surface is ignored, not used: `undeclared_surface_warnings`.
        .filter(|o| is_declared_go_package(&declared, &o.package))
        .map(|o| {
            format!(
                "sky-ffi/{}.* ({}) was generated by another sky (surface format {}; this sky \
                 writes {}) — run `sky install` to regenerate it. {}",
                o.slug,
                o.package,
                o.format,
                ffi::gen::SURFACE_FORMAT,
                crate::migration_see("ffi-surface-format-3")
            )
        })
        .collect()
}

/// Locate the pinned FFI surface for an example: prefer the committed
/// `sky-ffi/` layout (doc 09 §C.1); fall back to the oracle's `.skycache/`
/// cache. Returns the loaded registry (empty when neither exists).
///
/// Only packages `sky.toml` declares under `["go.dependencies"]` (a version or
/// a local `{ path = … }`) are kept. `sky remove` deletes a surface, but a git
/// branch switch that drops the declaration leaves the generated files on
/// disk, and a loaded orphan used to stage its `_bindings.go` into the build,
/// where `go build` failed on a module the manifest no longer requires. The
/// files stay where they are (switching back needs no `sky install`), and
/// [`undeclared_surface_warnings`] names them.
pub fn load_ffi_surface(example_dir: &Path) -> ffi::FfiRegistry {
    let mut reg = load_ffi_surface_unfiltered(example_dir);
    let declared = declared_go_packages(example_dir);
    reg.packages
        .retain(|_, p| is_declared_go_package(&declared, &p.go_package));
    reg
}

fn load_ffi_surface_unfiltered(example_dir: &Path) -> ffi::FfiRegistry {
    let pinned_ffi = example_dir.join("sky-ffi");
    let pinned_go = pinned_ffi.join("go");
    if pinned_ffi.is_dir() {
        let reg = ffi::load_surface(&pinned_ffi, &pinned_go);
        if !reg.is_empty() {
            return reg;
        }
    }
    let cache_ffi = example_dir.join(".skycache").join("ffi");
    let cache_go = example_dir.join(".skycache").join("go");
    ffi::load_surface(&cache_ffi, &cache_go)
}

/// Every Go package key `sky.toml` declares under `["go.dependencies"]`:
/// version-pinned modules and local path dependencies alike.
fn declared_go_packages(example_dir: &Path) -> Vec<String> {
    let sky_toml = example_dir.join("sky.toml");
    let mut keys: Vec<String> = crate::ffi_ops::read_go_dependencies(&sky_toml)
        .into_iter()
        .map(|(k, _)| k)
        .collect();
    keys.extend(
        crate::path_deps::read_path_dependencies_of(&sky_toml, crate::path_deps::PathDepKind::Go)
            .into_iter()
            .map(|d| d.key),
    );
    keys
}

/// A surface for Go package `pkg` belongs to a declared key when it IS the
/// key or a package inside it (`example.com/media/codec` under the module
/// `example.com/media`).
fn is_declared_go_package(declared: &[String], pkg: &str) -> bool {
    let pkg = pkg.trim();
    declared
        .iter()
        .any(|k| pkg == k || pkg.starts_with(&format!("{k}/")))
}

/// One line naming the `sky-ffi/` surfaces whose package `sky.toml` no longer
/// declares (empty when there are none). The build ignores them.
pub fn undeclared_surface_warnings(example_dir: &Path) -> Vec<String> {
    let declared = declared_go_packages(example_dir);
    let orphans: Vec<String> = load_ffi_surface_unfiltered(example_dir)
        .packages
        .values()
        .filter(|p| !is_declared_go_package(&declared, &p.go_package))
        .map(|p| {
            let file = p
                .kernel_json
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            format!("{file} ({})", p.go_package.trim())
        })
        .collect();
    if orphans.is_empty() {
        return Vec::new();
    }
    vec![format!(
        "ignored FFI surface not declared in sky.toml [\"go.dependencies\"]: {}. \
         Add the dependency back, or delete the files with `sky remove <package>`.",
        orphans.join(", ")
    )]
}

/// The kernel-symbol prefix a Sky.Spa-GENERATED project may bind with
/// `Ffi.kernel`: the split's own backend plumbing (`Spa_runServerPerform`,
/// `Spa_ssrSettle`, …; see `spa_split.rs`). Nothing else in a generated project
/// may use `Sky.Ffi`.
pub const SPA_GENERATED_KERNEL_PREFIX: &str = "Spa_";

/// The `Sky.Ffi` grants of one build (`hir::FfiTrust`, the `[E1011]` scan).
///
/// App code gets none. Two facts widen it, and neither is a module NAME:
///
/// * A checked module whose source text is byte-identical to a file under
///   `<repo_root>/sky-bundled/*/src` is the compiler's own bundled-app source
///   (the Sky Console, the doc server), built from the embedded copy or a cache
///   copy of it. It gets full `Sky.Ffi`, like the stdlib, because its kernel
///   bindings (`Hub_*`, `Doc_*`) ship with the compiler that checks them.
/// * A project the Sky.Spa split generated (`[spa] generated = true`, written
///   only by the generator) may bind `Spa_*` kernels with `Ffi.kernel`. Its
///   user-written modules were already checked in the source project before the
///   split, so the grant reaches only the generator's plumbing.
pub fn ffi_trust(
    db: &skydb::SkyDatabase,
    repo_root: &Path,
    example_dir: &Path,
    check_ids: &[base::ModuleId],
) -> hir::FfiTrust {
    let mut trust = hir::FfiTrust::default();
    let texts: Vec<(String, String)> = check_ids
        .iter()
        .map(|m| {
            (
                hir::SkyDb::module_name(db, *m).to_string(),
                db.source_file(*m).text(db).to_string(),
            )
        })
        .collect();
    // Only a module that mentions `Ffi` can need a grant; skip the bundled-source
    // read for the ordinary project.
    if texts.iter().any(|(_, t)| t.contains("Ffi")) {
        let bundled = bundled_source_texts(repo_root);
        for (name, text) in &texts {
            if bundled.contains(text) {
                trust.modules.insert(name.clone());
            }
        }
    }
    if is_spa_generated_project(example_dir) {
        trust
            .kernel_prefixes
            .insert(SPA_GENERATED_KERNEL_PREFIX.to_string());
    }
    trust
}

/// Every `.sky` source text under `<repo_root>/sky-bundled/` (the compiler's
/// bundled apps), for the content comparison in [`ffi_trust`].
pub fn bundled_source_texts(repo_root: &Path) -> std::collections::HashSet<String> {
    let mut files = Vec::new();
    collect_sky(&repo_root.join("sky-bundled"), &mut files);
    files
        .iter()
        .filter_map(|p| std::fs::read_to_string(p).ok())
        .collect()
}

/// `[spa] generated = true` in the project's `sky.toml`: the Sky.Spa split
/// wrote this project (the same marker `sky build` keys its no-re-split guard
/// on).
fn timing_role(project_dir: &Path) {
    if crate::timings::enabled() {
        let role = match spa_role(project_dir).as_deref() {
            Some("backend") => crate::timings::Role::Backend,
            Some("frontend") => crate::timings::Role::Frontend,
            _ => crate::timings::Role::Source,
        };
        crate::timings::set_role(role);
    }
}

/// The `[spa] role` of a generated Sky.Spa half (`frontend` or `backend`).
fn spa_role(example_dir: &Path) -> Option<String> {
    let s = std::fs::read_to_string(example_dir.join("sky.toml")).ok()?;
    s.lines().find_map(|l| {
        let l = l.trim();
        let rest = l.strip_prefix("role")?.trim_start().strip_prefix('=')?;
        Some(rest.trim().trim_matches('"').to_string())
    })
}

pub fn is_spa_generated_project(example_dir: &Path) -> bool {
    std::fs::read_to_string(example_dir.join("sky.toml"))
        .map(|s| s.contains("[spa]") && s.contains("generated = true"))
        .unwrap_or(false)
}

/// Project the loaded registry to the signature table the type checker reads
/// (`hir::FfiSurface`, served by `SkyDb::ffi_fn`). Only the raw `skyType`
/// strings and arities are copied; `ty::ffi_sig` parses one lazily when a
/// reference to it is first inferred.
pub fn ffi_type_surface(reg: &ffi::FfiRegistry) -> hir::FfiSurface {
    let mut surface = hir::FfiSurface::new();
    for (module, pkg) in &reg.packages {
        let fns = pkg
            .functions
            .iter()
            .map(|(name, info)| {
                (
                    name.clone(),
                    hir::FfiFnSig {
                        arity: info.arity,
                        sky_type: std::sync::Arc::from(info.sky_type.as_str()),
                    },
                )
            })
            .collect();
        surface.insert_package(module, fns);
    }
    surface
}

/// Project the loaded registry to the `lower::FfiTable` the lowerer consumes.
fn build_ffi_table(reg: &ffi::FfiRegistry) -> lower::FfiTable {
    let mut table = lower::FfiTable::default();
    for (module, pkg) in &reg.packages {
        table.mods.insert(
            module.clone(),
            lower::FfiModInfo {
                kernel_name: pkg.kernel_name.clone(),
                go_symbols: pkg.go_symbols.clone(),
                ffi_slots: pkg.ffi_slots.clone(),
                wrapper_params: pkg.wrapper_params.clone(),
            },
        );
    }
    table
}

/// Copy the Go wrapper for each called FFI package into `<out_dir>/skyffi/`.
/// The wrappers are `package skyffi` (a dot-import of `rt`), NOT `package rt`, so
/// base `rt` stays byte-stable across projects — its compiled object then caches
/// across every project instead of being rebuilt for each distinct FFI surface.
///
/// `skyffi/` is this build's own output, so it is made to hold EXACTLY the
/// wrappers this build stages: a wrapper an earlier build copied (a package no
/// longer called, or no longer declared in `sky.toml`) is removed. Left in
/// place it was compiled with the rest of the package, and `go build` failed on
/// the import of a module the current `go.mod` does not require.
fn materialise_ffi_bindings(
    reg: &ffi::FfiRegistry,
    used: &std::collections::BTreeSet<String>,
    out_dir: &Path,
) -> std::io::Result<()> {
    let ffi_dir = out_dir.join("skyffi");
    let mut keep: std::collections::BTreeSet<std::ffi::OsString> =
        std::collections::BTreeSet::new();
    let mut copies: Vec<(&Path, std::ffi::OsString)> = Vec::new();
    for module in used {
        let Some(pkg) = reg.resolve(module) else {
            continue;
        };
        let Some(src) = &pkg.binding_file else {
            continue;
        };
        if let Some(name) = src.file_name() {
            keep.insert(name.to_os_string());
            copies.push((src.as_path(), name.to_os_string()));
        }
    }
    if let Ok(rd) = std::fs::read_dir(&ffi_dir) {
        for entry in rd.flatten() {
            let name = entry.file_name();
            let generated = name.to_string_lossy().ends_with("_bindings.go");
            if generated && !keep.contains(&name) {
                std::fs::remove_file(entry.path())?;
            }
        }
    }
    if copies.is_empty() {
        return Ok(());
    }
    std::fs::create_dir_all(&ffi_dir)?;
    for (src, name) in copies {
        std::fs::copy(src, ffi_dir.join(name))?;
    }
    Ok(())
}

/// Add a `require` for every external Go-FFI package the program calls, honoring
/// the version declared in the project's `sky.toml [go.dependencies]`. Stdlib
/// packages (`net/http`, `io`, `os`) never need a require and are skipped.
///
/// The declared spec is the source of truth — NOT `sky-out/go.mod`, which
/// `write_out` has already clobbered with `runtime-go/go.mod` by the time this
/// runs. Each used import path is matched to its declared module by LONGEST
/// import-path prefix (so `…/v84/customer` maps to the `…/v84` module root), and
/// `go get module@<spec>` is issued even when the inherited runtime go.mod
/// already `require`s a DIFFERENT version — the sky.toml pin must win. This runs
/// after `write_out`, so the sky.toml-sourced (re)pin lands last.
///
/// An UNdeclared transitive module (used but not in sky.toml) keeps `@latest`
/// with a warning; if it is already required in the inherited go.mod it is left
/// as-is.
fn inject_ffi_deps(
    reg: &ffi::FfiRegistry,
    used: &std::collections::BTreeSet<String>,
    out_dir: &Path,
    example_dir: &Path,
    recorded_graph: Option<&str>,
    warnings: &mut Vec<String>,
) -> std::io::Result<()> {
    // A package under a Go PATH dependency is already wired by
    // `path_deps::apply_go_path_deps` (require + replace to the local dir); a
    // `go get` for it would try the network for a module that exists only here.
    let local: Vec<String> = crate::path_deps::read_path_dependencies_of(
        &example_dir.join("sky.toml"),
        crate::path_deps::PathDepKind::Go,
    )
    .into_iter()
    .map(|d| d.key)
    .collect();
    let mut paths: Vec<String> = used
        .iter()
        .filter_map(|m| reg.resolve(m))
        .map(|p| p.go_package.trim().to_string())
        .filter(|p| is_external_module(p))
        .filter(|p| {
            !local
                .iter()
                .any(|m| p == m || p.starts_with(&format!("{m}/")))
        })
        .collect();
    paths.sort();
    paths.dedup();
    if paths.is_empty() {
        return Ok(());
    }

    // Declared Go deps from sky.toml — the authoritative version source. Reject a
    // dep whose spec is a non-Go range constraint rather than silently @latest it.
    let declared: Vec<(String, String)> =
        crate::ffi_ops::read_go_dependencies(&example_dir.join("sky.toml"))
            .into_iter()
            .filter(|(p, _)| is_external_module(p))
            .filter(|(p, spec)| match crate::ffi_ops::validate_spec(p, spec) {
                Ok(()) => true,
                Err(e) => {
                    warnings.push(e);
                    false
                }
            })
            .collect();

    let go_mod = out_dir.join("go.mod");
    let existing = std::fs::read_to_string(&go_mod).unwrap_or_default();

    // The `go get` list, in order: `module@spec` for a declared module (the
    // sky.toml pin must win), or the bare path (`@latest`) for an undeclared
    // one that the inherited go.mod does not already require.
    let mut fetches: Vec<String> = Vec::new();
    // `(module, version)` for each fetch pinned to an exact version.
    let mut pins: Vec<(String, String)> = Vec::new();
    let mut all_exact = true;
    for path in &paths {
        // Longest declared import-path prefix wins (module root over subpackage).
        let matched = declared
            .iter()
            .filter(|(module, _)| path == module || path.starts_with(&format!("{module}/")))
            .max_by_key(|(module, _)| module.len());

        match matched {
            Some((module, spec)) => {
                let spec = crate::ffi_ops::spec_or_latest(spec);
                // A floating spec (`latest`, a branch) takes the version
                // `sky install` resolved: the build re-resolves nothing, and
                // `latest` moves on `sky install` / `sky update`.
                let installed = recorded_graph
                    .filter(|_| !crate::go_get_memo::exact_version(spec))
                    .and_then(|g| crate::go_graph::recorded_version(g, module));
                let spec = installed.as_deref().unwrap_or(spec);
                let target = format!("{module}@{spec}");
                // Two used paths under one module fetch it once.
                if fetches.contains(&target) {
                    continue;
                }
                fetches.push(target);
                if crate::go_get_memo::exact_version(spec) {
                    pins.push((module.clone(), spec.to_string()));
                } else {
                    all_exact = false;
                }
            }
            None => {
                // Undeclared transitive: leave an existing require untouched;
                // otherwise pull @latest and warn (naming the module).
                if module_required(&existing, path) {
                    continue;
                }
                warnings.push(format!(
                    "ffi go.mod: {path} used but not declared in sky.toml [\"go.dependencies\"]; resolving @latest"
                ));
                fetches.push(path.clone());
                all_exact = false;
            }
        }
    }
    if fetches.is_empty() {
        return Ok(());
    }

    // With every fetch pinned exactly and no Go path dependency, the go.mod /
    // go.sum these `go get`s produce are known from their inputs: reuse them
    // (go_get_memo.rs). A floating spec re-resolves on every build, as before.
    let memo_key = (all_exact && local.is_empty())
        .then(|| crate::go_get_memo::go_version_in(out_dir))
        .flatten()
        .map(|v| {
            // The starting go.sum is an input too: `go get` keeps its lines.
            let sum = std::fs::read_to_string(out_dir.join("go.sum")).unwrap_or_default();
            crate::go_get_memo::key(
                &existing,
                &sum,
                &pins,
                &v,
                &crate::go_get_memo::env_inputs(),
            )
        });
    if let Some(k) = &memo_key {
        if crate::go_get_memo::restore(out_dir, k) {
            crate::timings::note("go get: skipped (the exact pins' go.mod/go.sum are known)");
            return Ok(());
        }
    }

    let mut all_ok = true;
    for target in &fetches {
        // `go get module@<spec>` edits go.mod (up- OR down-grade), writes
        // go.sum, and downloads — overriding any inherited require. A failure
        // surfaces in the `go build` that follows, as before.
        let ok = Command::new("go")
            .args(["get", target])
            .current_dir(out_dir)
            .env("GOFLAGS", "-mod=mod")
            .output()
            .is_ok_and(|o| o.status.success());
        all_ok &= ok;
    }
    if let Some(k) = &memo_key {
        let after = std::fs::read_to_string(&go_mod).unwrap_or_default();
        if all_ok && crate::go_get_memo::requires_all(&after, &pins) {
            crate::go_get_memo::store(out_dir, k);
        }
    }
    Ok(())
}

/// A Go import path names an external module (needs a `require`) when its first
/// segment carries a dot (`github.com/…`, `gopkg.in/…`). Stdlib paths (`io`,
/// `net/http`, `os`) never do.
fn is_external_module(path: &str) -> bool {
    path.split('/')
        .next()
        .is_some_and(|head| head.contains('.'))
}

/// Whether `go.mod` text already pins `path` in a require directive.
fn module_required(go_mod: &str, path: &str) -> bool {
    go_mod
        .lines()
        .any(|l| l.split_whitespace().next() == Some(path) || l.trim() == path)
}

fn write_out(
    repo_root: &Path,
    out_dir: &Path,
    source: &str,
    console_needed: bool,
) -> std::io::Result<()> {
    std::fs::create_dir_all(out_dir)?;
    // Replaced in one step, never rewritten in place: another command on the
    // same project may be running `go build` over these files (`copy_rt_file`).
    replace_file(&out_dir.join("main.go"), source.as_bytes(), None)?;
    // go.mod / go.sum from the runtime module (module `sky-app`).
    let rt_src = repo_root.join("runtime-go");
    let go_mod = std::fs::read_to_string(rt_src.join("go.mod"))?;
    replace_file(
        &out_dir.join("go.mod"),
        crate::go_floor::app_go_mod(&go_mod).as_bytes(),
        None,
    )?;
    let sum = rt_src.join("go.sum");
    if sum.exists() {
        copy_rt_file(&sum, &out_dir.join("go.sum"))?;
    }
    // materialise a pruned copy of runtime-go/rt (tests stripped).
    let rt_dst = out_dir.join("rt");
    materialise_rt(&rt_src.join("rt"), &rt_dst, console_needed)?;
    Ok(())
}

/// Escape a string into a Go double-quoted string literal. Used to embed the
/// migrations JSON (which can carry newlines from pretty-printing and, via a
/// user-typed text default, arbitrary characters, a U+FEFF among them) safely
/// into generated Go. The one rule for every Go literal: [`base::go_string_literal`].
fn go_string_literal(s: &str) -> String {
    base::go_string_literal(s)
}

/// Bake the project's committed `db/migrations/*.json` into a generated
/// `<out_dir>/embedded_migrations.go` (an `init()` that sets
/// `rt.SkyEmbeddedMigrations`), so a deployed `SKY_DB_OP=migrate ./app`
/// self-migrates with no source tree. When the project has no `db/migrations/`,
/// any stale generated file is removed so a binary never ships migrations the
/// project has dropped.
///
/// The `init()` sets the variable and nothing else. It used to CALL
/// `rt.MaybeApplyEmbeddedMigrationsAndExit` too, which could not work for an
/// `--embed` binary: Go runs every `init()` before `main`, and the cluster is
/// started from `main` — so the migration ran against a database that did not
/// exist yet. The call now lives in generated `main` immediately after
/// `rt.MaybeStartEmbeddedPostgres()` (`lower_main` in
/// `rust/crates/lower/src/lower.rs`, which documents why the start call cannot
/// move the other way to meet it). Setting the variable stays here, because a
/// plain assignment has no ordering requirement beyond "before `main` reads it",
/// which `init()` guarantees.
fn write_embedded_migrations(example_dir: &Path, out_dir: &Path) -> Result<(), String> {
    let migrations_dir = example_dir.join("db").join("migrations");
    let target = out_dir.join("embedded_migrations.go");
    if !migrations_dir.is_dir() {
        let _ = std::fs::remove_file(&target);
        return Ok(());
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(&migrations_dir)
        .map_err(|e| e.to_string())?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().map(|x| x == "json").unwrap_or(false))
        .collect();
    files.sort();
    let bodies: Vec<String> = files
        .iter()
        .filter_map(|p| std::fs::read_to_string(p).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if bodies.is_empty() {
        let _ = std::fs::remove_file(&target);
        return Ok(());
    }
    let json = format!("[{}]", bodies.join(","));
    let go = format!(
        "package main\n\nimport rt \"sky-app/rt\"\n\n\
         // Generated by `sky build` from db/migrations/*.json — do not edit.\n\
         //\n\
         // This init() only SETS the variable. `main` calls\n\
         // rt.MaybeApplyEmbeddedMigrationsAndExit() after starting the embedded\n\
         // cluster; calling it from here would migrate before the database exists.\n\
         func init() {{\n\
         \trt.SkyEmbeddedMigrations = {}\n\
         }}\n",
        go_string_literal(&json)
    );
    std::fs::write(&target, go).map_err(|e| e.to_string())
}

/// The archive `sky build --embed` stages in the out dir, and the literal the
/// generated `//go:embed` directive is written against. Fixed, because a
/// `go:embed` path is a literal and cannot carry a version or a platform — see
/// `EMBEDDED_BUNDLE_FILENAME` in `rust/crates/sky/src/db_embed.rs`, and
/// `bundleIdentity` in `runtime-go/rt/pg_embed_bundle.go` for why the runtime's
/// extraction marker therefore keys on the archive's CONTENT and not this name.
pub const EMBEDDED_BUNDLE_FILENAME: &str = "postgres-bundle.tar.gz";
/// The generated file holding the `//go:embed` and the two assignments.
const EMBEDDED_BUNDLE_GO: &str = "pg_embed_bundle_gen.go";
/// Records which archive the staged copy came from, so a rebuild that changes
/// nothing does not re-copy 25MB.
const EMBEDDED_BUNDLE_STAMP: &str = ".sky-postgres-bundle";

/// Stage the PostgreSQL bundle for `sky build --embed`, or remove every trace of
/// a previous one.
///
/// Three properties, each of which has a way of going wrong that is invisible
/// until the binary is on a server:
///
/// - **The archive is embedded AS A TAR.** `go:embed` forces mode 0444 on every
///   file it carries and cannot represent a symlink at all, so embedding the
///   *extracted* tree yields a `postgres` that cannot be executed and a
///   `libpq.5.dylib` that does not exist. The tar has to survive intact into the
///   binary and be unpacked by the runtime.
/// - **`None` actively cleans up.** A build without `--embed` deletes the staged
///   archive, the generated Go and the stamp. Leaving them would keep 25MB of
///   PostgreSQL — and a `go:embed` of it — in every subsequent ordinary build of
///   that project, which is the "non-embed builds pay nothing" property failing
///   silently and expensively.
/// - **Re-staging is skipped when nothing changed.** The stamp records the
///   source path, length and mtime; a matching stamp with the archive still in
///   place means the copy is a no-op. This is what makes `sky build --embed`
///   twice cost one copy rather than two.
fn write_postgres_bundle(archive: Option<&Path>, out_dir: &Path) -> Result<(), String> {
    let staged = out_dir.join(EMBEDDED_BUNDLE_FILENAME);
    let generated = out_dir.join(EMBEDDED_BUNDLE_GO);
    let stamp = out_dir.join(EMBEDDED_BUNDLE_STAMP);

    let Some(archive) = archive else {
        for p in [&staged, &generated, &stamp] {
            let _ = std::fs::remove_file(p);
        }
        return Ok(());
    };

    let meta = std::fs::metadata(archive).map_err(|e| {
        format!(
            "sky build --embed: cannot read the PostgreSQL bundle {}: {e}",
            archive.display()
        )
    })?;
    if meta.len() == 0 {
        return Err(format!(
            "sky build --embed: the PostgreSQL bundle {} is empty.\n\
             An interrupted download or pack leaves exactly this, and embedding it \
             would produce a binary whose only failure is at first start.",
            archive.display()
        ));
    }
    let want = bundle_stamp(archive, &meta);
    let fresh = staged.is_file()
        && std::fs::read_to_string(&stamp)
            .map(|s| s.trim() == want)
            .unwrap_or(false);
    if !fresh {
        // Copy through a sibling and rename: a `go build` racing a half-written
        // 25MB archive embeds a truncated one, and gzip only notices at the far
        // end of the deploy.
        let tmp = out_dir.join(format!(".{EMBEDDED_BUNDLE_FILENAME}.part"));
        let _ = std::fs::remove_file(&tmp);
        std::fs::copy(archive, &tmp).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!(
                "sky build --embed: cannot stage {} into {}: {e}",
                archive.display(),
                out_dir.display()
            )
        })?;
        std::fs::rename(&tmp, &staged)
            .map_err(|e| format!("sky build --embed: cannot stage {}: {e}", staged.display()))?;
        std::fs::write(&stamp, format!("{want}\n"))
            .map_err(|e| format!("sky build --embed: cannot write {}: {e}", stamp.display()))?;
    }

    let go = format!(
        "package main\n\n\
         // Generated by `sky build --embed` — do not edit.\n\
         //\n\
         // The bundle stays a TAR inside the embedded filesystem. `go:embed` forces\n\
         // mode 0444 on every file and cannot represent a symlink, so an embedded\n\
         // directory tree would give this binary a `postgres` it cannot execute and\n\
         // no `libpq.5.dylib` at all. rt unpacks it once, on first start.\n\n\
         import (\n\
         \t\"embed\"\n\n\
         \trt \"sky-app/rt\"\n\
         )\n\n\
         //go:embed {name}\n\
         var skyEmbeddedPostgresBundle embed.FS\n\n\
         func init() {{\n\
         \trt.EmbeddedPostgresBundle = skyEmbeddedPostgresBundle\n\
         \trt.EmbeddedPostgresBundleName = {lit}\n\
         }}\n",
        name = EMBEDDED_BUNDLE_FILENAME,
        lit = go_string_literal(EMBEDDED_BUNDLE_FILENAME),
    );
    // Only the assignment of the bundle lives in an `init()`. The two calls that
    // START and STOP a cluster are emitted into `func main()` (lower.rs
    // `lower_main`), because `[database] path`/`url` arrive as
    // `rt.SetSkyDefault` in the prologue `init()` and `--embed`'s ambiguity check
    // has to be able to see them.
    if std::fs::read_to_string(&generated)
        .map(|s| s == go)
        .unwrap_or(false)
    {
        return Ok(());
    }
    std::fs::write(&generated, go).map_err(|e| {
        format!(
            "sky build --embed: cannot write {}: {e}",
            generated.display()
        )
    })
}

fn bundle_stamp(archive: &Path, meta: &std::fs::Metadata) -> String {
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{} {} {}", archive.display(), meta.len(), mtime)
}

/// Copy `rt/` wholesale, skipping `*_test.go` and testdata (doc 09 §A.1). Copies
/// recursively (the runtime has a `console_app/` subtree).
///
/// `console_needed` — when the emitted `main.go` blank-imports
/// `sky-app/rt/console_app` (Sky.Live / Sky.Http.Server app), the
/// `rt/console_app` subpackage MUST be materialised or `go build` fails to
/// resolve the import. For CLI / Tui / Webview binaries (no blank import) it is
/// skipped so the console stack stays out of the build (leanness — mirrors the
/// oracle, whose linker tree-shakes it away when unimported). `testdata` is
/// always skipped.
/// The runtime as [`crate::go_graph::prepare`] loads it: every package a
/// build can compile, `console_app` included.
pub(crate) fn materialise_rt_for_graph(src: &Path, dst: &Path) -> std::io::Result<()> {
    materialise_rt(src, dst, true)
}

fn materialise_rt(src: &Path, dst: &Path, console_needed: bool) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    // Everything this call materialises at this level. Anything ELSE already in
    // `dst` is a leftover from a previous build with a different compiler and
    // gets pruned below.
    let mut produced: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        let name_s = name.to_string_lossy().to_string();
        if path.is_dir() {
            if name_s == "testdata" {
                continue;
            }
            // `console_app` (package console_app) is only linked when the program
            // blank-imports it — materialise it exactly then, skip it otherwise.
            if name_s == "console_app" && !console_needed {
                continue;
            }
            // `ai_train_assets` holds the Std.Ai.Train driver (Python) and
            // its hash locks, which `rt` embeds with `go:embed`: every file
            // in it is a build input, not only the `.go` ones.
            if name_s == "ai_train_assets" {
                materialise_assets(&path, &dst.join(&name_s))?;
                produced.insert(name_s);
                continue;
            }
            materialise_rt(&path, &dst.join(&name_s), console_needed)?;
            produced.insert(name_s);
        } else if name_s.ends_with("_test.go") {
            continue;
        } else if is_rt_source(&name_s) {
            copy_rt_file(&path, &dst.join(&name_s))?;
            produced.insert(name_s);
        }
    }
    prune_stale_rt(dst, &produced)?;
    Ok(())
}

/// Copy one materialised runtime file so that a reader never sees it half
/// written. Two commands on one project at once (`sky check` and `sky build`,
/// a watcher and a build) both materialise `sky-out/rt/`. `std::fs::copy`
/// truncates the target and then writes it, so the other command's
/// `go build` could read an empty `rt/ws_cfg_core.go` ("expected 'package',
/// found 'EOF'"; `go_phase_handover::two_builds_of_one_project_at_once_both_succeed`,
/// rust-ci run 52000425109). Now a target that already holds these bytes is
/// left alone, and any other is written to a hidden temporary beside it and
/// renamed over it, which replaces it in one step. Go skips a file whose name
/// starts with `.`, and the temporary's name is not a Go source, so
/// `prune_stale_rt` never removes another command's temporary.
pub(crate) fn copy_rt_file(src: &Path, dst: &Path) -> std::io::Result<()> {
    let bytes = std::fs::read(src)?;
    replace_file(
        dst,
        &bytes,
        std::fs::metadata(src).ok().map(|m| m.permissions()),
    )
}

/// Write `bytes` to `dst` so that a concurrent reader sees the old file or the
/// new one, never a part of either ([`copy_rt_file`]); leave `dst` alone when
/// it already holds them. `sky-out/main.go`, `go.mod` and `go.sum` are
/// written this way too, for the same two-commands-at-once reason.
pub(crate) fn replace_file(
    dst: &Path,
    bytes: &[u8],
    perms: Option<std::fs::Permissions>,
) -> std::io::Result<()> {
    if std::fs::read(dst).ok().as_deref() == Some(bytes) {
        return Ok(());
    }
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let name = dst
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = dst.with_file_name(format!(
        ".{name}.sky-tmp-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::write(&tmp, bytes)?;
    if let Some(p) = perms {
        let _ = std::fs::set_permissions(&tmp, p);
    }
    std::fs::rename(&tmp, dst).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// Copy an embedded-asset tree whole (every file, any extension), pruning
/// what the source no longer has. Hidden files are never copied, as staging
/// never embeds them.
fn materialise_assets(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    let mut produced: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let path = entry.path();
        let name_s = entry.file_name().to_string_lossy().to_string();
        if name_s.starts_with('.') || name_s == "__pycache__" {
            continue;
        }
        if path.is_dir() {
            materialise_assets(&path, &dst.join(&name_s))?;
        } else {
            copy_rt_file(&path, &dst.join(&name_s))?;
        }
        produced.insert(name_s);
    }
    prune_stale_rt(dst, &produced)
}

/// Delete anything in a materialised `rt/` directory that this build did not
/// just write.
///
/// Without this, upgrading the compiler across a release that REMOVES a runtime
/// file leaves the old `.go` behind in an existing `sky-out/rt/`, and `go build`
/// then compiles a file whose helpers no longer exist:
///
///   rt/dict_key_display.go:31:30: undefined: dictKeyTagByte
///
/// The error names a file the user never wrote, about symbols that are correctly
/// absent, and it survives every rebuild until someone thinks to wipe `sky-out/`
/// — so the failure looks like a compiler bug rather than a stale artefact. The
/// examples are documented to build from a wiped slate, which is exactly why
/// nothing caught this: the wipe hid it.
///
/// Safe against the FFI wrappers that also live in `rt/`: `materialise_rt` runs
/// inside `write_out`, and `materialise_ffi_bindings` re-copies every binding
/// the program actually calls immediately afterwards in the same build. A
/// binding pruned here is either rewritten seconds later or genuinely no longer
/// used (`sky remove`), which is the case this also fixes.
fn prune_stale_rt(
    dst: &Path,
    produced: &std::collections::BTreeSet<String>,
) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dst)? {
        let entry = entry?;
        let name_s = entry.file_name().to_string_lossy().to_string();
        if produced.contains(&name_s) {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            std::fs::remove_dir_all(&path)?;
        } else if is_rt_source(&name_s) {
            // Only Go and assembly sources are ours to remove. Any other file
            // in here was not put there by the compiler, so leave it rather
            // than deleting something whose owner we cannot identify.
            std::fs::remove_file(&path)?;
        }
    }
    Ok(())
}

/// A runtime source file the build compiles: Go, or Go assembly (`rt/stackhi`
/// reads the goroutine's stack bound in `stackhi_<arch>.s`, the stack byte
/// guard of `rt/stack_guard.go`). A `.s` file left out is a link error on
/// every app (`missing function body`), so both kinds are copied and pruned.
pub(crate) fn is_rt_source(name: &str) -> bool {
    name.ends_with(".go") || name.ends_with(".s")
}

#[cfg(test)]
mod copy_rt_file_tests {
    use super::copy_rt_file;

    fn scratch(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!(
            "sky-copy-rt-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A changed file is REPLACED (a new inode), never rewritten in place: a
    /// reader that opened the old file reads it whole, and no reader can open
    /// a truncated one. An unchanged file is not touched. No temporary is
    /// left behind.
    #[cfg(unix)]
    #[test]
    fn a_changed_runtime_file_is_replaced_in_one_step_and_an_equal_one_is_left_alone() {
        use std::io::Read;
        use std::os::unix::fs::MetadataExt;
        let d = scratch("replace");
        let (src, dst) = (d.join("src.go"), d.join("out.go"));
        std::fs::write(&src, "package rt\n// new\n").unwrap();
        std::fs::write(&dst, "package rt\n// old\n").unwrap();
        let mut held = std::fs::File::open(&dst).unwrap();
        let before = std::fs::metadata(&dst).unwrap().ino();
        copy_rt_file(&src, &dst).unwrap();
        let after = std::fs::metadata(&dst).unwrap().ino();
        assert_ne!(
            before, after,
            "the file must be replaced, not rewritten in place"
        );
        let mut old = String::new();
        held.read_to_string(&mut old).unwrap();
        assert_eq!(
            old, "package rt\n// old\n",
            "an open reader keeps the whole old file"
        );
        assert_eq!(
            std::fs::read_to_string(&dst).unwrap(),
            "package rt\n// new\n"
        );
        copy_rt_file(&src, &dst).unwrap();
        assert_eq!(
            std::fs::metadata(&dst).unwrap().ino(),
            after,
            "equal bytes: untouched"
        );
        let names: Vec<String> = std::fs::read_dir(&d)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(names.iter().all(|n| !n.contains("sky-tmp")), "{names:?}");
        let _ = std::fs::remove_dir_all(&d);
    }
}

// ---- module loading (mirrors xtask/infer_gate) ---------------------------

/// Load every Sky-source module from fetched package dependencies under
/// `.skydeps/<pkg>/src/`. A package ships its own demo `module Main`; those are
/// dropped here so they can never be mistaken for — nor shadow — the consuming
/// example's entry point. Enumeration is sorted (via `load_dir`) so the result
/// is deterministic. Absent `.skydeps/` → empty (the common no-deps case).
/// Assemble a read-only source db for `example_dir`: stdlib + fetched `.skydeps`
/// + the project's own `src/`, each registered as a module. Returns the db, the
/// entry module id, and the app (check) module ids — the same load path
/// [`assemble_and_emit_with`] uses, stopping BEFORE type-check / lower / emit.
/// Used by read-only analyses (`sky spa-partition`) that need the resolved world
/// without building. Reuses the SAME loader primitives (`load_dir` /
/// `load_skydeps` / `configured_source_root`), never a parallel discovery.
pub(crate) fn load_source_db(
    repo_root: &Path,
    example_dir: &Path,
    entry_module: Option<&str>,
) -> Result<(skydb::SkyDatabase, base::ModuleId, Vec<base::ModuleId>), String> {
    timing_role(example_dir);
    let _source_load_phase = crate::timings::phase("source database load");
    crate::timings::count_source_load();
    let mut db = skydb::SkyDatabase::with_kernel();
    let mut next_id: u32 = 0;
    let stdlib = load_dir(&db, &mut next_id, &repo_root.join("sky-stdlib"));
    if stdlib.is_empty() {
        return Err("no stdlib under sky-stdlib".into());
    }
    let stdlib_names: std::collections::BTreeSet<String> =
        stdlib.iter().map(|(n, _, _)| n.clone()).collect();
    for (n, file, _p) in stdlib {
        db.add_module(&n, file);
    }
    let (registry, notes) = load_registry_dependencies(&db, &mut next_id, example_dir, repo_root)?;
    for note in notes {
        eprintln!("  {note}");
    }
    let registry_files: Vec<(String, skydb::SourceFile)> =
        registry.iter().map(|(n, f, _)| (n.clone(), *f)).collect();
    // The registry packages and the path dependencies, as the build loads
    // them: registered before the project's own modules (which shadow a
    // same-named one) and type-checked below. They are not in `check_ids`: an
    // analysis over this db (the Sky.Spa split) treats them as the
    // dependencies the generated projects declare, never as project modules
    // to copy.
    let (path_locals, _) = load_path_dependency_sources(&db, &mut next_id, example_dir);
    let mut dep_locals = registry;
    dep_locals.extend(path_locals);
    let source_root = configured_source_root(example_dir);
    if let Some(e) = unreadable_sources(example_dir, &[example_dir.join(&source_root)]) {
        return Err(e);
    }
    let locals = load_dir(&db, &mut next_id, &example_dir.join(&source_root));
    if locals.is_empty() {
        return Err(format!("no .sky under {source_root}/"));
    }
    check_module_ownership(example_dir, &stdlib_names, &dep_locals, &locals)?;
    let mut path_mods: Vec<(base::ModuleId, PathBuf)> = Vec::new();
    for (n, file, p) in dep_locals {
        path_mods.push((db.add_module(&n, file), p));
    }
    let mut entry = None;
    let mut check_ids: Vec<base::ModuleId> = Vec::new();
    for (n, file, _p) in locals {
        let id = db.add_module(&n, file);
        check_ids.push(id);
        let is_entry = match entry_module {
            Some(want) => n == want,
            None => n == "Main" || n.ends_with(".Main") || n == "main",
        };
        if is_entry {
            entry = Some(id);
        }
    }
    let entry = entry.ok_or_else(|| match entry_module {
        Some(want) => format!("no entry module named {want}"),
        None => "no entry module named Main".into(),
    })?;
    // The same pinned Go-FFI signatures the build checks against, so an
    // analysis over this db (the Sky.Spa partition) types FFI calls exactly as
    // `sky check` does.
    let mut surface = ffi_type_surface(&load_ffi_surface(example_dir));
    let mut trust = ffi_trust(&db, repo_root, example_dir, &check_ids);
    trust.packages = registry_package_names(&db, &registry_files);
    surface.set_trust(trust);
    db.set_ffi_surface(std::sync::Arc::new(surface));
    // A dependency module (registry package or path dependency) is checked,
    // as the build does, and an error is reported under the module's own
    // path. A module the project shadows (it declares the same name) is the
    // project's and is checked by the caller.
    path_mods.retain(|(m, _)| !check_ids.contains(m));
    if !path_mods.is_empty() {
        let ids: Vec<base::ModuleId> = path_mods.iter().map(|(m, _)| *m).collect();
        crate::timings::count_type_check();
        let checked = ty::check_modules(&db, &ids);
        let errors: Vec<diagnostics::Diagnostic> = checked
            .diagnostics
            .iter()
            .filter(|d| is_build_rejection(d))
            .map(as_build_error)
            .collect();
        if !errors.is_empty() {
            let text: std::collections::HashMap<base::FileId, String> = path_mods
                .iter()
                .map(|(m, _)| {
                    (
                        base::FileId(m.index()),
                        db.source_file(*m).text(&db).to_string(),
                    )
                })
                .collect();
            let paths: std::collections::HashMap<base::FileId, String> = path_mods
                .iter()
                .map(|(m, p)| (base::FileId(m.index()), display_path(example_dir, p)))
                .collect();
            let sources = CliSources {
                text: &text,
                paths: &paths,
            };
            return Err(render_diags(&errors, &sources).render());
        }
    }
    Ok((db, entry, check_ids))
}

/// Load the project's fetched REGISTRY Sky packages (`.skydeps/<pkg>/src/`),
/// parsed but NOT registered, and check the local path dependencies are
/// present. Returns the package modules (name, file, path) and the notes of any
/// local Go path dependency whose stale FFI surface was refreshed, for the
/// caller to print.
///
/// The caller registers the package modules as CHECKED modules, exactly as it
/// does a path dependency's: parse-gated, type-checked (the `[E1011]` scan and
/// the Go-FFI `Result` included) and reported under their own path. v0.27.0:
/// they used to be registered here as trusted, never in `check_ids`, so a
/// package binding `probe : String -> Int = Ffi.kernel "Crypto_sha256"` passed
/// `sky check` and panicked at run time. A pinned version is not a verdict: the
/// same text can be fetched into a project whose compiler, stdlib or Go
/// surface differs from the one its author checked against.
///
/// One of the two dependency loaders every db shares (the build,
/// [`assemble_and_emit_with`], and every analysis db, [`load_source_db`]:
/// the Sky.Spa split, `sky spa-partition`, the diagrams, the fuzz harnesses),
/// so an analysis sees exactly the modules the build compiles. The other is
/// [`load_path_dependency_sources`].
///
/// Registry packages load BEFORE the project's own `src/` so a package's demo
/// `Main` is dropped and never shadows the project's real `Main`. `sky build`
/// never network-clones: a declared `[dependencies]` package whose
/// `.skydeps/<slug>/` tree is absent is an actionable error naming `sky
/// install`, and a declared path directory that is gone stops the load the
/// same way. (An empty or absent `[dependencies]` section is a no-op.)
pub(crate) fn load_registry_dependencies(
    db: &skydb::SkyDatabase,
    next_id: &mut u32,
    example_dir: &Path,
    repo_root: &Path,
) -> Result<(Vec<(String, skydb::SourceFile, PathBuf)>, Vec<String>), String> {
    for (path, _spec) in crate::ffi_ops::read_sky_dependencies(&example_dir.join("sky.toml")) {
        let slug = path.replace('/', "_");
        if !example_dir.join(".skydeps").join(&slug).is_dir() {
            return Err(format!(
                "Sky dependency {path} not fetched — run 'sky install'"
            ));
        }
    }
    let packages = load_skydeps(db, next_id, &example_dir.join(".skydeps"));
    if let Some(e) = crate::path_deps::missing_error(example_dir) {
        return Err(e);
    }
    // A local Go path dependency whose exported API changed since its surface
    // was generated is re-inspected now, before the surface is loaded: the
    // bindings would otherwise call a function that no longer exists (or miss
    // a new one). Registry dependencies keep their pinned surface.
    let notes = crate::ffi_ops::refresh_stale_path_surfaces(example_dir, repo_root)?;
    Ok((packages, notes))
}

/// The modules of the project's local Sky PATH dependencies (`sky add ./dir`,
/// from each package's source root), parsed but NOT registered, with the set
/// of their files. The caller registers them as APP modules — parse-gated,
/// type-checked, reported under their own path — before the project's own
/// modules, so a same-named local module shadows them; a path module never
/// provides the entry (a package's demo `Main` is dropped here).
///
/// The build and [`load_source_db`] both call it. v0.27.0: `load_source_db`
/// loaded no path package, so the Sky.Spa split type-checked `import Geo.Shape
/// exposing (Point)` against a missing module and failed with `Point vs
/// record` on a program `sky check` accepted.
/// Refuse a module world in which a dependency takes a standard-library or
/// kernel name, two dependencies define one module, or the project replaces a
/// standard-library or dependency module ([`crate::module_ownership`]). Both
/// loaders call it with the same lists, before any module is registered.
fn check_module_ownership(
    example_dir: &Path,
    stdlib: &std::collections::BTreeSet<String>,
    deps: &[(String, skydb::SourceFile, PathBuf)],
    app: &[(String, skydb::SourceFile, PathBuf)],
) -> Result<(), String> {
    use crate::module_ownership::{check, path_dep_owner, registry_owner, Owner};
    let skydeps = example_dir.join(".skydeps");
    let source_dirs = crate::path_deps::sky_source_dirs(example_dir);
    let mut modules: Vec<(String, Owner, PathBuf)> = Vec::new();
    for (n, _, p) in deps {
        let owner = if p.starts_with(&skydeps) {
            registry_owner(example_dir, p)
        } else {
            path_dep_owner(&source_dirs, p)
        };
        modules.push((n.clone(), owner, p.clone()));
    }
    for (n, _, p) in app {
        modules.push((n.clone(), Owner::App, p.clone()));
    }
    check(example_dir, stdlib, &modules)
}

pub(crate) fn load_path_dependency_sources(
    db: &skydb::SkyDatabase,
    next_id: &mut u32,
    example_dir: &Path,
) -> (
    Vec<(String, skydb::SourceFile, PathBuf)>,
    std::collections::HashSet<PathBuf>,
) {
    let mut out = Vec::new();
    let mut files: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    for dir in crate::path_deps::sky_source_dirs(example_dir) {
        for (n, file, p) in load_dir(db, next_id, &dir) {
            if n == "Main" || n == "main" {
                continue;
            }
            files.insert(p.clone());
            out.push((n, file, p));
        }
    }
    (out, files)
}

pub(crate) fn load_skydeps(
    sdb: &skydb::SkyDatabase,
    next_id: &mut u32,
    skydeps: &Path,
) -> Vec<(String, skydb::SourceFile, PathBuf)> {
    let mut out = Vec::new();
    for path in enumerate_skydep_files(skydeps) {
        let Ok(src) = std::fs::read_to_string(&path) else {
            continue;
        };
        let (n, file) = parse_via_salsa(sdb, next_id, src, &path);
        if n == "Main" || n == "main" {
            continue;
        }
        out.push((n, file, path));
    }
    out
}

/// The registry-package module names still held by `db` after registration
/// (a same-named project or path module replaces the package's file and is
/// not a package module any more). These get no `Sky.Ffi` grant
/// (`hir::FfiTrust::packages`).
fn registry_package_names(
    db: &skydb::SkyDatabase,
    packages: &[(String, skydb::SourceFile)],
) -> std::collections::BTreeSet<String> {
    packages
        .iter()
        .filter(|(n, file)| {
            hir::SkyDb::module_by_name(db, n).is_some_and(|m| db.source_file(m) == *file)
        })
        .map(|(n, _)| n.clone())
        .collect()
}

/// Enumerate every `.sky` source file under `<skydeps>/<pkg>/src/`, sorted, over
/// all package directories (sorted). The single source of truth for which files
/// a project's fetched Sky dependencies contribute — shared by the build's
/// [`load_skydeps`] and the LSP's external-dep loader so the two never drift.
/// Absent `.skydeps/` → empty (the common no-deps case). `collect_sky` (via
/// `load_dir`) deliberately prunes any path under `.skydeps/`, so this walks the
/// dep `src/` trees directly with the unfiltered collector. The project's
/// LOCAL Sky path dependencies (`sky add ./dir`) follow, from their source
/// roots.
pub fn enumerate_dependency_files(project_dir: &Path) -> Vec<PathBuf> {
    let mut out = enumerate_skydep_files(&project_dir.join(".skydeps"));
    for dir in crate::path_deps::sky_source_dirs(project_dir) {
        collect_sky(&dir, &mut out);
    }
    out
}

/// Every `.sky` file under `<skydeps>/<pkg>/src/` (fetched packages only). See
/// [`enumerate_dependency_files`] for the full set including local path
/// dependencies.
pub fn enumerate_skydep_files(skydeps: &Path) -> Vec<PathBuf> {
    let mut pkgs: Vec<PathBuf> = match std::fs::read_dir(skydeps) {
        Ok(rd) => rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .collect(),
        Err(_) => return Vec::new(),
    };
    pkgs.sort();
    let mut out = Vec::new();
    for pkg in pkgs {
        collect_sky_unfiltered(&pkg.join("src"), &mut out);
    }
    out
}

/// Route a module's source through the Stage-A salsa input + Stage-B `parse`
/// query (doc 01, doc 12): intern the text as a [`skydb::SourceFile`] and read
/// its name off the memoised `parse` leaf query. `next_id` mints a distinct
/// `file_id` per module (the module's load-order ordinal). Returns the module's
/// declared name (from its header, else file stem) + the `SourceFile` input
/// handle — the whole module set now lives in the salsa db (the resolve-stage
/// port), so `resolve`/`module_exports` key off these handles rather than cloned
/// `Parse`s. No `FileId`/span reaches emitted Go, so build + repro are unchanged.
/// How a diagnostic names a source file: relative to the project root, with
/// `/` separators — `src/Main.sky`, `tests/FooTest.sky`, or, for a path
/// dependency outside the project, `../widgets/src/Widget.sky`. Falls back to
/// the path as loaded when no relative form exists (another drive).
fn display_path(project_dir: &Path, p: &Path) -> String {
    let slash = |x: &Path| x.to_string_lossy().replace('\\', "/");
    if let Ok(rel) = p.strip_prefix(project_dir) {
        return slash(rel);
    }
    let canon = |x: &Path| x.canonicalize().unwrap_or_else(|_| x.to_path_buf());
    let (base, target) = (canon(project_dir), canon(p));
    let b: Vec<_> = base.components().collect();
    let t: Vec<_> = target.components().collect();
    let common = b.iter().zip(&t).take_while(|(x, y)| x == y).count();
    if common == 0 {
        return slash(p);
    }
    let mut rel = PathBuf::new();
    for _ in common..b.len() {
        rel.push("..");
    }
    for c in &t[common..] {
        rel.push(c.as_os_str());
    }
    slash(&rel)
}

/// Non-self-referential diagnostic facade over the database's exact input
/// owners. No source String or Parse is copied; the owned map contains stable
/// SourceFile handles only. Returned text cannot outlive this shared DB borrow.
struct AssemblySources<'a> {
    db: &'a skydb::SkyDatabase,
    files: std::collections::HashMap<base::FileId, skydb::SourceFile>,
    paths: &'a std::collections::HashMap<base::FileId, String>,
}

fn assembly_sources<'a>(
    db: &'a skydb::SkyDatabase,
    modules: &[base::ModuleId],
    paths: &'a std::collections::HashMap<base::FileId, String>,
) -> AssemblySources<'a> {
    let files = modules
        .iter()
        .map(|m| (base::FileId(m.index()), db.source_file(*m)))
        .collect();
    AssemblySources { db, files, paths }
}

impl diagnostics::SourceProvider for AssemblySources<'_> {
    fn text(&self, file: base::FileId) -> Option<&str> {
        self.files
            .get(&file)
            .map(|input| input.text(self.db).as_str())
    }
    fn path(&self, file: base::FileId) -> Option<&str> {
        self.paths.get(&file).map(String::as_str)
    }
}

/// A CLI source provider: the `FileId → text` map for the caret excerpt PLUS a
/// `FileId → display path` map so the header shows `src/Main.sky:line:col`
/// (matching the oracle) rather than a bare `line:col`.
struct CliSources<'a> {
    text: &'a std::collections::HashMap<base::FileId, String>,
    paths: &'a std::collections::HashMap<base::FileId, String>,
}

impl diagnostics::SourceProvider for CliSources<'_> {
    fn text(&self, file: base::FileId) -> Option<&str> {
        self.text.get(&file).map(String::as_str)
    }
    fn path(&self, file: base::FileId) -> Option<&str> {
        self.paths.get(&file).map(String::as_str)
    }
}

/// Render a batch of Sky-frontend diagnostics as Elm-style terminal blocks,
/// one per diagnostic, separated by a blank line. `sources` supplies each span's
/// source line for the caret excerpt + the module's display path for the header
/// (`Diagnostic::render_cli`). The joined string becomes the `BuildReport.note`
/// printed by `sky`.
/// Whether a type-check diagnostic fails a build: an `[E1…]` name error or an
/// `[E2…]` type error at error severity, or a non-exhaustive `case`
/// (`[E3001]`). `ty::exhaustive` produces `[E3001]` at WARNING severity (the
/// `infer` gate counts it on its own axis), yet every build gate rejects it, so
/// a filter on `Severity::Error` alone silently dropped it.
pub(crate) fn is_build_rejection(d: &diagnostics::Diagnostic) -> bool {
    d.code.0 == "E3001"
        || (d.severity == diagnostics::Severity::Error
            && (d.code.0.starts_with("E1") || d.code.0.starts_with("E2")))
}

/// A diagnostic that fails the build, reported at ERROR severity. An `[E3001]`
/// kept its warning severity and printed as `warning:`, followed by an EMPTY
/// `sky check:` failure line, because the CLI prints only the errors there.
pub(crate) fn as_build_error(d: &diagnostics::Diagnostic) -> diagnostics::Diagnostic {
    let mut d = d.clone();
    d.severity = diagnostics::Severity::Error;
    d
}

fn render_diags(
    diags: &[diagnostics::Diagnostic],
    sources: &dyn diagnostics::SourceProvider,
) -> BuildFailure {
    BuildFailure {
        diagnostics: diags
            .iter()
            .map(|d| diagnostics::Reported::from_diagnostic(d, sources))
            .collect(),
    }
}

/// Why the front half of a build (parse → type → lower → emit) stopped: the
/// diagnostics, resolved against their sources. The CLI's text mode prints
/// [`BuildFailure::render`] and its `--format json` mode prints the fields of
/// the same values, so the two modes report the same diagnostics.
pub(crate) struct BuildFailure {
    pub(crate) diagnostics: Vec<diagnostics::Reported>,
}

impl BuildFailure {
    /// The human text: every diagnostic's rendering, joined by a newline.
    pub(crate) fn render(&self) -> String {
        self.diagnostics
            .iter()
            .map(|d| d.rendered.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// A driver failure with no source span ("no entry module named Main").
impl From<String> for BuildFailure {
    fn from(message: String) -> Self {
        BuildFailure {
            diagnostics: vec![diagnostics::Reported::plain(
                diagnostics::Severity::Error,
                diagnostics::Origin::Sky,
                message,
            )],
        }
    }
}

impl From<&str> for BuildFailure {
    fn from(message: &str) -> Self {
        BuildFailure::from(message.to_string())
    }
}

fn parse_via_salsa(
    db: &skydb::SkyDatabase,
    next_id: &mut u32,
    src: String,
    path: &Path,
) -> (String, skydb::SourceFile) {
    let file = db.new_source(*next_id, src);
    *next_id += 1;
    let name = module_name(skydb::parse(db, file), path);
    (name, file)
}

/// Recursively collect `*.sky` files, sorted, with no generated-dir pruning.
/// Used for `.skydeps/` trees which `collect_sky` deliberately excludes.
fn collect_sky_unfiltered(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<PathBuf> = match std::fs::read_dir(dir) {
        Ok(rd) => rd.filter_map(|e| e.ok().map(|e| e.path())).collect(),
        Err(_) => return,
    };
    entries.sort();
    for path in entries {
        if path.is_dir() {
            collect_sky_unfiltered(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("sky") {
            out.push(path);
        }
    }
}

/// A `.sky` file under `roots` that cannot be read as text. [`load_dir`]
/// skips such a file, so a project whose only module is not valid UTF-8 was
/// reported as "no .sky under src/" (F-15); this names the file instead.
fn unreadable_sources(project_dir: &Path, roots: &[PathBuf]) -> Option<String> {
    for root in roots {
        let mut files = Vec::new();
        collect_sky(root, &mut files);
        for f in files {
            let shown = display_path(project_dir, &f);
            match std::fs::read(&f) {
                Ok(bytes) => {
                    if let Err(e) = std::str::from_utf8(&bytes) {
                        return Some(format!(
                            "{shown} is not valid UTF-8 (byte {}); Sky source must be UTF-8",
                            e.valid_up_to()
                        ));
                    }
                }
                Err(e) => return Some(format!("cannot read {shown}: {e}")),
            }
        }
    }
    None
}

pub(crate) fn load_dir(
    sdb: &skydb::SkyDatabase,
    next_id: &mut u32,
    dir: &Path,
) -> Vec<(String, skydb::SourceFile, PathBuf)> {
    let mut files = Vec::new();
    collect_sky(dir, &mut files);
    let mut out = Vec::new();
    for path in files {
        let Ok(src) = std::fs::read_to_string(&path) else {
            continue;
        };
        let (name, file) = parse_via_salsa(sdb, next_id, src, &path);
        out.push((name, file, path));
    }
    out
}

fn module_name(parse: &syntax::Parse, path: &Path) -> String {
    let tree = parse.tree();
    if let Some(n) = tree
        .module_header()
        .and_then(|h| h.name())
        .map(|n| n.text())
    {
        if !n.is_empty() {
            return n;
        }
    }
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Main")
        .to_string()
}

fn is_generated(path: &Path) -> bool {
    path.components().any(|c| {
        matches!(
            c.as_os_str().to_str(),
            Some("sky-out") | Some("sky-out-rust") | Some(".skycache") | Some(".skydeps")
        )
    })
}

pub(crate) fn collect_sky(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<PathBuf> = match std::fs::read_dir(dir) {
        Ok(rd) => rd.filter_map(|e| e.ok().map(|e| e.path())).collect(),
        Err(_) => return,
    };
    entries.sort();
    for path in entries {
        if is_generated(&path) {
            continue;
        }
        if path.is_dir() {
            collect_sky(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("sky") {
            out.push(path);
        }
    }
}

#[cfg(test)]
mod embed_bundle_tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sky-p5b-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// The `go:embed` directive, the `EmbeddedPostgresBundleName` assignment and
    /// the staged file must all name one literal. They are three separate
    /// strings in the generated Go; if they drift, the binary carries an archive
    /// under a name nothing opens, and the failure is at first start on the
    /// deployed host rather than here.
    #[test]
    fn the_generated_go_names_the_staged_archive_three_times_consistently() {
        let root = scratch("gen");
        let src = root.join("bundle.tar.gz");
        std::fs::write(&src, b"pretend gzip").unwrap();
        let out = root.join("sky-out");
        std::fs::create_dir_all(&out).unwrap();

        write_postgres_bundle(Some(&src), &out).unwrap();

        let staged = out.join(EMBEDDED_BUNDLE_FILENAME);
        assert!(staged.is_file(), "the archive was not staged");
        assert_eq!(std::fs::read(&staged).unwrap(), b"pretend gzip");

        let go = std::fs::read_to_string(out.join(EMBEDDED_BUNDLE_GO)).unwrap();
        assert!(
            go.contains(&format!("//go:embed {EMBEDDED_BUNDLE_FILENAME}")),
            "{go}"
        );
        assert!(
            go.contains(&format!(
                "rt.EmbeddedPostgresBundleName = \"{EMBEDDED_BUNDLE_FILENAME}\""
            )),
            "{go}"
        );
        assert!(
            go.contains("rt.EmbeddedPostgresBundle = skyEmbeddedPostgresBundle"),
            "{go}"
        );
        // The two calls that START a cluster belong in `func main()`, never here:
        // `[database] path`/`url` arrive as rt.SetSkyDefault in the prologue
        // `init()`, and from a second `init()` the ambiguity check cannot see
        // them (filename order decides which runs first).
        assert!(
            !go.contains("MaybeStartEmbeddedPostgres"),
            "the start call must not be emitted into an init(): {go}"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// A build without `--embed` must leave nothing behind. Otherwise the first
    /// `--embed` build in a project silently makes every later ordinary build
    /// 25MB heavier, which is the "non-embed builds pay nothing" property
    /// failing in the most expensive possible way.
    #[test]
    fn a_build_without_embed_removes_what_an_earlier_embed_build_left() {
        let root = scratch("clean");
        let src = root.join("bundle.tar.gz");
        std::fs::write(&src, b"pretend gzip").unwrap();
        let out = root.join("sky-out");
        std::fs::create_dir_all(&out).unwrap();

        write_postgres_bundle(Some(&src), &out).unwrap();
        assert!(out.join(EMBEDDED_BUNDLE_FILENAME).exists());

        write_postgres_bundle(None, &out).unwrap();
        for f in [
            EMBEDDED_BUNDLE_FILENAME,
            EMBEDDED_BUNDLE_GO,
            EMBEDDED_BUNDLE_STAMP,
        ] {
            assert!(!out.join(f).exists(), "{f} survived a non-embed build");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The generated `embedded_migrations.go` SETS the migrations and does
    /// nothing else.
    ///
    /// It used to call `rt.MaybeApplyEmbeddedMigrationsAndExit()` from the same
    /// `init()`, which made `SKY_DB_OP=migrate ./app --embed` impossible by
    /// construction: Go runs every `init()` before `main`, the embedded cluster
    /// is started from `main`, so the migration ran against a database that did
    /// not exist yet and the binary exited saying so. The call belongs in
    /// `main`, immediately after the start (see `lower_main` in
    /// `rust/crates/lower/src/lower.rs` and
    /// `rust/crates/project/tests/embedded_main_prologue.rs`). The ASSIGNMENT
    /// stays here — a variable has no ordering requirement beyond "before `main`
    /// reads it", which is exactly what `init()` guarantees.
    #[test]
    fn the_generated_migrations_init_sets_them_and_does_not_apply_them() {
        let root = scratch("migrations");
        let out = root.join("sky-out");
        std::fs::create_dir_all(&out).unwrap();
        let mig = root.join("db").join("migrations");
        std::fs::create_dir_all(&mig).unwrap();
        std::fs::write(
            mig.join("0001_widgets.json"),
            r#"{"id":"0001_widgets","ops":[{"kind":"createTable","table":"widgets"}]}"#,
        )
        .unwrap();

        write_embedded_migrations(&root, &out).unwrap();
        let target = out.join("embedded_migrations.go");
        let go = std::fs::read_to_string(&target).unwrap();
        // Comment lines are stripped: the file explains WHY it does not apply the
        // migrations, and a gate that reads its own explanation as the thing it
        // forbids would make the file undocumentable.
        let code = go
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(code.contains("rt.SkyEmbeddedMigrations = "), "{go}");
        assert!(
            code.contains("0001_widgets"),
            "the migration body is missing:\n{go}"
        );
        assert!(
            !code.contains("rt.MaybeApplyEmbeddedMigrationsAndExit()"),
            "the migration is applied from an init(), which runs BEFORE main — so \
             before `--embed` has started the database it is supposed to migrate:\n{go}"
        );

        // Dropping the migrations drops the generated file, so a rebuilt binary
        // never ships migrations the project no longer has.
        std::fs::remove_dir_all(root.join("db")).unwrap();
        write_embedded_migrations(&root, &out).unwrap();
        assert!(!target.exists(), "a stale embedded_migrations.go survived");

        let _ = std::fs::remove_dir_all(&root);
    }

    /// Two `--embed` builds with nothing changed copy the archive once.
    #[test]
    fn re_staging_an_unchanged_bundle_is_a_no_op() {
        let root = scratch("idem");
        let src = root.join("bundle.tar.gz");
        std::fs::write(&src, b"pretend gzip").unwrap();
        let out = root.join("sky-out");
        std::fs::create_dir_all(&out).unwrap();

        write_postgres_bundle(Some(&src), &out).unwrap();
        let staged = out.join(EMBEDDED_BUNDLE_FILENAME);
        let first = std::fs::metadata(&staged).unwrap().modified().unwrap();

        // Scribble on the staged copy: if it is re-copied, the scribble is gone.
        std::fs::write(&staged, b"scribbled").unwrap();
        write_postgres_bundle(Some(&src), &out).unwrap();
        assert_eq!(
            std::fs::read(&staged).unwrap(),
            b"scribbled",
            "an unchanged bundle was staged a second time"
        );
        let _ = first;

        // A CHANGED source is re-staged, though — that is the whole point of the
        // stamp carrying length and mtime rather than just the path.
        std::fs::write(&src, b"a different pretend gzip").unwrap();
        write_postgres_bundle(Some(&src), &out).unwrap();
        assert_eq!(std::fs::read(&staged).unwrap(), b"a different pretend gzip");

        let _ = std::fs::remove_dir_all(&root);
    }

    /// An interrupted download or pack leaves a zero-length archive. Embedding
    /// it produces a binary whose only failure is at first start, on the host.
    #[test]
    fn an_empty_or_missing_archive_fails_the_build_rather_than_being_embedded() {
        let root = scratch("empty");
        let out = root.join("sky-out");
        std::fs::create_dir_all(&out).unwrap();

        let empty = root.join("empty.tar.gz");
        std::fs::write(&empty, b"").unwrap();
        let e = write_postgres_bundle(Some(&empty), &out).unwrap_err();
        assert!(e.contains("empty"), "{e}");
        assert!(!out.join(EMBEDDED_BUNDLE_FILENAME).exists());

        let e = write_postgres_bundle(Some(&root.join("nope.tar.gz")), &out).unwrap_err();
        assert!(e.contains("cannot read"), "{e}");

        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod sky_toml_tests {
    use super::{
        accepted_config_keys, configured_bin_name, configured_source_root, db_driver_conflict,
        driver_for_dsn, ignored_config_key_warnings, read_sky_toml_config, sky_toml_flag,
        sky_toml_section_key, unknown_config_keys,
    };

    #[test]
    fn goflags_preserve_user_flags_and_force_mod_and_buildvcs() {
        // Empty env → just Sky's two required flags.
        assert_eq!(crate::go_cmd::goflags_from(""), "-mod=mod -buildvcs=false");
        // A user's -buildvcs=false is honoured (dedup — Sky forces it anyway);
        // an unrelated flag is kept.
        assert_eq!(
            crate::go_cmd::goflags_from("-buildvcs=false -tags netgo"),
            "-tags netgo -mod=mod -buildvcs=false"
        );
        // A conflicting user -mod / -buildvcs is replaced by Sky's values.
        assert_eq!(
            crate::go_cmd::goflags_from("-mod=vendor -buildvcs=true"),
            "-mod=mod -buildvcs=false"
        );
    }

    #[test]
    fn live_keys_map_to_runtime_default_suffixes_and_auth_is_inert() {
        let dir = std::env::temp_dir().join(format!("skytoml-cfg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sky.toml");
        std::fs::write(
            &path,
            "name = \"x\"\n[env]\nprefix = \"FENCE\"\n[live]\nport = 9000\n\
             static = \"public\"\nstore = \"sqlite\"\nstorePath = \"s.db\"\nttl = \"24h\"\n\
             maxBodyBytes = 10485760\n[auth]\ncookieName = \"my_sid\"\ntokenTtl = 3600\n\
             driver = \"jwt\"\n[log]\nformat = \"json\"\nlevel = \"debug\"\n\
             [database]\ndriver = \"sqlite\"\npath = \"app.db\"\n",
        )
        .unwrap();
        let cfg = read_sky_toml_config(&path);

        assert_eq!(cfg.port.as_deref(), Some("9000"));
        let has = |suffix: &str, value: &str| {
            cfg.extra_defaults
                .iter()
                .any(|(s, v)| s == suffix && v == value)
        };
        // [live] keys → the suffixes the runtime reads (previously dropped).
        assert!(has("LIVE_STATIC_DIR", "public"), "{:?}", cfg.extra_defaults);
        assert!(has("LIVE_STORE", "sqlite"));
        assert!(has("LIVE_STORE_PATH", "s.db"));
        assert!(has("LIVE_TTL", "24h"));
        assert!(has("LIVE_MAX_BODY_BYTES", "10485760"));
        // [auth] is DELETED (§1.11): its keys seed NOTHING — no AUTH_* suffix is
        // emitted for any program. They are picked up by the inert-key warning
        // and their Removed migration rows instead.
        assert!(
            !cfg.extra_defaults
                .iter()
                .any(|(s, _)| s.starts_with("AUTH_")),
            "no AUTH_* suffix may be seeded: {:?}",
            cfg.extra_defaults
        );
        // [log] keys → Std.Log's LOG_FORMAT / LOG_LEVEL.
        assert!(has("LOG_FORMAT", "json"));
        assert!(has("LOG_LEVEL", "debug"));
        // [database]. `path` is real — the runtime reads DB_PATH. `driver` is
        // NOT: nothing in runtime-go ever read DB_DRIVER / SKY_DB_DRIVER, and
        // the driver is chosen from the DSN's shape (`rt.detectDriver`,
        // runtime-go/rt/db_auth.go). Emitting it advertised a contract that did
        // not exist — two docs promised `SKY_DB_DRIVER` would select the driver.
        // The declared value is kept for the consistency check below, never
        // emitted as an env default.
        assert!(has("DB_PATH", "app.db"));
        assert!(
            !cfg.extra_defaults.iter().any(|(s, _)| s == "DB_DRIVER"),
            "DB_DRIVER must not be emitted — nothing reads it: {:?}",
            cfg.extra_defaults
        );
        assert_eq!(cfg.db_driver.as_deref(), Some("sqlite"));
        assert_eq!(cfg.db_dsn.as_deref(), Some("app.db"));
        // [env] prefix is a dedicated field (emitted as rt.SetEnvPrefix).
        assert_eq!(cfg.env_prefix.as_deref(), Some("FENCE"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `[jobs]` must reach the two suffixes `jobs_kernel.go` actually reads.
    ///
    /// It reached NOTHING before v0.19.14: no `jobs` arm existed, so the
    /// parser's `_ => {}` dropped the section — while the runtime's own degrade
    /// message instructed operators to "set sky.toml [jobs] store_path", and
    /// with `ENV=production` turned an unopenable store into a hard startup
    /// failure. Following the instruction changed nothing and the app still
    /// refused to start.
    #[test]
    fn jobs_section_seeds_the_store_env_defaults() {
        let dir = std::env::temp_dir().join("sky-jobs-toml-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sky.toml");
        std::fs::write(
            &path,
            "name = \"x\"\n[jobs]\nstore = \"postgres\"\n\
             storePath = \"postgres://u:p@h/db\"\n",
        )
        .unwrap();
        let cfg = read_sky_toml_config(&path);
        let has = |suffix: &str, value: &str| {
            cfg.extra_defaults
                .iter()
                .any(|(s, v)| s == suffix && v == value)
        };
        assert!(has("JOBS_STORE", "postgres"), "{:?}", cfg.extra_defaults);
        assert!(has("JOBS_STORE_PATH", "postgres://u:p@h/db"));
        // A section Sky reads in full must not also report itself unknown.
        assert!(
            cfg.unknown_config_keys.is_empty(),
            "{:?}",
            cfg.unknown_config_keys
        );

        // `store_path` is the spelling the runtime message used. It is accepted
        // rather than left inert, which is the whole point of this fix.
        std::fs::write(&path, "[jobs]\nstore_path = \"/tmp/j.db\"\n").unwrap();
        let cfg = read_sky_toml_config(&path);
        assert!(cfg
            .extra_defaults
            .iter()
            .any(|(s, v)| s == "JOBS_STORE_PATH" && v == "/tmp/j.db"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `[database]`'s pool + isolation keys must reach the suffixes
    /// `runtime-go/rt/db_pool.go` reads, and must not report themselves unknown.
    ///
    /// Before these existed, the PostgreSQL pool had no configuration surface at
    /// all — the runtime fell through on Go's `database/sql` defaults
    /// (`MaxOpenConns = 0`, i.e. unlimited) under a comment asserting those
    /// defaults were "already sane".
    #[test]
    fn database_pool_and_isolation_keys_seed_env_defaults() {
        let dir = std::env::temp_dir().join("sky-db-pool-toml-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sky.toml");
        std::fs::write(
            &path,
            "name = \"x\"\n[database]\nurl = \"postgres://u:p@h/db\"\n\
             maxOpenConns = 12\nmaxIdleConns = 12\n\
             connMaxLifetime = \"30m\"\nconnMaxIdleTime = \"5m\"\n\
             isolation = \"serializable\"\ntxRetry = 3\n",
        )
        .unwrap();
        let cfg = read_sky_toml_config(&path);
        let has = |suffix: &str, value: &str| {
            cfg.extra_defaults
                .iter()
                .any(|(s, v)| s == suffix && v == value)
        };
        assert!(has("DB_MAX_OPEN_CONNS", "12"), "{:?}", cfg.extra_defaults);
        assert!(has("DB_MAX_IDLE_CONNS", "12"));
        assert!(has("DB_CONN_MAX_LIFETIME", "30m"));
        assert!(has("DB_CONN_MAX_IDLE_TIME", "5m"));
        assert!(has("DB_ISOLATION", "serializable"));
        assert!(has("DB_TX_RETRY", "3"));
        assert!(
            cfg.unknown_config_keys.is_empty(),
            "{:?}",
            cfg.unknown_config_keys
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `[database] embedded` is the embedded-PostgreSQL opt-in
    /// (docs/skydb/embedded-postgres.md). It is read by `sky run`, not by the
    /// app, so it must seed NO runtime default — and it must not be reported as
    /// a key Sky ignores, because the one key that opts a project in cannot also
    /// be the one key that warns it has no effect.
    #[test]
    fn the_embedded_opt_in_is_a_toolchain_key_that_seeds_nothing_and_warns_nothing() {
        let dir = std::env::temp_dir().join("sky-embedded-toml-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sky.toml");
        std::fs::write(&path, "name = \"x\"\n[database]\nembedded = true\n").unwrap();

        let cfg = read_sky_toml_config(&path);
        assert!(
            !cfg.extra_defaults.iter().any(|(s, _)| s.starts_with("DB_")),
            "`embedded` must not reach the app's environment: {:?}",
            cfg.extra_defaults
        );
        assert!(
            cfg.unknown_config_keys.is_empty(),
            "the opt-in key reports itself as honoured by nothing: {:?}",
            cfg.unknown_config_keys
        );
        assert!(sky_toml_flag(&dir, "database", "embedded"));
        assert!(!sky_toml_flag(&dir, "database", "isolation"));

        // Bare TOML `false`, the quoted spellings, and the absent case.
        for (text, want) in [
            ("[database]\nembedded = false\n", false),
            ("[database]\nembedded = \"true\"\n", true),
            ("[database]\nembedded = true  # dev only\n", true),
            ("[database]\npath = \"a.db\"\n", false),
            // Right key, wrong section: the flag is scoped, or a `[live]
            // embedded` would silently start a PostgreSQL.
            ("[live]\nembedded = true\n", false),
        ] {
            std::fs::write(&path, text).unwrap();
            assert_eq!(
                sky_toml_flag(&dir, "database", "embedded"),
                want,
                "{text:?}"
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `sky_toml_section_key` must read a DSN back VERBATIM. The older
    /// `sky_toml_project_key` sanitises its value to a single path segment, so a
    /// `postgres://…` URL comes back as the default — a caller that used it for
    /// the embedded/DSN ambiguity check would see "no DSN declared" and start a
    /// cluster over the top of the operator's database.
    #[test]
    fn section_keys_come_back_verbatim_and_distinguish_empty_from_absent() {
        let dir = std::env::temp_dir().join("sky-section-key-test");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("sky.toml"),
            "name = \"x\"\n[env]\nprefix = \"FENCE\"\n\
             [database]\nurl = \"postgres://u:p@host/db\"\npath = \"\"\n",
        )
        .unwrap();

        assert_eq!(
            sky_toml_section_key(&dir, "database", "url").as_deref(),
            Some("postgres://u:p@host/db")
        );
        assert_eq!(
            sky_toml_section_key(&dir, "env", "prefix").as_deref(),
            Some("FENCE")
        );
        // Set-but-empty is not the same as absent.
        assert_eq!(
            sky_toml_section_key(&dir, "database", "path").as_deref(),
            Some("")
        );
        assert_eq!(sky_toml_section_key(&dir, "database", "driver"), None);
        assert_eq!(sky_toml_section_key(&dir, "nosuch", "url"), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A key in a runtime config section that Sky does not read must be
    /// REPORTED, not dropped.
    ///
    /// The `[auth]` keys below are not hypothetical: `examples/08-notes-app`
    /// and `examples/12-skyvote` both shipped exactly these. `[auth]` is now a
    /// DELETED section (its parse arms and prologue seeds are gone, §1.11), so
    /// EVERY key under it — including `cookieName`, once half-accepted — is
    /// reported as inert, and the message names `[auth]` as not a section Sky
    /// reads. A `[live]` typo (`prot`) is the other half of the class.
    /// A section another tool owns goes under `[tool.<name>]`, which Sky never
    /// reads and never warns about (also as an array of tables). A misspelt Sky
    /// section (`[liv]`) still warns, and an unknown top-level section warns ONCE
    /// (not once per key) and names the `[tool.<name>]` home. A project tool's
    /// own `[sqlgen]` section used to print one warning per key on every build.
    #[test]
    fn tool_sections_are_silent_and_misspelt_sections_still_warn() {
        let dir = std::env::temp_dir().join(format!("sky-tool-section-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sky.toml");
        std::fs::write(
            &path,
            "name = \"x\"\n[tool.sqlgen]\nout = \"src/Db\"\nschema = \"db/schema.sql\"\n\
             [tool.sqlgen.queries]\ndir = \"db/queries\"\n\
             [[tool.lint.rules]]\nname = \"no-todo\"\n\
             [sqlgen]\nout = \"src/Db\"\nschema = \"db/schema.sql\"\n\
             [liv]\nport = 9000\n",
        )
        .unwrap();
        let cfg = read_sky_toml_config(&path);
        assert!(
            !cfg.unknown_config_keys
                .iter()
                .any(|(s, _)| s == "tool" || s.starts_with("tool.")),
            "[tool.*] is never reported: {:?}",
            cfg.unknown_config_keys
        );
        let msgs = unknown_config_keys(&cfg.unknown_config_keys);
        assert!(
            !msgs.iter().any(|m| m.starts_with("sky.toml: `[tool")),
            "{msgs:?}"
        );
        let liv: Vec<&String> = msgs.iter().filter(|m| m.contains("`[liv]`")).collect();
        assert_eq!(liv.len(), 1, "a misspelt Sky section still warns: {msgs:?}");
        assert!(liv[0].contains("port"), "{}", liv[0]);
        assert!(
            liv[0].contains("Did you mean `[live]`?") && !liv[0].contains("[tool.liv]"),
            "a near miss names the Sky section, not a tool home: {}",
            liv[0]
        );
        let sqlgen: Vec<&String> = msgs.iter().filter(|m| m.contains("`[sqlgen]`")).collect();
        assert_eq!(
            sqlgen.len(),
            1,
            "one warning per unknown section, not per key: {msgs:?}"
        );
        assert!(
            sqlgen[0].contains("out") && sqlgen[0].contains("schema"),
            "it names the keys: {}",
            sqlgen[0]
        );
        assert!(
            sqlgen[0].contains("[tool.sqlgen]"),
            "it names the [tool.<name>] home: {}",
            sqlgen[0]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unknown_keys_in_config_sections_are_reported() {
        let dir = std::env::temp_dir().join("sky-unknown-key-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sky.toml");
        std::fs::write(
            &path,
            "name = \"x\"\n[auth]\nmethod = \"password\"\n\
             session_ttl = \"24h\"\nemail_verification = true\n\
             cookieName = \"ok\"\n[live]\nprot = 9000\n\
             [source]\nroot = \"src\"\n[\"go.dependencies\"]\n\"os\" = \"latest\"\n",
        )
        .unwrap();
        let cfg = read_sky_toml_config(&path);

        let flagged: Vec<&str> = cfg
            .unknown_config_keys
            .iter()
            .map(|(_, k)| k.as_str())
            .collect();
        assert!(flagged.contains(&"method"), "{flagged:?}");
        assert!(flagged.contains(&"session_ttl"), "{flagged:?}");
        assert!(flagged.contains(&"email_verification"), "{flagged:?}");
        // A typo in a real section is the other half of the class.
        assert!(flagged.contains(&"prot"), "{flagged:?}");
        // `[auth]` is gone: even `cookieName`, once an accepted key, is now inert
        // and must be flagged. (It is ALSO named by its Removed migration row —
        // the two are complementary, not exclusive.)
        assert!(flagged.contains(&"cookieName"), "{flagged:?}");
        // Sections consumed elsewhere are out of scope — flagging `root` or a Go
        // module path would be noise, and noise is what gets warnings ignored.
        assert!(!flagged.contains(&"root"), "{flagged:?}");
        assert!(!flagged.contains(&"\"os\""), "{flagged:?}");

        // The message has to name what to do. An `[auth]` key now warns that
        // `[auth]` is not a section Sky reads (naming the real runtime sections),
        // rather than suggesting a sibling `[auth]` key — because there are none.
        let msgs = unknown_config_keys(&cfg.unknown_config_keys);
        let auth_msg = msgs
            .iter()
            .find(|m| m.contains("session_ttl"))
            .expect("session_ttl warned");
        assert!(auth_msg.contains("no effect"), "{auth_msg}");
        assert!(auth_msg.contains("not a section Sky reads"), "{auth_msg}");
        // And the runtime-sections list it names must no longer advertise
        // `[auth]` as a section (it opens with the key `[auth] session_ttl`, so
        // we check the section LIST fragment specifically).
        assert!(!auth_msg.contains("`[database]`, `[auth]`"), "{auth_msg}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The accepted-key table must not drift from the `match` that implements
    /// it. If it does, the warning starts recommending a key the parser ignores
    /// — advice that is worse than no advice.
    ///
    /// This asserts the direction that matters: every key the table advertises
    /// is a key the parser actually honours.
    #[test]
    fn advertised_keys_are_keys_the_parser_honours() {
        let dir = std::env::temp_dir().join("sky-accepted-keys-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sky.toml");
        for section in [
            "live",
            "database",
            "auth",
            "log",
            "analytics",
            "jobs",
            "env",
            "security",
        ] {
            for key in accepted_config_keys(section) {
                std::fs::write(&path, format!("[{section}]\n{key} = \"v\"\n")).unwrap();
                let cfg = read_sky_toml_config(&path);
                assert!(
                    cfg.unknown_config_keys.is_empty(),
                    "`[{section}] {key}` is advertised as accepted but the parser \
                     does not handle it: {:?}",
                    cfg.unknown_config_keys
                );
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `[security]` was parsed by nothing AND absent from
    /// `is_runtime_config_section`, so its keys were dropped without even the
    /// unknown-key warning that covers every other runtime section.
    ///
    /// That silence had a victim: `runtime-go/rt/observability.go` serves a 401
    /// whose hint tells the locked-out operator to "set [security] env" — advice
    /// that could not work, given to someone already locked out of their own
    /// metrics endpoint.
    #[test]
    fn security_section_keys_are_not_silently_dropped() {
        let dir = std::env::temp_dir().join("sky-security-section-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sky.toml");

        // `[security] env` is NOT wired (deployment environment is not a
        // build-time constant — see the parser comment). It must therefore
        // WARN rather than vanish.
        std::fs::write(&path, "[security]\nenv = \"production\"\n").unwrap();
        let cfg = read_sky_toml_config(&path);
        assert!(
            cfg.unknown_config_keys
                .iter()
                .any(|(s, k)| s == "security" && k == "env"),
            "`[security] env` was dropped with no warning: {:?}",
            cfg.unknown_config_keys
        );
        let warnings = unknown_config_keys(&cfg.unknown_config_keys);
        assert!(
            warnings.iter().any(|w| w.contains("ENV")),
            "the `[security] env` warning must name the ENV environment \
             variable that DOES work: {warnings:?}"
        );

        // `[security] csrf` is IGNORED since v0.33.0: turning CSRF off is code
        // only (`Sky.Config.withCsrf False`), and the runtime ignores a seeded
        // off. So the build no longer seeds it, and warns naming the builder.
        std::fs::write(&path, "[security]\ncsrf = false\n").unwrap();
        let cfg = read_sky_toml_config(&path);
        assert!(
            !cfg.extra_defaults.iter().any(|(k, _)| k == "CSRF"),
            "`[security] csrf` must not seed the CSRF runtime default any more, \
             got extra_defaults {:?}",
            cfg.extra_defaults
        );
        let ignored = ignored_config_key_warnings(&cfg.present_runtime_config_keys);
        assert!(
            ignored.len() == 1
                && ignored[0].contains("[security] csrf")
                && ignored[0].contains("ignored")
                && ignored[0].contains("Sky.Config.withCsrf False"),
            "`[security] csrf` must warn that it is ignored and name \
             `Sky.Config.withCsrf False`: {ignored:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The root cause behind the `[security]` bug: a key in an UNRECOGNISED
    /// section was dropped in total silence, because the unknown-key warning
    /// only ever fired for sections already on the known list.
    ///
    /// So the warning could never tell you about the one mistake it is most
    /// important to catch — a section name that is wrong. A typo'd
    /// `[databse] path` and a whole-cloth `[observability] enabled` were
    /// equally invisible.
    #[test]
    fn keys_in_unknown_sections_warn() {
        let dir = std::env::temp_dir().join("sky-unknown-section-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sky.toml");

        for (section, key) in [
            ("databse", "path"),          // typo of an existing section
            ("observability", "enabled"), // claimed by observability.go, parsed by nothing
            ("totally_made_up", "x"),
        ] {
            std::fs::write(&path, format!("[{section}]\n{key} = \"v\"\n")).unwrap();
            let cfg = read_sky_toml_config(&path);
            assert!(
                cfg.unknown_config_keys
                    .iter()
                    .any(|(s, k)| s == section && k == key),
                "`[{section}] {key}` was dropped with no warning: {:?}",
                cfg.unknown_config_keys
            );
        }

        // …and the sections that are consumed elsewhere must stay quiet, or
        // every real project gets noise on every build.
        for (section, key) in [
            ("project", "bin"),
            ("source", "root"),
            ("dependencies", "somelib"),
            ("go.dependencies", "github.com/x/y"),
            ("lib", "name"),
            ("spa", "generated"), // build recursion guard
            ("app", "target"),    // persisted build backend (App.cli/App.tui)
            ("", "port"),
        ] {
            let body = if section.is_empty() {
                format!("{key} = \"v\"\n")
            } else {
                format!("[{section}]\n{key} = \"v\"\n")
            };
            std::fs::write(&path, body).unwrap();
            let cfg = read_sky_toml_config(&path);
            assert!(
                cfg.unknown_config_keys.is_empty(),
                "`[{section}] {key}` is consumed elsewhere and must not warn: {:?}",
                cfg.unknown_config_keys
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `driver_for_dsn` must stay a faithful mirror of `rt.detectDriver`
    /// (`runtime-go/rt/db_auth.go`) — it is the whole basis of the consistency
    /// check, so a drift here would make the check itself lie.
    #[test]
    fn driver_for_dsn_mirrors_the_runtime() {
        assert_eq!(driver_for_dsn("postgres://u:p@h/db"), "pgx");
        assert_eq!(driver_for_dsn("postgresql://u:p@h/db"), "pgx");
        assert_eq!(driver_for_dsn("POSTGRES://u:p@h/db"), "pgx");
        assert_eq!(driver_for_dsn("host=localhost user=app dbname=x"), "pgx");
        assert_eq!(driver_for_dsn("./app.db"), "sqlite");
        assert_eq!(driver_for_dsn("app.db"), "sqlite");
        assert_eq!(driver_for_dsn("file:x.db?cache=shared"), "sqlite");
    }

    /// The defect, pinned: `driver = "postgres"` beside a SQLite path used to be
    /// accepted in silence while the app opened SQLite. It must now be reported.
    #[test]
    fn contradicting_driver_and_dsn_is_reported() {
        let w = db_driver_conflict(Some("postgres"), Some("./app.db"))
            .expect("a postgres driver over a sqlite path must be reported");
        assert!(
            w.contains("sqlite"),
            "must name the driver actually used: {w}"
        );
        assert!(w.contains("./app.db"), "must quote the DSN: {w}");

        let w = db_driver_conflict(Some("sqlite"), Some("postgres://u@h/db"))
            .expect("a sqlite driver over a postgres URL must be reported");
        assert!(
            w.contains("postgres"),
            "must name the driver actually used: {w}"
        );
    }

    /// …and the converse, so the check cannot pass by shouting at everyone.
    #[test]
    fn agreeing_or_absent_driver_is_silent() {
        assert!(db_driver_conflict(Some("sqlite"), Some("./app.db")).is_none());
        // `pgx` is the runtime's internal name; users write postgres/postgresql.
        assert!(db_driver_conflict(Some("postgres"), Some("postgres://u@h/d")).is_none());
        assert!(db_driver_conflict(Some("postgresql"), Some("postgres://u@h/d")).is_none());
        assert!(db_driver_conflict(Some("pgx"), Some("postgres://u@h/d")).is_none());
        // No declared driver, or no declared DSN (it may arrive at run time via
        // SKY_DB_PATH / DATABASE_URL) → nothing to check.
        assert!(db_driver_conflict(None, Some("./app.db")).is_none());
        assert!(db_driver_conflict(Some("postgres"), None).is_none());
    }

    #[test]
    fn scalar_values_strip_inline_comments_and_quotes() {
        // Regression: a `store = "postgres"  # note` line used to seed
        // LIVE_STORE=`postgres"       # note`, which never matched `case
        // "postgres"` in the runtime → silent fallback (in-memory session store)
        // on a raw-binary deploy. Values must drop the inline comment + quotes;
        // a `#` INSIDE a quoted value is preserved.
        let dir = std::env::temp_dir().join(format!("skytoml-comment-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sky.toml");
        std::fs::write(
            &path,
            "[live]   # section trailing comment\n\
             store        = \"postgres\"       # sessions in the shared Postgres\n\
             ttl          = 2592000          # 30 days\n\
             static       = public            # bare unquoted value + comment\n\
             storePath    = \"data/a#b.db\"    # a # inside quotes is preserved\n\
             [log]\n\
             format       = \"json\"           # structured\n\
             level        = debug\n",
        )
        .unwrap();
        let cfg = read_sky_toml_config(&path);
        let has = |suffix: &str, value: &str| {
            cfg.extra_defaults
                .iter()
                .any(|(s, v)| s == suffix && v == value)
        };
        assert!(has("LIVE_STORE", "postgres"), "{:?}", cfg.extra_defaults);
        assert!(has("LIVE_TTL", "2592000"));
        assert!(has("LIVE_STATIC_DIR", "public"));
        assert!(has("LIVE_STORE_PATH", "data/a#b.db")); // '#' inside quotes kept
        assert!(has("LOG_FORMAT", "json")); // quoted value + trailing comment
        assert!(has("LOG_LEVEL", "debug")); // bare value
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn project_key_reads_sections_and_sanitises() {
        let dir = std::env::temp_dir().join(format!("skytoml-projkey-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let write = |body: &str| std::fs::write(dir.join("sky.toml"), body).unwrap();

        // Top-level (bare) keys.
        write("name = \"x\"\nbin = \"myserver\"\nroot = \"lib\"\n");
        assert_eq!(configured_bin_name(&dir), "myserver");
        assert_eq!(configured_source_root(&dir), "lib");

        // [project] table form.
        write("[project]\nbin = \"srv\"\nroot = \"app_src\"\n");
        assert_eq!(configured_bin_name(&dir), "srv");
        assert_eq!(configured_source_root(&dir), "app_src");

        // [source] table form for root.
        write("name = \"x\"\n[source]\nroot = \"code\"\n");
        assert_eq!(configured_source_root(&dir), "code");

        // Defaults when absent.
        write("name = \"x\"\n");
        assert_eq!(configured_bin_name(&dir), "app");
        assert_eq!(configured_source_root(&dir), "src");

        // Inline comment after a quoted value is stripped (was a garbage name).
        write("bin = \"srv\"  # output name\nroot = \"code\"  # source dir\n");
        assert_eq!(configured_bin_name(&dir), "srv");
        assert_eq!(configured_source_root(&dir), "code");

        // Sanitisation: a path-escaping value falls back to the default so
        // `go build -o` can never write outside the out dir.
        write("bin = \"../evil\"\nroot = \"a/b\"\n");
        assert_eq!(configured_bin_name(&dir), "app");
        assert_eq!(configured_source_root(&dir), "src");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn database_url_is_an_alias_for_path() {
        let dir = std::env::temp_dir().join(format!("skytoml-dburl-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sky.toml");
        std::fs::write(
            &path,
            "name = \"x\"\n[database]\ndriver = \"postgres\"\n\
             url = \"postgres://localhost/mydb\"\n",
        )
        .unwrap();
        let cfg = read_sky_toml_config(&path);
        // `url` seeds DB_PATH (detectDriver routes the postgres:// DSN to pgx).
        assert!(
            cfg.extra_defaults
                .iter()
                .any(|(s, v)| s == "DB_PATH" && v == "postgres://localhost/mydb"),
            "{:?}",
            cfg.extra_defaults
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod materialise_rt_tests {
    use super::materialise_rt;
    use std::fs;
    use std::path::{Path, PathBuf};

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sky-rtmat-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn write(p: &Path, name: &str, body: &str) {
        fs::create_dir_all(p).unwrap();
        fs::write(p.join(name), body).unwrap();
    }

    /// The upgrade path: a release REMOVES a runtime file, and an existing
    /// `sky-out/` must not keep compiling the old one.
    ///
    /// Before the prune, `dst` kept `dropped.go` forever and `go build` failed
    /// on symbols that were correctly deleted — an error naming a file the user
    /// never wrote, surviving every rebuild until someone wiped `sky-out/`.
    #[test]
    fn a_runtime_file_deleted_upstream_is_removed_from_an_existing_out_dir() {
        let root = scratch("del");
        let src = root.join("src");
        let dst = root.join("dst");

        write(&src, "kept.go", "package rt\n");
        write(&src, "dropped.go", "package rt\nfunc gone() {}\n");
        materialise_rt(&src, &dst, false).unwrap();
        assert!(
            dst.join("dropped.go").exists(),
            "setup: first build copies it"
        );

        // The upgrade: upstream no longer ships `dropped.go`.
        fs::remove_file(src.join("dropped.go")).unwrap();
        write(&src, "added.go", "package rt\n");
        materialise_rt(&src, &dst, false).unwrap();

        assert!(
            dst.join("kept.go").exists(),
            "an unchanged file must survive"
        );
        assert!(dst.join("added.go").exists(), "a new file must appear");
        assert!(
            !dst.join("dropped.go").exists(),
            "STALE RUNTIME FILE: `dropped.go` no longer exists upstream but was \
             left in the materialised rt/, so `go build` would compile it and \
             fail on helpers that are correctly gone"
        );

        let _ = fs::remove_dir_all(&root);
    }

    /// Same hazard one level down — `rt/` has subpackages.
    #[test]
    fn a_deleted_file_in_a_subpackage_is_also_removed() {
        let root = scratch("sub");
        let src = root.join("src");
        let dst = root.join("dst");

        write(&src.join("sub"), "a.go", "package sub\n");
        write(&src.join("sub"), "b.go", "package sub\n");
        materialise_rt(&src, &dst, false).unwrap();

        fs::remove_file(src.join("sub").join("b.go")).unwrap();
        materialise_rt(&src, &dst, false).unwrap();

        assert!(dst.join("sub").join("a.go").exists());
        assert!(
            !dst.join("sub").join("b.go").exists(),
            "the prune must recurse; a subpackage is where console_app lives"
        );

        let _ = fs::remove_dir_all(&root);
    }

    /// `rt/stackhi` is assembly: its `stackhi_<arch>.s` files must reach the
    /// materialised tree (else every app fails to link: `missing function
    /// body`), and one the runtime drops must be pruned like a `.go` file.
    #[test]
    fn an_assembly_file_is_copied_and_pruned() {
        let root = scratch("asm");
        let src = root.join("src");
        let dst = root.join("dst");

        write(&src.join("stackhi"), "stackhi.go", "package stackhi\n");
        write(
            &src.join("stackhi"),
            "stackhi_arm64.s",
            "TEXT ·Hi(SB),4,$0-8\n",
        );
        write(
            &src.join("stackhi"),
            "stackhi_amd64.s",
            "TEXT ·Hi(SB),4,$0-8\n",
        );
        materialise_rt(&src, &dst, false).unwrap();
        assert!(dst.join("stackhi").join("stackhi_arm64.s").exists());
        assert!(dst.join("stackhi").join("stackhi_amd64.s").exists());

        fs::remove_file(src.join("stackhi").join("stackhi_amd64.s")).unwrap();
        materialise_rt(&src, &dst, false).unwrap();
        assert!(dst.join("stackhi").join("stackhi_arm64.s").exists());
        assert!(
            !dst.join("stackhi").join("stackhi_amd64.s").exists(),
            "a stale assembly file must be pruned like a .go file"
        );

        let _ = fs::remove_dir_all(&root);
    }

    /// A whole subpackage that stops being materialised must not linger.
    /// `console_app` is skipped when the program does not blank-import it, so a
    /// CLI rebuilt from a Live app's out-dir would otherwise keep the console
    /// package sitting in its tree.
    #[test]
    fn a_subpackage_no_longer_materialised_is_removed() {
        let root = scratch("consoleapp");
        let src = root.join("src");
        let dst = root.join("dst");

        write(&src, "rt.go", "package rt\n");
        write(&src.join("console_app"), "app.go", "package console_app\n");

        materialise_rt(&src, &dst, true).unwrap();
        assert!(dst.join("console_app").join("app.go").exists());

        // Rebuilt as a program that does not need the console.
        materialise_rt(&src, &dst, false).unwrap();
        assert!(dst.join("rt.go").exists());
        assert!(
            !dst.join("console_app").exists(),
            "console_app was skipped this build, so the stale copy must go"
        );

        let _ = fs::remove_dir_all(&root);
    }

    /// The prune must not reach past what the compiler owns. Only `.go` files
    /// are removed; anything else in the directory has an owner we cannot
    /// identify, and deleting a user's file to fix our own staleness would be a
    /// far worse bug than the one being fixed.
    #[test]
    fn a_non_go_file_is_left_alone() {
        let root = scratch("nongo");
        let src = root.join("src");
        let dst = root.join("dst");

        write(&src, "rt.go", "package rt\n");
        materialise_rt(&src, &dst, false).unwrap();
        write(&dst, "notes.txt", "not ours\n");

        materialise_rt(&src, &dst, false).unwrap();
        assert!(
            dst.join("notes.txt").exists(),
            "only .go files are the compiler's to delete"
        );

        let _ = fs::remove_dir_all(&root);
    }

    /// `_test.go` files are never copied, so they must never be "pruned" in a
    /// way that makes the copy step and the prune step disagree.
    #[test]
    fn test_files_are_neither_copied_nor_resurrected() {
        let root = scratch("tests");
        let src = root.join("src");
        let dst = root.join("dst");

        write(&src, "rt.go", "package rt\n");
        write(&src, "rt_test.go", "package rt\n");
        materialise_rt(&src, &dst, false).unwrap();

        assert!(dst.join("rt.go").exists());
        assert!(!dst.join("rt_test.go").exists(), "tests are stripped");

        let _ = fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod offline_db_plan_tests {
    //! Regression for the `sky test` / `sky fuzz` offline-DB substrate.
    //!
    //! The bug this gates: the substrate forced `SKY_EMBED_POSTGRES` onto ANY
    //! `[database]` project, including a SQLite one. A SQLite app carries a
    //! compiled `<PREFIX>_DB_PATH`, and embed + a DSN is a conflict the runtime
    //! REFUSES (`rt.embeddedDSNConflict`) — so a real DB-backed SQLite Live app
    //! (e.g. `examples/12-skyvote`) never booted and the run FAILED before a
    //! single Msg was folded. The engine must decide the plan.

    use super::{offline_db_plan, OfflineDbPlan};
    use std::path::PathBuf;

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "sky-offlinedb-{tag}-{}-{}",
            (u64::from(std::process::id()) << 32) | {
                static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            },
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn plan_for(tag: &str, sky_toml: &str) -> OfflineDbPlan {
        let d = scratch(tag);
        std::fs::write(d.join("sky.toml"), sky_toml).unwrap();
        let p = offline_db_plan(&d);
        let _ = std::fs::remove_dir_all(&d);
        p
    }

    #[test]
    fn sqlite_driver_redirects_the_path_not_embedded_postgres() {
        // The exact 12-skyvote shape: `driver = "sqlite"`, no explicit path.
        let p = plan_for(
            "sqlite",
            "name = \"skyvote\"\nversion = \"0.1.0\"\n\n[database]\ndriver = \"sqlite\"\n",
        );
        assert_eq!(
            p,
            OfflineDbPlan::Sqlite {
                db_path_env: "SKY_DB_PATH".to_string()
            },
            "a SQLite app must have its path redirected, NOT be forced onto embedded Postgres"
        );
    }

    #[test]
    fn sqlite_via_file_path_dsn_with_no_explicit_driver_is_sqlite() {
        let p = plan_for(
            "sqlitepath",
            "name = \"a\"\nversion = \"0.1.0\"\n\n[database]\npath = \"app.db\"\n",
        );
        assert_eq!(
            p,
            OfflineDbPlan::Sqlite {
                db_path_env: "SKY_DB_PATH".to_string()
            }
        );
    }

    #[test]
    fn postgres_driver_provisions_embedded_postgres() {
        let p = plan_for(
            "pg",
            "name = \"a\"\nversion = \"0.1.0\"\n\n[database]\ndriver = \"postgres\"\n",
        );
        assert_eq!(p, OfflineDbPlan::Postgres);
    }

    #[test]
    fn postgres_url_dsn_with_no_explicit_driver_is_postgres() {
        let p = plan_for(
            "pgurl",
            "name = \"a\"\nversion = \"0.1.0\"\n\n[database]\nurl = \"postgres://localhost/db\"\n",
        );
        assert_eq!(p, OfflineDbPlan::Postgres);
    }

    #[test]
    fn bare_database_section_defaults_to_embedded_postgres() {
        // A `[database]` whose DSN arrives at run time (the phase-3b `dbdemo`
        // shape) provisions the ephemeral embedded cluster.
        let p = plan_for(
            "bare",
            "name = \"a\"\nversion = \"0.1.0\"\n\n[database]\nmaxOpenConns = 4\n",
        );
        assert_eq!(p, OfflineDbPlan::Postgres);
    }

    #[test]
    fn no_database_section_is_none() {
        let p = plan_for("nodb", "name = \"a\"\nversion = \"0.1.0\"\n");
        assert_eq!(p, OfflineDbPlan::None);
    }

    fn plan_with_code(tag: &str, main_sky: &str) -> OfflineDbPlan {
        let d = scratch(tag);
        std::fs::write(
            d.join("sky.toml"),
            "name = \"a\"\nversion = \"0.1.0\"\n\n[source]\nroot = \"src\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(d.join("src")).unwrap();
        std::fs::write(d.join("src/Main.sky"), main_sky).unwrap();
        let p = offline_db_plan(&d);
        let _ = std::fs::remove_dir_all(&d);
        p
    }

    /// Configuration is code (v0.28.0): a database named with
    /// `Config.withDatabase` and no `[database]` table still gets the throwaway
    /// test database. Before, `sky test` on examples/72-ai-support-desk (no
    /// `[database]`) wrote the project's real `support-desk.db`.
    #[test]
    fn a_database_named_in_code_gets_the_throwaway_database() {
        let p = plan_with_code(
            "codesqlite",
            "module Main exposing (main)\n\ndatabase =\n    Config.default\n        |> Config.withDatabase (Config.Sqlite \"desk.db\")\n",
        );
        assert_eq!(
            p,
            OfflineDbPlan::Sqlite {
                db_path_env: "SKY_DB_PATH".to_string()
            }
        );
        let p = plan_with_code(
            "codepg",
            "module Main exposing (main)\n\nconfig =\n    Config.default |> Config.withDatabase (Postgres \"postgres://db/app\")\n",
        );
        assert_eq!(p, OfflineDbPlan::Postgres);
        let p = plan_with_code(
            "codecomment",
            "module Main exposing (main)\n\n-- Config.withDatabase (Sqlite \"x.db\")\nmain = ()\n",
        );
        assert_eq!(p, OfflineDbPlan::None);
    }

    #[test]
    fn env_prefix_renames_the_sqlite_db_path_var() {
        // `[env] prefix` re-namespaces every SKY_* read, so the redirect var
        // must follow it or it seeds nothing the app reads.
        let p = plan_for(
            "prefix",
            "name = \"a\"\nversion = \"0.1.0\"\n\n[env]\nprefix = \"FENCE\"\n\n[database]\ndriver = \"sqlite\"\n",
        );
        assert_eq!(
            p,
            OfflineDbPlan::Sqlite {
                db_path_env: "FENCE_DB_PATH".to_string()
            }
        );
    }
}

#[cfg(test)]
mod go_diagnostics_tests {
    //! `go build` stderr → structured diagnostics (`sky build --format json`).
    use super::*;

    #[test]
    fn located_lines_become_ranges_under_the_go_dir() {
        let stderr = "# sky-app\n\
                      ./main.go:12:5: undefined: foo\n\
                      ../../greet/greet.go:3:41: cannot use 42 (untyped int constant) as string value in return statement\n\
                      ./main.go:12:5: undefined: foo\n";
        let ds = go_diagnostics(stderr, Some("sky-out"));
        assert_eq!(
            ds.len(),
            2,
            "the duplicate (static + cgo retry) is reported once: {ds:?}"
        );
        assert_eq!(ds[0].file.as_deref(), Some("sky-out/main.go"));
        let r = ds[0].range.unwrap();
        assert_eq!((r.start.line, r.start.character), (11, 4), "0-based");
        assert_eq!(ds[0].message, "undefined: foo");
        assert_eq!(ds[0].origin, diagnostics::Origin::Go);
        // A file in a local path dependency reads from the project root.
        assert_eq!(ds[1].file.as_deref(), Some("../greet/greet.go"));
    }

    #[test]
    fn unlocated_output_is_one_error_with_the_whole_text() {
        let ds = go_diagnostics("go: cannot find main module\n", Some("sky-out"));
        assert_eq!(ds.len(), 1);
        assert!(ds[0].file.is_none() && ds[0].range.is_none());
        assert_eq!(ds[0].message, "go: cannot find main module");
        let ds = go_diagnostics("", None);
        assert_eq!(ds[0].message, "go build failed");
    }

    #[test]
    fn a_line_without_a_column_starts_at_column_one() {
        let ds = go_diagnostics("./x.go:7: something odd\n", None);
        assert_eq!(ds[0].file.as_deref(), Some("x.go"));
        let r = ds[0].range.unwrap();
        assert_eq!((r.start.line, r.start.character), (6, 0));
        assert_eq!(ds[0].message, "something odd");
    }
}

#[cfg(test)]
mod ffi_trust_tests {
    //! The `Sky.Ffi` grants (`ffi_trust`, the checker's `[E1011]` scan).
    use super::*;

    fn repo_root() -> PathBuf {
        let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        while !dir.join("sky-stdlib").is_dir() {
            assert!(dir.pop(), "no sky-stdlib ancestor");
        }
        dir
    }

    /// Load `example_dir`'s modules the way the build does and return its grants.
    fn trust_for(example_dir: &Path) -> hir::FfiTrust {
        let root = repo_root();
        let (db, _entry, ids) = load_source_db(&root, example_dir, None).expect("load");
        ffi_trust(&db, &root, example_dir, &ids)
    }

    fn scratch(tag: &str, files: &[(&str, &str)]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "sky-ffi-trust-{tag}-{}-{}",
            (u64::from(std::process::id()) << 32) | {
                static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            },
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        for (rel, text) in files {
            let p = dir.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        dir
    }

    #[test]
    fn a_verbatim_copy_of_bundled_source_is_trusted_by_content() {
        let root = repo_root();
        let catalog =
            std::fs::read_to_string(root.join("sky-bundled/doc/src/DocCatalog.sky")).unwrap();
        let main = "module Main exposing (main)\n\nimport DocCatalog\n\n\nmain =\n    DocCatalog.loadCatalog \"x\"\n";
        let dir = scratch(
            "bundled",
            &[
                ("sky.toml", "name = \"t\"\nentry = \"src/Main.sky\"\n"),
                ("src/Main.sky", main),
                ("src/DocCatalog.sky", &catalog),
            ],
        );
        let t = trust_for(&dir);
        assert!(t.modules.contains("DocCatalog"), "{t:?}");
        assert!(!t.modules.contains("Main"), "{t:?}");
        assert!(t.kernel_prefixes.is_empty(), "{t:?}");

        // One changed byte and it is app code again.
        std::fs::write(dir.join("src/DocCatalog.sky"), format!("{catalog}\n")).unwrap();
        let t = trust_for(&dir);
        assert!(!t.modules.contains("DocCatalog"), "{t:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_spa_generated_project_gets_only_the_spa_kernel_prefix() {
        let main = "module Main exposing (main)\n\nimport Sky.Ffi as Ffi\n\n\nmain =\n    Ffi.kernel \"Spa_newBroker\"\n";
        let dir = scratch(
            "spa",
            &[
                (
                    "sky.toml",
                    "name = \"t-backend\"\nentry = \"src/Main.sky\"\n\n[spa]\ngenerated = true\nrole = \"backend\"\n",
                ),
                ("src/Main.sky", main),
            ],
        );
        let t = trust_for(&dir);
        assert!(t.modules.is_empty(), "{t:?}");
        assert_eq!(
            t.kernel_prefixes.iter().cloned().collect::<Vec<_>>(),
            vec![SPA_GENERATED_KERNEL_PREFIX.to_string()]
        );
        std::fs::write(
            dir.join("sky.toml"),
            "name = \"t\"\nentry = \"src/Main.sky\"\n",
        )
        .unwrap();
        assert_eq!(trust_for(&dir), hir::FfiTrust::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Every kernel the Sky.Spa generator binds carries the granted prefix, so
    /// a generated backend never needs a wider grant.
    #[test]
    fn every_generator_kernel_carries_the_spa_prefix() {
        let src = include_str!("spa_split.rs");
        let needle = "SpaFfi_.kernel \\\"";
        let mut n = 0;
        for (at, _) in src.match_indices(needle) {
            let sym = &src[at + needle.len()..];
            assert!(
                sym.starts_with(SPA_GENERATED_KERNEL_PREFIX),
                "generator binds {} outside the granted prefix",
                &sym[..sym.find('\\').unwrap_or(sym.len())]
            );
            n += 1;
        }
        assert!(n >= 17, "found only {n} generator kernel bindings");
    }
}

#[cfg(test)]
mod stdlib_parse_tests {
    //! A stdlib module that does not parse is a parse error naming its file,
    //! never an internal compiler error at lowering.
    use super::*;

    #[test]
    fn a_stdlib_module_that_does_not_parse_names_its_file() {
        let root = std::env::temp_dir().join(format!(
            "sky-stdlib-parse-{}-{}",
            (u64::from(std::process::id()) << 32) | {
                static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            },
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let lib = root.join("sky-stdlib/Std/Broken.sky");
        std::fs::create_dir_all(lib.parent().unwrap()).unwrap();
        std::fs::write(
            &lib,
            "module Std.Broken exposing (total)\n\n\ntotal : List Int -> Int\ntotal xs =\n    List.foldl (+ 1) 0 xs\n",
        )
        .unwrap();
        let app = root.join("app");
        std::fs::create_dir_all(app.join("src")).unwrap();
        std::fs::write(
            app.join("sky.toml"),
            "name = \"t\"\nentry = \"src/Main.sky\"\n",
        )
        .unwrap();
        std::fs::write(
            app.join("src/Main.sky"),
            "module Main exposing (main)\n\nimport Std.Broken\n\n\nmain =\n    Std.Broken.total [ 1 ]\n",
        )
        .unwrap();
        let err = match assemble_and_emit(&root, &app) {
            Ok(_) => panic!("a stdlib module that does not parse was built"),
            Err(e) => e,
        };
        let text: String = err
            .diagnostics
            .iter()
            .map(|d| format!("{d:?}"))
            .collect::<Vec<_>>()
            .join("\n");
        let _ = std::fs::remove_dir_all(&root);
        assert!(text.contains("E0001"), "not a parse error:\n{text}");
        assert!(
            text.contains("Broken.sky"),
            "the stdlib file is not named:\n{text}"
        );
        assert!(
            !text.contains("error-recovery"),
            "still an internal error:\n{text}"
        );
    }
}

#[cfg(test)]
mod go_build_child_tests {
    //! Each `go build` child measured on its own; an SSR backend's wasm name kept.
    use super::*;

    /// S1: `run_bounded` reports the peak of ITS child. Before, the peak came
    /// from `getrusage(RUSAGE_CHILDREN)` after the build, the largest child the
    /// process had ever waited for, so a second, small `go build` reported the
    /// first one's peak.
    ///
    /// The measurement runs in a fresh copy of this test binary that runs only
    /// this test. On Linux a child's `ru_maxrss` starts at the spawning
    /// process's own peak RSS (the kernel records the old address space's
    /// high-water mark at `exec`, and a `posix_spawn` child execs from the
    /// parent's), so a 1 MB `dd` started from the whole test binary, after
    /// the other tests have run in it, reported more than 100 MB. A fresh
    /// process keeps that floor small, so the bound tests only the child.
    #[test]
    #[cfg(unix)]
    fn each_bounded_child_reports_its_own_peak() {
        const INNER: &str = "SKY_TEST_PEAK_PROBE_INNER";
        if std::env::var_os(INNER).is_none() {
            let out = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "build::go_build_child_tests::each_bounded_child_reports_its_own_peak",
                    "--test-threads=1",
                    "--nocapture",
                ])
                .env(INNER, "1")
                .output()
                .unwrap();
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(out.status.success(), "the probe failed:\n{text}");
            assert!(text.contains("1 passed"), "the probe ran no test:\n{text}");
            return;
        }
        let dd = |mb: u64| {
            let mut c = Command::new("dd");
            c.args([
                "if=/dev/zero",
                "of=/dev/null",
                &format!("bs={}", mb << 20),
                "count=1",
            ]);
            c
        };
        let big = run_bounded(dd(300), Duration::from_secs(60)).unwrap();
        let small = run_bounded(dd(1), Duration::from_secs(60)).unwrap();
        assert!(big.status.is_some_and(|s| s.success()));
        assert!(big.peak_rss.unwrap() >= 300 << 20, "{:?}", big.peak_rss);
        let small = small.peak_rss.unwrap();
        assert!(small < 100 << 20, "the second child reported {small} bytes");
    }

    /// A `go build` stopped by a signal from another process (a memory
    /// watchdog) used to fail with an empty message. Its stderr now names the
    /// signal and the knobs; a compile step Go reports as `signal: killed` too.
    #[test]
    #[cfg(unix)]
    fn a_go_build_stopped_by_a_signal_says_so() {
        let mut c = Command::new("sh");
        c.args(["-c", "kill -TERM $$"]);
        let out = run_bounded(c, Duration::from_secs(60)).unwrap();
        assert!(
            out.stderr.contains(
                "go build stopped by SIGTERM from another process (a memory watchdog?). \
                 Free memory, or set SKY_GO_BUILD_JOBS=1"
            ),
            "{:?}",
            out.stderr
        );
        let mut c = Command::new("sh");
        c.args([
            "-c",
            "echo '# sky-app/rt' >&2; echo 'signal: killed' >&2; exit 1",
        ]);
        let out = run_bounded(c, Duration::from_secs(60)).unwrap();
        assert!(
            out.stderr
                .contains("a go build compile step stopped by SIGKILL from another process"),
            "{:?}",
            out.stderr
        );
        // An ordinary failure gains no signal line.
        let mut c = Command::new("sh");
        c.args(["-c", "echo './main.go:1:1: bad' >&2; exit 1"]);
        let out = run_bounded(c, Duration::from_secs(60)).unwrap();
        assert_eq!(out.stderr, "./main.go:1:1: bad\n");
    }

    /// N3: a backend built on its own (`cd .split/backend && sky build`, no
    /// parent handing a name over) keeps the wasm name its last build linked.
    #[test]
    fn a_backend_built_alone_keeps_its_linked_wasm_name() {
        let d = std::env::temp_dir().join(format!("sky-keptwasm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        assert!(crate::spa_wasm_handoff::get().is_none());
        assert_eq!(kept_spa_wasm_name(&d), None);
        let s = crate::build_stamp::client_stamp();
        crate::build_stamp::write_go_stamp_with(&d, &s, Some("main.0a1b.wasm")).unwrap();
        assert_eq!(kept_spa_wasm_name(&d).as_deref(), Some("main.0a1b.wasm"));
        let _ = std::fs::remove_dir_all(&d);
    }
}

#[cfg(test)]
mod go_build_timeout_tests {
    use super::{parse_go_build_timeout, DEFAULT_GO_BUILD_TIMEOUT};
    use std::time::Duration;

    #[test]
    fn the_go_build_limit_parses_seconds_and_units() {
        assert_eq!(DEFAULT_GO_BUILD_TIMEOUT, Duration::from_secs(600));
        assert_eq!(
            parse_go_build_timeout("900").unwrap(),
            Duration::from_secs(900)
        );
        assert_eq!(
            parse_go_build_timeout(" 45s ").unwrap(),
            Duration::from_secs(45)
        );
        assert_eq!(
            parse_go_build_timeout("15m").unwrap(),
            Duration::from_secs(900)
        );
        assert_eq!(
            parse_go_build_timeout("2h").unwrap(),
            Duration::from_secs(7200)
        );
        for bad in ["", "0", "0m", "-5", "1.5m", "ten", "5d", "m"] {
            let e = parse_go_build_timeout(bad).unwrap_err();
            assert!(e.contains("15m"), "{bad:?}: {e}");
        }
    }
}

#[cfg(test)]
mod checker_report_lifetime_tests {
    use super::*;

    #[test]
    fn report_types_release_storage_before_lowering_without_changing_check_results() {
        let diagnostics = vec![diagnostics::Diagnostic::error(
            "E2001",
            "synthetic diagnostic",
        )];
        let mut checked = ty::CheckOutput {
            type_errors: 2,
            exhaustiveness_warnings: 3,
            name_errors: 4,
            diagnostics: diagnostics.clone(),
            def_types: vec![ty::DefType {
                module: "Main".into(),
                name: "model".into(),
                ty: ty::Ty::Tuple(vec![ty::Ty::Error; 256]),
                declared: true,
            }],
        };
        let diagnostics_storage = checked.diagnostics.as_ptr();
        assert!(checked.def_types.capacity() > 0);
        release_checker_report_types(&mut checked);
        assert!(checked.def_types.is_empty());
        assert_eq!(
            checked.def_types.capacity(),
            0,
            "release the allocation, not just its entries"
        );
        assert_eq!(checked.type_errors, 2);
        assert_eq!(checked.exhaustiveness_warnings, 3);
        assert_eq!(checked.name_errors, 4);
        assert_eq!(checked.diagnostics, diagnostics);
        assert_eq!(checked.diagnostics.as_ptr(), diagnostics_storage);

        // Check the actual phase boundary too: the operation must follow all
        // diagnostic gates and precede configuration and lowering allocations.
        let source = include_str!("build.rs");
        let assembly = source.split_once("fn assemble_and_emit_loaded(").unwrap().1;
        let release = assembly
            .find("release_checker_report_types(&mut checked);")
            .unwrap();
        assert!(assembly.find("if !exhaustive_diags.is_empty()").unwrap() < release);
        assert!(release < assembly.find("let mut cfg = read_sky_toml_config").unwrap());
        assert!(release < assembly.find("single_use_go_program(").unwrap());
        // A split build stops at the checked program (#350, cause 6): after
        // every gate (the exhaustiveness gate, the report-type release and
        // the device-slot errors), before the lowering phase begins.
        let stop = assembly
            .find("if until == Until::Checked {")
            .expect("the checked stop point");
        assert!(release < stop);
        assert!(assembly.find("if !device_errors.is_empty()").unwrap() < stop);
        assert!(
            stop < assembly
                .find("crate::timings::phase(\"lower + emit Go\")")
                .unwrap()
        );
        assert!(stop < assembly.find("single_use_go_program(").unwrap());
    }

    #[test]
    fn split_report_types_release_precedes_partition_allocations() {
        // Runtime storage/verdict/diagnostic preservation is checked by the
        // existing release helper test above. Check its actual split call site.
        let source = include_str!("spa_split.rs");
        let function = source.split_once("fn analyze_for_split(").unwrap().1;
        let function = function.split_once("\n}\n").unwrap().0;
        let release = function
            .find("crate::build::release_checker_report_types(&mut checked);")
            .expect("split must explicitly dispose report types");
        assert!(function.find("check_phase.end();").unwrap() < release);
        assert!(release < function.find("let _partition_phase").unwrap());
        assert!(
            release
                < function
                    .find("spa_partition::analyze_checked_promoting(")
                    .unwrap()
        );
        assert!(
            !function.contains("def_types: Vec::new()"),
            "a partial struct update is not explicit disposal"
        );
    }
}

#[cfg(test)]
mod check_world_checkpoint_tests {
    use super::*;

    #[test]
    fn profiled_check_preserves_verdict_and_world_without_collecting_report_types() {
        for source in [
            "module Main exposing (..)\nid : a -> a\nid x = x\nmain = id 7\n",
            "module Main exposing (..)\nmain : Int\nmain = \"bad\"\n",
            "module Main exposing (..)\nmain = missing\n",
            "module Main exposing (..)\ntype Choice = One | Two\nmain choice = case choice of\n    One -> 1\n",
        ] {
            let mut db = skydb::SkyDatabase::with_kernel();
            let file = db.new_source(0, source.to_string());
            let parsed = skydb::parse(&db, file);
            assert!(parsed.errors().is_empty() && parsed.error_node_count() == 0);
            let module = db.add_module("Main", file);
            let first_world = ty::TyDb::check_world(&db);
            let expected = ty::check_modules(&db, &[module]);
            let actual = check_modules_profiled(&db, &[module]);
            assert!(!expected.def_types.is_empty(), "the fixture must be checked");
            let last_world = ty::TyDb::check_world(&db);
            assert!(std::sync::Arc::ptr_eq(&first_world, &last_world));
            assert_eq!(actual.type_errors, expected.type_errors);
            assert_eq!(actual.name_errors, expected.name_errors);
            assert_eq!(actual.exhaustiveness_warnings, expected.exhaustiveness_warnings);
            assert_eq!(actual.diagnostics, expected.diagnostics);
            let signatures = |out: &ty::CheckOutput| out.def_types.iter()
                .map(|d| (d.module.clone(), d.name.clone(), d.ty.clone(), d.declared))
                .collect::<Vec<_>>();
            let reporting = ty::check_modules_with_world(&db, first_world, &[module]);
            assert_eq!(signatures(&reporting), signatures(&expected), "reporting API changed");
            assert!(actual.def_types.is_empty(), "build checker collected reporting-only type trees");
        }
    }

    #[test]
    fn build_check_never_collects_wide_declared_type_reports() {
        let fields: Vec<_> = (0..80).map(|i| format!("f{i} : Int")).collect();
        let values: Vec<_> = (0..80).map(|i| format!("f{i} = 0")).collect();
        let mut source = format!(
            "module Main exposing (..)\n\ntype alias Wide = {{ {} }}\n\n",
            fields.join(", ")
        );
        for i in 0..24 {
            source.push_str(&format!(
                "value{i} : Wide\nvalue{i} = {{ {} }}\n\n",
                values.join(", ")
            ));
        }
        source.push_str("main = value0.f0\n");
        let mut db = skydb::SkyDatabase::with_kernel();
        let file = db.new_source(0, source);
        let parsed = skydb::parse(&db, file);
        assert!(parsed.errors().is_empty() && parsed.error_node_count() == 0);
        let module = db.add_module("Main", file);
        let world = ty::TyDb::check_world(&db);
        let expected = ty::check_modules_with_world(&db, world.clone(), &[module]);
        assert_eq!(
            (
                expected.type_errors,
                expected.name_errors,
                expected.exhaustiveness_warnings
            ),
            (0, 0, 0)
        );
        let report_fields: usize = expected
            .def_types
            .iter()
            .map(|d| match &d.ty {
                ty::Ty::Record(fields, None) => fields.len(),
                _ => 0,
            })
            .sum();
        assert!(
            report_fields >= 24 * 80,
            "fixture must materialize many owned reporting fields"
        );
        let actual = check_modules_profiled(&db, &[module]);
        assert_eq!(actual.type_errors, expected.type_errors);
        assert_eq!(actual.name_errors, expected.name_errors);
        assert_eq!(
            actual.exhaustiveness_warnings,
            expected.exhaustiveness_warnings
        );
        assert_eq!(actual.diagnostics, expected.diagnostics);
        assert!(std::sync::Arc::ptr_eq(&world, &ty::TyDb::check_world(&db)));
        assert!(
            actual.def_types.is_empty(),
            "build collected type-report trees only to discard them later"
        );
    }
}

#[cfg(test)]
mod assembly_source_owner_tests {
    use super::*;
    use diagnostics::SourceProvider;

    fn fixture(source: &str) -> (skydb::SkyDatabase, skydb::SourceFile, base::ModuleId) {
        let mut db = skydb::SkyDatabase::with_kernel();
        let input = db.new_source(0, source.to_string());
        let module = db.add_module("Main", input);
        (db, input, module)
    }

    fn assert_original_rendering(
        db: &skydb::SkyDatabase,
        modules: &[base::ModuleId],
        paths: &std::collections::HashMap<base::FileId, String>,
        diagnostics: &[diagnostics::Diagnostic],
    ) {
        // Independent exact pre-change implementation retained as the byte,
        // label, path and ordering oracle; it deliberately owns its text.
        let copied: std::collections::HashMap<base::FileId, String> = modules
            .iter()
            .map(|m| {
                (
                    base::FileId(m.index()),
                    db.source_file(*m).text(db).to_string(),
                )
            })
            .collect();
        let old = CliSources {
            text: &copied,
            paths,
        };
        let actual = assembly_sources(db, modules, paths);
        let a = render_diags(diagnostics, &actual);
        let b = render_diags(diagnostics, &old);
        assert_eq!(a.diagnostics, b.diagnostics);
        assert_eq!(a.render(), b.render());
        for file in modules
            .iter()
            .map(|m| base::FileId(m.index()))
            .chain([base::FileId(999)])
        {
            assert_eq!(actual.text(file), old.text(file));
            assert_eq!(actual.path(file), old.path(file));
        }
        assert_eq!(actual.text(base::FileId(999)), None);
        assert_eq!(actual.path(base::FileId(999)), None);
    }

    #[test]
    fn assembly_diagnostics_share_actual_nonempty_source_input_owner() {
        let source =
            "module Main exposing (main)\n\n-- λ and 雪 are UTF-8 source bytes\nmain = \"héllo\"\n";
        let (db, input, module) = fixture(source);
        let parsed = skydb::parse(&db, input);
        assert!(parsed.errors().is_empty() && parsed.error_node_count() == 0);
        let paths = std::collections::HashMap::from([(
            base::FileId(module.index()),
            "src/Unicode.sky".to_string(),
        )]);
        let provider = assembly_sources(&db, &[module], &paths);
        let original = input.text(&db);
        let supplied = provider.text(base::FileId(module.index())).unwrap();
        assert_eq!(supplied, source);
        assert_eq!(supplied.len(), original.len());
        assert!(original.len() > 64, "nonempty actual source-byte premise");
        // Both owners are alive: allocator address reuse cannot mask the
        // original retained .to_string allocation. No asset bytes are counted.
        assert!(
            std::ptr::eq(supplied, original.as_str()),
            "assembly diagnostics copied the database source text"
        );
    }

    #[test]
    fn assembly_diagnostic_bytes_labels_and_order_survive_ffi_and_source_revisions() {
        for source in [
            "module Main exposing (main)\n\n-- λ雪\nmain = \"héllo\"\n",
            "module Main exposing (main)\n\n-- λ雪\nmain : Int\nmain = \"wrong\"\n",
            "module Main exposing (main)\n\n-- λ雪\nmain = (\n",
        ] {
            let (mut db, input, module) = fixture(source);
            let file = base::FileId(module.index());
            let paths = std::collections::HashMap::from([(file, "src/Unicode.sky".to_string())]);
            let parsed = skydb::parse(&db, input);
            let malformed = source.ends_with("(\n");
            assert_eq!(
                !parsed.errors().is_empty() || parsed.error_node_count() > 0,
                malformed
            );
            let offset = source.find('λ').unwrap() as u32;
            let custom = diagnostics::Diagnostic::error("E2001", "first diagnostic")
                .with_label(
                    base::Span::new(file, offset, offset + 'λ'.len_utf8() as u32),
                    "primary unicode",
                )
                .with_label(
                    base::Span::new(base::FileId(999), 0, 1),
                    "missing secondary source",
                );
            let unlocated = diagnostics::Diagnostic::error("E2007", "second diagnostic");
            let mut diags = vec![custom, unlocated];
            diags.extend(parsed.errors().iter().cloned());
            if !malformed {
                let checked = ty::check_modules(&db, &[module]);
                assert_eq!(checked.name_errors, 0);
                assert_eq!(checked.type_errors > 0, source.contains("main : Int"));
                diags.extend(checked.diagnostics);
            }
            assert_original_rendering(&db, &[module], &paths, &diags);
            let before = {
                let facade = assembly_sources(&db, &[module], &paths);
                render_diags(&diags, &facade).diagnostics
            }; // all facade/text borrows end BEFORE the real FFI input mutation
            db.set_ffi_surface(std::sync::Arc::new(hir::FfiSurface::default()));
            let after = {
                let facade = assembly_sources(&db, &[module], &paths);
                assert_eq!(facade.text(file), Some(source));
                assert_eq!(facade.path(file), Some("src/Unicode.sky"));
                render_diags(&diags, &facade).diagnostics
            };
            assert_eq!(before, after, "FFI input mutation changed source rendering");
            assert_original_rendering(&db, &[module], &paths, &diags);

            let revised = "module Main exposing (main)\n\n-- λ revised 雪\nmain = \"updated\"\n";
            db.set_source_text(input, revised.to_string());
            let facade = assembly_sources(&db, &[module], &paths);
            assert_eq!(facade.text(file), Some(revised));
            assert!(
                std::ptr::eq(facade.text(file).unwrap(), input.text(&db).as_str()),
                "revised source owner was copied"
            );
            assert_original_rendering(&db, &[module], &paths, &diags);
            // Reports are owned values and remain stable after their source
            // revision; no borrowed diagnostic text escapes into LoadedProgram.
            assert_eq!(before, after);
        }
    }
}

#[cfg(test)]
mod single_use_go_program_tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn fixture(source: &str) -> (skydb::SkyDatabase, base::ModuleId, Arc<Mutex<Vec<String>>>) {
        let logs = Arc::new(Mutex::new(Vec::new()));
        let mut db = skydb::SkyDatabase::with_kernel_events(logs.clone());
        let file = db.new_source(0, source.to_string());
        let parsed = skydb::parse(&db, file);
        assert!(parsed.errors().is_empty() && parsed.error_node_count() == 0);
        let module = db.add_module("Main", file);
        (db, module, logs)
    }

    // Tracked reference remains public and independently exercises the query
    // route. Skydb's additional regression retains the original lower+emit pair.
    fn tracked_reference(
        db: &skydb::SkyDatabase,
        entry: base::ModuleId,
        cfg: &lower::LowerConfig,
    ) -> skydb::GoProgram {
        let config = skydb::BuildConfig::new(db, cfg.clone());
        skydb::go_program(db, entry, config).clone()
    }

    fn same(actual: &skydb::GoProgram, expected: &skydb::GoProgram) {
        assert_eq!(actual.source, expected.source);
        let diagnostics = |ds: &[lower::LowerDiag]| {
            ds.iter()
                .map(|d| (d.message.clone(), d.span))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            diagnostics(&actual.warnings),
            diagnostics(&expected.warnings)
        );
        assert_eq!(diagnostics(&actual.errors), diagnostics(&expected.errors));
        assert_eq!(actual.entry_ok, expected.entry_ok);
        assert_eq!(actual.ffi_used, expected.ffi_used);
        assert_eq!(actual.console_needed, expected.console_needed);
    }

    #[test]
    fn actual_single_use_assembly_produces_owned_source_without_whole_program_memo() {
        let (db, module, logs) =
            fixture("module Main exposing (main)\nmain = \"owned program source\"\n");
        let cfg = lower::LowerConfig::default();
        let expected = tracked_reference(&db, module, &cfg);
        assert!(expected.entry_ok && expected.errors.is_empty());
        assert!(
            expected.source.as_ref().is_some_and(|s| s.len() > 64),
            "real nonempty emitted source premise"
        );
        logs.lock().unwrap().clear();
        let mut actual = single_use_go_program(&db, module, cfg);
        let events = std::mem::take(&mut *logs.lock().unwrap());
        same(&actual, &expected);
        // BASE extraction still executes the actual original Stage-E query,
        // storing the complete source/config in Salsa before returning its copy.
        assert!(
            !events
                .iter()
                .any(|e| e.starts_with("WillExecute") && e.contains("go_program")),
            "single-use CLI retained output through the whole-program query"
        );
        // The returned owned allocation is moved, not cloned, into Emitted.
        let before = actual.source.as_ref().unwrap().as_ptr();
        let moved = actual.source.take().unwrap();
        assert_eq!(before, moved.as_ptr());
        assert!(actual.source.is_none());
        // Structural route check ties this real helper to actual CLI assembly.
        let source = include_str!("build.rs");
        let assembly = source.split_once("fn assemble_and_emit_loaded(").unwrap().1;
        let assembly = assembly
            .split_once("\n/// Resolve a lowering diagnostic")
            .unwrap()
            .0;
        assert!(assembly.contains("single_use_go_program(&db, entry, cfg)"));
        assert!(!assembly.contains("skydb::go_program("));
        assert!(!assembly.contains("ffi_used: prog.ffi_used.clone()"));
    }

    #[test]
    fn single_use_and_tracked_programs_preserve_all_original_pair_fields() {
        for source in [
            "module Main exposing (main)\nmain = \"owned program source\"\n",
            "module Main exposing (x)\nx = 1\n",
            "module Main exposing (main)\nmain = missing\n",
        ] {
            for port in [None, Some("8751".to_string())] {
                let (db, module, _) = fixture(source);
                let mut cfg = lower::LowerConfig::default();
                cfg.port = port;
                let expected = tracked_reference(&db, module, &cfg);
                let actual = single_use_go_program(&db, module, cfg.clone());
                same(&actual, &expected);
                let config = skydb::BuildConfig::new(&db, cfg);
                same(skydb::go_program(&db, module, config), &expected);
                if source.contains("owned program") {
                    assert!(actual.entry_ok && actual.errors.is_empty() && actual.source.is_some());
                } else {
                    assert!(actual.source.is_none(), "missing main/error emitted source");
                }
            }
        }
    }

    /// A one-shot lowering (one type table for every def, #350 cause 5)
    /// emits what the memo lowering emits, and infers each def once without
    /// filling the `infer` memo.
    #[test]
    fn one_shot_lowering_matches_memo_lowering() {
        const WIDE: &str = "module Main exposing (main)\n\n\
type alias Model =\n    { a : Int, b : String, c : List Int, d : Maybe String }\n\n\
init : Model\ninit =\n    { a = 1, b = \"x\", c = [ 1 ], d = Nothing }\n\n\
bump : Model -> Model\nbump m =\n    { m | a = m.a + 1 }\n\n\
name m =\n    m.b ++ String.fromInt (List.length m.c)\n\n\
pair m =\n    ( bump m, name m )\n\n\
main =\n    case pair (bump init) of\n        ( _, n ) ->\n            n\n";
        for source in [
            "module Main exposing (main)\nmain = \"owned program source\"\n",
            "module Main exposing (main)\nmain = missing\n",
            WIDE,
        ] {
            for port in [None, Some("8751".to_string())] {
                let (memo_db, module, memo_logs) = fixture(source);
                let mut cfg = lower::LowerConfig::default();
                cfg.port = port;
                memo_logs.lock().unwrap().clear();
                let expected = tracked_reference(&memo_db, module, &cfg);
                if source == WIDE {
                    // WIDE must lower clean: a name error stops lowering
                    // before any body is inferred (v0.33.0). It used
                    // `Tuple.second`, which the kernel-only fixture has not.
                    assert!(expected.errors.is_empty(), "{:?}", expected.errors);
                    // The premise: the memo lowering does run the query the
                    // one-shot lowering must not.
                    assert!(memo_logs
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|e| { e.starts_with("WillExecute") && e.contains("infer_query") }));
                }
                let (db, module, logs) = fixture(source);
                cfg.one_shot = true;
                logs.lock().unwrap().clear();
                let actual = single_use_go_program(&db, module, cfg.clone());
                same(&actual, &expected);
                let events = std::mem::take(&mut *logs.lock().unwrap());
                assert!(
                    !events
                        .iter()
                        .any(|e| e.starts_with("WillExecute") && e.contains("infer_query")),
                    "a one-shot lowering filled the infer memo"
                );
                let config = skydb::BuildConfig::new(&db, cfg.clone());
                same(skydb::go_program(&db, module, config), &expected);
                // The defs read into the one table in another order number
                // its nodes differently; the emitted Go is the same (#350 C3).
                for seed in [1u64, 7, 0x5eed] {
                    let (db, module, _) = fixture(source);
                    let mut shuffled = cfg.clone();
                    shuffled.intake_shuffle = Some(seed);
                    same(&single_use_go_program(&db, module, shuffled), &expected);
                }
            }
        }
    }

    /// Every example lowered one-shot with its defs read into the shared
    /// table in DefId order and in a shuffled order emits the same Go
    /// (#350 C3, F9: emission never observes the table's numbering).
    #[test]
    fn one_shot_lowering_ignores_intake_order_on_every_example() {
        let mut root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        while !root.join("sky-stdlib").is_dir() {
            assert!(root.pop(), "no sky-stdlib ancestor");
        }
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(root.join("examples"))
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.join("src").join("Main.sky").is_file())
            // USER RULE (anzellai/sky#299): examples/76-ai-shell-command is excluded
            // from CI in general, so it is skipped here by name (this crate cannot read
            // xtask's `ci_excluded` list; tests/ci_excluded_examples.rs checks this site).
            .filter(|p| !p.ends_with("76-ai-shell-command"))
            .collect();
        dirs.sort();
        // Each example is three whole lowerings, independent of the others:
        // they run on a few threads, so this test is not the tail of the
        // crate's run (it was 3 minutes of a CI runner alone).
        let compare = |dir: &PathBuf| -> bool {
            // An FFI example needs its generated surface; the projects that
            // load are compared, and the count below proves most did.
            let emit = |shuffle: Option<u64>| {
                let Ok((db, entry, _)) = load_source_db(&root, dir, None) else {
                    return None;
                };
                let cfg = lower::LowerConfig {
                    one_shot: true,
                    intake_shuffle: shuffle,
                    ..Default::default()
                };
                let prog = single_use_go_program(&db, entry, cfg);
                Some((prog.source, prog.errors.len()))
            };
            let Some(plain) = emit(None) else {
                return false;
            };
            let shuffled = emit(Some(0x5eed)).expect("loaded once, loads again");
            assert!(
                plain == shuffled,
                "{}: the emitted Go depends on the intake order",
                dir.display()
            );
            // The memo lowering (one table per def, the def types read by
            // reference into each def's own table) emits the same Go
            // (#350 C4, F13): multi-module examples included.
            assert!(
                plain == memo_emit(&root, dir).expect("loaded once, loads again"),
                "{}: the memo lowering emits other Go than the one-shot lowering",
                dir.display()
            );
            true
        };
        let threads = std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .clamp(1, 4);
        let next = std::sync::atomic::AtomicUsize::new(0);
        let compared: usize = std::thread::scope(|s| {
            let workers: Vec<_> = (0..threads)
                .map(|_| {
                    std::thread::Builder::new()
                        .stack_size(64 << 20)
                        .spawn_scoped(s, || {
                            let mut n = 0usize;
                            loop {
                                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                let Some(dir) = dirs.get(i) else { break n };
                                n += usize::from(compare(dir));
                            }
                        })
                        .expect("spawn a comparison thread")
                })
                .collect();
            workers
                .into_iter()
                .map(|w| w.join().expect("a comparison thread panicked"))
                .sum()
        });
        assert!(compared >= 40, "only {compared} examples compared");
    }

    /// The emitted Go and lowering-error count of `dir` lowered in memo mode.
    fn memo_emit(root: &Path, dir: &Path) -> Option<(Option<String>, usize)> {
        let (db, entry, _) = load_source_db(root, dir, None).ok()?;
        let prog = single_use_go_program(&db, entry, lower::LowerConfig::default());
        Some((prog.source, prog.errors.len()))
    }

    /// One-shot, shuffled one-shot and memo lowerings of `dir` emit the same
    /// Go; returns it.
    fn emit_three_ways(root: &Path, dir: &Path) -> String {
        let emit = |shuffle: Option<u64>| {
            let (db, entry, _) = load_source_db(root, dir, None).expect("project loads");
            let cfg = lower::LowerConfig {
                one_shot: true,
                intake_shuffle: shuffle,
                ..Default::default()
            };
            let prog = single_use_go_program(&db, entry, cfg);
            assert!(
                prog.errors.is_empty(),
                "{}: {:?}",
                dir.display(),
                prog.errors
            );
            (prog.source, prog.errors.len())
        };
        let one = emit(None);
        assert!(one == emit(Some(7)), "{}: intake order", dir.display());
        assert!(
            Some(one.clone()) == memo_emit(root, dir),
            "{}: memo and one-shot lowerings differ",
            dir.display()
        );
        one.0.expect("emitted Go")
    }

    /// The two legs of a Sky.Spa split lower the same in memo and one-shot
    /// mode (#350 C4, F13).
    #[test]
    fn spa_split_legs_lower_the_same_in_memo_and_one_shot_mode() {
        let mut root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        while !root.join("sky-stdlib").is_dir() {
            assert!(root.pop(), "no sky-stdlib ancestor");
        }
        let app = root.join("examples").join("60-spa-todos").join("client");
        let out = std::env::temp_dir().join(format!(
            "sky-c4-spa-legs-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        crate::spa_split::generate(&root, &app, None, &out, None, None).expect("the split runs");
        for leg in ["backend", "frontend"] {
            let go = emit_three_ways(&root, &out.join(leg));
            assert!(go.contains("func main()"), "{leg} emitted a program");
        }
        let _ = std::fs::remove_dir_all(&out);
    }

    /// Every lowering a build runs is one-shot (#350 cause 5, G5): one type
    /// table for every def, no per-def `infer` memo. The flag is set from
    /// `Until::Emit` and nowhere else; the one memo path (`Until::EmitKeep`,
    /// [`front_half_loaded`]) has no caller in the CLI or the test runner. A
    /// Sky.Spa leg, a desktop, iOS or Android shell and a `sky test` run each
    /// lower through a child `sky build` / `sky check` or `build_project`,
    /// so through `assemble_and_emit_with` (`Until::Emit`). The memory gate
    /// checks the same at run time for both legs (`lower::lowerings`).
    #[test]
    fn every_build_lowering_is_one_shot() {
        let build = include_str!("build.rs");
        let prod = &build[..build.find("\n#[cfg(test)]\nmod ").expect("a test module")];
        assert_eq!(prod.matches("one_shot =").count(), 1);
        assert!(prod.contains("cfg.one_shot = until == Until::Emit;"));
        assert!(!prod.contains("skydb::go_program("));
        assert_eq!(prod.matches("Until::EmitKeep").count(), 1);
        let keep = prod.split_once("pub fn front_half_loaded(").unwrap().1;
        let keep = &keep[..keep.find("\n}\n").unwrap()];
        assert!(
            keep.contains("Until::EmitKeep"),
            "only front_half_loaded keeps the memo"
        );
        let with = prod.split_once("fn assemble_and_emit_with(").unwrap().1;
        let with = &with[..with.find("\n}\n").unwrap()];
        assert!(with.contains("Until::Emit,"));
        let mut root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        root.pop();
        let mut scanned = 0;
        for krate in ["sky", "testrunner"] {
            let mut stack = vec![root.join(krate).join("src")];
            while let Some(d) = stack.pop() {
                for e in std::fs::read_dir(&d).unwrap().flatten() {
                    let p = e.path();
                    if p.is_dir() {
                        stack.push(p);
                    } else if p.extension().is_some_and(|x| x == "rs") {
                        let text = std::fs::read_to_string(&p).unwrap();
                        let code: String = text
                            .lines()
                            .filter(|l| !l.trim_start().starts_with("//"))
                            .collect::<Vec<_>>()
                            .join("\n");
                        for banned in ["front_half_loaded(", "go_program(", "one_shot"] {
                            assert!(!code.contains(banned), "{} calls {banned}", p.display());
                        }
                        scanned += 1;
                    }
                }
            }
        }
        assert!(scanned > 10, "scanned {scanned} files");
        // The legs and the desktop shell are child `sky build` (or `sky
        // check`) runs.
        let main = std::fs::read_to_string(root.join("sky").join("src").join("main.rs")).unwrap();
        let verb = main.split_once("fn split_verb()").unwrap().1;
        assert!(verb[..200].contains("\"build\"") && verb[..200].contains("\"check\""));
        let shell = main.split_once("fn build_desktop_shell(").unwrap().1;
        assert!(shell[..shell.find("\n}\n").unwrap()].contains(".arg(\"build\")"));
        // The iOS and Android shells run no Sky front end (#350 C6): native
        // tools only, no child `sky` and no lowering.
        for f in ["fn build_ios_app_in(", "fn build_android_apk_in("] {
            let body = main.split_once(f).unwrap().1;
            let body = &body[..body.find("\n}\n").unwrap()];
            for banned in [
                "current_exe",
                ".arg(\"build\")",
                ".arg(\"check\")",
                "project::front_half",
                "assemble_and_emit",
                "build_project",
            ] {
                assert!(!body.contains(banned), "{f} calls {banned}");
            }
            assert!(
                body.contains(".command(\"bash\")"),
                "{f} runs its native build"
            );
        }
    }

    /// Two modules that each declare `Msg`, with calls across them and a
    /// zero-parameter value of the other module's `Msg` (#350 C4, F11). A
    /// def's parameter and result Go types are memoised per (def, slot,
    /// module): a caller in `Main` types a call of `Counter.step` with
    /// `Counter`'s `Msg`, and the zero-parameter reference `Counter.start`
    /// in the caller's module, as before (`lower_var`). Memo and one-shot
    /// lowerings agree, in any intake order.
    #[test]
    fn two_modules_declaring_msg_lower_by_module() {
        let mut root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        while !root.join("sky-stdlib").is_dir() {
            assert!(root.pop(), "no sky-stdlib ancestor");
        }
        let dir = std::env::temp_dir().join(format!(
            "sky-c4-two-msg-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let src = dir.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(
            dir.join("sky.toml"),
            "name = \"two-msg\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n",
        )
        .unwrap();
        std::fs::write(
            src.join("Counter.sky"),
            "module Counter exposing (Msg(..), start, step, label)\n\n\
             type Msg\n    = Inc\n    | Dec Int\n\n\
             start : Msg\nstart =\n    Dec 2\n\n\
             step : Msg -> Int -> Int\nstep msg n =\n    case msg of\n        Inc ->\n            n + 1\n\n        Dec k ->\n            n - k\n\n\
             label : Msg -> String\nlabel msg =\n    case msg of\n        Inc ->\n            \"inc\"\n\n        Dec _ ->\n            \"dec\"\n",
        )
        .unwrap();
        std::fs::write(
            src.join("Main.sky"),
            "module Main exposing (main)\n\n\
             import Sky.Core.Prelude exposing (..)\n\
             import Sky.Core.String as String\n\
             import Sky.Core.List as List\n\
             import Std.Log exposing (println)\n\
             import Counter\n\n\
             type Msg\n    = Tick\n    | Wrap Counter.Msg\n\n\
             first : Msg\nfirst =\n    Wrap Counter.start\n\n\
             run : Msg -> Int -> Int\nrun msg n =\n    case msg of\n        Tick ->\n            Counter.step Counter.Inc n\n\n        Wrap m ->\n            Counter.step m n\n\n\
             main =\n    println (String.fromInt (run first 10) ++ \" \" ++ Counter.label Counter.start ++ \" \" ++ String.fromInt (List.length (List.map (\\m -> Counter.step m 1) [ Counter.start, Counter.Inc ])))\n",
        )
        .unwrap();
        let go = emit_three_ways(&root, &dir);
        // Each module's `Msg` is its own Go type, and the cross-module
        // references are typed with `Counter`'s.
        assert!(
            go.contains("Counter_Msg"),
            "Counter's Msg is emitted:\n{go}"
        );
        assert!(go.contains("Main_Msg"), "Main's Msg is emitted:\n{go}");
        assert!(
            go.contains("func Counter_start() Counter_Msg"),
            "the zero-parameter value keeps Counter's Msg:\n{go}"
        );
        assert!(
            go.contains("func Counter_step(v_0 Counter_Msg, v_1 int) int"),
            "the callee's parameters are Counter's Msg:\n{go}"
        );
        assert!(
            go.contains("return Counter_step(Counter_Msg_Inc(), v_1)"),
            "a call from Main passes Counter's Msg:\n{go}"
        );
        assert!(
            go.contains("return Main_Msg_Wrap(Counter_start())"),
            "the zero-parameter value is called in Main:\n{go}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod one_shot_body_types_tests {
    //! Memo and one-shot body tables agree, def by def, on every example
    //! (#350 cause 5): `TyDb::body_types_one_shot` is the `infer` query's
    //! value computed without the memo, and a `BodyTableIntake` over those
    //! tables reads every value back unchanged. The lowering's direct form
    //! (`TyDb::body_types_into`, #350 C3: each def read straight into the
    //! one table) freezes to the same table, node for node, with the same
    //! values.
    use super::*;
    use ty::TyDb;

    fn repo_root() -> PathBuf {
        let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        while !dir.join("sky-stdlib").is_dir() {
            assert!(dir.pop(), "no sky-stdlib ancestor");
        }
        dir
    }

    fn projection(t: &ty::BodyTypes) -> (Option<ty::Ty>, Option<ty::Ty>, Vec<String>) {
        let mut rows: Vec<String> = t
            .exprs()
            .map(|(k, v)| format!("e {:?} {v:?}", k))
            .chain(t.locals().map(|(k, v)| format!("l {:?} {v:?}", k)))
            .collect();
        rows.sort();
        (t.result(), t.signature(), rows)
    }

    #[test]
    fn memo_and_one_shot_body_types_agree_on_every_example_def() {
        let root = repo_root();
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(root.join("examples"))
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.join("src").join("Main.sky").is_file())
            // USER RULE (anzellai/sky#299): examples/76-ai-shell-command is excluded
            // from CI in general, so it is skipped here by name (this crate cannot read
            // xtask's `ci_excluded` list; tests/ci_excluded_examples.rs checks this site).
            .filter(|p| !p.ends_with("76-ai-shell-command"))
            .collect();
        dirs.sort();
        let mut defs_compared = 0usize;
        let mut examples = 0usize;
        for dir in &dirs {
            // An FFI example needs its generated surface; the projects that
            // load are compared, and the count below proves most did.
            let Ok((db, _entry, ids)) = load_source_db(&root, dir, None) else {
                continue;
            };
            examples += 1;
            let mut intake = ty::BodyTableIntake::new();
            let mut direct = ty::BodyTableIntake::new();
            let mut wants = Vec::new();
            for m in ids {
                let resolved = hir::SkyDb::resolve(&db, m);
                for td in &resolved.top_defs {
                    if db.elaborated_body_of(m, td.def).is_none() {
                        continue;
                    }
                    let memo = db.body_types_of(m, td.def);
                    let one = db.body_types_one_shot(m, td.def);
                    let want = projection(&memo);
                    assert_eq!(
                        projection(&one),
                        want,
                        "{}: {} differs one-shot vs memo",
                        dir.display(),
                        td.name.as_str()
                    );
                    intake.add(one);
                    db.body_types_into(m, td.def, &mut direct);
                    wants.push((td.name.as_str().to_string(), want));
                    defs_compared += 1;
                }
            }
            let shared = intake.freeze();
            let direct = direct.freeze();
            assert_eq!(direct.len(), shared.len());
            if let (Some(a), Some(b)) = (shared.first(), direct.first()) {
                assert!(
                    a.table() == b.table(),
                    "{}: the direct one-shot table differs from the re-interned one",
                    dir.display()
                );
            }
            for (((name, want), got), dir_got) in wants.iter().zip(&shared).zip(&direct) {
                assert_eq!(
                    &projection(got),
                    want,
                    "{}: {name} changed in the shared table",
                    dir.display()
                );
                assert_eq!(
                    &projection(dir_got),
                    want,
                    "{}: {name} differs read straight into the one table",
                    dir.display()
                );
                assert!(got.shares_table(&shared[0]));
                assert!(dir_got.shares_table(&direct[0]));
            }
        }
        assert!(examples >= 40, "only {examples} examples loaded");
        assert!(defs_compared >= 500, "only {defs_compared} defs compared");
    }
}

#[cfg(test)]
mod coverage_build_tests {
    //! A coverage build (`sky test --coverage`) emits the same `main.go` as an
    //! ordinary build, and its map locates every point.
    use super::*;

    fn repo_root() -> PathBuf {
        let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        while !dir.join("sky-stdlib").is_dir() {
            assert!(dir.pop(), "no sky-stdlib ancestor");
        }
        dir
    }

    fn emit(dir: &Path, coverage: bool) -> Emitted {
        let coverage = coverage.then_some(crate::coverage::CoverageBuild {
            go_cover: true,
            hits: false,
        });
        match assemble_and_emit_with(&repo_root(), dir, &[], None, false, AppScope::All, coverage) {
            Ok(e) => e,
            Err(f) => panic!("{} did not emit:\n{}", dir.display(), f.render()),
        }
    }

    /// The markers are invisible: with coverage on, every byte of `main.go`
    /// is the ordinary build's. The examples carry `case` in tail position
    /// (TCO loops), in expression position (IIFEs, flattened or not), inside
    /// `let` helpers and lambdas, CAFs and a Sky.Live app, and every stdlib
    /// function they reach is marked too.
    #[test]
    fn a_coverage_build_emits_the_ordinary_main_go() {
        for example in ["examples/00-standard-libs", "examples/19-skyforum"] {
            let dir = repo_root().join(example);
            let plain = emit(&dir, false);
            assert!(plain.coverage_map.is_none());
            let covered = emit(&dir, true);
            assert!(
                plain.source == covered.source,
                "{example}: the coverage build changed main.go"
            );
            let map = crate::coverage::CoverageMap::from_json(
                covered.coverage_map.as_deref().expect("a coverage map"),
            )
            .unwrap();
            let app_arms = map
                .points
                .iter()
                .filter(|p| p.arm && p.source == crate::coverage::SourceKind::App)
                .count();
            assert!(app_arms > 0, "{example}: no app case arm was recorded");
            // Every lowered point stands at a real main.go position.
            let lines: Vec<&str> = covered.source.lines().collect();
            for p in map.points.iter().filter(|p| p.go.is_some()) {
                let (l, c) = p.go.unwrap();
                let line = lines.get(l as usize - 1).copied().unwrap_or_default();
                assert!(
                    (c as usize) <= line.len() + 1 && c >= 1,
                    "{example}: {p:?} is outside main.go"
                );
            }
        }
    }
}
