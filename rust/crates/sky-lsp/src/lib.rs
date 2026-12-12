//! `sky_lsp` — the analysis engine behind the LSP server (doc 10). Per law L2
//! the LSP is *not* a special case: every request is a query over the same
//! `hir` resolver + `ty` inference the CLI uses — no LSP-private fixpoint, no
//! background `sky check` thread, no externals side-channel. This module holds
//! the driver-set state (open documents) and answers hover / goto-definition /
//! completion / diagnostics by resolving the cursor to a `Res` (via the
//! resolver's occurrence index) and reading the type table.
//!
//! `SourceDb` uses `Rc`/`RefCell` internally (so it is `!Send`); tower-lsp needs
//! a `Send` backend. We therefore keep the *inputs* here — parsed documents,
//! which are cheap `Arc`-backed `syntax::Parse` values (`Send + Sync`) — and
//! rebuild the lightweight `SourceDb` synchronously inside each request, never
//! holding it across an `await`. (The salsa `db` in doc 10 makes this a
//! memoised handle; this is the value-threaded variant the task permits.)
//!
//! The analysis engine is deliberately independent of `tower-lsp` so it can be
//! unit- and integration-tested directly. The `tower-lsp` transport lives in the
//! [`server`] submodule and is exposed as [`run`], so the LSP can run inline
//! inside the `sky` binary (`sky lsp`) — no separate `sky-lsp` process required.
//!
//! **Persistent salsa db (doc 10 §"Incremental for free", the salsa payoff).**
//! The engine holds ONE long-lived `skydb::SkyDatabase`. On `didOpen`/`didChange`
//! only the edited file's `SourceFile` input is `set_source_text`-ed; every
//! feature answers by running the same tracked queries (`resolve`/`type_world`/
//! `infer`) the CLI uses, reached through the forbid-clean `SkyDb`/`TyDb` traits.
//! Salsa recomputes only the edited module + its dependents — an untouched
//! module's memoised `resolve`/`infer` stands, so a keystroke no longer re-walks
//! the whole stdlib+project (the per-request `SourceDb` rebuild is gone). The
//! `SkyDatabase` is `Send`, so it is held across `await` behind the server's one
//! async mutex; no salsa is imported here (it stays quarantined in `skydb`, L1).

mod docs;
mod server;
pub use server::run;

use base::{DefId, FileId, ModuleId, Span};
use hir::{
    DefKind, FieldDecl, FieldOcc, FieldRecv, ImportSource, LocalId, RefOcc, Res, ResolveResult,
    ScopeNameKind, SkyDb, TypeOcc,
};
use skydb::{SkyDatabase, SourceFile};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use syntax::ast::{self, AstNode};
use syntax::SyntaxKind;
use ty::{Ty, TyDb, Typer};

use tower_lsp::lsp_types::{
    CodeAction, CodeActionContext, CodeActionKind, CodeActionOrCommand, CodeActionResponse,
    CompletionItem, CompletionItemKind, Diagnostic, DiagnosticRelatedInformation,
    DiagnosticSeverity, DocumentHighlight, DocumentHighlightKind, DocumentSymbol, Hover,
    HoverContents, InlayHint, InlayHintKind, InlayHintLabel, Location, MarkupContent, MarkupKind,
    ParameterInformation, ParameterLabel, Position, PrepareRenameResponse, Range, SemanticToken,
    SemanticTokenType, SemanticTokens, SemanticTokensLegend, SemanticTokensResult, SignatureHelp,
    SignatureInformation, SymbolInformation, SymbolKind, TextEdit, Url, WorkspaceEdit,
};

/// One loaded document: its parsed tree, source text, and url. (The module name
/// keys `by_name`; it need not be duplicated on the doc.)
struct Doc {
    parse: syntax::Parse,
    text: String,
    url: Url,
}

/// The workspace: a persistent salsa `SkyDatabase` plus the driver-set inputs.
/// The db is long-lived — an edit `set_source_text`s the one changed file's input
/// and every query recomputes only the dirty sub-DAG (L2). `docs`/`files` mirror
/// the db's module registry position-for-position so a `ModuleId`/span
/// (`FileId(module.index())`) indexes straight back into `docs` for text + url.
pub struct Analysis {
    /// The one incremental engine — held across requests (and `await`s), so
    /// memoised queries survive keystrokes.
    db: SkyDatabase,
    /// The `SourceFile` input backing each module, parallel to `docs` (index ==
    /// `ModuleId` == span `FileId`); editing calls `set_text` on `files[i]`.
    files: Vec<SourceFile>,
    /// Documents in insertion order; the index doubles as the db's
    /// `ModuleId`/`FileId` (register-in-order is deterministic — L4). Holds the
    /// text + url + eager parse for span↔position conversion and token walks.
    docs: Vec<Doc>,
    /// Module name → index in `docs` (dedup so indices stay 1:1 with modules).
    by_name: HashMap<String, usize>,
    /// Canonical fs-path key → index (request routing; urls agree after
    /// canonicalisation regardless of encoding differences).
    by_path: HashMap<String, usize>,
    stdlib_loaded: bool,
    /// The modules loaded from the stdlib directory, and the root holding it
    /// (`<root>/sky-stdlib`, `<root>/sky-bundled`). They feed the `Sky.Ffi`
    /// grants (`hir::FfiTrust`): a stdlib file opened in the editor is trusted
    /// like the build trusts the stdlib, and the compiler's bundled-app source is
    /// trusted by content, as `project::ffi_trust` does for `sky check`.
    stdlib_modules: std::collections::BTreeSet<String>,
    assets_root: Option<PathBuf>,
    /// Project roots whose `src/`+`tests/` have already been loaded, so opening
    /// a second file in the same project doesn't re-walk it.
    loaded_projects: std::collections::HashSet<PathBuf>,
    /// The Go-FFI surface of each loaded project, keyed by PROJECT ROOT (then by
    /// Sky module path inside the registry). Loaded by
    /// [`Analysis::ensure_project_for`] from each project's `sky-ffi/` (or
    /// `.skycache/ffi/`) via the BUILD path's `load_ffi_surface`, so hover /
    /// completion on a Go-FFI alias (`Uuid.newString`) render the pinned HM
    /// signature the build uses — never a fork. Keyed per project, not merged:
    /// two projects may pin different versions of one Go package, and the type
    /// checker must see the surface of the project being edited, exactly as
    /// `sky check` in that project would.
    ffi: HashMap<PathBuf, ffi::FfiRegistry>,
    /// The project whose surface is installed on the salsa db (the checker's
    /// `SkyDb::ffi_fn`). Switched by [`Analysis::activate_ffi_for`] when the
    /// edited document belongs to another project.
    active_ffi: Option<PathBuf>,
    /// Per-root newest-mtime snapshot of `.skydeps/` + `sky-ffi/`, taken at the
    /// last load. When a subsequent `ensure_project_for` finds the newest mtime
    /// has advanced (a mid-session `sky add` / `install` / `update` rewrote a
    /// dep), the root is reloaded before serving — the #1 staleness gap. `None`
    /// snapshot means neither tree existed at load time.
    project_scan: HashMap<PathBuf, Option<std::time::SystemTime>>,
    /// Field name → every record-alias field declaration, across the workspace
    /// (see `field_decl_index`). Valid until the next `set_document`.
    field_index: Mutex<HashMap<String, Vec<(ModuleId, FieldDecl)>>>,
    field_index_valid: std::sync::atomic::AtomicBool,
    /// The disk state of every module read from a project or dependency file
    /// (not the stdlib, which never changes in a session): document index →
    /// (file, stamp at the last read). [`Analysis::refresh_from_disk`] compares
    /// each stamp with the file now and re-reads a changed file, so a library
    /// edited outside this editor reaches hover, completion and diagnostics
    /// without a restart (#206). Only the file that WON its module name is
    /// here (a project module overriding a same-named dependency module).
    disk: HashMap<usize, (PathBuf, DiskStamp)>,
    /// Every project or dependency file read so far, with the module name it
    /// had. A file under a loaded root that is not here is new and is loaded
    /// on the next refresh.
    /// The value is (module name, whether the file is a dependency's).
    seen_files: HashMap<PathBuf, (String, bool)>,
    /// Documents the editor holds open. Their text comes from the editor
    /// (`didOpen` / `didChange`), so a refresh never replaces it with disk text.
    open: HashSet<usize>,
}

/// What a file looked like at its last read: a change in either field means the
/// file must be read again.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct DiskStamp {
    modified: Option<std::time::SystemTime>,
    len: u64,
}

fn disk_stamp(path: &Path) -> Option<DiskStamp> {
    let md = std::fs::metadata(path).ok()?;
    md.is_file().then(|| DiskStamp {
        modified: md.modified().ok(),
        len: md.len(),
    })
}

impl Default for Analysis {
    fn default() -> Self {
        Analysis::new()
    }
}

impl Analysis {
    pub fn new() -> Self {
        Analysis::from_db(SkyDatabase::with_kernel())
    }

    /// Test seam: an engine whose salsa db mirrors every event `kind` into `sink`,
    /// so an integration test can assert WHICH queries re-execute after an edit
    /// (the incrementality proof) — the LSP peer of `skydb`'s
    /// `with_kernel_events`. Behaviour is otherwise identical to [`Analysis::new`].
    pub fn with_event_log(sink: Arc<Mutex<Vec<String>>>) -> Self {
        Analysis::from_db(SkyDatabase::with_kernel_events(sink))
    }

    fn from_db(db: SkyDatabase) -> Self {
        Analysis {
            db,
            files: Vec::new(),
            docs: Vec::new(),
            by_name: HashMap::new(),
            by_path: HashMap::new(),
            stdlib_loaded: false,
            stdlib_modules: std::collections::BTreeSet::new(),
            assets_root: None,
            loaded_projects: std::collections::HashSet::new(),
            ffi: HashMap::new(),
            active_ffi: None,
            project_scan: HashMap::new(),
            field_index: Mutex::new(HashMap::new()),
            field_index_valid: std::sync::atomic::AtomicBool::new(false),
            disk: HashMap::new(),
            seen_files: HashMap::new(),
            open: HashSet::new(),
        }
    }

    /// The persistent salsa db as the query interface every feature runs on.
    fn db(&self) -> &SkyDatabase {
        &self.db
    }

    /// Test seam: the declaration world the engine's queries read now. A test
    /// takes a weak handle on its core to prove that nothing but the salsa
    /// memo keeps an old world alive across an edit (#350).
    #[doc(hidden)]
    pub fn type_world_for_test(&self) -> Arc<ty::World> {
        use ty::TyDb;
        self.db.type_world()
    }

    // ---- loading -------------------------------------------------------

    /// Register (or update) one source under a url. Idempotent per module name:
    /// a re-add (didChange) updates the module in place, keeping its index so
    /// spans (which carry a `FileId` == index) stay valid.
    ///
    /// The salsa payoff lives here: on an UPDATE we `set_source_text` the existing
    /// module's `SourceFile` input — the sole mutation — so salsa invalidates only
    /// that module's `parse` and its transitive dependents; an unrelated module's
    /// memoised `resolve`/`infer` is untouched. On a NEW module we mint a fresh
    /// input and register it (position == `ModuleId` == span `FileId`).
    pub fn set_document(&mut self, url: Url, text: String) {
        *self.field_index_valid.get_mut() = false;
        let parse = syntax::parse(&text, FileId(0));
        let name = module_name(&parse, url_key(&url).as_deref());
        let idx = match self.by_name.get(&name) {
            Some(&i) => {
                // In-place edit: mutate the salsa input (incremental), then the
                // eager Doc bookkeeping (text/url/parse for position + tokens).
                self.db.set_source_text(self.files[i], text.clone());
                self.docs[i] = Doc {
                    parse,
                    text,
                    url: url.clone(),
                };
                i
            }
            None => {
                let i = self.docs.len();
                // New module: a fresh SourceFile input, registered under `name`
                // so `ModuleId(i)` binds to it; `file_id == i` keeps span
                // `FileId(module.index())` indexing straight back into `docs`.
                let file = self.db.new_source(i as u32, text.clone());
                self.db.add_module(&name, file);
                self.files.push(file);
                self.docs.push(Doc {
                    parse,
                    text,
                    url: url.clone(),
                });
                self.by_name.insert(name, i);
                i
            }
        };
        if let Some(p) = url_key(&url) {
            self.by_path.insert(p, idx);
        }
    }

    /// Load the stdlib (kernel-module Sky source) so cross-module + kernel
    /// signatures resolve. Located via `SKY_STDLIB_DIR`, else an upward search
    /// for a `sky-stdlib` directory from `root` / the cwd.
    pub fn load_stdlib(&mut self, root: Option<&Path>) {
        if self.stdlib_loaded {
            return;
        }
        if let Some(dir) = stdlib_dir(root) {
            let before: std::collections::HashSet<String> = self.by_name.keys().cloned().collect();
            self.load_dir(&dir);
            self.stdlib_modules = self
                .by_name
                .keys()
                .filter(|n| !before.contains(*n))
                .cloned()
                .collect();
            self.assets_root = dir.parent().map(Path::to_path_buf);
            self.stdlib_loaded = true;
        }
    }

    /// Load every `.sky` under a project's `src/` + `tests/` so sibling-module
    /// imports resolve even before the editor opens them, PLUS the external Sky
    /// modules fetched under `.skydeps/` so a `import Foo exposing (bar)` from a
    /// dependency resolves exactly as the build path resolves it (via
    /// `classify_import` → `ImportSource::Dep`).
    ///
    /// **Order is load-bearing.** `.skydeps/` loads FIRST, then `src/`+`tests/`.
    /// `set_document` updates a same-named module IN PLACE (keeping its index), so
    /// loading the project's own `src/` module last lets it OVERRIDE a
    /// same-named dependency module — never the reverse.
    pub fn load_project(&mut self, root: &Path) {
        for (path, is_dep) in project_files(root) {
            self.load_project_file(&path, is_dep);
        }
    }

    /// Read one project or dependency file and register it, recording its disk
    /// stamp for [`Analysis::refresh_from_disk`]. A dependency's demo
    /// `module Main` is dropped (build.rs parity). A module the editor holds
    /// open keeps the editor's text. Returns whether a module's text changed.
    fn load_project_file(&mut self, path: &Path, is_dep: bool) -> bool {
        let Some(stamp) = disk_stamp(path) else {
            return false;
        };
        let Ok(text) = std::fs::read_to_string(path) else {
            return false;
        };
        let Ok(url) = Url::from_file_path(path) else {
            return false;
        };
        let parse = syntax::parse(&text, FileId(0));
        let name = module_name(&parse, path.to_str());
        self.seen_files
            .insert(path.to_path_buf(), (name.clone(), is_dep));
        if is_dep && (name == "Main" || name == "main") {
            return false;
        }
        if let Some(&i) = self.by_name.get(&name) {
            if self.open.contains(&i) {
                return false;
            }
            // Another file used to hold this module: it no longer does.
            self.disk.remove(&i);
            self.disk.insert(i, (path.to_path_buf(), stamp));
            if self.docs[i].text == text && self.docs[i].url == url {
                return false;
            }
            self.set_document(url, text);
            return true;
        }
        self.set_document(url, text);
        if let Some(&i) = self.by_name.get(&name) {
            self.disk.insert(i, (path.to_path_buf(), stamp));
        }
        true
    }

    /// Bring every module read from disk up to date with its file: re-read a
    /// file whose stamp changed, empty the module of a deleted file, load a
    /// new file under a loaded project or dependency root, and reload a
    /// project's Go-FFI surface when its `sky-ffi/` changed. Open documents
    /// keep the editor's text. Returns whether anything changed, so the server
    /// knows to publish diagnostics again (#206).
    ///
    /// The server calls this on a timer, on `didSave`, on `didClose` and on
    /// `workspace/didChangeWatchedFiles`, so an edit to a library outside the
    /// editor needs no restart.
    pub fn refresh_from_disk(&mut self) -> bool {
        let mut changed = false;
        let mut tracked: Vec<(usize, PathBuf, DiskStamp)> = self
            .disk
            .iter()
            .map(|(&i, (p, s))| (i, p.clone(), *s))
            .collect();
        tracked.sort_by_key(|t| t.0);
        for (i, path, old) in tracked {
            if self.open.contains(&i) {
                continue;
            }
            match disk_stamp(&path) {
                Some(now) if now == old => {}
                Some(_) => {
                    let before = self.docs[i].text.clone();
                    let name_before = self.seen_files.get(&path).cloned();
                    let is_dep = name_before.as_ref().is_some_and(|n| n.1);
                    self.load_project_file(&path, is_dep);
                    let name_after = self.seen_files.get(&path).cloned();
                    if name_before != name_after {
                        // The module was renamed in its header: the old name
                        // no longer has a file.
                        self.disk.remove(&i);
                        self.set_text_at(i, String::new());
                        changed = true;
                    } else if self.docs[i].text != before {
                        changed = true;
                    }
                }
                None => {
                    // Deleted: the module no longer exists on disk. Its index
                    // stays (spans carry it), with no declarations.
                    self.disk.remove(&i);
                    let name = self.seen_files.remove(&path);
                    if !self.docs[i].text.is_empty() {
                        self.set_text_at(i, String::new());
                        changed = true;
                    }
                    // A file this one overrode (a dependency module of the same
                    // name) holds the module again: forget it so the scan below
                    // loads it.
                    if let Some((name, _)) = name {
                        self.seen_files.retain(|_, n| n.0 != name);
                    }
                }
            }
        }
        let mut projects: Vec<PathBuf> = self.loaded_projects.iter().cloned().collect();
        projects.sort();
        for proj in projects {
            for (path, is_dep) in project_files(&proj) {
                if !self.seen_files.contains_key(&path) && self.load_project_file(&path, is_dep) {
                    changed = true;
                }
            }
            if self.dep_trees_advanced(&proj) {
                self.load_ffi_for(&proj);
                self.project_scan
                    .insert(proj.clone(), newest_dep_mtime(&proj));
                changed = true;
            }
        }
        changed
    }

