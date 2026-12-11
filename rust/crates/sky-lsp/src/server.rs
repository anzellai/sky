//! `sky-lsp` — the `tower-lsp` transport over the `crate::Analysis` engine
//! (doc 10). This binary is *thin*: it owns a shared source db behind one async
//! mutex and answers each request by running a query — no fixpoint loop, no
//! background `sky check` thread, no externals timeout (L1/L2). All the analysis
//! lives in the library (`lib.rs`) so it is testable without a client.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::task::{Context, Poll};
use std::time::Duration;

use crate::Analysis;
use tokio::sync::{Mutex, Notify};
use tower_lsp::jsonrpc::{Request, Result};
use tower_lsp::lsp_types::*;
use tower_lsp::{Client, LanguageServer, LspService, Server};

/// Quiet window before a `didChange` publishes diagnostics. Rapid edits inside
/// this window coalesce into ONE publish (the newest generation wins); a
/// superseded generation's delayed publish is dropped. Only publish *timing*
/// changes — diagnostic content is exactly what a synchronous publish produced.
const DEBOUNCE_MS: u64 = 200;

/// How often the server compares the files it read from disk (project modules,
/// `.skydeps/` packages, local path dependencies, `sky-ffi/`) with the disk.
/// An edit made outside the editor (another editor, `sky update`, `git pull`)
/// reaches hover, completion and diagnostics within this time, with no restart
/// and no editor support needed (#206). A client that supports
/// `workspace/didChangeWatchedFiles` is told at once as well.
const DISK_POLL_MS: u64 = 1000;

struct Backend {
    client: Client,
    /// The one piece of state: the analysis engine (source db + open docs).
    analysis: Arc<Mutex<Analysis>>,
    /// Per-document monotonic edit generation. Each `didChange` bumps its
    /// document's counter and spawns a delayed publish that fires only if its
    /// captured generation is STILL the latest — so a stale (superseded) publish
    /// for an older edit is dropped, and a keystroke burst yields one publish.
    gens: Arc<StdMutex<HashMap<Url, u64>>>,
    /// Whether the client can register file watchers for us
    /// (`workspace.didChangeWatchedFiles.dynamicRegistration`).
    watch_files: AtomicBool,
    /// Set once the disk poll task runs, so a second `initialized` starts none.
    polling: AtomicBool,
}

/// Publish the diagnostics of EVERY open document. An edit to one module can
/// change the diagnostics of every module that imports it, so a change never
/// republishes only the edited document (#206).
async fn publish_open(client: &Client, analysis: &Mutex<Analysis>) {
    let batch: Vec<(Url, Vec<Diagnostic>)> = {
        let a = analysis.lock().await;
        a.open_urls()
            .into_iter()
            .map(|u| {
                let d = a.diagnostics(&u);
                (u, d)
            })
            .collect()
    };
    for (uri, diags) in batch {
        client.publish_diagnostics(uri, diags, None).await;
    }
}

impl Backend {
    async fn publish_all(&self) {
        publish_open(&self.client, &self.analysis).await;
    }

    /// Compare the files read from disk with the disk, and republish when one
    /// changed.
    async fn refresh(&self) {
        let changed = {
            let mut a = self.analysis.lock().await;
            a.refresh_from_disk()
        };
        if changed {
            self.publish_all().await;
        }
    }
}

