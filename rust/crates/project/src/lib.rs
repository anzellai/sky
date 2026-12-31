//! `project` — `sky.toml`, module discovery, dependency graph, the driver that
//! runs the build + `go build`, stdlib embedding (doc 02, doc 08, doc 09).
//!
//! M0 stub: the driver entry point exists and assembles the query db. It sets an
//! input and reads a query end-to-end — proving the CLI/LSP-shared engine wiring
//! (doc 01). Real module discovery + `go build` land in M4/M5.

// `pub` so `tests/kernel_signature_runtime_arity.rs` can check every declared
// kernel signature against the SAME runtime scan the lowerer uses to decide
// partial application. A private copy of that scan in the test would be a
// second definition of "the runtime's arity", and second definitions drift.
pub mod abi_guard;
/// The project's AI pipeline entry (`src/Ai.sky`) for the project-mode
/// `sky ai` verbs.
pub mod ai_entry;
pub mod ai_slots;
pub mod app_entry;
mod build;
pub mod build_stamp;
/// Why a process ended when a signal ended it, and `sky`'s own SIGTERM line.
pub mod child_exit;
/// `sky config migrate` — the automatic legacy-`sky.toml` → typed-`config`
/// rewriter. Reuses the ONE `config_migration::MIGRATIONS` table, never a copy.
pub mod config_migrate;
/// The ONE legacy-`sky.toml` → `withX` migration table (design §8.1). `pub` so
/// the `config-migration` xtask gate can assert it covers every Sky.Config env
/// target in `runtime-go/rt/sky_config.go` — a new builder cannot ship without
/// its migration entry.
pub mod config_migration;
pub mod coverage;
mod credential_lint;
mod cst_names;
/// `sky doc --diagram components` — a read-only architecture/component diagram
/// of a Sky app (module nodes + capability buckets + edges, with the Sky.Spa
/// client/server split). Reads the resolved HIR; never lowers, emits, or writes.
pub mod diagram;
/// Self-contained SVG drawing primitives for `sky doc --diagram --format svg`.
/// We emit the SVG XML ourselves — no external tool. See the module docstring.
pub mod diagram_svg;
mod doc;
mod driver;
mod ffi_ops;
pub mod go_cache;
/// The one `go build` command builder (`-trimpath`, GOFLAGS, cache).
pub mod go_cmd;
/// The Go toolchain floor: supported minors, their secure patch, the `go` line.
pub mod go_floor;
/// Reuse of the `go get` result for exactly pinned Go FFI modules.
pub mod go_get_memo;
/// The Go module graph `sky install` prepares and every build uses.
pub mod go_graph;
/// `go build -p`: how many packages compile at once, from available memory.
pub mod go_jobs;
/// `sky build` runs its `go build` in a fresh process image (#350).
pub mod go_phase;
mod go_tool_metadata;
#[cfg(test)]
mod harvest_identity_tests;
pub mod i18n;
/// Available memory and the per-project peak records (`go_jobs`, the Sky.Spa
/// leg plan).
pub mod memory;
/// Which module names a dependency or the project may define (F-1).
mod module_ownership;
/// `sky doc --api openapi` — a valid OpenAPI 3.1 spec generated statically from
/// the app's typed source, reusing the `diagram::wire` analysis.
pub mod openapi;
pub mod origin_env;
/// `sky add ./path` — local path dependencies (Go modules and Sky packages).
pub mod path_deps;
/// `sky audit --posture` (#401): the builders, strings and app shape of the
/// type-checked program, read from the HIR of the defs `main` reaches.
pub mod posture_facts;
pub mod security;
pub mod sha256;
/// `spa_diff_gen` — the type-directed value-generator EMITTER for the Sky.Spa
/// differential split fuzzer (phase 1 of `docs/design/auto-testing.md`). Emits
/// Sky generators from `ty::Ty`; runs nothing. See the module docstring.
pub mod spa_diff_gen;
/// `spa_diff_harness` — the EMITTER for the Sky.Spa differential split fuzzer
/// (phase 2 of `docs/design/auto-testing.md`). Emits per-branch `checkOne` arms
/// that run each checkable server branch two ways (direct vs the split plumbing)
/// and assert they agree. See the module docstring.
pub mod spa_diff_harness;
/// `sky spa-partition` — read-only Sky.Spa client/server partition analysis
/// (Phase 1 of the auto-split; no codegen). See the module docstring.
pub mod spa_partition;
mod spa_signed;
pub mod spa_split;
pub mod spa_trust;
/// The frontend wasm name handed to a Sky.Spa backend leg that is already building.
pub mod spa_wasm_handoff;
/// `SKY_TIMINGS=1` / `sky build --timings` — the per-phase wall-clock report.
pub mod timings;