    /// Replace module `i`'s text in place (keeping its url and index).
    fn set_text_at(&mut self, i: usize, text: String) {
        *self.field_index_valid.get_mut() = false;
        self.db.set_source_text(self.files[i], text.clone());
        self.docs[i].parse = syntax::parse(&text, FileId(0));
        self.docs[i].text = text;
    }

    /// The editor opened `url` with `text`: the editor's text is the truth for
    /// it until [`Analysis::close_document`].
    pub fn open_document(&mut self, url: Url, text: String) {
        self.set_document(url.clone(), text);
        if let Some(i) = self.index_of(&url) {
            self.open.insert(i);
        }
    }

    /// The editor closed `url`. The buffer may have held unsaved text, so the
    /// module reads its file again. Returns whether its text changed.
    pub fn close_document(&mut self, url: &Url) -> bool {
        let Some(i) = self.index_of(url) else {
            return false;
        };
        self.open.remove(&i);
        let Ok(url_path) = url.to_file_path() else {
            return false;
        };
        let same = |p: &Path| {
            p == url_path || std::fs::canonicalize(p).ok() == std::fs::canonicalize(&url_path).ok()
        };
        let Some((path, is_dep)) = self
            .seen_files
            .iter()
            .find(|(p, _)| same(p))
            .map(|(p, n)| (p.clone(), n.1))
        else {
            // Not a project or dependency file (a scratch buffer, a stdlib
            // file): nothing on disk to return to.
            return false;
        };
        let before = self.docs[i].text.clone();
        self.load_project_file(&path, is_dep);
        self.docs[i].text != before
    }

    /// The urls of the documents the editor holds open.
    pub fn open_urls(&self) -> Vec<Url> {
        let mut idx: Vec<usize> = self.open.iter().copied().collect();
        idx.sort();
        idx.into_iter().map(|i| self.docs[i].url.clone()).collect()
    }

    /// Ensure the stdlib and the project owning `file` are loaded, resolved from
    /// the file itself. Robust to how the client set the workspace root (some
    /// send the git root, some the folder, some only `workspaceFolders`) and to
    /// editing a project outside the compiler repo (embedded stdlib). Idempotent
    /// per project root.
    pub fn ensure_project_for(&mut self, file: &Path) {
        let proj = project::project_dir_for(file);
        self.load_stdlib(Some(&proj));
        if self.loaded_projects.insert(proj.clone()) {
            self.load_project(&proj);
            self.load_ffi_for(&proj);
            let snap = newest_dep_mtime(&proj);
            self.project_scan.insert(proj.clone(), snap);
        } else if self.dep_trees_advanced(&proj) {
            // Mid-session `sky add`/`install`/`update` rewrote a dep tree —
            // reload so the new external Sky modules + FFI surface resolve
            // without an editor restart (the #1 staleness gap).
            self.reload_project(&proj);
        }
        // The checker must read THIS project's Go-FFI surface.
        self.activate_ffi(&proj);
    }

    /// Whether `proj`'s `.skydeps/`+`sky-ffi/` newest mtime has advanced since the
    /// snapshot taken at its last (re)load. An absent snapshot (root not tracked)
    /// is treated as "not advanced" — `ensure_project_for` only reaches here after
    /// the root is already in `loaded_projects`, which always records a snapshot.
    fn dep_trees_advanced(&self, proj: &Path) -> bool {
        let now = newest_dep_mtime(proj);
        match self.project_scan.get(proj) {
            Some(prev) => now > *prev,
            None => false,
        }
    }

    /// Re-run a project's load after its dependency trees changed on disk: drop
    /// the loaded-marker so `load_project` re-walks `.skydeps/`+`src/`+`tests/`
    /// (`set_document` updates each module in place, preserving indices), reload
    /// the FFI surface merging into `self.ffi`, and re-snapshot the mtime. The
    /// stdlib stays loaded (it never changes mid-session).
    pub fn reload_project(&mut self, proj: &Path) {
        self.load_project(proj);
        self.load_ffi_for(proj);
        let snap = newest_dep_mtime(proj);
        self.project_scan.insert(proj.to_path_buf(), snap);
        self.loaded_projects.insert(proj.to_path_buf());
    }

    /// Load `proj`'s pinned Go-FFI surface via the BUILD path's loader, replacing
    /// any earlier load of the same project (post-`sky add` refresh), and make
    /// it the surface the type checker reads. Reusing `project::load_ffi_surface`
    /// (not a fork) keeps the LSP's rendered FFI signatures — and its FFI type
    /// errors — identical to what `sky build` sees.
    fn load_ffi_for(&mut self, proj: &Path) {
        let reg = project::load_ffi_surface(proj);
        self.ffi.insert(proj.to_path_buf(), reg);
        self.active_ffi = None;
        self.activate_ffi(proj);
    }

    /// Install the Go-FFI surface of the project owning `file` on the salsa db,
    /// when it is not already the active one. Cheap on the common path (same
    /// project): one directory walk to find `sky.toml` and a path compare. The
    /// server calls this before every analysis of an edited document.
    pub fn activate_ffi_for(&mut self, file: &Path) {
        let proj = project::project_dir_for(file);
        self.activate_ffi(&proj);
    }

    fn activate_ffi(&mut self, proj: &Path) {
        if self.active_ffi.as_deref() == Some(proj) {
            return;
        }
        let mut surface = self
            .ffi
            .get(proj)
            .map(project::ffi_type_surface)
            .unwrap_or_default();
        surface.set_trust(self.ffi_trust_for(proj));
        self.db.set_ffi_surface(std::sync::Arc::new(surface));
        self.active_ffi = Some(proj.to_path_buf());
    }

    /// The `Sky.Ffi` grants for `proj` (`hir::FfiTrust`, the checker's
    /// `[E1011]` scan): the stdlib modules, the documents whose text is the
    /// compiler's own bundled-app source, and the `Spa_*` kernels for a
    /// Sky.Spa-generated project — the same grants `sky check` computes.
    fn ffi_trust_for(&self, proj: &Path) -> hir::FfiTrust {
        let mut trust = hir::FfiTrust {
            modules: self.stdlib_modules.clone(),
            ..hir::FfiTrust::default()
        };
        if let Some(root) = &self.assets_root {
            let bundled = project::bundled_source_texts(root);
            if !bundled.is_empty() {
                for (name, &i) in &self.by_name {
                    if bundled.contains(&self.docs[i].text) {
                        trust.modules.insert(name.clone());
                    }
                }
            }
        }
        if project::is_spa_generated_project(proj) {
            trust
                .kernel_prefixes
                .insert(project::SPA_GENERATED_KERNEL_PREFIX.to_string());
        }
        // A fetched registry package gets no grant (`hir::FfiTrust::packages`),
        // as in `sky check`.
        for (name, &i) in &self.by_name {
            let in_skydeps = self.docs[i]
                .url
                .to_file_path()
                .is_ok_and(|p| p.components().any(|c| c.as_os_str() == ".skydeps"));
            if in_skydeps {
                trust.packages.insert(name.clone());
            }
        }
        trust
    }

    /// The Go-FFI registry of the project that owns module `m`'s document (the
    /// hover / completion source), falling back to the active project's.
    fn ffi_for_module(&self, m: ModuleId) -> Option<&ffi::FfiRegistry> {
        let from_doc = self
            .docs
            .get(m.index() as usize)
            .and_then(|d| d.url.to_file_path().ok())
            .map(|p| project::project_dir_for(&p))
            .and_then(|proj| self.ffi.get(&proj));
        from_doc.or_else(|| self.active_ffi.as_ref().and_then(|p| self.ffi.get(p)))
    }

    fn load_dir(&mut self, dir: &Path) {
        let mut files = Vec::new();
        collect_sky(dir, &mut files);
        for path in files {
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            if let Ok(url) = Url::from_file_path(&path) {
                self.set_document(url, text);
            }
        }
    }

    // ---- request routing ----------------------------------------------

    fn index_of(&self, url: &Url) -> Option<usize> {
        let key = url_key(url)?;
        self.by_path.get(&key).copied()
    }

    fn text_at(&self, file: u32) -> Option<&str> {
        self.docs.get(file as usize).map(|d| d.text.as_str())
    }

    fn slice(&self, span: Span) -> &str {
        match self.text_at(span.file.index()) {
            Some(t) => t
                .get(span.range.0 as usize..span.range.1 as usize)
                .unwrap_or(""),
            None => "",
        }
    }

    // ---- hover ---------------------------------------------------------

    pub fn hover(&self, url: &Url, pos: Position) -> Option<Hover> {
        let idx = self.index_of(url)?;
        let text = &self.docs[idx].text;
        let off = offset_of(text, pos)?;
        let db = self.db();
        let module = ModuleId(idx as u32);
        let resolved = db.resolve(module);
        let typer = Typer::new(db);
        // The module name of an import: its stability tier (#292).
        if let Some(md) = import_tier_markdown(db, &self.docs[idx].parse, off) {
            return Some(Hover {
                contents: HoverContents::Markup(MarkupContent {
                    kind: MarkupKind::Markdown,
                    value: md,
                }),
                range: None,
            });
        }
        let md = if let Some(b) = bind_at(&resolved, off) {
            self.hover_bind(&typer, db, module, b)
        } else {
            None
        };
        let md = match md {
            Some(md) => Some(md),
            None => match self.cand_at(db, &resolved, module, off) {
                Some(Cand::Ref(o)) => self.hover_ref(&typer, db, o),
                Some(Cand::Field(o)) => self.hover_field(&typer, db, &resolved, module, o),
                Some(Cand::FieldDecl(f)) => Some(self.render_field_decl(f, None)),
                Some(Cand::Type(o)) => Some(self.type_def_markdown(db, o.con, o.name.as_str())),
                Some(Cand::Def { def, .. }) => self.hover_def(&typer, db, def),
                // A type VARIABLE in an annotation (`Maybe a`) is not an occurrence
                // the resolver indexes; answer from the tree.
                None => match type_name_at(&self.docs[idx].parse, off) {
                    Some(TypeName::Var(v)) => Some(format!("```sky\n{v}\n```\n\nType variable")),
                    // A type name the resolver leaves nominal (a kernel-implicit
                    // `Cmd`/`Sub`/`Decoder`, a kernel-qualified type): answer by name.
                    Some(TypeName::Con(n)) => Some(self.type_name_markdown(db, &n)),
                    Some(TypeName::BoolLit(b)) => Some(with_doc(
                        format!("```sky\n{b} : Bool\n```"),
                        docs::builtin_type("Bool").map(|(_, d)| d.to_string()),
                    )),
                    None => None,
                },
            },
        }?;
        Some(Hover {
            contents: HoverContents::Markup(MarkupContent {
                kind: MarkupKind::Markdown,
                value: md,
            }),
            range: None,
        })
    }

    fn hover_ref(&self, typer: &Typer, db: &dyn SkyDb, o: &RefOcc) -> Option<String> {
        let name = self.slice(o.span).trim().to_string();
        let ty = self
            .ref_type_string(typer, db, o)
            .unwrap_or_else(|| "?".to_string());
        let doc = match &o.res {
            Res::Ctor(cr)
                if db
                    .def_loc(cr.def)
                    .is_some_and(|l| l.module.index() == u32::MAX) =>
            {
                db.def_loc(cr.def)
                    .and_then(|l| docs::builtin_ctor_parent(l.name.as_str()))
                    .and_then(docs::builtin_type)
                    .map(|(_, d)| d.to_string())
            }
            Res::Def(d) | Res::Ctor(hir::CtorRef { def: d, .. }) => self.def_doc(db, *d),
            Res::Kernel { module, func } => self.kernel_doc(db, module.as_str(), func.as_str()),
            // A reference occurrence is a written name: never a bind line's
            // placeholder (those are `bind_occs`, hovered by `hover_bind`).
            Res::BindAndThen => None,
            Res::Local(_) | Res::Foreign { .. } | Res::Error => None,
        };
        Some(with_doc(format!("```sky\n{name} : {ty}\n```"), doc))
    }

    /// The doc comment of a top-level declaration: above its type annotation when
    /// it has one (that is where a value's doc sits), else above the declaration.
    fn def_doc(&self, db: &dyn SkyDb, d: DefId) -> Option<String> {
        let loc = db.def_loc(d)?;
        if loc.module.index() == u32::MAX {
            return None;
        }
        let (start, _) = self.decl_range(db, loc.module, loc.name.as_str(), loc.kind)?;
        let text = &self.docs.get(loc.module.index() as usize)?.text;
        docs::doc_comment_before(text, start)
    }

    /// The doc comment of a kernel function (`List.map`): its Sky-source stub in
    /// the stdlib module the kernel pseudo-module is imported as.
    fn kernel_doc(&self, db: &dyn SkyDb, kmod: &str, func: &str) -> Option<String> {
        self.def_doc(db, kernel_source_def(db, kmod, func)?)
    }

    /// Byte range (first to last significant token) of the top-level declaration
    /// of `name` in module `m`. For a value, the range starts at its annotation
    /// when present. For a constructor, it is the enclosing union.
    fn decl_range(
        &self,
        db: &dyn SkyDb,
        m: ModuleId,
        name: &str,
        kind: DefKind,
    ) -> Option<(usize, usize)> {
        let tree = db.module_parse(m).tree();
        let tok_is = |t: Option<syntax::SyntaxToken>| t.is_some_and(|t| t.text() == name);
        let mut anno: Option<(usize, usize)> = None;
        for decl in tree.decls() {
            let hit = match (&decl, kind) {
                (ast::Decl::TypeAnno(a), DefKind::Value) => {
                    if tok_is(a.name()) && anno.is_none() {
                        anno = Some(sig_range(decl.syntax()));
                    }
                    false
                }
                (ast::Decl::Value(v), DefKind::Value) => tok_is(v.name()),
                (ast::Decl::Union(u), DefKind::TypeCon) => tok_is(u.name()),
                (ast::Decl::Alias(a), DefKind::TypeAlias) => tok_is(a.name()),
                (ast::Decl::Union(u), DefKind::Ctor) => {
                    u.variants().iter().any(|v| tok_is(v.name()))
                }
                _ => false,
            };
            if hit {
                let r = sig_range(decl.syntax());
                return Some(match anno {
                    Some(a) if kind == DefKind::Value => (a.0, r.1),
                    _ => r,
                });
            }
        }
        anno
    }

    /// Hover markdown for a type known only by NAME (no Sky declaration): a
    /// builtin (`Maybe`, `Int`, …) renders its definition; a kernel-implicit
    /// runtime type (`Cmd`, `Sub`, `Decoder`) renders `type Name` plus the doc of
    /// the stdlib module that owns it (`Std.Cmd`), when there is one.
    fn type_name_markdown(&self, db: &dyn SkyDb, name: &str) -> String {
        if let Some(m) = db.module_by_name(&format!("Sky.Core.{name}")) {
            for k in [DefKind::TypeCon, DefKind::TypeAlias] {
                if let Some((s, e)) = self.decl_range(db, m, name, k) {
                    let text = &self.docs[m.index() as usize].text;
                    let src = docs::decl_source(&text[s..e]);
                    return with_doc(
                        format!("```sky\n{src}\n```"),
                        docs::doc_comment_before(text, s),
                    );
                }
            }
        }
        if let Some((def, doc)) = docs::builtin_type(name) {
            return with_doc(format!("```sky\n{def}\n```"), Some(doc.to_string()));
        }
        let module_doc = [format!("Std.{name}"), format!("Sky.Core.{name}")]
            .iter()
            .find_map(|mn| {
                let m = db.module_by_name(mn)?;
                let text = &self.docs.get(m.index() as usize)?.text;
                let start = module_kw_offset(text)?;
                docs::doc_comment_before(text, start)
            });
        with_doc(format!("```sky\ntype {name}\n```"), module_doc)
    }