#[tower_lsp::async_trait]
impl LanguageServer for Backend {
    async fn initialize(&self, params: InitializeParams) -> Result<InitializeResult> {
        // Prefer the deprecated `root_uri`, but fall back to `workspaceFolders`
        // (what modern clients — Helix included — send). Without this a client
        // that only sends workspaceFolders would leave the LSP with no root.
        let root: Option<PathBuf> = params
            .root_uri
            .as_ref()
            .and_then(|u| u.to_file_path().ok())
            .or_else(|| {
                params
                    .workspace_folders
                    .as_ref()
                    .and_then(|fs| fs.first())
                    .and_then(|f| f.uri.to_file_path().ok())
            });
        let dynamic_watch = params
            .capabilities
            .workspace
            .as_ref()
            .and_then(|w| w.did_change_watched_files.as_ref())
            .and_then(|c| c.dynamic_registration)
            .unwrap_or(false);
        self.watch_files.store(dynamic_watch, Ordering::SeqCst);
        {
            let mut a = self.analysis.lock().await;
            a.load_stdlib(root.as_deref());
            if let Some(r) = &root {
                a.load_project(r);
            }
        }
        Ok(InitializeResult {
            server_info: Some(ServerInfo {
                name: "sky-lsp".into(),
                version: Some("1.0.0".into()),
            }),
            capabilities: ServerCapabilities {
                text_document_sync: Some(TextDocumentSyncCapability::Options(
                    TextDocumentSyncOptions {
                        open_close: Some(true),
                        change: Some(TextDocumentSyncKind::FULL),
                        save: Some(TextDocumentSyncSaveOptions::Supported(true)),
                        ..Default::default()
                    },
                )),
                hover_provider: Some(HoverProviderCapability::Simple(true)),
                definition_provider: Some(OneOf::Left(true)),
                declaration_provider: Some(DeclarationCapability::Simple(true)),
                completion_provider: Some(CompletionOptions {
                    trigger_characters: Some(vec![".".into()]),
                    ..Default::default()
                }),
                references_provider: Some(OneOf::Left(true)),
                workspace_symbol_provider: Some(OneOf::Left(true)),
                document_highlight_provider: Some(OneOf::Left(true)),
                rename_provider: Some(OneOf::Right(RenameOptions {
                    prepare_provider: Some(true),
                    work_done_progress_options: Default::default(),
                })),
                document_symbol_provider: Some(OneOf::Left(true)),
                document_formatting_provider: Some(OneOf::Left(true)),
                inlay_hint_provider: Some(OneOf::Left(true)),
                code_action_provider: Some(CodeActionProviderCapability::Options(
                    CodeActionOptions {
                        code_action_kinds: Some(vec![
                            CodeActionKind::QUICKFIX,
                            CodeActionKind::SOURCE_ORGANIZE_IMPORTS,
                        ]),
                        work_done_progress_options: Default::default(),
                        resolve_provider: Some(false),
                    },
                )),
                signature_help_provider: Some(SignatureHelpOptions {
                    trigger_characters: Some(vec!["(".into(), ",".into()]),
                    retrigger_characters: Some(vec![",".into()]),
                    work_done_progress_options: Default::default(),
                }),
                semantic_tokens_provider: Some(
                    SemanticTokensServerCapabilities::SemanticTokensOptions(
                        SemanticTokensOptions {
                            legend: crate::semantic_legend(),
                            full: Some(SemanticTokensFullOptions::Bool(true)),
                            range: Some(false),
                            work_done_progress_options: Default::default(),
                        },
                    ),
                ),
                ..Default::default()
            },
        })
    }