/// The v0.26 -> v0.27 migration guide, in the URL form Sky diagnostics
/// already use for docs links.
pub const MIGRATION_GUIDE: &str =
    "https://github.com/anzellai/sky/blob/main/docs/migration/v0.27.md";

/// `see <guide>#<anchor>`: the last line of a diagnostic for a change that
/// makes an older project fail.
pub fn migration_see(anchor: &str) -> String {
    format!("see {MIGRATION_GUIDE}#{anchor}")
}
pub use build::{
    build_example, build_project, build_project_coverage, build_project_instrumented,
    build_project_scoped, bundled_source_texts, configured_bin_name, configured_source_root,
    db_driver_conflict, driver_for_dsn, emit_example_source, emit_example_warnings,
    enumerate_dependency_files, enumerate_skydep_files, ffi_trust, ffi_type_surface,
    front_half_checked, front_half_errors, front_half_loaded, go_diagnostics,
    is_spa_generated_project, load_ffi_surface, migration_hint_for, offline_db_plan, parse_errors,
    parse_go_build_timeout, sky_toml_flag, sky_toml_project_key, sky_toml_section_key, AppScope,
    BuildOptions, BuildReport, LoadedProgram, OfflineDbPlan, DEFAULT_GO_BUILD_TIMEOUT,
    EMBEDDED_BUNDLE_FILENAME, ENV_GO_BUILD_TIMEOUT, SPA_GENERATED_KERNEL_PREFIX,
};
/// The structured diagnostic types a [`BuildReport`] carries, re-exported so
/// the CLI and `testrunner` read them without a second dependency edge.
pub use diagnostics;
pub use doc::{
    list_modules, module_tier, render_doc_site, render_doc_site_export, render_guides,
    render_landing, render_learn_tour, render_module, stdlib_denominators, tier_note,
    ModuleDenominator, Tier,
};
pub use driver::{
    app_run_cwd, assets_root_for, declared_module_name, is_compiler_repo_root,
    module_name_from_path, project_dir_for, project_run_cwd, repo_root_for, run_app,
    run_app_with_args, source_root_for_declared,
};
/// Re-exported so `sky init` can scaffold an embedded template (`CLAUDE.md`)
/// when running standalone, outside the repo tree (doc 09 §E).
pub use ffi::assets::embed_fingerprint;
pub use ffi::extract_template;
pub use ffi_ops::{
    add as ffi_add, add_path as ffi_add_path, add_sky as ffi_add_sky, add_smart as ffi_add_smart,
    install as ffi_install, remove as ffi_remove, remove_sky as ffi_remove_sky,
    remove_smart as ffi_remove_smart, update as ffi_update, FfiReport,
};

use skydb::{parse, SkyDatabase, SourceFile};
use std::path::Path;

/// The Sky external-package dependencies declared under `[dependencies]` in a
/// project's `sky.toml`, as `(import-path, version-spec)` pairs. Re-exported for
/// the LSP's unfetched-dependency hint (a declared dep whose `.skydeps/<slug>`
/// tree is missing → "run `sky install`"). Absent / unreadable `sky.toml` →
/// empty.
pub fn read_sky_dependencies(sky_toml: &Path) -> Vec<(String, String)> {
    ffi_ops::read_sky_dependencies(sky_toml)
}

/// The build driver's project handle. Owns the salsa db — the single state
/// holder (L1). The CLI and LSP are two front-ends over this same db (doc 01).
pub struct Project {
    db: SkyDatabase,
}

impl Default for Project {
    fn default() -> Self {
        Project::new()
    }
}

impl Project {
    pub fn new() -> Self {
        Project {
            db: SkyDatabase::default(),
        }
    }

    /// Stage-B smoke: set the source-text input for a file and pull the `parse`
    /// leaf query through the db, proving inputs → queries flow (doc 01). Returns
    /// the parsed module's `ERROR`-node count (0 for well-formed input). The
    /// build path (`build::assemble_and_emit_with`) drives the same input+query.
    pub fn analyze(&self, file_id: u32, text: &str) -> usize {
        let file = SourceFile::new(&self.db, file_id, text.to_string());
        parse(&self.db, file).error_node_count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn driver_runs_a_query_through_the_db() {
        let p = Project::new();
        assert_eq!(p.analyze(0, "module Main exposing (main)\n\nmain = 1\n"), 0);
    }
}