    /// Hover markdown for a type name: the type's definition (its source for a
    /// user/stdlib type, the builtin definition for `Maybe`/`Result`/…) plus its
    /// doc comment.
    fn type_def_markdown(&self, db: &dyn SkyDb, con: DefId, name: &str) -> String {
        let loc = db.def_loc(con);
        let (m, kind, name) = match &loc {
            Some(l) if l.module.index() != u32::MAX => (Some(l.module), l.kind, l.name.as_str()),
            // A builtin type: prefer its stdlib source (`Error` lives in
            // `Sky.Core.Error`), else the builtin table.
            _ => {
                let nm = loc.as_ref().map(|l| l.name.as_str()).unwrap_or(name);
                let m = db.module_by_name(&format!("Sky.Core.{nm}"));
                let found = m.and_then(|m| {
                    [DefKind::TypeCon, DefKind::TypeAlias]
                        .into_iter()
                        .find(|k| self.decl_range(db, m, nm, *k).is_some())
                        .map(|k| (m, k))
                });
                match found {
                    Some((m, k)) => (Some(m), k, nm),
                    None => return self.type_name_markdown(db, nm),
                }
            }
        };
        let Some(m) = m else {
            return format!("```sky\ntype {name}\n```");
        };
        let Some(text) = self.docs.get(m.index() as usize).map(|d| d.text.as_str()) else {
            return format!("```sky\ntype {name}\n```");
        };
        match self.decl_range(db, m, name, kind) {
            Some((s, e)) => {
                let decl_src = docs::decl_source(&text[s..e]);
                with_doc(
                    format!("```sky\n{decl_src}\n```"),
                    docs::doc_comment_before(text, s),
                )
            }
            None => format!("```sky\ntype {name}\n```"),
        }
    }

    /// The rendered type of a reference occurrence — the shared core of hover and
    /// signature help. `Res::Def` prefers the declared signature, then the
    /// pass-3 inferred scheme, then the body-inferred result; `Res::Kernel` /
    /// `Res::Ctor` read their scheme; `Res::Local` reads the owning body's
    /// per-local table (doc 10 §"resolve at call head → infer signature").
    fn ref_type_string(&self, typer: &Typer, db: &dyn SkyDb, o: &RefOcc) -> Option<String> {
        match &o.res {
            Res::Def(d) => self.def_sig_string(typer, db, *d),
            // A kernel with no pinned scheme (a builtin like `identity`) answers
            // from its Sky-source stub in the stdlib.
            Res::Kernel { module, func } => typer
                .kernel_sig(module.as_str(), func.as_str())
                .or_else(|| typer.check_kernel_sig(module.as_str(), func.as_str()))
                .map(|s| s.ty.render_pretty())
                .or_else(|| {
                    let d = kernel_source_def(db, module.as_str(), func.as_str())?;
                    self.def_sig_string(typer, db, d)
                }),
            Res::Ctor(cr) => typer
                .ctor_sig_by_def(cr.def)
                .or_else(|| {
                    // A builtin ctor (`Just`, `Ok`, `True`) has no per-def scheme.
                    let loc = db.def_loc(cr.def)?;
                    (loc.module.index() == u32::MAX)
                        .then(|| typer.builtin_ctor_sig(loc.name.as_str()))
                        .flatten()
                })
                .map(|s| s.ty.render_pretty()),
            Res::Local(l) => {
                let body = typer.elaborated_body(o.owner)?;
                let body: &hir::Body = &body;
                typer
                    .body_types_annotated(o.owner, body)
                    .local(*l)
                    .map(|t| t.render_pretty())
            }
            // A Go-FFI symbol (`Uuid.newString`): render the pinned HM signature
            // the build path uses, read VERBATIM from the loaded FFI surface (no
            // `@package` stripping). The `is_empty` guard drops inspector entries
            // that omit `skyType` (`requestCancel`, …) so hover falls back to `?`
            // rather than an empty type — never a spurious blank.
            Res::Foreign { package, name } => self
                .ffi_for_module(ModuleId(o.span.file.index()))?
                .resolve(package.as_str())
                .and_then(|p| p.functions.get(name.as_str()))
                .map(|f| f.sky_type.clone())
                .filter(|s| !s.is_empty()),
            Res::BindAndThen | Res::Error => None,
        }
    }

    /// The rendered type of a top-level value `def`: its declared signature, then
    /// the pass-3 inferred scheme, then the body-inferred FULL signature (the arrow
    /// spine — `bt.signature()`), falling back to the body-root `result` only if the
    /// signature is somehow absent. Using `signature` (not `result`) is what makes
    /// an unannotated function hover as `Int -> Int -> Int` rather than the
    /// body-result-only `Int` (bug (b)). Shared by `ref_type_string` (use sites) +
    /// `hover_def` (declaration sites).
    fn def_sig_string(&self, typer: &Typer, db: &dyn SkyDb, d: DefId) -> Option<String> {
        // Prefer the def's DECLARED annotation, rendered from its source text, so
        // hover shows the alias the user wrote (`describe : User -> String`) rather
        // than the alias-EXPANDED record `value_sig` carries (the `ty` layer expands
        // aliases eagerly for unification). This also keeps a record's fields in the
        // written order, matching the oracle. Unannotated defs fall through to the
        // inferred type below (unchanged).
        if let Some(anno) = declared_anno_text(db, d) {
            // Since v0.27.0 each `any` in a user annotation is a hole the
            // checker fills from the body, so the written text is not the type
            // a caller sees: show the filled scheme (`toLabel : Int -> String`,
            // not `Int -> any`).
            let has_any = anno
                .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                .any(|w| w == "any");
            if has_any {
                if let Some(filled) = typer.any_filled_sig(d) {
                    return Some(filled.ty.render_pretty());
                }
            }
            return Some(anno);
        }
        typer
            .value_sig(d)
            .or_else(|| typer.inferred_sig(d))
            .map(|s| s.ty.render_pretty())
            .or_else(|| {
                // Body-inferred fallback for an UNANNOTATED def. Resolve it from
                // its OWN module (via `def_loc`), not the hovered document — so an
                // unannotated value/function imported from ANOTHER user module
                // hovers its inferred type instead of `?`. For a same-module def
                // the owner IS the current module, so this is byte-identical to
                // the old current-module-only path.
                let body = typer.elaborated_body(d)?;
                let body: &hir::Body = &body;
                // A bound the checker enforces (`comparable`, `number`, …) is
                // part of the signature: show it (`List comparable -> …`).
                if let Some(s) = typer.bounded_scheme(d, body) {
                    return Some(s.ty.render_pretty());
                }
                let bt = typer.body_types_annotated(d, body);
                bt.signature()
                    .or_else(|| bt.result())
                    .map(|t| t.render_pretty())
            })
    }

    /// Hover for a record-field name at any site (`r.f`, `{ f = … }`,
    /// `{ r | f = … }`, `{ f }` pattern, `.f`). The field's DECLARED type (the
    /// alias the user wrote, e.g. `user : User`) when the record resolves to a
    /// known record alias, else its inferred type; plus the alias it belongs to.
    fn hover_field(
        &self,
        typer: &Typer,
        db: &dyn SkyDb,
        resolved: &ResolveResult,
        module: ModuleId,
        o: &FieldOcc,
    ) -> Option<String> {
        let info = field_info(typer, o);
        match self.find_field_decl(db, resolved, module, o.field.as_str(), &info) {
            Some(FieldMatch {
                decl,
                certain: true,
            }) => Some(self.render_field_decl(&decl, info.field.as_ref())),
            _ => {
                let ty = info
                    .field
                    .map(|t| t.render_pretty())
                    .unwrap_or_else(|| "?".to_string());
                Some(format!("```sky\n{} : {ty}\n```", o.field.as_str()))
            }
        }
    }

    /// `name : T` for a record-alias field declaration, with the alias it belongs
    /// to. `T` is the declared text unless the alias is generic (then the
    /// use-site `inferred` type, when known, is the accurate one).
    fn render_field_decl(&self, decl: &FieldDecl, inferred: Option<&Ty>) -> String {
        let declared = decl.ty_span.map(|s| {
            self.slice(s)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        });
        let ty = match (declared, inferred) {
            (Some(_), Some(t)) if decl.generic => t.render_pretty(),
            (Some(d), _) => d,
            (None, Some(t)) => t.render_pretty(),
            (None, None) => "?".to_string(),
        };
        format!(
            "```sky\n{} : {ty}\n```\n\nField of `{}`",
            decl.field.as_str(),
            decl.alias.as_str()
        )
    }

    /// The record-alias field declaration a field occurrence refers to. Prefers
    /// this module, then the modules it imports, then every loaded module (a
    /// record alias from a module the file never imports still reaches it through
    /// a value's type). `certain` is true when the record's field set EQUALS the
    /// alias's (a closed record), or when exactly one alias in the nearest tier
    /// carries a compatible field set.
    fn find_field_decl(
        &self,
        db: &dyn SkyDb,
        resolved: &ResolveResult,
        module: ModuleId,
        field: &str,
        info: &FieldInfo,
    ) -> Option<FieldMatch> {
        let imported: HashSet<ModuleId> = resolved
            .qualifiers
            .values()
            .filter_map(|src| match src {
                ImportSource::Dep(m) => Some(*m),
                _ => None,
            })
            .collect();
        let rank = |m: ModuleId| -> u8 {
            if m == module {
                0
            } else if imported.contains(&m) {
                1
            } else {
                2
            }
        };
        let mut cands: Vec<(u8, FieldDecl)> = self
            .field_decl_index(db)
            .get(field)
            .map(|v| v.iter().map(|(m, f)| (rank(*m), f.clone())).collect())
            .unwrap_or_default();
        cands.sort_by_key(|(r, f)| (*r, f.span.file.index(), f.span.range.0));
        let first_local = cands.iter().find(|(r, _)| *r == 0).map(|(_, f)| f.clone());
        let compatible: Vec<(u8, FieldDecl)> = cands
            .into_iter()
            .filter(|(_, f)| {
                info.names
                    .iter()
                    .all(|n| f.siblings.iter().any(|s| s.as_str() == n))
            })
            .collect();
        if info.closed {
            if let Some((_, f)) = compatible
                .iter()
                .find(|(_, f)| f.siblings.len() == info.names.len())
            {
                return Some(FieldMatch {
                    decl: f.clone(),
                    certain: true,
                });
            }
        }
        let nearest = compatible.first().map(|(r, _)| *r);
        let tier: Vec<FieldDecl> = compatible
            .into_iter()
            .filter(|(r, _)| Some(*r) == nearest)
            .map(|(_, f)| f)
            .collect();
        let certain = tier.len() == 1 && !info.names.is_empty();
        tier.into_iter()
            .next()
            .or(first_local)
            .map(|decl| FieldMatch { decl, certain })
    }