    async fn initialized(&self, _: InitializedParams) {
        self.client
            .log_message(MessageType::INFO, "sky-lsp ready")
            .await;
        if self.watch_files.load(Ordering::SeqCst) {
            let watchers = ["**/*.sky", "**/sky.toml", "**/*.kernel.json"]
                .into_iter()
                .map(|g| FileSystemWatcher {
                    glob_pattern: GlobPattern::String(g.into()),
                    kind: None,
                })
                .collect();
            let options = DidChangeWatchedFilesRegistrationOptions { watchers };
            if let Ok(opts) = serde_json::to_value(options) {
                let _ = self
                    .client
                    .register_capability(vec![Registration {
                        id: "sky-watched-files".into(),
                        method: "workspace/didChangeWatchedFiles".into(),
                        register_options: Some(opts),
                    }])
                    .await;
            }
        }
        // The disk poll: a library edited outside the editor needs no restart,
        // whatever the client supports (#206). Files watched outside the
        // workspace (a path dependency in a sibling directory) are covered too.
        if !self.polling.swap(true, Ordering::SeqCst) {
            let client = self.client.clone();
            let analysis = self.analysis.clone();
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_millis(DISK_POLL_MS)).await;
                    let changed = {
                        let mut a = analysis.lock().await;
                        a.refresh_from_disk()
                    };
                    if changed {
                        publish_open(&client, &analysis).await;
                    }
                }
            });
        }
    }

    async fn shutdown(&self) -> Result<()> {
        Ok(())
    }

    async fn did_open(&self, params: DidOpenTextDocumentParams) {
        let uri = params.text_document.uri.clone();
        {
            let mut a = self.analysis.lock().await;
            // Load the stdlib + this file's project, resolved from the file path
            // itself — so hover/completion/goto work regardless of how the client
            // chose the workspace root, and even for a project outside the
            // compiler repo (embedded stdlib).
            if let Ok(path) = uri.to_file_path() {
                a.ensure_project_for(&path);
            }
            a.open_document(uri, params.text_document.text);
        }
        self.publish_all().await;
    }

    async fn did_save(&self, _: DidSaveTextDocumentParams) {
        // The saved file is open (its text is already current); a save often
        // comes with other files written (a formatter, a code generator).
        self.refresh().await;
    }

    async fn did_close(&self, params: DidCloseTextDocumentParams) {
        let uri = params.text_document.uri;
        {
            let mut a = self.analysis.lock().await;
            a.close_document(&uri);
        }
        // A closed document's diagnostics are no longer kept up to date, so
        // they are cleared rather than left to go stale.
        self.client.publish_diagnostics(uri, Vec::new(), None).await;
        self.publish_all().await;
    }

    async fn did_change_watched_files(&self, _: DidChangeWatchedFilesParams) {
        self.refresh().await;
    }

    async fn did_change(&self, params: DidChangeTextDocumentParams) {
        let uri = params.text_document.uri.clone();
        // FULL sync: the last content change is the whole buffer. Apply it
        // IMMEDIATELY (before any await on the publish) so hover/completion/goto
        // on the next request already see the fresh text — only the diagnostics
        // publish is debounced.
        if let Some(change) = params.content_changes.into_iter().next_back() {
            let mut a = self.analysis.lock().await;
            // The checker reads the Go-FFI surface of the edited document's
            // project (a no-op when it is already the active one).
            if let Ok(path) = uri.to_file_path() {
                a.activate_ffi_for(&path);
            }
            a.open_document(uri.clone(), change.text);
        }
        // Bump this document's generation and capture it for the delayed publish.
        let my_gen = {
            let mut g = self.gens.lock().unwrap();
            let e = g.entry(uri.clone()).or_insert(0);
            *e += 1;
            *e
        };
        // Debounced, version-guarded publish. After the quiet window, publish
        // only if no newer edit superseded this generation; otherwise the stale
        // publish is dropped. Diagnostics are computed from the (always-latest)
        // analysis state, so a surviving publish reflects the newest edit.
        let client = self.client.clone();
        let analysis = self.analysis.clone();
        let gens = self.gens.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(DEBOUNCE_MS)).await;
            // Superseded by a later edit while we slept → drop this publish.
            if gens.lock().unwrap().get(&uri).copied() != Some(my_gen) {
                return;
            }
            // Every open document: the edited module may be imported by them.
            publish_open(&client, &analysis).await;
        });
    }

    async fn hover(&self, params: HoverParams) -> Result<Option<Hover>> {
        let p = params.text_document_position_params;
        let a = self.analysis.lock().await;
        Ok(a.hover(&p.text_document.uri, p.position))
    }

    async fn goto_definition(
        &self,
        params: GotoDefinitionParams,
    ) -> Result<Option<GotoDefinitionResponse>> {
        let p = params.text_document_position_params;
        let a = self.analysis.lock().await;
        Ok(a.goto(&p.text_document.uri, p.position)
            .map(GotoDefinitionResponse::Scalar))
    }

    /// `textDocument/declaration` — for Sky, a symbol's declaration IS its
    /// definition (no forward-declare / header split), so this delegates to the
    /// exact engine resolution `goto_definition` uses. Advertised via
    /// `declaration_provider`; without this method a client's request would get
    /// `method_not_found` (the tower-lsp default), a protocol bug.
    async fn goto_declaration(
        &self,
        params: request::GotoDeclarationParams,
    ) -> Result<Option<request::GotoDeclarationResponse>> {
        let p = params.text_document_position_params;
        let a = self.analysis.lock().await;
        Ok(a.goto(&p.text_document.uri, p.position)
            .map(request::GotoDeclarationResponse::Scalar))
    }

    async fn completion(&self, params: CompletionParams) -> Result<Option<CompletionResponse>> {
        let p = params.text_document_position;
        let a = self.analysis.lock().await;
        let items = a.completion(&p.text_document.uri, p.position);
        Ok(Some(CompletionResponse::Array(items)))
    }

    async fn references(&self, params: ReferenceParams) -> Result<Option<Vec<Location>>> {
        let p = params.text_document_position;
        let include_decl = params.context.include_declaration;
        let a = self.analysis.lock().await;
        Ok(Some(a.references(
            &p.text_document.uri,
            p.position,
            include_decl,
        )))
    }

    async fn symbol(
        &self,
        params: WorkspaceSymbolParams,
    ) -> Result<Option<Vec<SymbolInformation>>> {
        let a = self.analysis.lock().await;
        Ok(Some(a.workspace_symbol(&params.query)))
    }

    async fn document_highlight(
        &self,
        params: DocumentHighlightParams,
    ) -> Result<Option<Vec<DocumentHighlight>>> {
        let p = params.text_document_position_params;
        let a = self.analysis.lock().await;
        Ok(Some(a.document_highlight(&p.text_document.uri, p.position)))
    }

    async fn prepare_rename(
        &self,
        params: TextDocumentPositionParams,
    ) -> Result<Option<PrepareRenameResponse>> {
        let a = self.analysis.lock().await;
        Ok(a.prepare_rename(&params.text_document.uri, params.position))
    }

    async fn rename(&self, params: RenameParams) -> Result<Option<WorkspaceEdit>> {
        let p = params.text_document_position;
        let a = self.analysis.lock().await;
        Ok(a.rename(&p.text_document.uri, p.position, &params.new_name))
    }

    async fn document_symbol(
        &self,
        params: DocumentSymbolParams,
    ) -> Result<Option<DocumentSymbolResponse>> {
        let a = self.analysis.lock().await;
        let syms = a.document_symbols(&params.text_document.uri);
        Ok(Some(DocumentSymbolResponse::Nested(syms)))
    }

    async fn semantic_tokens_full(
        &self,
        params: SemanticTokensParams,
    ) -> Result<Option<SemanticTokensResult>> {
        let a = self.analysis.lock().await;
        Ok(a.semantic_tokens(&params.text_document.uri))
    }

    async fn formatting(&self, params: DocumentFormattingParams) -> Result<Option<Vec<TextEdit>>> {
        let a = self.analysis.lock().await;
        Ok(a.formatting(&params.text_document.uri))
    }

    async fn inlay_hint(&self, params: InlayHintParams) -> Result<Option<Vec<InlayHint>>> {
        let a = self.analysis.lock().await;
        Ok(Some(a.inlay_hints(&params.text_document.uri, params.range)))
    }

    async fn code_action(&self, params: CodeActionParams) -> Result<Option<CodeActionResponse>> {
        let a = self.analysis.lock().await;
        Ok(Some(a.code_actions(
            &params.text_document.uri,
            params.range,
            &params.context,
        )))
    }

    async fn signature_help(&self, params: SignatureHelpParams) -> Result<Option<SignatureHelp>> {
        let p = params.text_document_position_params;
        let a = self.analysis.lock().await;
        Ok(a.signature_help(&p.text_document.uri, p.position))
    }
}