    /// Every record-alias field declaration in the workspace, keyed by field
    /// name. Built once per workspace state (any `set_document` drops it), so a
    /// field hover does not re-walk every module's resolution.
    fn field_decl_index(
        &self,
        db: &dyn SkyDb,
    ) -> std::sync::MutexGuard<'_, HashMap<String, Vec<(ModuleId, FieldDecl)>>> {
        let mut guard = self.field_index.lock().unwrap_or_else(|e| e.into_inner());
        if !self
            .field_index_valid
            .load(std::sync::atomic::Ordering::Acquire)
        {
            guard.clear();
            for mi in 0..self.docs.len() {
                let m = ModuleId(mi as u32);
                for f in &db.resolve(m).field_decls {
                    guard
                        .entry(f.field.as_str().to_string())
                        .or_default()
                        .push((m, f.clone()));
                }
            }
            self.field_index_valid
                .store(true, std::sync::atomic::Ordering::Release);
        }
        guard
    }

    /// Hover for a cursor ON a declaration name (bug (a)). A value renders the
    /// same `name : ty` a use site would (via `def_sig_string`); a constructor
    /// renders its scheme; a type-con / alias renders `type Name`. Mirrors the
    /// hover a use of the symbol produces.
    fn hover_def(&self, typer: &Typer, db: &dyn SkyDb, def: DefId) -> Option<String> {
        let loc = db.def_loc(def)?;
        let name = loc.name.as_str().to_string();
        let md = match loc.kind {
            DefKind::Value => {
                let ty = self
                    .def_sig_string(typer, db, def)
                    .unwrap_or_else(|| "?".to_string());
                with_doc(format!("```sky\n{name} : {ty}\n```"), self.def_doc(db, def))
            }
            DefKind::Ctor => {
                let ty = typer
                    .ctor_sig_by_def(def)
                    .map(|s| s.ty.render_pretty())
                    .unwrap_or_else(|| "?".to_string());
                with_doc(format!("```sky\n{name} : {ty}\n```"), self.def_doc(db, def))
            }
            DefKind::TypeCon | DefKind::TypeAlias => self.type_def_markdown(db, def, &name),
        };
        Some(md)
    }

    /// Hover on the `<-` of a bind line `p <- e`: the `andThen` the type
    /// checker chose for it, with its type, and the type `p` binds
    /// (docs/design/let-bind-lines.md §7). Read from the check path's choice
    /// (`TyDb::bind_elaboration_of`) and the elaborated body, never chosen here.
    fn hover_bind(
        &self,
        typer: &Typer,
        db: &dyn TyDb,
        module: ModuleId,
        b: &hir::BindOcc,
    ) -> Option<String> {
        let Some(d) = chosen_and_then(db, module, b) else {
            return Some(
                "A bind line: the rest of the block is chained with the `andThen` of the \
                 type of the expression after `<-`. No `andThen` is chosen yet (see the \
                 error on this line)."
                    .to_string(),
            );
        };
        let loc = db.def_loc(d)?;
        let qualified = format!("{}.{}", db.module_name(loc.module), loc.name.as_str());
        let sig = self
            .def_sig_string(typer, db, d)
            .unwrap_or_else(|| "?".to_string());
        let body = typer.elaborated_body(b.owner)?;
        let bound = match &body.exprs[b.call] {
            hir::Expr::Call(_, args) if args.len() == 2 => typer
                .body_types_annotated(b.owner, &body)
                .expr(args[1])
                .map(|t| match &t {
                    Ty::App(_, xs) if !xs.is_empty() => xs[xs.len() - 1].clone(),
                    _ => t,
                }),
            _ => None,
        };
        let mut md = format!("```sky\n{qualified} : {sig}\n```\n\nA bind line: the rest of the block is the function `{qualified}` chains after the expression on the right of `<-`.");
        if let Some(t) = bound {
            md.push_str(&format!(
                " The pattern on the left binds `{}`.",
                t.render_pretty()
            ));
        }
        Some(md)
    }

    // ---- goto-definition ----------------------------------------------

    pub fn goto(&self, url: &Url, pos: Position) -> Option<Location> {
        let idx = self.index_of(url)?;
        let text = &self.docs[idx].text;
        let off = offset_of(text, pos)?;
        let db = self.db();
        let module = ModuleId(idx as u32);
        let resolved = db.resolve(module);
        // The `<-` of a bind line goes to the `andThen` the checker chose.
        if let Some(b) = bind_at(&resolved, off) {
            let d = chosen_and_then(db, module, b)?;
            return self.location(def_span(db, &resolved, module, d)?);
        }
        let cand = self.cand_at(db, &resolved, module, off)?;
        let span = match cand {
            // On a declaration name → jump to the definition site (from an
            // annotation `foo : T` this jumps to the `foo =` value site; on the
            // value/type/ctor name itself it is the decl's own span). (bug (a))
            Cand::Def { def, .. } => def_span(db, &resolved, module, def),
            Cand::Ref(o) => match &o.res {
                Res::Def(d) => def_span(db, &resolved, module, *d),
                Res::Ctor(cr) => def_span(db, &resolved, module, cr.def),
                Res::Local(l) => resolved
                    .binders
                    .iter()
                    .find(|b| b.owner == o.owner && b.local == *l)
                    .map(|b| b.span),
                // A kernel function jumps to its Sky-source stub in the stdlib.
                Res::Kernel { module: kmod, func } => {
                    let d = kernel_source_def(db, kmod.as_str(), func.as_str())?;
                    def_span(db, &resolved, module, d)
                }
                // A Go binding has no Sky source: jump to its line in the
                // generated catalogue (`sky-ffi/<slug>.skyi`), else to its
                // pinned entry in `<slug>.kernel.json`.
                Res::Foreign { package, name } => {
                    let pkg = self.ffi_for_module(module)?.resolve(package.as_str())?;
                    return ffi_binding_location(pkg, name.as_str());
                }
                Res::BindAndThen | Res::Error => None,
            },
            Cand::Type(o) => def_span(db, &resolved, module, o.con)
                .or_else(|| builtin_type_source(db, o.name.as_str())),
            Cand::Field(o) => {
                let typer = Typer::new(db);
                let info = field_info(&typer, o);
                self.find_field_decl(db, &resolved, module, o.field.as_str(), &info)
                    .map(|m| m.decl.span)
            }
            Cand::FieldDecl(f) => Some(f.span),
        }?;
        self.location(span)
    }

    fn location(&self, span: Span) -> Option<Location> {
        let doc = self.docs.get(span.file.index() as usize)?;
        Some(Location {
            uri: doc.url.clone(),
            range: span_to_range(&doc.text, span),
        })
    }

    // ---- completion ----------------------------------------------------

    pub fn completion(&self, url: &Url, pos: Position) -> Vec<CompletionItem> {
        let Some(idx) = self.index_of(url) else {
            return Vec::new();
        };
        let text = &self.docs[idx].text;
        let Some(off) = offset_of(text, pos) else {
            return Vec::new();
        };
        let before = &text[..off as usize];
        let db = self.db();
        let module = ModuleId(idx as u32);
        let resolved = db.resolve(module);

        if let Some((recv, _partial)) = split_qualified(before) {
            // Qualified module member: `M.` → enumerate M's exports.
            if let Some(ImportSource::Dep(dep)) = resolved.qualifiers.get(&recv) {
                return module_completion(db, *dep, &recv);
            }
            // Go-FFI alias member: `Uuid.` → enumerate the package's pinned
            // symbols from the loaded FFI surface (each with its `skyType` as
            // detail when non-empty). Turns a previously-empty list into the full
            // member set.
            if let Some(ImportSource::Foreign(pkg)) = resolved.qualifiers.get(&recv) {
                if let Some(p) = self.ffi_for_module(module).and_then(|r| r.resolve(pkg)) {
                    return p
                        .functions
                        .iter()
                        .map(|(name, info)| ffi_member_item(&recv, name, &info.sky_type))
                        .collect();
                }
            }
            // Record field: `record.` → the receiver type's fields.
            if let Some(items) = self.field_completion(db, &resolved, &recv, off as usize) {
                return items;
            }
            return Vec::new();
        }

        self.scope_completion(&resolved)
    }

    fn field_completion(
        &self,
        db: &dyn TyDb,
        resolved: &ResolveResult,
        recv: &str,
        off: usize,
    ) -> Option<Vec<CompletionItem>> {
        // The nearest same-named reference occurrence ending before the cursor
        // is the receiver we are completing on.
        let cand = resolved
            .ref_occs
            .iter()
            .filter(|o| self.slice(o.span) == recv && (o.span.range.1 as usize) <= off)
            .max_by_key(|o| o.span.range.1)?;
        let typer = Typer::new(db);
        let ty = match &cand.res {
            Res::Local(l) => {
                let body = typer.elaborated_body(cand.owner)?;
                let body: &hir::Body = &body;
                typer.body_types_annotated(cand.owner, body).local(*l)
            }
            Res::Def(d) => typer.value_sig(*d).map(|s| s.ty.clone()),
            // A written name: never a bind line placeholder (`bind_occs`).
            Res::BindAndThen => None,
            Res::Kernel { .. } | Res::Ctor(_) | Res::Foreign { .. } | Res::Error => None,
        }?;
        if let Ty::Record(fields, _) = &ty {
            return Some(
                fields
                    .iter()
                    .map(|(n, _)| plain_item(n.as_str(), CompletionItemKind::FIELD))
                    .collect(),
            );
        }
        None
    }

    fn scope_completion(&self, resolved: &ResolveResult) -> Vec<CompletionItem> {
        let mut seen: HashSet<String> = HashSet::new();
        let mut items = Vec::new();
        for b in &resolved.binders {
            let n = self.slice(b.span).to_string();
            if !n.is_empty() && seen.insert(n.clone()) {
                items.push(plain_item(&n, CompletionItemKind::VARIABLE));
            }
        }
        for td in &resolved.top_defs {
            let n = td.name.as_str().to_string();
            if !n.is_empty() && seen.insert(n.clone()) {
                items.push(plain_item(&n, CompletionItemKind::FUNCTION));
            }
        }
        // `qualifiers` is a `HashMap`, so its key-iteration order is randomized
        // per process — sort before pushing so the completion list is
        // deterministic (L4) run-to-run and testable.
        let mut quals: Vec<&String> = resolved.qualifiers.keys().collect();
        quals.sort();
        for q in quals {
            if seen.insert(q.clone()) {
                items.push(plain_item(q, CompletionItemKind::MODULE));
            }
        }
        // Unqualified names brought into scope by `import M exposing (…)` /
        // `exposing (..)` and the Prelude/builtin seed — the resolver already
        // records them (name + lexical class), so completion can offer a bare
        // `println` / `Just` / `identity` without a `M.` prefix. Deduped against
        // the locals / top-defs / qualifiers already offered above.
        for (name, kind) in &resolved.scope_names {
            if name.is_empty() || !seen.insert(name.clone()) {
                continue;
            }
            let ck = match kind {
                ScopeNameKind::Value => CompletionItemKind::FUNCTION,
                ScopeNameKind::Ctor => CompletionItemKind::ENUM_MEMBER,
                ScopeNameKind::Type => CompletionItemKind::CLASS,
            };
            items.push(plain_item(name, ck));
        }
        items
    }

    // ---- diagnostics ---------------------------------------------------

    pub fn diagnostics(&self, url: &Url) -> Vec<Diagnostic> {
        let Some(idx) = self.index_of(url) else {
            return Vec::new();
        };
        let text = &self.docs[idx].text;
        let db = self.db();
        let module = ModuleId(idx as u32);
        let mut out: Vec<diagnostics::Diagnostic> = Vec::new();
        out.extend(db.module_parse(module).errors().iter().cloned());
        let resolved = db.resolve(module);
        out.extend(resolved.diagnostics.iter().cloned());
        let checked = ty::check_modules(db, &[module]);
        out.extend(checked.diagnostics);
        out.extend(self.unfetched_dep_hints(db, module, url));
        // `ty::check_modules` re-publishes every ERROR-severity resolve
        // diagnostic (`check.rs`'s `name_errors` loop) on top of the copy this
        // function already took from `db.resolve(module)`. Without this dedupe
        // the editor draws EVERY naming error twice — two identical squiggles,
        // two quickfix rows — for `[E1001]` undefined names and every `[E1012]`
        // ambiguity (value, constructor AND type). The CLI shows one, so the
        // editor disagreeing with `sky check` is the bug. Compare the whole
        // diagnostic (severity + code + message + labels + suggestion), so two
        // genuinely distinct errors that merely share a code both survive.
        let mut seen: Vec<diagnostics::Diagnostic> = Vec::with_capacity(out.len());
        for d in out {
            if !seen.contains(&d) {
                seen.push(d);
            }
        }
        cause_errors_only(&mut seen);
        seen.into_iter()
            .map(|d| to_lsp_diag(&self.docs, text, &d))
            .collect()
    }

    /// Hint diagnostics for a `import Foo …` whose module resolves `Foreign` (not
    /// loaded as a `Dep`) AND names a declared-but-unfetched Sky dependency: a
    /// `sky.toml [dependencies]` entry whose `.skydeps/<slug>` tree is missing.
    /// The actionable fix is `sky install`, so this is an INFO hint (not the bare
    /// `[E1001]` an unknown qualifier would raise) pointing at the import.
    ///
    /// Pure Go-FFI foreign imports are left untouched (lenient): they are declared
    /// under `[go.dependencies]` with a `sky-ffi/` surface — never matched here —
    /// and one already resolved in `self.ffi` is skipped explicitly.
    fn unfetched_dep_hints(
        &self,
        db: &dyn SkyDb,
        module: ModuleId,
        url: &Url,
    ) -> Vec<diagnostics::Diagnostic> {
        let mut out = Vec::new();
        let Some(proj) = url
            .to_file_path()
            .ok()
            .map(|p| project::project_dir_for(&p))
        else {
            return out;
        };
        // Declared Sky deps whose fetched tree is missing on disk.
        let missing: Vec<String> = project::read_sky_dependencies(&proj.join("sky.toml"))
            .into_iter()
            .map(|(path, _)| path)
            .filter(|path| !proj.join(".skydeps").join(path.replace('/', "_")).is_dir())
            .collect();
        if missing.is_empty() {
            return out;
        }
        let tree = db.module_parse(module);
        for imp in tree.tree().imports() {
            let Some(nm) = imp.name() else { continue };
            let path = nm.text();
            if !matches!(db.classify_import(&path), ImportSource::Foreign(_)) {
                continue;
            }
            // A resolved Go-FFI package is a real import — never an unfetched dep.
            if self
                .ffi
                .get(&proj)
                .is_some_and(|r| r.resolve(&path).is_some())
            {
                continue;
            }
            let Some(dep) = missing.iter().find(|d| dep_matches_import(d, &path)) else {
                continue;
            };
            let r = nm.syntax().text_range();
            let span = Span::new(
                FileId(module.index()),
                u32::from(r.start()),
                u32::from(r.end()),
            );
            let mut d = diagnostics::Diagnostic {
                severity: diagnostics::Severity::Info,
                code: diagnostics::Code("SKY-DEP-UNFETCHED".to_string()),
                message: format!(
                    "`{path}` is declared in sky.toml [dependencies] (`{dep}`) but not fetched — run `sky install`"
                ),
                labels: Vec::new(),
                suggestion: Some("sky install".to_string()),
            };
            d = d.with_label(span, "unfetched dependency");
            out.push(d);
        }
        out
    }

    // ---- references / rename target resolution -------------------------

    /// Resolve the cursor to a rename/reference target plus the *name* span at
    /// the cursor (already narrowed to the identifier token, so a qualified
    /// `M.foo` reports only `foo`). Reuses the same occurrence index + candidate
    /// selection hover/goto use — no new index (doc 10 §references/rename).
    /// The candidate the cursor resolves to. `best_candidate` covers the four
    /// resolved channels (uses + `def_spans` declaration names); this adds the one
    /// site the resolver does not index — a top-level `foo : T` annotation name —
    /// as a `Cand::Def` fallback, so hover/goto/references/rename answer there too
    /// (bug (a)). The annotation site is only consulted when nothing else matched,
    /// so an overlapping use/decl (there is none in practice) still wins.
    fn cand_at<'r>(
        &self,
        db: &dyn SkyDb,
        resolved: &'r ResolveResult,
        module: ModuleId,
        off: u32,
    ) -> Option<Cand<'r>> {
        if let Some(c) = best_candidate(resolved, off) {
            return Some(c);
        }
        self.annotation_decl_at(db, module, off)
            .map(|(def, span)| Cand::Def { def, span })
    }

    /// If `off` sits on a top-level `foo : T` annotation NAME token, return the
    /// value def it names plus the token span. The annotation shares the value
    /// def's identity but is not in `def_spans` (which records the `foo =` site),
    /// so we walk the parse tree and map the name back to its `DefId` via the
    /// module's `def_spans` (a value def of the same name). Bug (a) resolution
    /// counterpart of the collection-side `annotation_name_spans`.
    fn annotation_decl_at(
        &self,
        db: &dyn SkyDb,
        module: ModuleId,
        off: u32,
    ) -> Option<(DefId, Span)> {
        let tree = db.module_parse(module);
        for node in tree.syntax().children() {
            if node.kind() != SyntaxKind::TypeAnnoDecl {
                continue;
            }
            let Some(tok) = node
                .children_with_tokens()
                .filter_map(|e| e.into_token())
                .find(|t| t.kind() == SyntaxKind::LowerIdent)
            else {
                continue;
            };
            let r = tok.text_range();
            let (s, e) = (u32::from(r.start()), u32::from(r.end()));
            if off < s || off > e {
                continue;
            }
            let name = tok.text();
            let resolved = db.resolve(module);
            for (id, _) in &resolved.def_spans {
                if let Some(loc) = db.def_loc(*id) {
                    if loc.module == module
                        && loc.kind == DefKind::Value
                        && loc.name.as_str() == name
                    {
                        return Some((*id, Span::new(FileId(module.index()), s, e)));
                    }
                }
            }
            return None;
        }
        None
    }

    fn resolve_target(
        &self,
        db: &dyn SkyDb,
        resolved: &ResolveResult,
        module: ModuleId,
        off: u32,
    ) -> Option<(Target, Span)> {
        let cand = self.cand_at(db, resolved, module, off)?;
        match cand {
            // Cursor ON a declaration name → the same `Target::Global(def)` a use
            // site resolves to, so references/rename from the decl == from a use.
            Cand::Def { def, span } => Some((Target::Global(def), span)),
            Cand::Ref(o) => {
                let name_span = self.narrow_to_name(o.span);
                let t = match &o.res {
                    Res::Def(d) => Target::Global(*d),
                    Res::Ctor(cr) => Target::Global(cr.def),
                    Res::Local(l) => Target::Local {
                        owner: o.owner,
                        local: *l,
                    },
                    Res::Kernel { module, func } => Target::Kernel {
                        module: module.as_str().to_string(),
                        func: func.as_str().to_string(),
                    },
                    Res::Foreign { .. } | Res::BindAndThen | Res::Error => return None,
                };
                Some((t, name_span))
            }
            Cand::Type(o) => Some((Target::Global(o.con), o.span)),
            Cand::Field(o) => Some((Target::Field(o.field.as_str().to_string()), o.span)),
            Cand::FieldDecl(f) => Some((Target::Field(f.field.as_str().to_string()), f.span)),
        }
    }

    /// The kind of a `DefId` (value / type / ctor), for rename validation +
    /// symbol classification. `None` when the def is a builtin (Prelude) — those
    /// are not renameable.
    fn def_kind(&self, db: &dyn SkyDb, d: DefId) -> Option<DefKind> {
        let loc = db.def_loc(d)?;
        if loc.module.index() == u32::MAX {
            return None; // builtin/Prelude — no rename
        }
        Some(loc.kind)
    }

    /// Narrow an occurrence span down to its trailing identifier token, so a
    /// qualified reference (`M.foo`, recorded as the whole `QualRefExpr` node)
    /// yields just the `foo` token's span. Simple references already are the
    /// bare token, so we only pay the tree walk when the span text contains `.`.
    fn narrow_to_name(&self, span: Span) -> Span {
        if !self.slice(span).contains('.') {
            return span;
        }
        let mi = span.file.index() as usize;
        let Some(doc) = self.docs.get(mi) else {
            return span;
        };
        let mut best = span;
        for el in doc.parse.syntax().descendants_with_tokens() {
            if let Some(t) = el.as_token() {
                if matches!(t.kind(), SyntaxKind::LowerIdent | SyntaxKind::UpperIdent) {
                    let r = t.text_range();
                    let (s, e) = (u32::from(r.start()), u32::from(r.end()));
                    if s >= span.range.0 && e <= span.range.1 {
                        best = Span::new(span.file, s, e); // last one within wins
                    }
                }
            }
        }
        best
    }

    /// Every occurrence span of `target` across the workspace. Declarations are
    /// included iff `include_decl`. Deterministic order: (file, start) sorted,
    /// deduplicated (L4).
    fn collect_occurrences(
        &self,
        db: &dyn SkyDb,
        target: &Target,
        include_decl: bool,
    ) -> Vec<Span> {
        let mut out: Vec<Span> = Vec::new();
        match target {
            Target::Local { owner, local } => {
                // Locals never escape their body → resolve only the owner's
                // module. The binder site is itself a `ref_occs` entry
                // (`record_binder`), so all uses + the declaration are covered.
                // NB: bind the module out of the borrow BEFORE calling
                // `hir::resolve` (which takes `defs().borrow_mut()`), else the
                // if-let temporary keeps the shared borrow alive across it.
                let owner_mod = db.def_loc(*owner).map(|l| l.module);
                if let Some(m) = owner_mod {
                    let r = db.resolve(m);
                    for o in &r.ref_occs {
                        if o.owner == *owner {
                            if let Res::Local(l) = &o.res {
                                if l == local {
                                    out.push(o.span);
                                }
                            }
                        }
                    }
                }
            }
            Target::Global(d) => {
                for mi in 0..self.docs.len() {
                    let m = ModuleId(mi as u32);
                    let r = db.resolve(m);
                    for o in &r.ref_occs {
                        if res_is_def(&o.res, *d) {
                            out.push(self.narrow_to_name(o.span));
                        }
                    }
                    for t in &r.type_occs {
                        if t.con == *d {
                            out.push(t.span);
                        }
                    }
                    if include_decl {
                        for (id, s) in &r.def_spans {
                            if id == d {
                                out.push(*s);
                            }
                        }
                        // A `foo : T` annotation name shares the def's identity
                        // but is a separate top-level decl not in `def_spans`;
                        // add it so rename touches the signature too.
                        for s in self.annotation_name_spans(db, m, *d) {
                            out.push(s);
                        }
                    }
                }
            }
            Target::Kernel { module, func } => {
                for mi in 0..self.docs.len() {
                    let m = ModuleId(mi as u32);
                    let r = db.resolve(m);
                    for o in &r.ref_occs {
                        if let Res::Kernel {
                            module: km,
                            func: kf,
                        } = &o.res
                        {
                            if km.as_str() == module && kf.as_str() == func {
                                out.push(self.narrow_to_name(o.span));
                            }
                        }
                    }
                }
            }
            Target::Field(name) => {
                for mi in 0..self.docs.len() {
                    let m = ModuleId(mi as u32);
                    let r = db.resolve(m);
                    for o in &r.field_occs {
                        if o.field.as_str() == name {
                            out.push(o.span);
                        }
                    }
                    if include_decl {
                        for f in &r.field_decls {
                            if f.field.as_str() == name {
                                out.push(f.span);
                            }
                        }
                    }
                }
            }
        }
        out.sort_by_key(|s| (s.file.index(), s.range.0, s.range.1));
        out.dedup_by_key(|s| (s.file.index(), s.range.0, s.range.1));
        out
    }

    /// Top-level `name : T` annotation-name spans in module `m` whose identifier
    /// matches def `d`'s name — recovers the signature occurrence the resolver's
    /// `def_spans` (which records the `name =` value site) does not carry.
    fn annotation_name_spans(&self, db: &dyn SkyDb, m: ModuleId, d: DefId) -> Vec<Span> {
        let Some(loc) = db.def_loc(d) else {
            return Vec::new();
        };
        if loc.module != m || loc.kind != DefKind::Value {
            return Vec::new();
        }
        let name = loc.name.as_str().to_string();
        let mut out = Vec::new();
        for node in db.module_parse(m).syntax().children() {
            if node.kind() == SyntaxKind::TypeAnnoDecl {
                if let Some(tok) = node
                    .children_with_tokens()
                    .filter_map(|e| e.into_token())
                    .find(|t| t.kind() == SyntaxKind::LowerIdent)
                {
                    if tok.text() == name {
                        let r = tok.text_range();
                        out.push(Span::new(
                            FileId(m.index()),
                            u32::from(r.start()),
                            u32::from(r.end()),
                        ));
                    }
                }
            }
        }
        out
    }

    // ---- textDocument/references ---------------------------------------

    pub fn references(&self, url: &Url, pos: Position, include_decl: bool) -> Vec<Location> {
        let Some(idx) = self.index_of(url) else {
            return Vec::new();
        };
        let text = &self.docs[idx].text;
        let Some(off) = offset_of(text, pos) else {
            return Vec::new();
        };
        let db = self.db();
        let module = ModuleId(idx as u32);
        let resolved = db.resolve(module);
        let Some((target, _)) = self.resolve_target(db, &resolved, module, off) else {
            return Vec::new();
        };
        self.collect_occurrences(db, &target, include_decl)
            .into_iter()
            .filter_map(|s| self.location(s))
            .collect()
    }

    // ---- textDocument/documentHighlight --------------------------------

    /// Highlight every occurrence of the symbol under the cursor IN THIS FILE.
    /// Resolves the cursor through the SAME `resolve_target` references/rename
    /// use — so it answers from a declaration, a use, a local, a type name, or a
    /// field — then returns each in-file occurrence (declaration included) as a
    /// `DocumentHighlight`. Declaration/binder sites are tagged `Write`, uses
    /// `Read` (editors tint them differently). Per-document by contract: only
    /// the current file's spans are returned even for a workspace-wide symbol.
    pub fn document_highlight(&self, url: &Url, pos: Position) -> Vec<DocumentHighlight> {
        let Some(idx) = self.index_of(url) else {
            return Vec::new();
        };
        let text = &self.docs[idx].text;
        let Some(off) = offset_of(text, pos) else {
            return Vec::new();
        };
        let db = self.db();
        let module = ModuleId(idx as u32);
        let resolved = db.resolve(module);
        let Some((target, _)) = self.resolve_target(db, &resolved, module, off) else {
            return Vec::new();
        };
        let this_file = FileId(module.index());
        let writes = self.highlight_write_spans(db, &resolved, &target, module);
        self.collect_occurrences(db, &target, true)
            .into_iter()
            .filter(|s| s.file == this_file)
            .map(|s| {
                let kind = if writes.contains(&(s.range.0, s.range.1)) {
                    DocumentHighlightKind::WRITE
                } else {
                    DocumentHighlightKind::READ
                };
                DocumentHighlight {
                    range: span_to_range(text, s),
                    kind: Some(kind),
                }
            })
            .collect()
    }

    /// The declaration/binder spans of `target` within module `m` — the sites a
    /// document highlight tags `Write`. These match, byte-for-byte, the
    /// declaration spans `collect_occurrences(.., include_decl=true)` adds for
    /// the same module (def-name spans + `foo : T` annotation names for globals;
    /// the binder site for a local; the field-decl span for a field), so every
    /// occurrence classifies cleanly as Write (in this set) or Read.
    fn highlight_write_spans(
        &self,
        db: &dyn SkyDb,
        resolved: &ResolveResult,
        target: &Target,
        m: ModuleId,
    ) -> HashSet<(u32, u32)> {
        let mut set: HashSet<(u32, u32)> = HashSet::new();
        match target {
            Target::Global(d) => {
                for (id, s) in &resolved.def_spans {
                    if id == d && s.file.index() == m.index() {
                        set.insert((s.range.0, s.range.1));
                    }
                }
                for s in self.annotation_name_spans(db, m, *d) {
                    set.insert((s.range.0, s.range.1));
                }
            }
            Target::Local { owner, local } => {
                for b in &resolved.binders {
                    if b.owner == *owner && &b.local == local {
                        set.insert((b.span.range.0, b.span.range.1));
                    }
                }
            }
            Target::Field(name) => {
                for f in &resolved.field_decls {
                    if f.field.as_str() == name {
                        set.insert((f.span.range.0, f.span.range.1));
                    }
                }
            }
            // Kernel/builtin functions have no Sky declaration site in-file.
            Target::Kernel { .. } => {}
        }
        set
    }

    // ---- textDocument/prepareRename ------------------------------------

    pub fn prepare_rename(&self, url: &Url, pos: Position) -> Option<PrepareRenameResponse> {
        let idx = self.index_of(url)?;
        let text = &self.docs[idx].text;
        let off = offset_of(text, pos)?;
        let db = self.db();
        let module = ModuleId(idx as u32);
        let resolved = db.resolve(module);
        let (target, span) = self.resolve_target(db, &resolved, module, off)?;
        if !self.is_renameable(db, &target) {
            return None;
        }
        Some(PrepareRenameResponse::Range(span_to_range(text, span)))
    }

    fn is_renameable(&self, db: &dyn SkyDb, target: &Target) -> bool {
        match target {
            // A local bound by a record pattern (`{ age }`) IS the field name:
            // renaming it would rename the field the pattern reads, so refuse
            // it like a field rename.
            Target::Local { owner, local } => !db.def_loc(*owner).is_some_and(|l| {
                db.resolve(l.module).field_occs.iter().any(|o| {
                    o.owner == *owner
                        && matches!(&o.recv, FieldRecv::Pattern { local: pl, .. } if pl == local)
                })
            }),
            Target::Global(d) => self.def_kind(db, *d).is_some(),
            // A kernel/builtin function has no Sky definition site; a field
            // rename would need whole-program record-shape analysis to be safe.
            Target::Kernel { .. } | Target::Field(_) => false,
        }
    }

    // ---- textDocument/rename -------------------------------------------

    pub fn rename(&self, url: &Url, pos: Position, new_name: &str) -> Option<WorkspaceEdit> {
        let idx = self.index_of(url)?;
        let text = &self.docs[idx].text;
        let off = offset_of(text, pos)?;
        let db = self.db();
        let module = ModuleId(idx as u32);
        let resolved = db.resolve(module);
        let (target, _) = self.resolve_target(db, &resolved, module, off)?;
        if !self.is_renameable(db, &target) {
            return None;
        }
        // The new name must match the lexical class of what it replaces: values
        // + locals are lower-ident; types + constructors are upper-ident.
        let upper = match &target {
            Target::Global(d) => matches!(
                self.def_kind(db, *d),
                Some(DefKind::TypeCon | DefKind::TypeAlias | DefKind::Ctor)
            ),
            _ => false,
        };
        if !is_valid_ident(new_name, upper) {
            return None;
        }
        let spans = self.collect_occurrences(db, &target, true);
        if spans.is_empty() {
            return None;
        }
        // Group by document, sorted edits per file (deterministic — L4).
        let mut by_url: BTreeMap<String, (Url, Vec<TextEdit>)> = BTreeMap::new();
        for s in spans {
            let Some(doc) = self.docs.get(s.file.index() as usize) else {
                continue;
            };
            let range = span_to_range(&doc.text, s);
            let entry = by_url
                .entry(doc.url.to_string())
                .or_insert_with(|| (doc.url.clone(), Vec::new()));
            entry.1.push(TextEdit {
                range,
                new_text: new_name.to_string(),
            });
        }
        let mut changes: HashMap<Url, Vec<TextEdit>> = HashMap::new();
        for (_, (u, mut edits)) in by_url {
            edits.sort_by_key(|e| (e.range.start.line, e.range.start.character));
            changes.insert(u, edits);
        }
        Some(WorkspaceEdit {
            changes: Some(changes),
            ..Default::default()
        })
    }

    // ---- textDocument/documentSymbol -----------------------------------

    pub fn document_symbols(&self, url: &Url) -> Vec<DocumentSymbol> {
        let Some(idx) = self.index_of(url) else {
            return Vec::new();
        };
        let text = &self.docs[idx].text.clone();
        let db = self.db();
        let resolved = db.resolve(ModuleId(idx as u32));
        let mut out = Vec::new();
        for (d, span) in &resolved.def_spans {
            let Some(loc) = db.def_loc(*d) else {
                continue;
            };
            let (kind, keep) = match loc.kind {
                DefKind::Value => (SymbolKind::FUNCTION, true),
                DefKind::TypeCon => (SymbolKind::ENUM, true),
                DefKind::TypeAlias => (SymbolKind::STRUCT, true),
                DefKind::Ctor => (SymbolKind::ENUM_MEMBER, false), // nested under types
            };
            if !keep {
                continue;
            }
            let range = span_to_range(text, *span);
            #[allow(deprecated)]
            out.push(DocumentSymbol {
                name: loc.name.as_str().to_string(),
                detail: None,
                kind,
                tags: None,
                deprecated: None,
                range,
                selection_range: range,
                children: None,
            });
        }
        out
    }

    // ---- workspace/symbol ----------------------------------------------

    /// Every top-level symbol across ALL loaded modules whose name fuzzy-matches
    /// `query` — the multi-file navigation the private deploy platform dashboard needs. Reuses
    /// the same per-module `def_spans` + `def_loc` enumeration `document_symbols`
    /// runs (here flattened workspace-wide, and — unlike the nested document
    /// outline — constructors are surfaced too, since `workspace/symbol` is a flat
    /// list). A `Location` is built from the def span (its `FileId.index()` indexes
    /// straight back into `docs` for the url + range). An empty query returns
    /// everything; the result is capped at [`WS_SYMBOL_CAP`] so an editor that
    /// opens the picker with an empty box does not receive the entire stdlib.
    /// The match is a case-insensitive subsequence (`upd` matches `update`), the
    /// convention editors expect from a fuzzy symbol picker.
    pub fn workspace_symbol(&self, query: &str) -> Vec<SymbolInformation> {
        let db = self.db();
        let q = query.to_lowercase();
        // Reverse the module-name index once so each symbol can carry its owning
        // module as `container_name` (deterministic — one pass over `by_name`).
        let mut mod_name: Vec<String> = vec![String::new(); self.docs.len()];
        for (name, &i) in &self.by_name {
            if i < mod_name.len() {
                mod_name[i] = name.clone();
            }
        }
        let mut out: Vec<SymbolInformation> = Vec::new();
        for idx in 0..self.docs.len() {
            let module = ModuleId(idx as u32);
            let resolved = db.resolve(module);
            let doc = &self.docs[idx];
            for (d, span) in &resolved.def_spans {
                let Some(loc) = db.def_loc(*d) else {
                    continue;
                };
                let name = loc.name.as_str().to_string();
                if !fuzzy_match(&name, &q) {
                    continue;
                }
                let kind = match loc.kind {
                    DefKind::Value => SymbolKind::FUNCTION,
                    DefKind::TypeCon => SymbolKind::ENUM,
                    DefKind::TypeAlias => SymbolKind::STRUCT,
                    DefKind::Ctor => SymbolKind::ENUM_MEMBER,
                };
                let range = span_to_range(&doc.text, *span);
                let container = mod_name.get(idx).filter(|s| !s.is_empty()).cloned();
                #[allow(deprecated)]
                out.push(SymbolInformation {
                    name,
                    kind,
                    tags: None,
                    deprecated: None,
                    location: Location {
                        uri: doc.url.clone(),
                        range,
                    },
                    container_name: container,
                });
                if out.len() >= WS_SYMBOL_CAP {
                    return out;
                }
            }
        }
        out
    }

    // ---- textDocument/semanticTokens/full ------------------------------

    pub fn semantic_tokens(&self, url: &Url) -> Option<SemanticTokensResult> {
        let idx = self.index_of(url)?;
        let text = self.docs[idx].text.clone();
        let db = self.db();
        let resolved = db.resolve(ModuleId(idx as u32));

        // Span-keyed classification from the occurrence index. First writer wins
        // (type/field beat the coarser ref span at the same key).
        let mut exact: HashMap<(u32, u32), u32> = HashMap::new();
        let mut ref_ranges: Vec<(u32, u32, u32)> = Vec::new();
        for o in &resolved.type_occs {
            exact.entry(o.span.range).or_insert(TOK_TYPE);
        }
        for o in &resolved.field_occs {
            exact.entry(o.span.range).or_insert(TOK_PROPERTY);
        }
        for o in &resolved.ref_occs {
            let tt = classify_res(&o.res);
            exact.entry(o.span.range).or_insert(tt);
            ref_ranges.push((o.span.range.0, o.span.range.1, tt));
        }
        for b in &resolved.binders {
            exact.entry(b.span.range).or_insert(TOK_PARAMETER);
        }
        for (d, s) in &resolved.def_spans {
            let tt = match db.def_loc(*d).map(|l| l.kind) {
                Some(DefKind::Value) => TOK_FUNCTION,
                Some(DefKind::TypeCon) | Some(DefKind::TypeAlias) => TOK_TYPE,
                Some(DefKind::Ctor) => TOK_ENUM_MEMBER,
                None => TOK_TYPE,
            };
            exact.entry(s.range).or_insert(tt);
        }

        let tokens: Vec<syntax::SyntaxToken> = resolved_tokens(db, ModuleId(idx as u32));
        let mut data: Vec<SemanticToken> = Vec::new();
        let (mut prev_line, mut prev_char) = (0u32, 0u32);
        for (i, t) in tokens.iter().enumerate() {
            let Some(tt) = classify_token(t, &tokens, i, &exact, &ref_ranges) else {
                continue;
            };
            let ttext = t.text();
            if ttext.contains('\n') {
                continue; // LSP tokens must not span lines
            }
            let r = t.text_range();
            let start = u32::from(r.start());
            let pos = position_at(&text, start);
            let length: u32 = ttext.chars().map(|c| c.len_utf16() as u32).sum();
            if length == 0 {
                continue;
            }
            let delta_line = pos.line - prev_line;
            let delta_start = if delta_line == 0 {
                pos.character - prev_char
            } else {
                pos.character
            };
            data.push(SemanticToken {
                delta_line,
                delta_start,
                length,
                token_type: tt,
                token_modifiers_bitset: 0,
            });
            prev_line = pos.line;
            prev_char = pos.character;
        }
        Some(SemanticTokensResult::Tokens(SemanticTokens {
            result_id: None,
            data,
        }))
    }

    // ---- textDocument/formatting ---------------------------------------

    /// Format the whole document via the shared `fmt::format_source` (the same
    /// entry point `sky fmt` uses — doc 10 §"`sky fmt` — exact formatter over
    /// the CST"). Returns a single whole-file replacement `TextEdit`, or an
    /// empty edit list when the buffer is already canonical (no client churn).
    /// `fmt` is lossless on broken input (L8), so this never throws.
    pub fn formatting(&self, url: &Url) -> Option<Vec<TextEdit>> {
        let idx = self.index_of(url)?;
        let text = &self.docs[idx].text;
        let formatted = fmt::format_source(text);
        if formatted == *text {
            return Some(Vec::new());
        }
        let end = position_at(text, text.len() as u32);
        Some(vec![TextEdit {
            range: Range {
                start: Position {
                    line: 0,
                    character: 0,
                },
                end,
            },
            new_text: formatted,
        }])
    }

    // ---- textDocument/inlayHint ----------------------------------------

    /// Inferred-type inlay hints on unannotated bindings (doc 10 §request→query
    /// map: `infer(def)` per-region types). Emits ` : T` after the name of every
    /// top-level value def that carries no `name : T` annotation (its
    /// `value_sig` is absent — typed by the body's inferred result), and after
    /// every `let name … = …` binding with no inline annotation (typed by the
    /// owning body's per-local table). Mirrors the Haskell server's
    /// `handleInlayHint` (Server.hs:2239) — kind `Type`, no left padding, label
    /// leads with " : ". `range` scopes the walk to the client's viewport.
    pub fn inlay_hints(&self, url: &Url, range: Range) -> Vec<InlayHint> {
        let Some(idx) = self.index_of(url) else {
            return Vec::new();
        };
        let text = &self.docs[idx].text.clone();
        let db = self.db();
        let module = ModuleId(idx as u32);
        let resolved = db.resolve(module);
        let typer = Typer::new(db);
        let lo = offset_of(text, range.start).unwrap_or(0);
        let hi = offset_of(text, range.end).unwrap_or(u32::MAX);
        // One body-types computation per owning def, shared across its binders.
        let mut body_cache: HashMap<DefId, ty::BodyTypes> = HashMap::new();
        let mut hints: Vec<InlayHint> = Vec::new();

        // Top-level unannotated value defs.
        for td in &resolved.top_defs {
            let def = td.def;
            if typer.value_sig(def).is_some() {
                continue; // has a declared signature — no hint
            }
            let Some((_, span)) = resolved.def_spans.iter().find(|(id, _)| *id == def) else {
                continue;
            };
            if span.range.1 < lo || span.range.0 > hi {
                continue;
            }
            if !resolved.bodies.contains_key(&def) {
                continue;
            }
            // The SAME type hover shows on the declaration (`def_sig_string`):
            // the inferred scheme, then the checker's bounded scheme (`add x y =
            // x + y` is `number -> number -> number`), then the FULL body
            // signature (the arrow spine, not the body-root result alone, bug
            // (b)). Before v0.29.2 the hint read the body types only, so it lost
            // the `number` bound hover showed (`a -> a -> a`).
            if let Some(ty) = self.def_sig_string(&typer, db, def) {
                hints.push(type_hint(text, span.range.1, &ty));
            }
        }

        // Let bindings without an inline annotation.
        let tree = db.module_parse(module);
        for node in tree.syntax().descendants() {
            let Some(let_expr) = ast::LetExpr::cast(node.clone()) else {
                continue;
            };
            // Names carried by an annotation binding (`x : T`) in this `let`;
            // an annotation binding has a type child but no value body.
            let annotated: HashSet<String> = let_expr
                .bindings()
                .filter(|b| b.body().is_none())
                .filter_map(|b| b.name().map(|t| t.text().to_string()))
                .collect();
            for b in let_expr.bindings() {
                if b.body().is_none() {
                    continue; // the annotation binding itself
                }
                let Some(tok) = b.name() else { continue };
                if annotated.contains(tok.text()) {
                    continue; // an explicit `x : T` already documents it
                }
                let r = tok.text_range();
                let (s, e) = (u32::from(r.start()), u32::from(r.end()));
                if e < lo || s > hi {
                    continue;
                }
                let Some(binder) = resolved.binders.iter().find(|bd| bd.span.range == (s, e))
                else {
                    continue;
                };
                let Some(obody) = typer.elaborated_body(binder.owner) else {
                    continue;
                };
                let obody: &hir::Body = &obody;
                let bt = body_cache
                    .entry(binder.owner)
                    .or_insert_with(|| typer.body_types_annotated(binder.owner, obody));
                if let Some(ty) = bt.local(binder.local) {
                    hints.push(type_hint(text, e, &ty.render_pretty()));
                }
            }
            // The names a bind line (`p <- e`) binds: each is a parameter of
            // the synthesised continuation, typed by the elaborated body.
            for bb in let_expr
                .syntax()
                .children()
                .filter_map(ast::BindBinding::cast)
            {
                let Some(p) = bb.pattern() else { continue };
                for tok in p
                    .syntax()
                    .descendants_with_tokens()
                    .filter_map(|e| e.into_token())
                    .filter(|t| t.kind() == SyntaxKind::LowerIdent)
                {
                    let r = tok.text_range();
                    let (s, e) = (u32::from(r.start()), u32::from(r.end()));
                    if e < lo || s > hi {
                        continue;
                    }
                    let Some(binder) = resolved.binders.iter().find(|bd| bd.span.range == (s, e))
                    else {
                        continue;
                    };
                    let Some(obody) = typer.elaborated_body(binder.owner) else {
                        continue;
                    };
                    let bt = body_cache
                        .entry(binder.owner)
                        .or_insert_with(|| typer.body_types_annotated(binder.owner, &obody));
                    if let Some(ty) = bt.local(binder.local) {
                        hints.push(type_hint(text, e, &ty.render_pretty()));
                    }
                }
            }
        }

        hints.sort_by_key(|h| (h.position.line, h.position.character));
        hints
    }

    // ---- textDocument/codeAction ---------------------------------------

    /// Quick-fixes for the requested range. NOT diagnostic-driven (the
    /// `Diagnostic.suggestion` field is never populated by any frontend, and the
    /// Haskell server's `handleCodeAction` also computes from the AST/inference,
    /// not `context.diagnostics`). v1 offers two engine-data actions, matching
    /// the Haskell surface (`Server.hs:2346`):
    ///   1. **Add type annotation** on an unannotated top-level value whose decl
    ///      intersects the range (reuses the inlay-hint inference path).
    ///   2. **Organize imports** — sort the import block by module path.
    ///
    /// The action list is order-stable (annotations in `top_defs` order, then
    /// organize-imports) for deterministic tests.
    pub fn code_actions(
        &self,
        url: &Url,
        range: Range,
        _ctx: &CodeActionContext,
    ) -> CodeActionResponse {
        let Some(idx) = self.index_of(url) else {
            return Vec::new();
        };
        let text = self.docs[idx].text.clone();
        let db = self.db();
        let module = ModuleId(idx as u32);
        let resolved = db.resolve(module);
        let typer = Typer::new(db);
        let lo = offset_of(&text, range.start).unwrap_or(0);
        let hi = offset_of(&text, range.end).unwrap_or(u32::MAX);
        let mut out: CodeActionResponse = Vec::new();

        // (1) Add type annotation on an unannotated top-level value in range.
        for td in &resolved.top_defs {
            let def = td.def;
            if typer.value_sig(def).is_some() {
                continue; // already annotated
            }
            let Some((_, span)) = resolved.def_spans.iter().find(|(id, _)| *id == def) else {
                continue;
            };
            if span.range.1 < lo || span.range.0 > hi {
                continue; // decl name doesn't intersect the requested range
            }
            let Some(body) = typer.elaborated_body(def) else {
                continue;
            };
            let body: &hir::Body = &body;
            let bt = typer.body_types_annotated(def, body);
            let Some(ty) = bt.signature().or_else(|| bt.result()) else {
                continue;
            };
            let name = td.name.as_str();
            let rendered = ty.render_pretty();
            let line = position_at(&text, span.range.0).line;
            let at = Range {
                start: Position { line, character: 0 },
                end: Position { line, character: 0 },
            };
            let edit = TextEdit {
                range: at,
                new_text: format!("{name} : {rendered}\n"),
            };
            out.push(quickfix(
                format!("Add type annotation: {name} : {rendered}"),
                CodeActionKind::QUICKFIX,
                ws_edit(url, vec![edit]),
            ));
        }

        // (2) Organize imports — sort the import block by module path.
        if let Some(edit) = organize_imports_edit(db, module, &text) {
            out.push(quickfix(
                "Organize imports".to_string(),
                CodeActionKind::SOURCE_ORGANIZE_IMPORTS,
                ws_edit(url, vec![edit]),
            ));
        }

        out
    }

    // ---- textDocument/signatureHelp ------------------------------------

    /// Parameter info for the call enclosing the cursor (doc 10 §request→query
    /// map: `resolve` at call head → `infer` signature). Finds the innermost
    /// `CallExpr` whose range contains the cursor but whose callee head does
    /// not (i.e. the cursor is in argument territory), resolves the head to its
    /// signature, and reports the active-parameter index. Mirrors the Haskell
    /// server's `handleSignatureHelp` (Server.hs:2963).
    pub fn signature_help(&self, url: &Url, pos: Position) -> Option<SignatureHelp> {
        let idx = self.index_of(url)?;
        let text = &self.docs[idx].text;
        let off = offset_of(text, pos)?;
        let db = self.db();
        let module = ModuleId(idx as u32);
        let resolved = db.resolve(module);
        let tree = db.module_parse(module);

        // The innermost enclosing call whose head ends before the cursor.
        let (head_off, active) = enclosing_call(&tree.syntax(), off)?;

        // Resolve the head identifier to its type via the same channels hover uses.
        let head_occ = resolved
            .ref_occs
            .iter()
            .filter(|o| contains(o.span, head_off))
            .min_by_key(|o| span_len(o.span))?;
        let name = self
            .slice(self.narrow_to_name(head_occ.span))
            .trim()
            .to_string();
        let typer = Typer::new(db);
        let ty = self.ref_type_string(&typer, db, head_occ)?;

        Some(build_signature(&name, &ty, active))
    }
}

// ---- references / rename / semantic-token support ---------------------

/// What a cursor resolves to for references + rename (doc 10). `Global` folds
/// value / constructor / type into one `DefId` — equality alone identifies the
/// symbol (distinct `DefKind`s never share an id).
enum Target {
    Global(DefId),
    Local { owner: DefId, local: LocalId },
    Kernel { module: String, func: String },
    Field(String),
}

/// Does resolution `res` name top-level def `d` (value or constructor)?
fn res_is_def(res: &Res, d: DefId) -> bool {
    match res {
        Res::Def(x) => *x == d,
        Res::Ctor(cr) => cr.def == d,
        // A bind line placeholder names no def until the checker chooses one;
        // rename and references read the chosen def through `bind_occs`.
        Res::BindAndThen => false,
        Res::Local(_) | Res::Kernel { .. } | Res::Foreign { .. } | Res::Error => false,
    }
}

/// A legal Sky identifier for rename: lower-ident for values/locals, upper-ident
/// for types/constructors. First char sets the class; the rest is `[A-Za-z0-9_]`;
/// keywords are rejected.
fn is_valid_ident(name: &str, upper: bool) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let head_ok = if upper {
        first.is_ascii_uppercase()
    } else {
        first.is_ascii_lowercase() || first == '_'
    };
    if !head_ok {
        return false;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return false;
    }
    !matches!(
        name,
        "module"
            | "import"
            | "exposing"
            | "as"
            | "type"
            | "alias"
            | "foreign"
            | "if"
            | "then"
            | "else"
            | "case"
            | "of"
            | "let"
            | "in"
            | "True"
            | "False"
    )
}