/// The service the transport drives, with one addition: it notices the `exit`
/// notification. tower-lsp's `serve` only ends when stdin closes or when the
/// NEXT message after `exit` finds the service gone, so a client that sends
/// `exit` and keeps the pipe open (the spec does not require it to close it)
/// left the server running.
struct ExitWatch<S> {
    inner: S,
    exited: Arc<Notify>,
    /// Set when the `shutdown` request arrives. The exit code after `exit`
    /// depends on it (LSP spec: 0 after a `shutdown`, 1 without one). It is
    /// set here, in arrival order, not in the async handler, which may run
    /// after an `exit` the client sent right behind it.
    shut_down: Arc<AtomicBool>,
}

impl<S> tower_service::Service<Request> for ExitWatch<S>
where
    S: tower_service::Service<Request>,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = S::Future;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<std::result::Result<(), S::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: Request) -> S::Future {
        if req.method() == "shutdown" {
            self.shut_down.store(true, Ordering::SeqCst);
        }
        let is_exit = req.method() == "exit";
        let fut = self.inner.call(req);
        if is_exit {
            // A stored permit: `run` sees it even if it is not waiting yet.
            self.exited.notify_one();
        }
        fut
    }
}

/// Serve LSP over stdio and return the process exit code: 0 after `shutdown`
/// then `exit`, 1 after an `exit` with no `shutdown` before it (LSP spec), and
/// 0 when the client closes stdin.
///
/// The caller must end the process with that code rather than go on to more
/// work: the tokio stdin reader is a blocking thread parked in `read(2)`, and
/// dropping the runtime waits for it. The runtime is therefore shut down in
/// the background, which does not wait for that thread.
pub fn run() -> i32 {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("sky-lsp: failed to start tokio runtime");
    let shut_down = Arc::new(AtomicBool::new(false));
    let exited = Arc::new(Notify::new());
    let got_exit = rt.block_on(async {
        let stdin = tokio::io::stdin();
        let stdout = tokio::io::stdout();
        let (service, socket) = LspService::new(|client| Backend {
            client,
            analysis: Arc::new(Mutex::new(Analysis::new())),
            gens: Arc::new(StdMutex::new(HashMap::new())),
            watch_files: AtomicBool::new(false),
            polling: AtomicBool::new(false),
        });
        let service = ExitWatch {
            inner: service,
            exited: exited.clone(),
            shut_down: shut_down.clone(),
        };
        tokio::select! {
            _ = Server::new(stdin, stdout, socket).serve(service) => false,
            _ = exited.notified() => true,
        }
    });
    rt.shutdown_background();
    if got_exit && !shut_down.load(Ordering::SeqCst) {
        1
    } else {
        0
    }
}