/// Upper bound on `workspace/symbol` results — an empty query (editor opens the
/// picker with an empty box) would otherwise enumerate the whole stdlib. 256 is
/// enough to fill a symbol picker page; a non-empty query narrows well below it.
const WS_SYMBOL_CAP: usize = 256;

/// Case-insensitive subsequence test used by `workspace/symbol`: is every char
/// of `query` (already lowercased) found in `name`, in order? An empty query
/// matches everything. `name` is lowercased on the fly so the caller passes it
/// verbatim. Subsequence (not substring) so `upd` matches `update` AND `updModel`.
fn fuzzy_match(name: &str, query_lower: &str) -> bool {
    if query_lower.is_empty() {
        return true;
    }
    let mut q = query_lower.chars().peekable();
    for nc in name.chars().flat_map(|c| c.to_lowercase()) {
        if let Some(&qc) = q.peek() {
            if nc == qc {
                q.next();
            }
        } else {
            break;
        }
    }
    q.peek().is_none()
}

// Semantic-token legend indices (doc 10 §semantic tokens — 12 types, frozen).
const TOK_NAMESPACE: u32 = 0;
const TOK_TYPE: u32 = 1;
const TOK_FUNCTION: u32 = 2;
const TOK_PARAMETER: u32 = 3;
const TOK_VARIABLE: u32 = 4;
const TOK_ENUM_MEMBER: u32 = 5;
const TOK_KEYWORD: u32 = 6;
const TOK_STRING: u32 = 7;
const TOK_NUMBER: u32 = 8;
const TOK_OPERATOR: u32 = 9;
const TOK_COMMENT: u32 = 10;
const TOK_PROPERTY: u32 = 11;

/// The 12-type semantic-token legend, in index order (matches `TOK_*`).
pub fn semantic_legend() -> SemanticTokensLegend {
    SemanticTokensLegend {
        token_types: vec![
            SemanticTokenType::NAMESPACE,
            SemanticTokenType::TYPE,
            SemanticTokenType::FUNCTION,
            SemanticTokenType::PARAMETER,
            SemanticTokenType::VARIABLE,
            SemanticTokenType::ENUM_MEMBER,
            SemanticTokenType::KEYWORD,
            SemanticTokenType::STRING,
            SemanticTokenType::NUMBER,
            SemanticTokenType::OPERATOR,
            SemanticTokenType::COMMENT,
            SemanticTokenType::PROPERTY,
        ],
        token_modifiers: vec![],
    }
}

fn classify_res(res: &Res) -> u32 {
    match res {
        Res::Local(_) => TOK_PARAMETER,
        Res::Def(_) | Res::Kernel { .. } | Res::Foreign { .. } => TOK_FUNCTION,
        Res::Ctor(_) => TOK_ENUM_MEMBER,
        // The `<-` of a bind line (never in `ref_occs`; kept total).
        Res::BindAndThen => TOK_KEYWORD,
        Res::Error => TOK_VARIABLE,
    }
}

/// Every token of module `m` in document order (trivia included — comments carry
/// a semantic-token class).
fn resolved_tokens(db: &dyn SkyDb, m: ModuleId) -> Vec<syntax::SyntaxToken> {
    db.module_parse(m)
        .syntax()
        .descendants_with_tokens()
        .filter_map(|e| e.into_token())
        .collect()
}

/// The next non-trivia token after index `i`.
fn next_significant(tokens: &[syntax::SyntaxToken], i: usize) -> Option<&syntax::SyntaxToken> {
    tokens[i + 1..].iter().find(|t| !t.kind().is_trivia())
}

fn classify_token(
    t: &syntax::SyntaxToken,
    tokens: &[syntax::SyntaxToken],
    i: usize,
    exact: &HashMap<(u32, u32), u32>,
    ref_ranges: &[(u32, u32, u32)],
) -> Option<u32> {
    use SyntaxKind::*;
    match t.kind() {
        Whitespace | Newline => None,
        LineComment | BlockComment => Some(TOK_COMMENT),
        String | MultilineString | Char | StringChunk => Some(TOK_STRING),
        Int | HexInt | Float => Some(TOK_NUMBER),
        ModuleKw | ExposingKw | ImportKw | AsKw | TypeKw | AliasKw | IfKw | ThenKw | ElseKw
        | CaseKw | OfKw | LetKw | InKw | TrueKw | FalseKw => Some(TOK_KEYWORD),
        // The `<-` of a bind line (`p <- e`) is a keyword of the `let` block.
        LArrow => Some(TOK_KEYWORD),
        Op | Arrow | Backslash | Pipe | DotDot | Eq | Colon | Colon2 => Some(TOK_OPERATOR),
        LowerIdent | UpperIdent => {
            // A module qualifier (`M.`) is a namespace, not the thing after it.
            if t.kind() == UpperIdent
                && next_significant(tokens, i)
                    .map(|n| n.kind() == Dot)
                    .unwrap_or(false)
            {
                return Some(TOK_NAMESPACE);
            }
            let r = t.text_range();
            let key = (u32::from(r.start()), u32::from(r.end()));
            if let Some(tt) = exact.get(&key) {
                return Some(*tt);
            }
            // Fall back to the smallest containing ref occurrence (a qualified
            // ref's tail identifier lives inside the whole-`QualRef` span).
            if let Some((_, _, tt)) = ref_ranges
                .iter()
                .filter(|(s, e, _)| *s <= key.0 && key.1 <= *e)
                .min_by_key(|(s, e, _)| e - s)
            {
                return Some(*tt);
            }
            Some(if t.kind() == UpperIdent {
                TOK_TYPE
            } else {
                TOK_VARIABLE
            })
        }
        _ => None,
    }
}

// ---- free helpers over a rebuilt db -----------------------------------

/// Declaration span of a def — this module first, else the def's home module
/// (cross-file goto for free: `DefId` carries its module via the interner).
fn def_span(db: &dyn SkyDb, resolved: &ResolveResult, this: ModuleId, d: DefId) -> Option<Span> {
    if let Some((_, s)) = resolved.def_spans.iter().find(|(id, _)| *id == d) {
        return Some(*s);
    }
    let loc = db.def_loc(d)?;
    if loc.module == this || loc.module.index() == u32::MAX {
        return None;
    }
    let other = db.resolve(loc.module);
    other
        .def_spans
        .iter()
        .find(|(id, _)| *id == d)
        .map(|(_, s)| *s)
}

fn module_completion(db: &dyn SkyDb, dep: ModuleId, recv: &str) -> Vec<CompletionItem> {
    let exports = db.module_exports(dep);
    let mut items = Vec::new();
    for (name, _) in &exports.values {
        items.push(qualified_item(recv, name.as_str()));
    }
    for u in &exports.unions {
        items.push(qualified_item(recv, u.name.as_str()));
        for c in &u.ctors {
            items.push(qualified_item(recv, c.name.as_str()));
        }
    }
    for a in &exports.aliases {
        items.push(qualified_item(recv, a.name.as_str()));
    }
    items
}

// ---- candidate selection ----------------------------------------------

enum Cand<'a> {
    Ref(&'a RefOcc),
    Field(&'a FieldOcc),
    /// The cursor sits on a field NAME in a record-alias declaration.
    FieldDecl(&'a FieldDecl),
    Type(&'a TypeOcc),
    /// The cursor sits ON a declaration name (a value `foo =` site, a type/alias
    /// con, or a constructor) — resolved from `def_spans`, or a top-level
    /// annotation `foo : T` name (recovered separately). Maps to the SAME
    /// `Target::Global(def)` a use site of the symbol resolves to, so
    /// hover/goto/references/rename all answer from the declaration too (bug (a)).
    Def {
        def: DefId,
        span: Span,
    },
}

/// The smallest span containing `off` across the occurrence channels — smallest
/// wins so a `.field` beats its enclosing receiver, etc. Scans the three use
/// channels (`field_occs`/`ref_occs`/`type_occs`) AND the declaration-name
/// channel (`def_spans`) so a cursor ON a decl name resolves (bug (a)); the
/// annotation-name site needs `db` + the parse tree and is handled by `cand_at`.
fn best_candidate(resolved: &ResolveResult, off: u32) -> Option<Cand<'_>> {
    let mut best: Option<(u32, Cand<'_>)> = None;
    for o in &resolved.field_occs {
        if contains(o.span, off) {
            let len = span_len(o.span);
            if best.as_ref().map(|(l, _)| len < *l).unwrap_or(true) {
                best = Some((len, Cand::Field(o)));
            }
        }
    }
    for o in &resolved.ref_occs {
        if contains(o.span, off) {
            let len = span_len(o.span);
            if best.as_ref().map(|(l, _)| len < *l).unwrap_or(true) {
                best = Some((len, Cand::Ref(o)));
            }
        }
    }
    for o in &resolved.type_occs {
        if contains(o.span, off) {
            let len = span_len(o.span);
            if best.as_ref().map(|(l, _)| len < *l).unwrap_or(true) {
                best = Some((len, Cand::Type(o)));
            }
        }
    }
    for f in &resolved.field_decls {
        if contains(f.span, off) {
            let len = span_len(f.span);
            if best.as_ref().map(|(l, _)| len < *l).unwrap_or(true) {
                best = Some((len, Cand::FieldDecl(f)));
            }
        }
    }
    for (d, span) in &resolved.def_spans {
        if contains(*span, off) {
            let len = span_len(*span);
            if best.as_ref().map(|(l, _)| len < *l).unwrap_or(true) {
                best = Some((
                    len,
                    Cand::Def {
                        def: *d,
                        span: *span,
                    },
                ));
            }
        }
    }
    best.map(|(_, c)| c)
}

fn contains(span: Span, off: u32) -> bool {
    off >= span.range.0 && off <= span.range.1
}
fn span_len(span: Span) -> u32 {
    span.range.1.saturating_sub(span.range.0)
}

/// What the inferred body says about a field occurrence's record: the field's
/// type, the record's known field names, and whether the record is closed.
struct FieldInfo {
    field: Option<Ty>,
    names: Vec<String>,
    closed: bool,
}

struct FieldMatch {
    decl: FieldDecl,
    certain: bool,
}

fn field_info(typer: &Typer, o: &FieldOcc) -> FieldInfo {
    let mut info = FieldInfo {
        field: None,
        names: Vec::new(),
        closed: false,
    };
    let Some(body) = typer.elaborated_body(o.owner) else {
        return info;
    };
    let body: &hir::Body = &body;
    let bt = typer.body_types_annotated(o.owner, body);
    let record = match &o.recv {
        FieldRecv::Access(e) | FieldRecv::Record(e) => bt.expr(*e),
        // `.f : record -> field` — the record is the argument, the field the result.
        FieldRecv::Accessor(e) => match bt.expr(*e).map(Ty::into_fun) {
            Some(Ok((arg, res))) => {
                info.field = Some(res);
                Some(arg)
            }
            _ => None,
        },
        FieldRecv::Pattern { local, fields } => {
            info.field = bt.local(*local);
            info.names = fields.iter().map(|n| n.as_str().to_string()).collect();
            return info;
        }
    };
    if let Some(rec @ Ty::Record(fields, ext)) = &record {
        info.names = fields.iter().map(|(n, _)| n.as_str().to_string()).collect();
        info.closed = ext.is_none();
        if let Some(t) = record_field(rec, o.field.as_str()) {
            info.field = Some(t);
        }
    }
    info
}

/// The stdlib Sky-source value def behind a kernel function (`Crypto.sha256` →
/// `Sky.Core.Crypto.sha256`), via the kernel pseudo-module table.
fn kernel_source_def(db: &dyn SkyDb, kmod: &str, func: &str) -> Option<DefId> {
    let m = hir::KERNEL_MODULES
        .iter()
        .filter(|(_, k)| *k == kmod)
        .find_map(|(path, _)| db.module_by_name(path))
        .or_else(|| db.module_by_name(kmod))?;
    let r = db.resolve(m);
    r.def_spans.iter().map(|(d, _)| *d).find(|d| {
        db.def_loc(*d)
            .is_some_and(|l| l.kind == DefKind::Value && l.name.as_str() == func)
    })
}

/// The declaration span of a builtin type that has Sky source in the stdlib
/// (`Error` → `Sky.Core.Error`).
fn builtin_type_source(db: &dyn SkyDb, name: &str) -> Option<Span> {
    let m = db.module_by_name(&format!("Sky.Core.{name}"))?;
    let r = db.resolve(m);
    r.def_spans
        .iter()
        .find(|(d, _)| {
            db.def_loc(*d).is_some_and(|l| {
                matches!(l.kind, DefKind::TypeCon | DefKind::TypeAlias) && l.name.as_str() == name
            })
        })
        .map(|(_, s)| *s)
}

/// Append a doc comment (if any) below a hover code block.
fn with_doc(md: String, doc: Option<String>) -> String {
    match doc {
        Some(d) => format!("{md}\n\n---\n\n{d}"),
        None => md,
    }
}

/// First-to-last significant-token byte range of a node.
fn sig_range(n: &syntax::SyntaxNode) -> (usize, usize) {
    let mut toks = n
        .descendants_with_tokens()
        .filter_map(|e| e.into_token())
        .filter(|t| !t.kind().is_trivia());
    let Some(first) = toks.next() else {
        let r = n.text_range();
        return (u32::from(r.start()) as usize, u32::from(r.end()) as usize);
    };
    let last = toks.last().unwrap_or_else(|| first.clone());
    (
        u32::from(first.text_range().start()) as usize,
        u32::from(last.text_range().end()) as usize,
    )
}

enum TypeName {
    Var(String),
    Con(String),
    /// A `True` / `False` literal (a keyword token, not a constructor reference).
    BoolLit(String),
}

/// The type-expression name at `off` that has no resolver occurrence: a type
/// VARIABLE (`a` in `Maybe a`), or the final name of a type constructor
/// (`Cmd`, `Sub.Sub`).
fn type_name_at(parse: &syntax::Parse, off: u32) -> Option<TypeName> {
    let tok = parse
        .syntax()
        .token_at_offset(syntax::TextSize::from(off))
        .find(|t| {
            matches!(
                t.kind(),
                SyntaxKind::LowerIdent
                    | SyntaxKind::UpperIdent
                    | SyntaxKind::TrueKw
                    | SyntaxKind::FalseKw
            )
        })?;
    if matches!(tok.kind(), SyntaxKind::TrueKw | SyntaxKind::FalseKw) {
        return Some(TypeName::BoolLit(tok.text().to_string()));
    }
    let parent = tok.parent()?;
    match (tok.kind(), parent.kind()) {
        (SyntaxKind::LowerIdent, SyntaxKind::TypeVar) => {
            Some(TypeName::Var(tok.text().to_string()))
        }
        (SyntaxKind::UpperIdent, SyntaxKind::TypeCon) => {
            Some(TypeName::Con(tok.text().to_string()))
        }
        (SyntaxKind::UpperIdent, SyntaxKind::TypeQual) => {
            // Only the final segment names the type; the rest is the qualifier.
            let last = parent
                .children_with_tokens()
                .filter_map(|e| e.into_token())
                .filter(|t| t.kind() == SyntaxKind::UpperIdent)
                .last()?;
            (last == tok).then(|| TypeName::Con(tok.text().to_string()))
        }
        _ => None,
    }
}

/// Byte offset of the `module` keyword that opens a module header.
fn module_kw_offset(text: &str) -> Option<usize> {
    let mut off = 0;
    for line in text.split_inclusive('\n') {
        if line.starts_with("module ") {
            return Some(off);
        }
        off += line.len();
    }
    None
}

fn record_field(ty: &Ty, field: &str) -> Option<Ty> {
    match ty {
        Ty::Record(fields, _) => fields
            .iter()
            .find(|(n, _)| n.as_str() == field)
            .map(|(_, t)| t.clone()),
        _ => None,
    }
}

// ---- completion-item constructors -------------------------------------

fn qualified_item(qualifier: &str, name: &str) -> CompletionItem {
    // label carries the `M.name` shown to the user; insertText is the bare name
    // so accepting after `M.` does NOT double the prefix (nvim:
    // completion-qualified-insert-text).
    CompletionItem {
        label: format!("{qualifier}.{name}"),
        insert_text: Some(name.to_string()),
        kind: Some(CompletionItemKind::FUNCTION),
        ..Default::default()
    }
}

/// A Go-FFI member completion: `M.name` label, bare `name` insert (so accepting
/// after `M.` doesn't double the prefix), FUNCTION kind, and the pinned `skyType`
/// as `detail` when non-empty.
fn ffi_member_item(qualifier: &str, name: &str, sky_type: &str) -> CompletionItem {
    CompletionItem {
        label: format!("{qualifier}.{name}"),
        insert_text: Some(name.to_string()),
        kind: Some(CompletionItemKind::FUNCTION),
        detail: (!sky_type.is_empty()).then(|| sky_type.to_string()),
        ..Default::default()
    }
}

fn plain_item(name: &str, kind: CompletionItemKind) -> CompletionItem {
    CompletionItem {
        label: name.to_string(),
        insert_text: Some(name.to_string()),
        kind: Some(kind),
        ..Default::default()
    }
}

// ---- inlay hint / signature help support ------------------------------

/// A `Type`-kind inlay hint ` : T` rendered at byte-offset `off` (no left
/// padding — the leading space is in the label, matching the Haskell server).
fn type_hint(text: &str, off: u32, ty: &str) -> InlayHint {
    InlayHint {
        position: position_at(text, off),
        label: InlayHintLabel::String(format!(" : {ty}")),
        kind: Some(InlayHintKind::TYPE),
        text_edits: None,
        tooltip: None,
        padding_left: Some(false),
        padding_right: Some(false),
        data: None,
    }
}

/// The innermost `CallExpr` enclosing byte-offset `off` whose callee head ends
/// before `off` (the cursor is in argument territory). Returns the head's start
/// offset (for resolution) and the active-parameter index (count of arguments
/// fully typed before the cursor). Calls are flat (`app_expr` — `parts[0]` is
/// the callee, the rest are arguments), so no nesting walk is needed.
fn enclosing_call(root: &syntax::SyntaxNode, off: u32) -> Option<(u32, u32)> {
    let mut best: Option<(u32, u32, u32)> = None; // (width, head_start, active)
    for node in root.descendants() {
        let Some(call) = ast::CallExpr::cast(node) else {
            continue;
        };
        let r = call.syntax().text_range();
        let (cs, ce) = (u32::from(r.start()), u32::from(r.end()));
        if off < cs || off > ce {
            continue;
        }
        let parts = call.parts();
        let Some(head) = parts.first() else {
            continue;
        };
        let hr = head.syntax().text_range();
        let (hs, he) = (u32::from(hr.start()), u32::from(hr.end()));
        if off < he {
            continue; // still inside the callee head — not yet in args
        }
        // Active parameter: arguments whose extent ends at/before the cursor.
        let active = parts[1..]
            .iter()
            .filter(|a| u32::from(a.syntax().text_range().end()) <= off)
            .count() as u32;
        let width = ce - cs;
        if best.as_ref().map(|(w, _, _)| width < *w).unwrap_or(true) {
            best = Some((width, hs, active));
        }
    }
    best.map(|(_, h, a)| (h, a))
}

/// Build the `SignatureHelp` for `name : ty`, splitting `ty` at top-level
/// arrows into per-parameter label offsets (the return-type tail is not a
/// parameter). `active` is clamped into range. Mirrors `mkSignature`
/// (Server.hs:3098).
fn build_signature(name: &str, ty: &str, active: u32) -> SignatureHelp {
    let label = format!("{name} : {ty}");
    let base = name.chars().count() + 3; // "name" + " : "
    let slots = param_slots(ty);
    let params: Vec<ParameterInformation> = slots
        .iter()
        .map(|(s, e)| ParameterInformation {
            label: ParameterLabel::LabelOffsets([(base + s) as u32, (base + e) as u32]),
            documentation: None,
        })
        .collect();
    let nparams = params.len() as u32;
    let active = if nparams == 0 {
        0
    } else {
        active.min(nparams - 1)
    };
    SignatureHelp {
        signatures: vec![SignatureInformation {
            label,
            documentation: None,
            parameters: Some(params),
            active_parameter: None,
        }],
        active_signature: Some(0),
        active_parameter: Some(active),
    }
}

/// Char-offset ranges of each parameter slot in a function-type string, split
/// at TOP-LEVEL `->` (parens / brackets / braces raise the depth so
/// `List a -> a` is one slot and `(a -> b) -> …` keeps the callback whole).
/// The final slot (the return type) is excluded.
fn param_slots(ty: &str) -> Vec<(usize, usize)> {
    let chars: Vec<char> = ty.chars().collect();
    let mut depth = 0i32;
    let mut slots: Vec<(usize, usize)> = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < chars.len() {
        match chars[i] {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            '-' if depth == 0 && i + 1 < chars.len() && chars[i + 1] == '>' => {
                slots.push(trim_slot(&chars, start, i));
                i += 2;
                start = i;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    // [start, len) is the return type — deliberately not a parameter.
    slots
}

/// Trim leading/trailing whitespace from a `[s, e)` char range, in char units.
fn trim_slot(chars: &[char], s: usize, e: usize) -> (usize, usize) {
    let mut a = s;
    let mut b = e;
    while a < b && chars[a].is_whitespace() {
        a += 1;
    }
    while b > a && chars[b - 1].is_whitespace() {
        b -= 1;
    }
    (a, b)
}

// ---- position / span conversion ---------------------------------------
//
// The byte↔line:col primitives (`line_starts`, `position_at`) live in the
// `diagnostics` crate so the CLI renderer and this position mapper share ONE
// implementation. The thin wrappers below adapt `diagnostics::position_at`'s
// `(line, col)` tuple to the LSP `Position` type (which `diagnostics` must not
// depend on — it sits below `tower-lsp`).

/// LSP `Position` (0-based line, UTF-16 character) → byte offset.
fn offset_of(text: &str, pos: Position) -> Option<u32> {
    let starts = diagnostics::line_starts(text);
    let start = *starts.get(pos.line as usize)?;
    let mut utf16 = 0u32;
    let mut byte = start;
    for ch in text[start..].chars() {
        if ch == '\n' || utf16 >= pos.character {
            break;
        }
        utf16 += ch.len_utf16() as u32;
        byte += ch.len_utf8();
    }
    Some(byte as u32)
}

/// byte offset → LSP `Position` (adapts the shared `diagnostics::position_at`).
fn position_at(text: &str, offset: u32) -> Position {
    let (line, character) = diagnostics::position_at(text, offset);
    Position { line, character }
}

/// Span → LSP `Range`, through the shared `diagnostics::span_range` (the same
/// mapping `sky check --format json` uses, so an editor and a CI tool agree).
fn span_to_range(text: &str, span: Span) -> Range {
    let r = diagnostics::span_range(text, span);
    Range {
        start: Position {
            line: r.start.line,
            character: r.start.character,
        },
        end: Position {
            line: r.end.line,
            character: r.end.character,
        },
    }
}

/// Map a structured `diagnostics::Diagnostic` into the LSP JSON shape. The
/// primary label (`labels[0]`) drives the underline `range`; the secondary
/// labels (`labels[1..]`) become `related_information` entries, resolving each
/// span's file (`span.file.index()`) back to its document url + range via
/// `docs` — so a secondary label pointing into a *different* file still links
/// correctly. `docs` is the loaded document set (indexed by module/file id).
///
/// Code actions are NOT driven by `d.suggestion` (never populated) — see
/// `Analysis::code_actions`, which computes from AST/inference like the Haskell
/// server.
///
/// A `WorkspaceEdit` touching a single file `url` with `edits`.
fn ws_edit(url: &Url, edits: Vec<TextEdit>) -> WorkspaceEdit {
    let mut changes = HashMap::new();
    changes.insert(url.clone(), edits);
    WorkspaceEdit {
        changes: Some(changes),
        ..Default::default()
    }
}

/// A `quickfix`-style `CodeAction` carrying a workspace edit.
fn quickfix(title: String, kind: CodeActionKind, edit: WorkspaceEdit) -> CodeActionOrCommand {
    CodeActionOrCommand::CodeAction(CodeAction {
        title,
        kind: Some(kind),
        edit: Some(edit),
        ..Default::default()
    })
}

/// An edit that sorts the import block by module path, or `None` when there are
/// ≤1 imports or they are already sorted. Whole-node source slices are moved
/// verbatim (alias / exposing clauses preserved). Assumes the imports form one
/// contiguous block (the canonical layout).
fn organize_imports_edit(db: &SkyDatabase, module: ModuleId, text: &str) -> Option<TextEdit> {
    let parse = db.module_parse(module);
    let tree = parse.tree();
    let imports: Vec<_> = tree.imports().collect();
    if imports.len() <= 1 {
        return None;
    }
    // (module-path key, byte start, byte end) in source order. A CST import node
    // captures leading trivia (the newline before it), so trim each slice to the
    // real import text — the replacement then preserves the surrounding newlines.
    let items: Vec<(String, u32, u32)> = imports
        .iter()
        .map(|imp| {
            let key = imp
                .name()
                .map(|n| n.syntax().text().to_string())
                .unwrap_or_default();
            let r = imp.syntax().text_range();
            let (s0, e0) = (usize::from(r.start()), usize::from(r.end()));
            let slice = &text[s0..e0];
            let lead = slice.len() - slice.trim_start().len();
            let trail = slice.len() - slice.trim_end().len();
            ((key), (s0 + lead) as u32, (e0 - trail) as u32)
        })
        .collect();
    let mut sorted = items.clone();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    if sorted.iter().map(|t| &t.0).eq(items.iter().map(|t| &t.0)) {
        return None; // already sorted
    }
    let first_start = items.iter().map(|t| t.1).min()?;
    let last_end = items.iter().map(|t| t.2).max()?;
    let new_text = sorted
        .iter()
        .map(|(_, s, e)| text[*s as usize..*e as usize].to_string())
        .collect::<Vec<_>>()
        .join("\n");
    Some(TextEdit {
        range: Range {
            start: position_at(text, first_start),
            end: position_at(text, last_end),
        },
        new_text,
    })
}

/// Where a Go binding is declared. The `.skyi` catalogue beside the
/// `kernel.json` prints one `-- [<effect>] <GoName> : <skyType>` line per
/// binding, and the Sky name is the Go name with its first letter lowered
/// (`Getenv` → `getenv`, `TODO` → `tODO`). Without a `.skyi` (or no matching
/// line), the binding's `"name": "<sky name>"` entry in the `kernel.json`.
fn ffi_binding_location(pkg: &ffi::FfiPackage, name: &str) -> Option<Location> {
    fn lower_first(s: &str) -> String {
        let mut c = s.chars();
        match c.next() {
            Some(f) => f.to_lowercase().chain(c).collect(),
            None => String::new(),
        }
    }
    let line_loc = |path: &Path, line: usize, start: usize, len: usize| -> Option<Location> {
        Some(Location {
            uri: Url::from_file_path(path).ok()?,
            range: Range {
                start: Position {
                    line: line as u32,
                    character: start as u32,
                },
                end: Position {
                    line: line as u32,
                    character: (start + len) as u32,
                },
            },
        })
    };
    let dir = pkg.kernel_json.parent()?;
    let slug = pkg
        .kernel_json
        .file_name()?
        .to_str()?
        .strip_suffix(".kernel.json")?;
    let skyi = dir.join(format!("{slug}.skyi"));
    if let Ok(text) = std::fs::read_to_string(&skyi) {
        for (i, l) in text.lines().enumerate() {
            let Some(rest) = l.strip_prefix("-- [") else {
                continue;
            };
            let Some((_, decl)) = rest.split_once("] ") else {
                continue;
            };
            let Some((go_name, _)) = decl.split_once(" : ") else {
                continue;
            };
            if lower_first(go_name) == name {
                let col = l.len() - decl.len();
                return line_loc(&skyi, i, col, go_name.len());
            }
        }
    }
    let text = std::fs::read_to_string(&pkg.kernel_json).ok()?;
    let needle = format!("\"name\": \"{name}\"");
    text.lines().enumerate().find_map(|(i, l)| {
        let col = l.find(&needle)?;
        line_loc(&pkg.kernel_json, i, col, needle.len())
    })
}

/// Keep only the CAUSE when a naming error makes the other errors its
/// consequence, exactly as `sky check` does (`project::build`, the cause gates
/// before the type gate). Under an ambiguous name (`[E1012]`) or an opaque
/// type's constructors asked for by `exposing (T(..))` (`[E1013]`) the resolver
/// still hands the checker one candidate, so a type or arity error at the use
/// (`[E2007]` "declared as 0-arg") is noise about a binding the user never
/// chose; the CLI prints only the cause. Under a dangling export (`[E1015]`)
/// the CLI prints the naming band only. Warnings and hints stay.
fn cause_errors_only(ds: &mut Vec<diagnostics::Diagnostic>) {
    let is_err = |d: &diagnostics::Diagnostic| d.severity == diagnostics::Severity::Error;
    let has = |code: &str, ds: &[diagnostics::Diagnostic]| {
        ds.iter().any(|d| is_err(d) && d.code.0 == code)
    };
    let keep: fn(&str) -> bool = if has("E1012", ds) || has("E1013", ds) || has("E1017", ds) {
        |c| c == "E0001" || c == "E1012" || c == "E1013" || c == "E1017"
    } else if has("E1015", ds) {
        |c| c == "E0001" || c.starts_with("E1")
    } else {
        return;
    };
    ds.retain(|d| !is_err(d) || keep(&d.code.0));
}

/// The editor text of a diagnostic: its message, then the fix hint the CLI
/// prints as `Try: …`. Many v0.27.0 hints (the FFI `Result`, a stale FFI
/// surface, a builder config key, a secret, a cast, a checked combinator) live
/// only in `suggestion`, and each ends with its `see docs/migration/v0.27.md#…`
/// link. The hint goes in the message itself because every editor renders the
/// message, while `relatedInformation` needs a location and `codeDescription`
/// an absolute URL.
fn lsp_message(d: &diagnostics::Diagnostic) -> String {
    match d.suggestion.as_deref().map(str::trim) {
        Some(s) if !s.is_empty() => format!("{}\n\nTry: {s}", d.message),
        _ => d.message.clone(),
    }
}

fn to_lsp_diag(docs: &[Doc], text: &str, d: &diagnostics::Diagnostic) -> Diagnostic {
    let range = d
        .labels
        .first()
        .map(|l| span_to_range(text, l.span))
        .unwrap_or(Range {
            start: Position {
                line: 0,
                character: 0,
            },
            end: Position {
                line: 0,
                character: 0,
            },
        });
    let severity = match d.severity {
        diagnostics::Severity::Error => DiagnosticSeverity::ERROR,
        diagnostics::Severity::Warning => DiagnosticSeverity::WARNING,
        diagnostics::Severity::Info => DiagnosticSeverity::INFORMATION,
    };
    // Secondary labels → related information (each resolved to its own file).
    let related: Vec<DiagnosticRelatedInformation> = d
        .labels
        .iter()
        .skip(1)
        .filter_map(|l| {
            let doc = docs.get(l.span.file.index() as usize)?;
            Some(DiagnosticRelatedInformation {
                location: Location {
                    uri: doc.url.clone(),
                    range: span_to_range(&doc.text, l.span),
                },
                message: l.message.clone(),
            })
        })
        .collect();
    let related_information = if related.is_empty() {
        None
    } else {
        Some(related)
    };
    Diagnostic {
        range,
        severity: Some(severity),
        code: Some(tower_lsp::lsp_types::NumberOrString::String(
            d.code.0.clone(),
        )),
        message: lsp_message(d),
        source: Some("sky".to_string()),
        related_information,
        ..Default::default()
    }
}

// ---- completion context -----------------------------------------------

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Split a `<receiver>.<partial>` completion context out of the text before the
/// cursor. `Some((receiver, partial))` when the cursor sits after `receiver.`.
fn split_qualified(before: &str) -> Option<(String, String)> {
    let bytes = before.as_bytes();
    let mut i = bytes.len();
    while i > 0 && is_ident_byte(bytes[i - 1]) {
        i -= 1;
    }
    let partial = before[i..].to_string();
    if i == 0 || bytes[i - 1] != b'.' {
        return None;
    }
    let dot = i - 1;
    let mut j = dot;
    while j > 0 && is_ident_byte(bytes[j - 1]) {
        j -= 1;
    }
    let recv = &before[j..dot];
    if recv.is_empty() {
        return None;
    }
    Some((recv.to_string(), partial))
}

// ---- module loading helpers -------------------------------------------

fn module_name(parse: &syntax::Parse, path: Option<&str>) -> String {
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
    path.and_then(|p| Path::new(p).file_stem().and_then(|s| s.to_str()))
        .unwrap_or("Main")
        .to_string()
}

/// Every Sky file a project contributes to the LSP, in load order, each with
/// whether it is a dependency's: the fetched `.skydeps/` packages and the local
/// path dependencies first (through the build's own enumerator), then the
/// project's `src/` and `tests/`.
///
/// **Order is load-bearing.** A project module loaded after a same-named
/// dependency module overrides it, never the reverse.
fn project_files(root: &Path) -> Vec<(PathBuf, bool)> {
    let mut out: Vec<(PathBuf, bool)> = project::enumerate_dependency_files(root)
        .into_iter()
        .map(|p| (p, true))
        .collect();
    for sub in ["src", "tests"] {
        let mut files = Vec::new();
        collect_sky(&root.join(sub), &mut files);
        out.extend(files.into_iter().map(|p| (p, false)));
    }
    out
}

fn collect_sky(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    for path in entries {
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if matches!(
            name,
            "sky-out" | ".skycache" | ".skydeps" | "node_modules" | ".git"
        ) {
            continue;
        }
        if path.is_dir() {
            collect_sky(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("sky") {
            out.push(path);
        }
    }
}

/// Whether a `[dependencies]` entry `dep` (a git import path like `foo` or
/// `github.com/org/mylib`) plausibly provides the Sky module named by a Foreign
/// `import` path. Since an UNfetched dep's source can't be read to learn its real
/// module names, this matches heuristically: the import's last dotted segment
/// equals (case-insensitively) the dep's last `/`-segment, OR the whole import
/// path equals the dep path. So `import Mylib` matches `github.com/org/mylib`,
/// and `import Foo` matches `foo` — the module a `sky add` produces.
/// The source text of a value def's DECLARED type annotation, whitespace-
/// normalised (a multi-line signature collapses to one line). `None` for an
/// unannotated def. Reading the annotation's CST text preserves the type
/// ALIASES the user wrote — the `ty` layer expands them eagerly, so `value_sig`
/// can't recover the alias name.
fn declared_anno_text(db: &dyn SkyDb, d: DefId) -> Option<String> {
    let loc = db.def_loc(d)?;
    let want = loc.name.as_str();
    for decl in db.module_parse(loc.module).tree().decls() {
        if let ast::Decl::TypeAnno(a) = decl {
            let matches = a.name().map(|t| t.text().to_string());
            if matches.as_deref() == Some(want) {
                let ty = a.ty()?;
                let text = ty.syntax().text().to_string();
                let normalised = text.split_whitespace().collect::<Vec<_>>().join(" ");
                return (!normalised.is_empty()).then_some(normalised);
            }
        }
    }
    None
}

fn dep_matches_import(dep: &str, import_path: &str) -> bool {
    // Normalise a slug/module segment for the common repo↔module conventions:
    // lowercase, drop a leading `sky-`/`sky_` (the `sky-<name>` repo → `<Name>`
    // module convention, e.g. `sky-tailwind` → `Tailwind`), and strip `-`/`_`
    // separators (`my-utils` → `myutils`). Purely for the unfetched-dep HINT, so
    // a heuristic match is fine — it never gates resolution or a hard diagnostic.
    fn norm(s: &str) -> String {
        let lower = s.to_ascii_lowercase();
        let core = lower
            .strip_prefix("sky-")
            .or_else(|| lower.strip_prefix("sky_"))
            .unwrap_or(&lower);
        core.chars().filter(|c| c.is_ascii_alphanumeric()).collect()
    }
    if dep.eq_ignore_ascii_case(import_path) {
        return true;
    }
    let dep_last = norm(dep.rsplit('/').next().unwrap_or(dep));
    if dep_last.is_empty() {
        return false;
    }
    // Match the dep against the import's FIRST or LAST dotted segment, so both
    // `import Tailwind` and `import Tailwind.Spacing` map to `sky-tailwind`.
    let imp_first = norm(import_path.split('.').next().unwrap_or(import_path));
    let imp_last = norm(import_path.rsplit('.').next().unwrap_or(import_path));
    dep_last == imp_first || dep_last == imp_last
}

#[cfg(test)]
mod dep_match_tests {
    use super::dep_matches_import;
    #[test]
    fn sky_prefix_and_segments() {
        // the `sky-<name>` repo convention → `<Name>` module
        assert!(dep_matches_import(
            "github.com/anzellai/sky-tailwind",
            "Tailwind"
        ));
        assert!(dep_matches_import(
            "github.com/anzellai/sky-tailwind",
            "Tailwind.Spacing"
        ));
        // plain + separator conventions
        assert!(dep_matches_import("github.com/x/my-utils", "MyUtils"));
        assert!(dep_matches_import("github.com/x/widgets", "Widgets"));
        // non-matches must not false-fire the hint
        assert!(!dep_matches_import("github.com/x/sky-tailwind", "Router"));
    }
}

/// The newest modification time anywhere under `<proj>/.skydeps/` +
/// `<proj>/sky-ffi/` (recursively), or `None` when neither tree exists. Used as
/// a cheap change-detector: a mid-session `sky add`/`install`/`update` rewrites
/// files under one of these trees, advancing the max mtime, which triggers an
/// LSP reload. Directory mtimes are included so an added/removed file (which may
/// not itself be newer than an existing sibling) is still detected via its parent
/// dir's touch.
fn newest_dep_mtime(proj: &Path) -> Option<std::time::SystemTime> {
    let mut newest: Option<std::time::SystemTime> = None;
    for sub in [".skydeps", "sky-ffi"] {
        walk_mtime(&proj.join(sub), &mut newest);
    }
    newest
}

fn walk_mtime(dir: &Path, newest: &mut Option<std::time::SystemTime>) {
    let Ok(md) = std::fs::metadata(dir) else {
        return;
    };
    if let Ok(m) = md.modified() {
        if newest.map(|n| m > n).unwrap_or(true) {
            *newest = Some(m);
        }
    }
    if !md.is_dir() {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        walk_mtime(&entry.path(), newest);
    }
}

/// A stable fs-path key for a `file://` url (canonical where possible).
fn url_key(url: &Url) -> Option<String> {
    let path = url.to_file_path().ok()?;
    let canon = std::fs::canonicalize(&path).unwrap_or(path);
    Some(canon.to_string_lossy().into_owned())
}

/// Locate `sky-stdlib`: `SKY_STDLIB_DIR` env wins; else search upward from
/// `root` (and the cwd) for a `sky-stdlib` directory.
fn stdlib_dir(root: Option<&Path>) -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("SKY_STDLIB_DIR") {
        let p = PathBuf::from(dir);
        if p.is_dir() {
            return Some(p);
        }
    }
    // Resolve via the same asset root the compiler uses: the on-disk repo tree
    // when editing inside the compiler repo (byte-identical dev path), otherwise
    // the embedded stdlib materialised to a cache dir. Without this fallback a
    // real user project — which has no `sky-stdlib/` on disk — would load no
    // stdlib, so hover/completion/types on `String`, `List`, `Std.*`, … would
    // all come back empty.
    let start = root
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok())?;
    project::assets_root_for(&start).map(|r| r.join("sky-stdlib"))
}

/// The bind line whose `<-` is at `off` (docs/design/let-bind-lines.md §7).
/// Hover text for the module name of an `import` at `off`: the module and its
/// stability tier (`docs/policy/stability.md`, #292). `None` off an import
/// name, and for a module that states no tier (a project module).
fn import_tier_markdown(db: &dyn SkyDb, parse: &syntax::Parse, off: u32) -> Option<String> {
    for imp in parse.tree().imports() {
        let Some(n) = imp.name() else {
            continue;
        };
        let r = n.syntax().text_range();
        if off < u32::from(r.start()) || off > u32::from(r.end()) {
            continue;
        }
        let name = n.text();
        let id = db.module_by_name(&name)?;
        let src = db.module_parse(id).syntax().to_string();
        let tier = project::module_tier(&src)?;
        return Some(format!(
            "```sky\nmodule {name}\n```\n\n{}",
            project::tier_note(tier)
        ));
    }
    None
}

fn bind_at(resolved: &ResolveResult, off: u32) -> Option<&hir::BindOcc> {
    resolved.bind_occs.iter().find(|b| contains(b.span, off))
}

/// The `andThen` the type checker chose for bind line `b` (the check path's
/// choice, `TyDb::bind_elaboration_of`). `None` when the checker refused it.
fn chosen_and_then(db: &dyn TyDb, module: ModuleId, b: &hir::BindOcc) -> Option<DefId> {
    match db.bind_elaboration_of(module, b.owner).choice(b.call)? {
        Res::Def(d) => Some(*d),
        _ => None,
    }
}
