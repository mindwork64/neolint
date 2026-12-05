//! Language Server Protocol adapter for the existing NeoLint analysis API.
//!
//! The server deliberately owns no parser or semantic rules. Each open LSL
//! document is prepared through [`AnalysisRun`] and analyzed through
//! [`crate::source::AnalysisUnit::analyze_with_config`], the same configured entry point used
//! by library consumers.

mod incremental;

use crate::ast::reuse::ReuseSource;
use crate::ast::TopLevel;
use crate::ast_semantic::scopes::{type_name, ScopeTree, Symbol, SymbolKind};
use crate::builtins::{self, Signature};
use crate::cancellation::AnalysisCancellationToken;
use crate::config::LintConfig;
use crate::diagnostic::{Severity, Span};
use crate::engine::{AnalysisEngine, EngineAnalysisOptions};
use crate::fix::{Fix, FixSafety};
use crate::pipeline::{AnalysisRun, CancellableSetupError};
use crate::preprocessor::PreprocessSettings;
use crate::project::ProjectManifest;
use crate::source::manager::{normalize_lexical_path, normalize_local_path};
use crate::source::unit::{AstAnalysisProduct, CancellableAnalysisError};
use crate::source::{SourceFile, SourceFileKind, SourceSpan};
use crossbeam_channel::{select, Receiver, Sender};
use incremental::{
    incremental_ast_reuse_enabled, log_analysis, AstCacheEnvironment, IncrementalAstCache,
};
use lsp_server::{Connection, Message, Notification, Response, ResponseError};
use lsp_types::{
    CodeAction, CodeActionKind, CodeActionOptions, CodeActionOrCommand, CodeActionParams,
    CodeActionProviderCapability, CompletionItem, CompletionItemKind, CompletionOptions,
    CompletionResponse, CompletionTextEdit, CreateFilesParams, DeleteFilesParams,
    Diagnostic as LspDiagnostic, DiagnosticRelatedInformation, DiagnosticSeverity,
    DidChangeWorkspaceFoldersParams, DocumentChanges, FileOperationFilter, FileOperationPattern,
    FileOperationRegistrationOptions, Hover, HoverContents, HoverProviderCapability,
    InitializeParams, InsertTextFormat, Location, MarkupContent, MarkupKind, MessageType, OneOf,
    OptionalVersionedTextDocumentIdentifier, Position, PublishDiagnosticsParams, Range,
    RenameFilesParams, ServerCapabilities, SymbolInformation, SymbolKind as LspSymbolKind,
    TextDocumentEdit, TextDocumentPositionParams, TextDocumentSyncCapability, TextDocumentSyncKind,
    TextDocumentSyncOptions, TextEdit, Url, WorkspaceEdit,
    WorkspaceFileOperationsServerCapabilities, WorkspaceFolder, WorkspaceFoldersServerCapabilities,
    WorkspaceServerCapabilities, WorkspaceSymbolParams,
};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::error::Error;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

const SERVER_NAME: &str = "NeoLint";
const MAX_PROJECT_ROOTS: usize = 128;
const MAX_PROJECT_MANIFEST_BYTES: u64 = 256 * 1024;
const MAX_PROJECT_ROOT_BYTES: u64 = 2 * 1024 * 1024;
const MAX_PROJECT_ROOT_TOTAL_BYTES: u64 = 32 * 1024 * 1024;
const MAX_SYMBOLS_PER_ROOT: usize = 4_096;
const MAX_WORKSPACE_SYMBOL_RESULTS: usize = 2_000;
const MAX_WORKSPACE_SYMBOL_SCAN: usize = 100_000;

/// Run the NeoLint language server over standard input/output.
///
/// Standard output is reserved for LSP frames. Logs and fatal errors go to
/// standard error so they cannot corrupt the JSON-RPC transport.
pub fn run_stdio() -> Result<(), Box<dyn Error + Send + Sync>> {
    let (connection, io_threads) = Connection::stdio();
    let (initialize_id, initialize_value) = connection.initialize_start()?;
    let initialize_params: InitializeParams = serde_json::from_value(initialize_value)?;
    let options =
        LspInitializationOptions::from_value(initialize_params.initialization_options.clone());
    let workspace_folders = initial_workspace_folders(&initialize_params);
    let known_workspace_folders = workspace_folders
        .iter()
        .filter_map(|folder| folder.uri.to_file_path().ok())
        .map(|path| normalize_path(&path))
        .collect();

    let file_operations = FileOperationRegistrationOptions {
        filters: vec![FileOperationFilter {
            scheme: Some("file".to_owned()),
            pattern: FileOperationPattern {
                glob: "**/*".to_owned(),
                // Omit matches to subscribe to both file and folder operations.
                matches: None,
                options: None,
            },
        }],
    };
    let completion_snippet_support = initialize_params
        .capabilities
        .text_document
        .as_ref()
        .and_then(|text_document| text_document.completion.as_ref())
        .and_then(|completion| completion.completion_item.as_ref())
        .and_then(|item| item.snippet_support)
        .unwrap_or(false);
    let code_action_capabilities = initialize_params
        .capabilities
        .text_document
        .as_ref()
        .and_then(|text_document| text_document.code_action.as_ref());
    let code_action_quickfix_support = code_action_capabilities
        .and_then(|capabilities| capabilities.code_action_literal_support.as_ref())
        .is_some_and(|literal| {
            literal
                .code_action_kind
                .value_set
                .iter()
                .any(|kind| kind == "quickfix")
        });
    let code_action_is_preferred_support = code_action_capabilities
        .and_then(|capabilities| capabilities.is_preferred_support)
        .unwrap_or(false);
    let workspace_edit_document_changes = initialize_params
        .capabilities
        .workspace
        .as_ref()
        .and_then(|workspace| workspace.workspace_edit.as_ref())
        .and_then(|edit| edit.document_changes)
        .unwrap_or(false);
    let client_file_operations = initialize_params
        .capabilities
        .workspace
        .as_ref()
        .and_then(|workspace| workspace.file_operations.as_ref());
    let server_file_operations =
        client_file_operations.map(|client| WorkspaceFileOperationsServerCapabilities {
            did_create: client
                .did_create
                .unwrap_or(false)
                .then(|| file_operations.clone()),
            did_rename: client
                .did_rename
                .unwrap_or(false)
                .then(|| file_operations.clone()),
            did_delete: client
                .did_delete
                .unwrap_or(false)
                .then(|| file_operations.clone()),
            ..Default::default()
        });
    let client_supports_workspace_folders = initialize_params
        .capabilities
        .workspace
        .as_ref()
        .and_then(|workspace| workspace.workspace_folders)
        .unwrap_or(false);
    let watched_file_registration_supported = initialize_params
        .capabilities
        .workspace
        .as_ref()
        .and_then(|workspace| workspace.did_change_watched_files.as_ref())
        .and_then(|watched_files| watched_files.dynamic_registration)
        .unwrap_or(false);
    let has_file_operations = server_file_operations.as_ref().is_some_and(|operations| {
        operations.did_create.is_some()
            || operations.did_rename.is_some()
            || operations.did_delete.is_some()
    });
    let workspace = (client_supports_workspace_folders || has_file_operations).then(|| {
        WorkspaceServerCapabilities {
            workspace_folders: client_supports_workspace_folders.then_some(
                WorkspaceFoldersServerCapabilities {
                    supported: Some(true),
                    change_notifications: Some(OneOf::Left(true)),
                },
            ),
            file_operations: server_file_operations,
        }
    });
    let capabilities = ServerCapabilities {
        text_document_sync: Some(TextDocumentSyncCapability::Options(
            TextDocumentSyncOptions {
                open_close: Some(true),
                change: Some(TextDocumentSyncKind::FULL),
                save: Some(lsp_types::TextDocumentSyncSaveOptions::Supported(true)),
                ..Default::default()
            },
        )),
        hover_provider: Some(HoverProviderCapability::Simple(true)),
        definition_provider: Some(OneOf::Left(true)),
        completion_provider: Some(CompletionOptions {
            resolve_provider: Some(false),
            ..Default::default()
        }),
        code_action_provider: code_action_quickfix_support.then_some(
            CodeActionProviderCapability::Options(CodeActionOptions {
                code_action_kinds: Some(vec![CodeActionKind::QUICKFIX]),
                resolve_provider: Some(false),
                ..Default::default()
            }),
        ),
        workspace_symbol_provider: Some(OneOf::Left(true)),
        workspace,
        ..Default::default()
    };
    let initialize_result = serde_json::json!({
        "capabilities": capabilities,
        "serverInfo": {
            "name": SERVER_NAME,
            "version": env!("CARGO_PKG_VERSION"),
        },
    });
    connection.initialize_finish(initialize_id, initialize_result)?;
    if watched_file_registration_supported {
        connection
            .sender
            .send(Message::Request(lsp_server::Request {
                id: lsp_server::RequestId::from(99_153),
                method: "client/registerCapability".to_owned(),
                params: json!({
                    "registrations": [{
                        "id": "neolint-workspace-file-watchers",
                        "method": "workspace/didChangeWatchedFiles",
                        "registerOptions": {
                            "watchers": [{ "globPattern": "**/*", "kind": 7 }]
                        }
                    }]
                }),
            }))?;
    }

    eprintln!("{SERVER_NAME} LSP initialized");

    let mut state = ServerState {
        workspace_folders,
        known_workspace_folders,
        open_documents: HashSet::new(),
        project_roots: HashSet::new(),
        config_path: options.config_path,
        configuration_errors_by_root: HashMap::new(),
        documents: Arc::new(HashMap::new()),
        published_by_root: HashMap::new(),
        symbols_by_root: HashMap::new(),
        workspace_symbols_by_root: HashMap::new(),
        dependencies_by_root: HashMap::new(),
        dependency_tracking_incomplete_by_root: HashSet::new(),
        next_revision: 0,
        workspace_revision: 0,
    };
    let initial_project_roots = refresh_project_roots(&mut state);
    let mut worker = AnalysisWorker::new()?;
    let mut initial_roots: Vec<_> = state
        .documents
        .keys()
        .filter(|uri| is_lsl_document(uri))
        .cloned()
        .collect();
    initial_roots.extend(initial_project_roots.changed);
    initial_roots.sort_by(|left, right| left.as_str().cmp(right.as_str()));
    initial_roots.dedup();
    schedule_roots(&connection, &mut state, &worker, initial_roots)?;

    loop {
        select! {
            recv(connection.receiver) -> message => {
                let Ok(message) = message else {
                    break;
                };
                match message {
                    Message::Request(request) => {
                        if connection.handle_shutdown(&request)? {
                            break;
                        }
                        let response = handle_request(
                            request,
                            &state,
                            completion_snippet_support,
                            code_action_quickfix_support,
                            code_action_is_preferred_support,
                            workspace_edit_document_changes,
                        );
                        connection.sender.send(Message::Response(response))?;
                    }
                    Message::Notification(notification) => {
                        if notification.method == "exit" {
                            break;
                        }
                        handle_notification(&connection, &mut state, &worker, notification)?;
                    }
                    Message::Response(_) => {}
                }
            }
            recv(worker.results) -> result => {
                match result {
                    Ok(result) => {
                        handle_analysis_result(&connection, &mut state, &worker, result)?;
                    }
                    Err(_) => {
                        eprintln!("{SERVER_NAME} analysis worker stopped unexpectedly");
                        break;
                    }
                }
            }
        }
    }

    // Pending work is discarded and the active analysis receives a cancellation
    // signal. The worker is detached so shutdown never waits on disk preprocessing.
    worker.stop();
    drop(state);
    drop(connection);
    io_threads.join()?;
    eprintln!("{SERVER_NAME} LSP stopped");
    Ok(())
}

#[derive(Debug, Default)]
struct LspInitializationOptions {
    config_path: Option<PathBuf>,
}

impl LspInitializationOptions {
    fn from_value(value: Option<Value>) -> Self {
        let config_path = value
            .as_ref()
            .and_then(|value| value.get("configPath"))
            .and_then(Value::as_str)
            .filter(|path| !path.trim().is_empty())
            .map(PathBuf::from);
        Self { config_path }
    }
}

#[derive(Clone, Debug)]
struct DocumentState {
    /// Immutable source storage is shared by live state and every queued task.
    text: Arc<str>,
    version: i32,
    /// Server-local revision distinguishes snapshots even when an LSP save
    /// updates text without changing the client-supplied document version.
    revision: u64,
}

type RootDiagnostics = HashMap<Url, Vec<LspDiagnostic>>;

struct ServerState {
    /// Workspace folders are kept in the client-provided order; the most
    /// specific containing folder owns a document in nested workspaces.
    workspace_folders: Vec<WorkspaceFolder>,
    /// Roots ever announced by the client. This prevents a document in a
    /// removed workspace from being mistaken for a Firestorm external copy
    /// when only one unrelated workspace folder remains.
    known_workspace_folders: HashSet<PathBuf>,
    /// URIs currently opened by the client. `documents` also contains bounded
    /// disk snapshots for explicitly declared project roots.
    open_documents: HashSet<Url>,
    /// Root scripts declared by workspace `neolint.project` manifests.
    project_roots: HashSet<Url>,
    /// Optional config overlay from the extension, resolved against each
    /// document's selected workspace folder.
    config_path: Option<PathBuf>,
    /// Avoid repeating the same configuration warning on every edit.
    configuration_errors_by_root: HashMap<Url, String>,
    /// Copy-on-write snapshots let queued roots share one document map.
    documents: Arc<HashMap<Url, DocumentState>>,
    /// Per-root diagnostic snapshots, keyed by the URI they belong to.
    /// A single included URI may be present in several root snapshots.
    published_by_root: HashMap<Url, RootDiagnostics>,
    /// Parsed symbol metadata is replaced atomically with each accepted root
    /// analysis and discarded as soon as a newer analysis is scheduled.
    symbols_by_root: HashMap<Url, CachedScriptSymbols>,
    /// Compact navigation-only entries retained for both open and declared
    /// project roots. Closed roots do not retain their full semantic index.
    workspace_symbols_by_root: HashMap<Url, CachedWorkspaceSymbols>,
    /// Source documents actually loaded by each root's most recent analysis.
    dependencies_by_root: HashMap<Url, HashSet<PathBuf>>,
    /// Roots whose dependency index exceeded its path budget; changes to any
    /// open local document conservatively reanalyze these roots.
    dependency_tracking_incomplete_by_root: HashSet<Url>,
    next_revision: u64,
    /// Workspace-environment generation. File operations and workspace-folder
    /// changes make older results stale, even if the worker has already
    /// finished and its result is waiting for the LSP thread.
    workspace_revision: u64,
}

struct AnalysisTask {
    root_uri: Url,
    root_version: i32,
    root_revision: u64,
    workspace_revision: u64,
    documents: Arc<HashMap<Url, DocumentState>>,
    open_documents: HashSet<Url>,
    config: LintConfig,
    configuration_dependencies: HashSet<PathBuf>,
}

struct AnalysisResult {
    root_uri: Url,
    root_version: i32,
    root_revision: u64,
    workspace_revision: u64,
    dependencies: HashSet<PathBuf>,
    dependencies_complete: bool,
    dependency_revisions: HashMap<PathBuf, HashMap<Url, u64>>,
    diagnostics: Result<RootDiagnostics, String>,
    symbols: Option<Arc<ScriptSymbolIndex>>,
    fixes: Vec<RootFix>,
}

struct AnalyzedDocument {
    diagnostics: RootDiagnostics,
    dependencies: HashSet<PathBuf>,
    dependencies_complete: bool,
    symbols: Arc<ScriptSymbolIndex>,
    fixes: Vec<RootFix>,
    /// AST parse product, retained only by the incremental LSP path.
    parse: Option<AstAnalysisProduct>,
}

/// One rule fix anchored to a published diagnostic and open document snapshot.
#[derive(Debug, Clone, PartialEq)]
struct RootFix {
    diagnostic: LspDiagnostic,
    uri: Url,
    version: i32,
    revision: u64,
    fix: Fix,
}

struct CachedScriptSymbols {
    version: i32,
    revision: u64,
    index: Arc<ScriptSymbolIndex>,
    fixes: Vec<RootFix>,
}

struct CachedWorkspaceSymbols {
    version: i32,
    revision: u64,
    entries: Vec<WorkspaceSymbolEntry>,
}

#[derive(Debug, PartialEq)]
struct ScriptSymbolIndex {
    /// Identifier occurrences mapped back to the open root buffer. Building
    /// these from the prepared AST keeps inactive preprocessor branches out of
    /// editor lookup and gives each occurrence its effective source mapping.
    occurrences: Vec<SymbolOccurrence>,
    /// The lexical tree used by semantic analysis, including target API metadata.
    scope_tree: ScopeTree,
    /// Lexical scope ranges projected into one or more ranges in the open root buffer.
    scope_ranges: Vec<((usize, usize), crate::ast_semantic::scopes::ScopeId)>,
    /// Root-buffer declaration start offsets keyed by lexical scope and AST span.
    /// Macro expansions use the latest root provenance start (the invocation),
    /// not the macro definition site. Included declarations have no root offset
    /// and remain globally visible throughout the including root.
    symbol_declaration_starts: HashMap<(usize, usize, usize), usize>,
    /// Rendered signatures for user-defined functions keyed by name offset.
    function_signatures: HashMap<usize, String>,
    /// Snippet-form calls for user-defined functions keyed by name offset.
    function_snippets: HashMap<usize, String>,
    /// Plain-text calls used when the client does not support snippets.
    function_plain_calls: HashMap<usize, String>,
    /// Workspace-navigation declarations owned by this root analysis.
    /// Entries are never merged into another root's semantic symbol table.
    workspace_symbols: Vec<WorkspaceSymbolEntry>,
}

struct SymbolLocationContext<'a> {
    root_uri: &'a Url,
    source_files: &'a [Arc<SourceFile>],
    open_paths: &'a HashMap<PathBuf, Url>,
}

#[derive(Debug, Clone, PartialEq)]
struct WorkspaceSymbolEntry {
    root_uri: Url,
    name: String,
    kind: LspSymbolKind,
    location: Location,
    container_name: String,
}

#[derive(Debug, PartialEq)]
struct SymbolOccurrence {
    span: Span,
    hover: String,
    definition: Option<Span>,
}

struct RunningAnalysis {
    root_uri: Url,
    cancellation: AnalysisCancellationToken,
}

#[derive(Default)]
struct PendingAnalyses {
    tasks: HashMap<Url, AnalysisTask>,
    order: VecDeque<Url>,
    running: Option<RunningAnalysis>,
    stopped: bool,
    /// Roots closed since the worker last drained this list; their cache state
    /// must be dropped.
    closed: Vec<Url>,
}

/// A single background worker with a latest-task-per-root pending queue.
///
/// New edits replace queued work for the same root. One task may already be
/// running; its result is accepted only while the root and its dependency-path
/// revision signatures still match the live document state.
struct AnalysisWorker {
    pending: Arc<(Mutex<PendingAnalyses>, Condvar)>,
    results: Receiver<AnalysisResult>,
    thread: Option<JoinHandle<()>>,
}

impl AnalysisWorker {
    fn new() -> Result<Self, std::io::Error> {
        let pending = Arc::new((Mutex::new(PendingAnalyses::default()), Condvar::new()));
        let worker_pending = Arc::clone(&pending);
        let (result_sender, results) = crossbeam_channel::unbounded();

        let thread = thread::Builder::new()
            .name("neolint-lsp-analysis".to_owned())
            .spawn(move || {
                analysis_worker_loop(worker_pending, result_sender);
            })?;

        Ok(Self {
            pending,
            results,
            thread: Some(thread),
        })
    }

    fn schedule_many(&self, tasks: Vec<AnalysisTask>) {
        if tasks.is_empty() {
            return;
        }
        let (lock, ready) = &*self.pending;
        let mut pending = lock.lock().expect("analysis queue mutex poisoned");
        if schedule_pending_tasks(&mut pending, tasks) {
            ready.notify_one();
        }
    }

    /// Return roots that are queued or currently being analyzed. A workspace
    /// file operation conservatively refreshes these roots because their
    /// dependency snapshots may not yet describe the filesystem they observe.
    fn roots_in_flight(&self) -> HashSet<Url> {
        let (lock, _) = &*self.pending;
        let pending = lock.lock().expect("analysis queue mutex poisoned");
        pending_and_running_roots(&pending)
    }

    fn close_root(&self, root_uri: &Url) {
        let (lock, ready) = &*self.pending;
        let mut pending = lock.lock().expect("analysis queue mutex poisoned");
        pending.tasks.remove(root_uri);
        pending.order.retain(|uri| uri != root_uri);
        pending.closed.push(root_uri.clone());
        if let Some(running) = &pending.running {
            if &running.root_uri == root_uri {
                running.cancellation.cancel();
            }
        }
        ready.notify_one();
    }

    fn stop(&mut self) {
        let (lock, ready) = &*self.pending;
        let mut pending = lock.lock().expect("analysis queue mutex poisoned");
        pending.stopped = true;
        pending.tasks.clear();
        pending.order.clear();
        if let Some(running) = &pending.running {
            running.cancellation.cancel();
        }
        ready.notify_one();
        drop(pending);
        // Dropping JoinHandle detaches a currently running analysis. The
        // worker owns no connection state and exits when that analysis ends.
        let _ = self.thread.take();
    }
}

impl Drop for AnalysisWorker {
    fn drop(&mut self) {
        self.stop();
    }
}

fn make_analysis_task(
    root_uri: Url,
    documents: Arc<HashMap<Url, DocumentState>>,
    open_documents: HashSet<Url>,
    config: LintConfig,
    configuration_dependencies: HashSet<PathBuf>,
    workspace_revision: u64,
) -> Option<AnalysisTask> {
    let root = documents.get(&root_uri)?;
    Some(AnalysisTask {
        root_uri,
        root_version: root.version,
        root_revision: root.revision,
        workspace_revision,
        documents,
        open_documents,
        config,
        configuration_dependencies,
    })
}

fn pending_and_running_roots(pending: &PendingAnalyses) -> HashSet<Url> {
    let mut roots: HashSet<_> = pending.tasks.keys().cloned().collect();
    if let Some(running) = &pending.running {
        roots.insert(running.root_uri.clone());
    }
    roots
}

fn schedule_pending_tasks(pending: &mut PendingAnalyses, tasks: Vec<AnalysisTask>) -> bool {
    let targeted_roots: HashSet<_> = tasks.iter().map(|task| task.root_uri.clone()).collect();
    if let Some(running) = &pending.running {
        // Only interrupt active work when one of its own roots is affected.
        if targeted_roots.contains(&running.root_uri) {
            running.cancellation.cancel();
        }
    }
    let mut scheduled = false;
    for task in tasks {
        scheduled |= enqueue_pending(pending, task);
    }
    scheduled
}

fn affected_roots_for_document(state: &ServerState, changed_uri: &Url) -> Vec<Url> {
    let mut roots = HashSet::new();
    if is_lsl_document(changed_uri) && state.documents.contains_key(changed_uri) {
        roots.insert(changed_uri.clone());
    }
    let changed_paths = changed_uri
        .to_file_path()
        .ok()
        .map(|path| [normalize_path(&path), normalize_lexical_path(&path)]);
    for (root_uri, dependencies) in &state.dependencies_by_root {
        if !state.documents.contains_key(root_uri) || changed_paths.is_none() {
            continue;
        }
        if state
            .dependency_tracking_incomplete_by_root
            .contains(root_uri)
            || changed_paths.as_ref().is_some_and(|paths| {
                dependencies.iter().any(|dependency| {
                    paths
                        .iter()
                        .any(|path| dependency == path || dependency.starts_with(path))
                })
            })
        {
            roots.insert(root_uri.clone());
        }
    }
    let mut roots: Vec<_> = roots.into_iter().collect();
    roots.sort_by(|left, right| left.as_str().cmp(right.as_str()));
    roots
}

fn enqueue_pending(pending: &mut PendingAnalyses, task: AnalysisTask) -> bool {
    if pending.stopped {
        return false;
    }
    if !pending.tasks.contains_key(&task.root_uri) {
        pending.order.push_back(task.root_uri.clone());
    }
    pending.tasks.insert(task.root_uri.clone(), task);
    true
}

fn dependency_revision_snapshot(
    dependencies: &HashSet<PathBuf>,
    documents: &HashMap<Url, DocumentState>,
    dependencies_complete: bool,
) -> HashMap<PathBuf, HashMap<Url, u64>> {
    let mut open_by_path = HashMap::<PathBuf, HashMap<Url, u64>>::new();
    for (uri, document) in documents {
        if let Ok(path) = uri.to_file_path() {
            for identity in [normalize_path(&path), normalize_lexical_path(&path)] {
                open_by_path
                    .entry(identity)
                    .or_default()
                    .insert(uri.clone(), document.revision);
            }
        }
    }
    if !dependencies_complete {
        return open_by_path;
    }
    dependencies
        .iter()
        .map(|path| (path.clone(), open_by_path.remove(path).unwrap_or_default()))
        .collect()
}

fn analysis_snapshot_is_current(state: &ServerState, result: &AnalysisResult) -> bool {
    state.workspace_revision == result.workspace_revision
        && state
            .documents
            .get(&result.root_uri)
            .is_some_and(|document| {
                document.version == result.root_version && document.revision == result.root_revision
            })
        && dependency_revision_snapshot(
            &result.dependencies,
            &state.documents,
            result.dependencies_complete,
        ) == result.dependency_revisions
}

fn analysis_worker_loop(
    pending: Arc<(Mutex<PendingAnalyses>, Condvar)>,
    result_sender: Sender<AnalysisResult>,
) {
    let mut incremental = IncrementalAstCache::default();
    loop {
        let (task, cancellation) = {
            let (lock, ready) = &*pending;
            let mut queue = lock.lock().expect("analysis queue mutex poisoned");
            loop {
                if queue.stopped {
                    return;
                }
                if !queue.closed.is_empty() {
                    for uri in std::mem::take(&mut queue.closed) {
                        incremental.close_root(&uri);
                    }
                }
                if let Some(uri) = queue.order.pop_front() {
                    if let Some(task) = queue.tasks.remove(&uri) {
                        let cancellation = AnalysisCancellationToken::new();
                        queue.running = Some(RunningAnalysis {
                            root_uri: task.root_uri.clone(),
                            cancellation: cancellation.clone(),
                        });
                        break (task, cancellation);
                    }
                } else {
                    queue = ready.wait(queue).expect("analysis queue mutex poisoned");
                }
            }
        };

        let reuse_enabled = incremental_ast_reuse_enabled();
        let environment = AstCacheEnvironment::from_config(&task.config);
        let mut reuse = reuse_enabled
            .then(|| incremental.checkout(&task.root_uri, &environment))
            .flatten();
        let result = analyze_document_with_reuse(
            &task.root_uri,
            task.documents
                .get(&task.root_uri)
                .expect("analysis task root document"),
            &task.config,
            task.documents.as_ref(),
            &task.open_documents,
            &cancellation,
            reuse.as_mut().and_then(Arc::get_mut),
            reuse_enabled,
        );
        let was_cancelled =
            cancellation.is_cancelled() || matches!(result, Err(AnalyzeDocumentError::Cancelled));
        {
            let (lock, _) = &*pending;
            let mut queue = lock.lock().expect("analysis queue mutex poisoned");
            queue.running = None;
        }
        let was_cancelled = was_cancelled || cancellation.is_cancelled();
        if was_cancelled {
            continue;
        }
        let result = match result {
            Ok(mut analysis) => {
                if let Some(product) = analysis.parse.take() {
                    if reuse_enabled {
                        let stats = product.stats;
                        if let Some(source) = product.source {
                            incremental.store(&task.root_uri, environment, source, stats);
                        }
                        log_analysis(&task.root_uri, stats, &incremental);
                    }
                }
                Ok(analysis)
            }
            Err(error) => Err(error),
        };
        let (mut dependencies, dependencies_complete, diagnostics, symbols, fixes) = match result {
            Ok(analysis) => (
                analysis.dependencies,
                analysis.dependencies_complete,
                Ok(analysis.diagnostics),
                Some(analysis.symbols),
                analysis.fixes,
            ),
            Err(AnalyzeDocumentError::Failure(error)) => {
                let dependencies = task
                    .root_uri
                    .to_file_path()
                    .ok()
                    .map(|path| HashSet::from([normalize_path(&path)]))
                    .unwrap_or_default();
                (dependencies, false, Err(error), None, Vec::new())
            }
            Err(AnalyzeDocumentError::Cancelled) => continue,
        };
        dependencies.extend(task.configuration_dependencies.iter().cloned());
        let dependency_revisions = dependency_revision_snapshot(
            &dependencies,
            task.documents.as_ref(),
            dependencies_complete,
        );
        if result_sender
            .send(AnalysisResult {
                root_uri: task.root_uri,
                root_version: task.root_version,
                root_revision: task.root_revision,
                workspace_revision: task.workspace_revision,
                dependencies,
                dependencies_complete,
                dependency_revisions,
                diagnostics,
                symbols,
                fixes,
            })
            .is_err()
        {
            return;
        }
    }
}

fn is_newer_version(current: i32, incoming: i32) -> bool {
    incoming > current
}

#[allow(deprecated)]
fn initial_workspace_folders(params: &InitializeParams) -> Vec<WorkspaceFolder> {
    if let Some(folders) = params
        .workspace_folders
        .as_ref()
        .filter(|folders| !folders.is_empty())
    {
        return folders.clone();
    }

    let fallback_uri = params.root_uri.clone().or_else(|| {
        params
            .root_path
            .as_ref()
            .and_then(|path| Url::from_file_path(path).ok())
    });
    fallback_uri
        .filter(|uri| uri.scheme() == "file")
        .map(|uri| {
            let name = uri
                .to_file_path()
                .ok()
                .and_then(|path| {
                    path.file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                })
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| "workspace".to_owned());
            vec![WorkspaceFolder { uri, name }]
        })
        .unwrap_or_default()
}

fn workspace_root_for_document(
    uri: &Url,
    folders: &[WorkspaceFolder],
    known_folders: &HashSet<PathBuf>,
) -> Option<PathBuf> {
    let document_path = uri.to_file_path().ok()?;
    let document_path = normalize_path(&document_path);
    let mut matching: Vec<_> = folders
        .iter()
        .filter_map(|folder| {
            let path = folder.uri.to_file_path().ok()?;
            let path = normalize_path(&path);
            document_path.starts_with(&path).then_some(path)
        })
        .collect();
    matching.sort_by_key(|path| path.components().count());
    matching.pop().or_else(|| {
        // Preserve the established single-folder Firestorm workflow: Viewer
        // temporary copies may live outside the project directory. With more
        // than one folder, an outside document is ambiguous and gets defaults.
        (folders.len() == 1
            && !known_folders
                .iter()
                .any(|known| document_path.starts_with(known)))
        .then(|| folders[0].uri.to_file_path().ok())
        .flatten()
        .map(|path| normalize_path(&path))
    })
}

fn load_document_config(
    document_path: &Path,
    workspace_root: Option<&Path>,
    explicit_path: Option<&Path>,
    open_documents: &HashMap<Url, DocumentState>,
) -> Result<(LintConfig, HashSet<PathBuf>), String> {
    let mut config = LintConfig::default();
    let mut dependencies = HashSet::new();

    if let Some(root) = workspace_root {
        let manifest_path = root.join("neolint.project");
        dependencies.insert(normalize_path(&manifest_path));
        if manifest_path.is_file()
            || open_document_text_for_path(&manifest_path, open_documents).is_some()
        {
            let manifest =
                load_project_manifest(&manifest_path, open_documents).map_err(|error| {
                    format!(
                        "invalid project manifest '{}': {error}",
                        manifest_path.display()
                    )
                })?;
            dependencies.insert(normalize_path(manifest.path()));

            // The project config is a folder-wide default, including for
            // external-editor copies and other open roots not listed as CLI
            // project entries. A script_config overlay is path-specific.
            if let Some(path) = manifest.default_config() {
                apply_config_layer(&mut config, path, &mut dependencies, open_documents)?;
            }
            let document_path =
                fs::canonicalize(document_path).unwrap_or_else(|_| normalize_path(document_path));
            if let Some(path) = manifest
                .scripts()
                .iter()
                .find(|script| script.path() == document_path)
                .and_then(|script| script.config())
            {
                apply_config_layer(&mut config, path, &mut dependencies, open_documents)?;
            }
        } else {
            let path = root.join(".neolint.conf");
            dependencies.insert(normalize_path(&path));
            if path.is_file() || open_document_text_for_path(&path, open_documents).is_some() {
                apply_config_layer(&mut config, &path, &mut dependencies, open_documents)?;
            }
        }
    }

    if let Some(path) = explicit_path {
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else if let Some(root) = workspace_root {
            root.join(path)
        } else {
            // A relative extension setting has no meaningful base for a
            // document outside every folder in a multi-root workspace.
            // Leave this root on defaults instead of silently resolving
            // against the server's process-wide (first-folder) cwd.
            PathBuf::new()
        };
        if !path.as_os_str().is_empty() {
            apply_config_layer(&mut config, &path, &mut dependencies, open_documents)?;
        }
    }

    // Firestorm may open a temporary copy outside the workspace folder. Keep
    // configured include directories first and the selected project root last.
    if config.preprocess_enabled() {
        if let Some(root) = workspace_root {
            let workspace_path = normalize_path(root);
            let mut include_dirs = config.include_dirs().to_vec();
            if !include_dirs
                .iter()
                .any(|directory| normalize_path(directory) == workspace_path)
            {
                include_dirs.push(workspace_path);
            }
            config.set_include_dirs(include_dirs);
        }
    }

    validate_effective_config(&config)?;
    Ok((config, dependencies))
}

fn apply_config_layer(
    config: &mut LintConfig,
    path: &Path,
    dependencies: &mut HashSet<PathBuf>,
    open_documents: &HashMap<Url, DocumentState>,
) -> Result<(), String> {
    let overrides = load_config_file_with_overlays(path, open_documents)?;
    config.apply_overrides_from(&overrides);
    dependencies.insert(normalize_path(path));
    Ok(())
}

/// Read one UTF-8 source with a hard byte ceiling, including when the file
/// grows after metadata inspection. The extra byte distinguishes an exact-size
/// file from an oversized one without reading unbounded input.
fn read_bounded_utf8(path: &Path, max_bytes: u64, description: &str) -> Result<String, String> {
    let file = fs::File::open(path)
        .map_err(|error| format!("cannot open {description} '{}': {error}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| format!("cannot read {description} '{}': {error}", path.display()))?;
    if bytes.len() as u64 > max_bytes {
        return Err(format!(
            "{description} '{}' exceeds the {} byte indexing limit",
            path.display(),
            max_bytes
        ));
    }
    String::from_utf8(bytes).map_err(|error| {
        format!(
            "{description} '{}' is not valid UTF-8: {error}",
            path.display()
        )
    })
}

fn load_project_manifest(
    path: &Path,
    open_documents: &HashMap<Url, DocumentState>,
) -> Result<ProjectManifest, String> {
    let source = if let Some(source) = open_document_text_for_path(path, open_documents) {
        source.to_owned()
    } else {
        let metadata = fs::metadata(path).map_err(|error| {
            format!(
                "cannot inspect project manifest '{}': {error}",
                path.display()
            )
        })?;
        if metadata.len() > MAX_PROJECT_MANIFEST_BYTES {
            return Err(format!(
                "project manifest '{}' exceeds the {} byte indexing limit",
                path.display(),
                MAX_PROJECT_MANIFEST_BYTES
            ));
        }
        read_bounded_utf8(path, MAX_PROJECT_MANIFEST_BYTES, "project manifest")?
    };
    if source.len() as u64 > MAX_PROJECT_MANIFEST_BYTES {
        return Err(format!(
            "project manifest '{}' exceeds the {} byte indexing limit",
            path.display(),
            MAX_PROJECT_MANIFEST_BYTES
        ));
    }
    ProjectManifest::parse(path, &source)
}

fn load_config_file_with_overlays(
    path: &Path,
    open_documents: &HashMap<Url, DocumentState>,
) -> Result<LintConfig, String> {
    if let Some(source) = open_document_text_for_path(path, open_documents) {
        parse_config_file(path, source)
    } else {
        load_config_file(path)
    }
}

fn open_document_text_for_path<'a>(
    path: &Path,
    open_documents: &'a HashMap<Url, DocumentState>,
) -> Option<&'a str> {
    let target = normalize_path(path);
    open_documents
        .iter()
        .filter_map(|(uri, document)| {
            let path = uri.to_file_path().ok()?;
            (normalize_path(&path) == target).then_some((uri, document.text.as_ref()))
        })
        .min_by(|(left, _), (right, _)| left.as_str().cmp(right.as_str()))
        .map(|(_, text)| text)
}

/// Parse one layer and resolve its relative include paths. Cross-layer
/// compatibility and include-directory validation happen only after overlays.
fn load_config_file(path: &Path) -> Result<LintConfig, String> {
    let source = fs::read_to_string(path)
        .map_err(|error| format!("cannot read '{}': {error}", path.display()))?;
    parse_config_file(path, &source)
}

fn parse_config_file(path: &Path, source: &str) -> Result<LintConfig, String> {
    let mut config = LintConfig::parse(source)
        .map_err(|error| format!("invalid config '{}': {error}", path.display()))?;
    if !config.include_dirs().is_empty() {
        let base = path.parent().unwrap_or_else(|| Path::new("."));
        let include_dirs = config
            .include_dirs()
            .iter()
            .map(|directory| {
                if directory.is_absolute() {
                    directory.clone()
                } else {
                    base.join(directory)
                }
            })
            .collect();
        config.set_include_dirs(include_dirs);
    }
    Ok(config)
}

fn validate_effective_config(config: &LintConfig) -> Result<(), String> {
    config.validate_target_settings()?;
    if config.target_explicit() && config.engine() == AnalysisEngine::Legacy {
        return Err(
            "target profiles require the AST or Compare engine; the frozen Legacy engine is not target-profile aware"
                .to_owned(),
        );
    }
    if !config.preprocess_enabled() && !config.include_dirs().is_empty() {
        return Err("include directories require --preprocess or --dialect firestorm".to_owned());
    }
    for directory in config.include_dirs() {
        match fs::metadata(directory) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                return Err(format!(
                    "include path '{}' is not a directory",
                    directory.display()
                ));
            }
            Err(error) => {
                return Err(format!(
                    "cannot access include directory '{}': {error}",
                    directory.display()
                ));
            }
        }
    }
    Ok(())
}

fn handle_notification(
    connection: &Connection,
    state: &mut ServerState,
    worker: &AnalysisWorker,
    notification: Notification,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    match notification.method.as_str() {
        "workspace/didChangeWatchedFiles" => {
            let params: lsp_types::DidChangeWatchedFilesParams =
                serde_json::from_value(notification.params)?;
            let relevant: Vec<_> = params
                .changes
                .into_iter()
                .map(|event| event.uri)
                .filter(|uri| is_relevant_watched_file_change(state, uri))
                .collect();
            if !relevant.is_empty() {
                schedule_file_operation_roots(connection, state, worker, relevant)?;
            }
        }
        "workspace/didChangeWorkspaceFolders" => {
            let params: DidChangeWorkspaceFoldersParams =
                serde_json::from_value(notification.params)?;
            state.workspace_revision = state.workspace_revision.wrapping_add(1);
            for removed in params.event.removed {
                state
                    .workspace_folders
                    .retain(|folder| folder.uri != removed.uri);
            }
            for added in params.event.added {
                if let Ok(path) = added.uri.to_file_path() {
                    state.known_workspace_folders.insert(normalize_path(&path));
                }
                if !state
                    .workspace_folders
                    .iter()
                    .any(|folder| folder.uri == added.uri)
                {
                    state.workspace_folders.push(added);
                }
            }
            state
                .workspace_folders
                .sort_by(|left, right| left.uri.as_str().cmp(right.uri.as_str()));
            let refresh = refresh_project_roots(state);
            for removed in refresh.removed {
                worker.close_root(&removed);
            }
            let mut roots = workspace_root_uris(state);
            roots.extend(refresh.changed);
            roots.sort_by(|left, right| left.as_str().cmp(right.as_str()));
            roots.dedup();
            schedule_roots(connection, state, worker, roots)?;
        }
        "textDocument/didOpen" => {
            let params: lsp_types::DidOpenTextDocumentParams =
                serde_json::from_value(notification.params)?;
            let document = params.text_document;
            if document.uri.scheme() != "file" {
                return Ok(());
            }
            state.next_revision = state.next_revision.saturating_add(1);
            state.open_documents.insert(document.uri.clone());
            Arc::make_mut(&mut state.documents).insert(
                document.uri.clone(),
                DocumentState {
                    text: Arc::from(document.text),
                    version: document.version,
                    revision: state.next_revision,
                },
            );
            if is_workspace_manifest(&document.uri, &state.workspace_folders) {
                schedule_workspace_root_refresh(connection, state, worker)?;
            } else {
                schedule_affected_roots(connection, state, worker, &document.uri)?;
            }
        }
        "textDocument/didChange" => {
            let params: lsp_types::DidChangeTextDocumentParams =
                serde_json::from_value(notification.params)?;
            let uri = params.text_document.uri;
            let Some(change) = params.content_changes.into_iter().last() else {
                return Ok(());
            };
            let is_newer = state.documents.get(&uri).is_some_and(|document| {
                is_newer_version(document.version, params.text_document.version)
            });
            if !is_newer {
                return Ok(());
            }
            state.next_revision = state.next_revision.saturating_add(1);
            if let Some(document) = Arc::make_mut(&mut state.documents).get_mut(&uri) {
                document.text = Arc::from(change.text);
                document.version = params.text_document.version;
                document.revision = state.next_revision;
            }
            if is_workspace_manifest(&uri, &state.workspace_folders) {
                schedule_workspace_root_refresh(connection, state, worker)?;
            } else {
                schedule_affected_roots(connection, state, worker, &uri)?;
            }
        }
        "textDocument/didSave" => {
            let params: lsp_types::DidSaveTextDocumentParams =
                serde_json::from_value(notification.params)?;
            let uri = params.text_document.uri;
            let changed = params
                .text
                .as_ref()
                .and_then(|text| {
                    state
                        .documents
                        .get(&uri)
                        .map(|document| document.text.as_ref() != text.as_str())
                })
                .unwrap_or(false);
            if changed {
                state.next_revision = state.next_revision.saturating_add(1);
                if let (Some(text), Some(document)) = (
                    params.text,
                    Arc::make_mut(&mut state.documents).get_mut(&uri),
                ) {
                    document.text = Arc::from(text);
                    document.revision = state.next_revision;
                }
            }
            if state.documents.contains_key(&uri) {
                if is_workspace_manifest(&uri, &state.workspace_folders) {
                    schedule_workspace_root_refresh(connection, state, worker)?;
                } else {
                    schedule_affected_roots(connection, state, worker, &uri)?;
                }
            }
        }
        "workspace/didCreateFiles" => {
            let params: CreateFilesParams = serde_json::from_value(notification.params)?;
            let uris = params
                .files
                .into_iter()
                .filter_map(|file| Url::parse(&file.uri).ok());
            schedule_file_operation_roots(connection, state, worker, uris)?;
        }
        "workspace/didRenameFiles" => {
            let params: RenameFilesParams = serde_json::from_value(notification.params)?;
            let uris = params.files.into_iter().flat_map(|file| {
                [
                    Url::parse(&file.old_uri).ok(),
                    Url::parse(&file.new_uri).ok(),
                ]
                .into_iter()
                .flatten()
            });
            schedule_file_operation_roots(connection, state, worker, uris)?;
        }
        "workspace/didDeleteFiles" => {
            let params: DeleteFilesParams = serde_json::from_value(notification.params)?;
            let uris: Vec<_> = params
                .files
                .into_iter()
                .filter_map(|file| Url::parse(&file.uri).ok())
                .collect();
            schedule_file_operation_roots(connection, state, worker, uris)?;
        }
        "textDocument/didClose" => {
            let params: lsp_types::DidCloseTextDocumentParams =
                serde_json::from_value(notification.params)?;
            let closed_uri = params.text_document.uri;
            state.open_documents.remove(&closed_uri);
            let was_tracked = state.documents.contains_key(&closed_uri);
            let was_project_root = state.project_roots.contains(&closed_uri);
            let was_manifest = is_workspace_manifest(&closed_uri, &state.workspace_folders);
            let mut affected = affected_roots_for_document(state, &closed_uri);

            if !was_project_root {
                remove_tracked_document(&mut state.documents, &closed_uri);
            }
            state.symbols_by_root.remove(&closed_uri);
            let refresh = if was_project_root || was_manifest {
                refresh_project_roots(state)
            } else {
                ProjectRootRefresh::default()
            };
            for removed in &refresh.removed {
                worker.close_root(removed);
            }

            if was_tracked {
                if !was_project_root {
                    worker.close_root(&closed_uri);
                    state.workspace_symbols_by_root.remove(&closed_uri);
                    state.configuration_errors_by_root.remove(&closed_uri);
                    state.dependencies_by_root.remove(&closed_uri);
                    state
                        .dependency_tracking_incomplete_by_root
                        .remove(&closed_uri);
                }
                affected.extend(refresh.changed);
                if was_manifest {
                    affected.extend(workspace_root_uris(state));
                }
                affected.sort_by(|left, right| left.as_str().cmp(right.as_str()));
                affected.dedup();
                schedule_roots(connection, state, worker, affected)?;
                clear_root_diagnostics(connection, state, &closed_uri)?;
            } else {
                clear_root_diagnostics(connection, state, &closed_uri)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn is_relevant_watched_file_change(state: &ServerState, uri: &Url) -> bool {
    uri.scheme() == "file"
        && (is_workspace_manifest(uri, &state.workspace_folders)
            || state.project_roots.contains(uri)
            || !affected_roots_for_document(state, uri).is_empty())
}

fn schedule_file_operation_roots(
    connection: &Connection,
    state: &mut ServerState,
    worker: &AnalysisWorker,
    changed_uris: impl IntoIterator<Item = Url>,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    // Advance before selecting roots. Results produced against the previous
    // filesystem generation must be discarded even when their dependency
    // scan has not populated dependencies_by_root yet (or the worker has
    // cleared `running` but the main thread has not accepted its result).
    state.workspace_revision = state.workspace_revision.wrapping_add(1);

    // Re-read declared roots after filesystem operations. This updates disk
    // snapshots for closed project scripts and removes deleted root entries.
    let changed_uris: Vec<_> = changed_uris.into_iter().collect();
    let manifest_changed = changed_uris
        .iter()
        .any(|uri| is_workspace_manifest(uri, &state.workspace_folders));
    let refresh = refresh_project_roots(state);
    for removed in &refresh.removed {
        worker.close_root(removed);
    }

    // Requeue pending and active roots immediately. The generation check below
    // remains necessary for the narrow completed-but-not-yet-accepted window.
    let mut roots = worker.roots_in_flight();
    for uri in &changed_uris {
        if uri.scheme() == "file" {
            roots.extend(affected_roots_for_document(state, uri));
        }
    }
    roots.extend(refresh.changed);
    if manifest_changed {
        roots.extend(workspace_root_uris(state));
    }
    let mut roots: Vec<_> = roots.into_iter().collect();
    roots.sort_by(|left, right| left.as_str().cmp(right.as_str()));
    roots.dedup();
    schedule_roots(connection, state, worker, roots)
}

fn schedule_workspace_root_refresh(
    connection: &Connection,
    state: &mut ServerState,
    worker: &AnalysisWorker,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let refresh = refresh_project_roots(state);
    for removed in &refresh.removed {
        worker.close_root(removed);
    }
    let mut roots = workspace_root_uris(state);
    roots.extend(refresh.changed);
    roots.sort_by(|left, right| left.as_str().cmp(right.as_str()));
    roots.dedup();
    schedule_roots(connection, state, worker, roots)
}

fn remove_tracked_document(documents: &mut Arc<HashMap<Url, DocumentState>>, uri: &Url) -> bool {
    Arc::make_mut(documents).remove(uri).is_some()
}

#[derive(Default)]
struct ProjectRootRefresh {
    changed: Vec<Url>,
    removed: Vec<Url>,
}

fn remove_project_root_snapshot(
    state: &mut ServerState,
    refresh: &mut ProjectRootRefresh,
    uri: &Url,
) {
    if state.open_documents.contains(uri) {
        return;
    }
    Arc::make_mut(&mut state.documents).remove(uri);
    state.symbols_by_root.remove(uri);
    state.workspace_symbols_by_root.remove(uri);
    state.dependencies_by_root.remove(uri);
    state.dependency_tracking_incomplete_by_root.remove(uri);
    state.configuration_errors_by_root.remove(uri);
    state.published_by_root.remove(uri);
    refresh.removed.push(uri.clone());
}

/// Refresh the bounded set of disk-backed root snapshots declared by project
/// manifests. Live editor buffers always take precedence over disk contents.
fn refresh_project_roots(state: &mut ServerState) -> ProjectRootRefresh {
    let mut declared = HashSet::new();
    let mut manifest_errors = Vec::new();

    for folder in &state.workspace_folders {
        let Ok(folder_path) = folder.uri.to_file_path() else {
            continue;
        };
        let manifest_path = folder_path.join("neolint.project");
        let open_manifest = open_document_text_for_path(&manifest_path, state.documents.as_ref());
        if !manifest_path.is_file() && open_manifest.is_none() {
            continue;
        }
        let manifest_size = open_manifest
            .map(str::len)
            .map(|size| size as u64)
            .or_else(|| {
                fs::metadata(&manifest_path)
                    .ok()
                    .map(|metadata| metadata.len())
            });
        if manifest_size.map_or(true, |size| size > MAX_PROJECT_MANIFEST_BYTES) {
            manifest_errors.push(format!(
                "project manifest '{}' exceeds the {} byte indexing limit or is unreadable",
                manifest_path.display(),
                MAX_PROJECT_MANIFEST_BYTES
            ));
            let folder_path = normalize_path(&folder_path);
            declared.extend(
                state
                    .project_roots
                    .iter()
                    .filter(|uri| {
                        uri.to_file_path()
                            .ok()
                            .is_some_and(|path| normalize_path(&path).starts_with(&folder_path))
                    })
                    .cloned(),
            );
            continue;
        }
        let manifest = match load_project_manifest(&manifest_path, state.documents.as_ref()) {
            Ok(manifest) => manifest,
            Err(error) => {
                manifest_errors.push(error);
                // Keep the last known roots for this folder while its manifest
                // is temporarily invalid (for example during an editor save).
                let folder_path = normalize_path(&folder_path);
                declared.extend(
                    state
                        .project_roots
                        .iter()
                        .filter(|uri| {
                            uri.to_file_path()
                                .ok()
                                .is_some_and(|path| normalize_path(&path).starts_with(&folder_path))
                        })
                        .cloned(),
                );
                continue;
            }
        };
        for script in manifest.scripts().iter().take(MAX_PROJECT_ROOTS) {
            if let Ok(uri) = Url::from_file_path(script.path()) {
                declared.insert(uri);
            }
        }
        if manifest.scripts().len() > MAX_PROJECT_ROOTS {
            manifest_errors.push(format!(
                "project '{}' declares {} scripts; only the first {} are indexed",
                manifest.path().display(),
                manifest.scripts().len(),
                MAX_PROJECT_ROOTS
            ));
        }
    }

    let mut declared: Vec<_> = declared.into_iter().collect();
    declared.sort_by(|left, right| left.as_str().cmp(right.as_str()));
    if declared.len() > MAX_PROJECT_ROOTS {
        manifest_errors.push(format!(
            "workspace declares more than {} project roots; excess roots are not indexed",
            MAX_PROJECT_ROOTS
        ));
        declared.truncate(MAX_PROJECT_ROOTS);
    }
    let declared: HashSet<_> = declared.into_iter().collect();

    let mut refresh = ProjectRootRefresh::default();
    let mut indexed_disk_bytes = 0u64;
    for uri in &declared {
        if state.open_documents.contains(uri) {
            continue;
        }
        let Ok(path) = uri.to_file_path() else {
            continue;
        };
        let metadata = match fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(_) => {
                remove_project_root_snapshot(state, &mut refresh, uri);
                continue;
            }
        };
        if !metadata.is_file() || metadata.len() > MAX_PROJECT_ROOT_BYTES {
            manifest_errors.push(format!(
                "project root '{}' exceeds the {} byte indexing limit or is not a file",
                path.display(),
                MAX_PROJECT_ROOT_BYTES
            ));
            remove_project_root_snapshot(state, &mut refresh, uri);
            continue;
        }
        let text = match read_bounded_utf8(&path, MAX_PROJECT_ROOT_BYTES, "project root") {
            Ok(text) => text,
            Err(error) => {
                manifest_errors.push(error);
                remove_project_root_snapshot(state, &mut refresh, uri);
                continue;
            }
        };
        let source_bytes = text.len() as u64;
        if indexed_disk_bytes.saturating_add(source_bytes) > MAX_PROJECT_ROOT_TOTAL_BYTES {
            manifest_errors.push(format!(
                "workspace closed project roots exceed the {} byte aggregate indexing limit; '{}' is omitted",
                MAX_PROJECT_ROOT_TOTAL_BYTES,
                path.display()
            ));
            remove_project_root_snapshot(state, &mut refresh, uri);
            continue;
        }
        indexed_disk_bytes = indexed_disk_bytes.saturating_add(source_bytes);
        let unchanged = state
            .documents
            .get(uri)
            .is_some_and(|document| document.text.as_ref() == text);
        if unchanged {
            continue;
        }
        state.next_revision = state.next_revision.saturating_add(1);
        let version = state
            .documents
            .get(uri)
            .map_or(0, |document| document.version);
        Arc::make_mut(&mut state.documents).insert(
            uri.clone(),
            DocumentState {
                text: Arc::from(text),
                version,
                revision: state.next_revision,
            },
        );
        refresh.changed.push(uri.clone());
    }

    for removed in state
        .project_roots
        .difference(&declared)
        .cloned()
        .collect::<Vec<_>>()
    {
        if state.open_documents.contains(&removed) {
            continue;
        }
        Arc::make_mut(&mut state.documents).remove(&removed);
        state.symbols_by_root.remove(&removed);
        state.workspace_symbols_by_root.remove(&removed);
        state.dependencies_by_root.remove(&removed);
        state
            .dependency_tracking_incomplete_by_root
            .remove(&removed);
        state.configuration_errors_by_root.remove(&removed);
        state.published_by_root.remove(&removed);
        refresh.removed.push(removed);
    }
    state.project_roots = declared;
    refresh
        .changed
        .sort_by(|left, right| left.as_str().cmp(right.as_str()));
    refresh
        .removed
        .sort_by(|left, right| left.as_str().cmp(right.as_str()));
    refresh.removed.dedup();
    for error in manifest_errors {
        eprintln!("{SERVER_NAME} workspace symbol index: {error}");
    }
    refresh
}

fn is_workspace_manifest(uri: &Url, folders: &[WorkspaceFolder]) -> bool {
    let Ok(path) = uri.to_file_path() else {
        return false;
    };
    if path
        .file_name()
        .map_or(true, |name| name != "neolint.project")
    {
        return false;
    }
    folders.iter().any(|folder| {
        folder.uri.to_file_path().ok().is_some_and(|root| {
            normalize_path(&root) == normalize_path(path.parent().unwrap_or(Path::new(".")))
        })
    })
}

fn workspace_root_uris(state: &ServerState) -> Vec<Url> {
    let mut roots: Vec<_> = state
        .documents
        .keys()
        .filter(|uri| is_lsl_document(uri))
        .filter(|uri| state.open_documents.contains(*uri) || state.project_roots.contains(*uri))
        .cloned()
        .collect();
    roots.sort_by(|left, right| left.as_str().cmp(right.as_str()));
    roots.dedup();
    roots
}

fn is_lsl_document(uri: &Url) -> bool {
    uri.scheme() == "file" && uri.path().to_ascii_lowercase().ends_with(".lsl")
}

fn schedule_affected_roots(
    connection: &Connection,
    state: &mut ServerState,
    worker: &AnalysisWorker,
    changed_uri: &Url,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let roots = affected_roots_for_document(state, changed_uri);
    schedule_roots(connection, state, worker, roots)
}

fn schedule_roots(
    connection: &Connection,
    state: &mut ServerState,
    worker: &AnalysisWorker,
    roots: Vec<Url>,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    if roots.is_empty() {
        return Ok(());
    }

    let mut tasks = Vec::with_capacity(roots.len());
    for root_uri in roots {
        state.symbols_by_root.remove(&root_uri);
        state.workspace_symbols_by_root.remove(&root_uri);
        if !state.documents.contains_key(&root_uri) {
            continue;
        }
        let root_path = match root_uri.to_file_path() {
            Ok(path) => path,
            Err(_) => {
                publish_for_root(connection, state, &root_uri, HashMap::new())?;
                continue;
            }
        };
        let workspace_root = workspace_root_for_document(
            &root_uri,
            &state.workspace_folders,
            &state.known_workspace_folders,
        );
        match load_document_config(
            &root_path,
            workspace_root.as_deref(),
            state.config_path.as_deref(),
            state.documents.as_ref(),
        ) {
            Ok((config, configuration_dependencies)) => {
                state.configuration_errors_by_root.remove(&root_uri);
                if let Some(task) = make_analysis_task(
                    root_uri,
                    Arc::clone(&state.documents),
                    state.open_documents.clone(),
                    config,
                    configuration_dependencies,
                    state.workspace_revision,
                ) {
                    tasks.push(task);
                }
            }
            Err(error) => {
                // A failed config/manifest parse has no worker result from
                // which to retain file dependencies. Keep a conservative
                // incomplete entry so editing any local file can recover it.
                if let Ok(path) = root_uri.to_file_path() {
                    state
                        .dependencies_by_root
                        .entry(root_uri.clone())
                        .or_insert_with(|| HashSet::from([normalize_path(&path)]));
                    state
                        .dependency_tracking_incomplete_by_root
                        .insert(root_uri.clone());
                }
                let should_report = state
                    .configuration_errors_by_root
                    .insert(root_uri.clone(), error.clone())
                    .as_ref()
                    != Some(&error);
                eprintln!("NeoLint configuration for {root_uri}: {error}");
                publish_for_root(connection, state, &root_uri, HashMap::new())?;
                if should_report {
                    send_show_message(
                        connection,
                        MessageType::ERROR,
                        &format!("NeoLint configuration for {}: {error}", root_uri),
                    )?;
                }
            }
        }
    }
    worker.schedule_many(tasks);
    Ok(())
}

fn handle_analysis_result(
    connection: &Connection,
    state: &mut ServerState,
    worker: &AnalysisWorker,
    result: AnalysisResult,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    if !analysis_snapshot_is_current(state, &result) {
        // A newer document snapshot arrived while the task was running.
        // Replacing the pending task coalesces any intermediate edits.
        schedule_roots(connection, state, worker, vec![result.root_uri.clone()])?;
        return Ok(());
    }

    match result.diagnostics {
        Ok(diagnostics) => {
            // A declared project root may close while its analysis is running.
            // Its compact workspace-symbol result remains useful, but a
            // completed task must never republish diagnostics for a closed URI.
            let diagnostics = diagnostics
                .into_iter()
                .filter(|(uri, _)| state.open_documents.contains(uri))
                .collect();
            if let Some(index) = result.symbols {
                state.workspace_symbols_by_root.insert(
                    result.root_uri.clone(),
                    CachedWorkspaceSymbols {
                        version: result.root_version,
                        revision: result.root_revision,
                        entries: index.workspace_symbols.clone(),
                    },
                );
                if state.open_documents.contains(&result.root_uri) {
                    state.symbols_by_root.insert(
                        result.root_uri.clone(),
                        CachedScriptSymbols {
                            version: result.root_version,
                            revision: result.root_revision,
                            index,
                            fixes: result.fixes,
                        },
                    );
                }
            }
            state
                .dependencies_by_root
                .insert(result.root_uri.clone(), result.dependencies);
            if result.dependencies_complete {
                state
                    .dependency_tracking_incomplete_by_root
                    .remove(&result.root_uri);
            } else {
                state
                    .dependency_tracking_incomplete_by_root
                    .insert(result.root_uri.clone());
            }
            publish_for_root(connection, state, &result.root_uri, diagnostics)?;
        }
        Err(error) => {
            // Keep the last successful dependency set. A failed disk read or
            // preprocessing attempt must not erase the edges that let a later
            // include edit recover this root.
            state
                .dependencies_by_root
                .entry(result.root_uri.clone())
                .or_insert_with(|| {
                    result
                        .root_uri
                        .to_file_path()
                        .ok()
                        .map(|path| HashSet::from([normalize_path(&path)]))
                        .unwrap_or_default()
                });
            // The failed attempt may not have completed include discovery.
            // Preserve the last successful edges but fall back to watching all
            // local file operations until a later analysis succeeds.
            state
                .dependency_tracking_incomplete_by_root
                .insert(result.root_uri.clone());
            eprintln!("NeoLint analysis failed for {}: {error}", result.root_uri);
            publish_for_root(connection, state, &result.root_uri, HashMap::new())?;
            send_show_message(
                connection,
                MessageType::WARNING,
                &format!("NeoLint could not analyze this document: {error}"),
            )?;
        }
    }
    Ok(())
}

#[derive(Debug)]
enum AnalyzeDocumentError {
    Cancelled,
    Failure(String),
}

impl From<String> for AnalyzeDocumentError {
    fn from(error: String) -> Self {
        Self::Failure(error)
    }
}

#[allow(dead_code)] // Used by the LSP unit tests and the non-incremental path.
fn analyze_document(
    root_uri: &Url,
    document: &DocumentState,
    config: &LintConfig,
    open_documents: &HashMap<Url, DocumentState>,
    cancellation: &AnalysisCancellationToken,
) -> Result<AnalyzedDocument, AnalyzeDocumentError> {
    let open_document_uris = open_documents.keys().cloned().collect();
    analyze_document_with_reuse(
        root_uri,
        document,
        config,
        open_documents,
        &open_document_uris,
        cancellation,
        None,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn analyze_document_with_reuse(
    root_uri: &Url,
    document: &DocumentState,
    config: &LintConfig,
    open_documents: &HashMap<Url, DocumentState>,
    open_document_uris: &HashSet<Url>,
    cancellation: &AnalysisCancellationToken,
    reuse: Option<&mut ReuseSource>,
    retain_fragments: bool,
) -> Result<AnalyzedDocument, AnalyzeDocumentError> {
    if cancellation.is_cancelled() {
        return Err(AnalyzeDocumentError::Cancelled);
    }
    let root_path = root_uri.to_file_path().map_err(|_| {
        AnalyzeDocumentError::Failure(format!("unsupported document URI: {root_uri}"))
    })?;
    let display_name = root_path.to_string_lossy().into_owned();

    let mut open_documents_by_uri: Vec<_> = open_documents.iter().collect();
    open_documents_by_uri.sort_by(|(left, _), (right, _)| left.as_str().cmp(right.as_str()));
    let mut open_paths = HashMap::<PathBuf, Url>::new();
    let mut include_overlays = HashMap::<PathBuf, Arc<str>>::new();
    for (uri, open_document) in open_documents_by_uri {
        if cancellation.is_cancelled() {
            return Err(AnalyzeDocumentError::Cancelled);
        }
        if let Ok(path) = uri.to_file_path() {
            let path = normalize_path(&path);
            // Resolve URI aliases deterministically for both buffer text and source mapping.
            if !open_paths.contains_key(&path) {
                open_paths.insert(path.clone(), uri.clone());
                include_overlays.insert(path, Arc::clone(&open_document.text));
            }
        }
    }

    let mut run =
        AnalysisRun::new().map_err(|error| AnalyzeDocumentError::Failure(error.to_string()))?;
    let unit_index = if config.preprocess_enabled() {
        let settings = PreprocessSettings::full()
            .with_dialect(config.dialect())
            .with_include_dirs(config.include_dirs().to_vec());
        run.add_preprocessed_text_cancellable_with_overlays(
            &display_name,
            &document.text,
            settings,
            include_overlays,
            cancellation,
        )
        .map_err(|error| match error {
            CancellableSetupError::Cancelled => AnalyzeDocumentError::Cancelled,
            CancellableSetupError::Setup(error) => AnalyzeDocumentError::Failure(error.to_string()),
        })?
    } else if config.engine() == AnalysisEngine::Legacy {
        run.add_legacy_text(&display_name, &document.text)
            .map_err(|error| AnalyzeDocumentError::Failure(error.to_string()))?
    } else {
        run.add_prepared_text(&display_name, &document.text)
            .map_err(|error| AnalyzeDocumentError::Failure(error.to_string()))?
    };

    if cancellation.is_cancelled() {
        return Err(AnalyzeDocumentError::Cancelled);
    }

    let unit = run
        .unit(unit_index)
        .ok_or_else(|| "analysis unit disappeared after construction".to_owned())?;
    let prepared = unit.prepared_source();
    let output = unit
        .analyze_with_config_cancellable_with_ast(
            config,
            &EngineAnalysisOptions::default(),
            cancellation,
            reuse,
            retain_fragments,
        )
        .map_err(|error| match error {
            CancellableAnalysisError::Cancelled => AnalyzeDocumentError::Cancelled,
            CancellableAnalysisError::Analysis(error) => {
                AnalyzeDocumentError::Failure(error.to_string())
            }
        })?;
    let analysis = output.analysis;
    let ast_product = output.ast;

    let dependencies = source_dependencies(
        root_uri,
        unit.manager().files(),
        unit.manager().include_dependencies(),
    );
    let dependencies_complete = unit.manager().include_dependencies_complete();

    let mut output = HashMap::<Url, Vec<LspDiagnostic>>::new();
    if open_document_uris.contains(root_uri) {
        output.entry(root_uri.clone()).or_default();
    }
    let mut fixes = Vec::new();
    let root_source = unit.root();

    for rendered in analysis.diagnostics() {
        if cancellation.is_cancelled() {
            return Err(AnalyzeDocumentError::Cancelled);
        }
        let source_id = rendered.source();
        let Some(source_file) = unit.manager().file(source_id) else {
            continue;
        };
        let source_uri = if Some(source_id) == root_source {
            Some(root_uri.clone())
        } else {
            uri_for_open_source(source_file, &open_paths, open_documents)
        };
        let Some(source_uri) = source_uri else {
            continue;
        };
        if !open_document_uris.contains(&source_uri) {
            continue;
        }
        let Some(open_source) = open_documents.get(&source_uri) else {
            continue;
        };
        // The preprocessor uses the selected immutable open-buffer overlay.
        // Keep this guard as a defensive check for sources not loaded via overlays.
        if source_file.text() != open_source.text.as_ref() {
            continue;
        }

        let span = rendered.diagnostic().span;
        let range = span_to_range(source_file.text(), span)?;
        let mut related_information = Vec::new();
        for related in rendered.related() {
            let Some(related_file) = unit.manager().file(related.span.source()) else {
                continue;
            };
            let related_uri = if Some(related.span.source()) == root_source {
                Some(root_uri.clone())
            } else {
                uri_for_open_source(related_file, &open_paths, open_documents)
            };
            let Some(related_uri) = related_uri else {
                continue;
            };
            let Some(related_document) = open_documents.get(&related_uri) else {
                continue;
            };
            if related_file.text() != related_document.text.as_ref() {
                continue;
            }
            let related_range = source_span_to_range(related_file.text(), related.span)?;
            related_information.push(DiagnosticRelatedInformation {
                location: Location {
                    uri: related_uri,
                    range: related_range,
                },
                message: related.label.clone(),
            });
        }

        let diagnostic = LspDiagnostic {
            range,
            severity: Some(map_severity(rendered.diagnostic().severity)),
            code: Some(lsp_types::NumberOrString::String(
                rendered.diagnostic().code.to_owned(),
            )),
            source: Some(SERVER_NAME.to_owned()),
            message: rendered.diagnostic().message.clone(),
            related_information: if related_information.is_empty() {
                None
            } else {
                Some(related_information)
            },
            ..Default::default()
        };
        // A fix belongs to the source document that owns the diagnostic, not
        // necessarily the analysis root. Open include buffers are first-class
        // edit targets when the source map proves every edit is direct.
        if let Some(open_source) = open_documents.get(&source_uri) {
            for fix in rendered.fixes() {
                if fix.safety != FixSafety::Safe
                    || fix
                        .edits
                        .iter()
                        .any(|edit| edit.source != rendered.source())
                {
                    continue;
                }
                fixes.push(RootFix {
                    diagnostic: diagnostic.clone(),
                    uri: source_uri.clone(),
                    version: open_source.version,
                    revision: open_source.revision,
                    fix: fix.clone(),
                });
            }
        }
        output.entry(source_uri).or_default().push(diagnostic);
    }
    if cancellation.is_cancelled() {
        return Err(AnalyzeDocumentError::Cancelled);
    }
    let symbol_locations = SymbolLocationContext {
        root_uri,
        source_files: unit.manager().files(),
        open_paths: &open_paths,
    };
    let symbols = Arc::new(
        match &ast_product {
            Some(product) => build_symbol_index_for_ast(
                &product.ast,
                config,
                prepared,
                root_source,
                &symbol_locations,
                cancellation,
            ),
            None => {
                let (symbol_source, parser_options) = prepared.map_or(
                    (document.text.as_ref(), crate::ast::AstParseOptions::lsl()),
                    |prepared| {
                        (
                            prepared.text(),
                            crate::ast::AstParseOptions::from_flags(
                                prepared.switches_enabled(),
                                prepared.lazy_lists_enabled(),
                            ),
                        )
                    },
                );
                build_script_symbol_index(
                    symbol_source,
                    config,
                    parser_options,
                    cancellation,
                    prepared,
                    root_source,
                    &symbol_locations,
                )
            }
        }
        .ok_or(AnalyzeDocumentError::Cancelled)?,
    );
    if cancellation.is_cancelled() {
        return Err(AnalyzeDocumentError::Cancelled);
    }
    Ok(AnalyzedDocument {
        diagnostics: output,
        dependencies,
        dependencies_complete,
        symbols,
        fixes,
        parse: ast_product,
    })
}

fn build_script_symbol_index(
    source: &str,
    config: &LintConfig,
    parser_options: crate::ast::AstParseOptions,
    cancellation: &AnalysisCancellationToken,
    prepared: Option<&crate::preprocessor::PreparedSource>,
    root_source: Option<crate::source::SourceId>,
    locations: &SymbolLocationContext<'_>,
) -> Option<ScriptSymbolIndex> {
    // The primary analysis and editor index must share one effective source:
    // inactive conditional branches are absent and macro expansions are
    // represented in the AST. SourceMap projects each indexed occurrence back
    // onto the exact open root buffer before it is exposed to the editor.
    let (tokens, _) = crate::lexer::lex_cancellable(source, cancellation)?;
    let (ast, _) =
        crate::ast::parse_ast_with_options_cancellable(&tokens, parser_options, cancellation)?;
    build_symbol_index_for_ast(&ast, config, prepared, root_source, locations, cancellation)
}

/// Build the editor index from an AST the caller already parsed.
fn build_symbol_index_for_ast(
    ast: &crate::ast::Ast,
    config: &LintConfig,
    prepared: Option<&crate::preprocessor::PreparedSource>,
    root_source: Option<crate::source::SourceId>,
    locations: &SymbolLocationContext<'_>,
    cancellation: &AnalysisCancellationToken,
) -> Option<ScriptSymbolIndex> {
    let scopes = ScopeTree::build_with_catalog(
        ast,
        builtins::catalog_for_target(config.target()),
        config.target(),
    );
    let workspace_symbols = build_workspace_symbol_entries(
        ast,
        &scopes,
        prepared,
        root_source,
        locations,
        cancellation,
    )?;
    let facts = crate::ast_semantic::expressions::collect_facts(ast, &scopes);
    let mut function_signatures = HashMap::new();
    let mut function_snippets = HashMap::new();
    let mut function_plain_calls = HashMap::new();
    for item in &ast.items {
        if let TopLevel::Function(function) = item {
            let return_type = function
                .return_type
                .map(|ty| type_name(ty.kind))
                .unwrap_or("void");
            let parameters = function
                .parameters
                .iter()
                .map(|parameter| format!("{} {}", type_name(parameter.ty.kind), parameter.name))
                .collect::<Vec<_>>()
                .join(", ");
            function_signatures.insert(
                function.name_span.start,
                format!("{return_type} {}({parameters})", function.name),
            );
            let parameter_names = function
                .parameters
                .iter()
                .map(|parameter| parameter.name.as_str())
                .collect::<Vec<_>>();
            function_snippets.insert(
                function.name_span.start,
                function_call_snippet(&function.name, parameter_names.iter().copied()),
            );
            function_plain_calls.insert(
                function.name_span.start,
                function_call_plain(&function.name, parameter_names.iter().copied()),
            );
        }
    }
    for recovered in &ast.recovered_functions {
        function_signatures
            .entry(recovered.name_span.start)
            .or_insert_with(|| {
                format!(
                    "{} {}({})",
                    recovered.return_type,
                    recovered.name,
                    recovered.parameter_types.join(", ")
                )
            });
        let parameters = (0..recovered.parameter_types.len())
            .map(|index| format!("arg{}", index + 1))
            .collect::<Vec<_>>();
        function_snippets
            .entry(recovered.name_span.start)
            .or_insert_with(|| {
                function_call_snippet(&recovered.name, parameters.iter().map(String::as_str))
            });
        function_plain_calls
            .entry(recovered.name_span.start)
            .or_insert_with(|| {
                function_call_plain(&recovered.name, parameters.iter().map(String::as_str))
            });
    }

    let mut occurrences = Vec::new();
    let mut occurrence_indices = HashMap::new();

    // Declarations themselves are valid hover/definition locations. A
    // declaration originating in an include can still provide contextual
    // hover text, but definition is deliberately limited to the open root.
    for scope in scopes.scopes() {
        for symbol in &scope.symbols {
            if cancellation.is_cancelled() {
                return None;
            }
            // Declarations in included files have no location in the currently
            // open root buffer, so keep navigation scoped to this script.
            if let Some(span) = map_index_span(prepared, root_source, symbol.span) {
                push_symbol_occurrence(
                    &mut occurrences,
                    &mut occurrence_indices,
                    SymbolOccurrence {
                        span,
                        hover: hover_for_user_symbol(&function_signatures, symbol),
                        definition: Some(span),
                    },
                );
            }
        }
    }

    // Resolve each parsed identifier reference using the same lexical scope
    // and declaration-order rules as semantic analysis. Component selectors
    // are not IdentifierUse nodes in the AST, so `position.x` cannot bind to an
    // unrelated variable named `x`.
    for usage in &facts.uses {
        if cancellation.is_cancelled() {
            return None;
        }
        let identifier = usage.identifier;
        let user_symbol = scopes
            .lookup_value_at(usage.scope, &identifier.name, identifier.span.start)
            .or_else(|| {
                scopes
                    .lookup(usage.scope, &identifier.name)
                    .filter(|symbol| symbol.kind == SymbolKind::Function)
            });
        let (hover, definition) = if let Some(symbol) = user_symbol {
            let definition = map_index_span(prepared, root_source, symbol.span);
            (
                hover_for_user_symbol(&function_signatures, symbol),
                definition,
            )
        } else {
            let Some(hover) = hover_for_builtin(&scopes, &identifier.name) else {
                continue;
            };
            (hover, None)
        };
        let Some(span) = map_index_span(prepared, root_source, identifier.span) else {
            continue;
        };
        push_symbol_occurrence(
            &mut occurrences,
            &mut occurrence_indices,
            SymbolOccurrence {
                span,
                hover,
                definition,
            },
        );
    }

    // Event names are declaration-like built-in uses, rather than expression
    // Identifier nodes, so index them explicitly from the parsed active AST.
    for item in &ast.items {
        let TopLevel::State(state) = item else {
            continue;
        };
        for event in &state.events {
            if cancellation.is_cancelled() {
                return None;
            }
            let Some(signature) = scopes.builtin_events().get(&event.name) else {
                continue;
            };
            let Some(span) = map_index_span(prepared, root_source, event.name_span) else {
                continue;
            };
            push_symbol_occurrence(
                &mut occurrences,
                &mut occurrence_indices,
                SymbolOccurrence {
                    span,
                    hover: format_builtin_signature(signature),
                    definition: None,
                },
            );
        }
    }

    occurrences.sort_by_key(|occurrence| (occurrence.span.start, occurrence.span.end));
    let mut scope_ranges = Vec::new();
    for ((start, end), scope) in scopes.scope_ranges() {
        if cancellation.is_cancelled() {
            return None;
        }
        for mapped in map_index_spans(prepared, root_source, byte_span(start, end)) {
            scope_ranges.push(((mapped.start, mapped.end), scope));
        }
    }
    // `ScopeTree::scope_ranges` walks hash maps, so normalize the order before
    // exposing it to the editor. This keeps the index deterministic across
    // analyses and identical between incremental and full parses.
    scope_ranges.sort_by_key(|((start, end), _)| (*start, *end));
    let mut symbol_declaration_starts = HashMap::new();
    for (scope_index, scope) in scopes.scopes().iter().enumerate() {
        for symbol in &scope.symbols {
            if cancellation.is_cancelled() {
                return None;
            }
            if let Some(declaration_start) =
                map_index_declaration_start(prepared, root_source, symbol.span)
            {
                symbol_declaration_starts.insert(
                    (scope_index, symbol.span.start, symbol.span.end),
                    declaration_start,
                );
            }
        }
    }

    (!cancellation.is_cancelled()).then_some(ScriptSymbolIndex {
        occurrences,
        scope_tree: scopes,
        scope_ranges,
        symbol_declaration_starts,
        function_signatures,
        function_snippets,
        function_plain_calls,
        workspace_symbols,
    })
}

fn build_workspace_symbol_entries(
    ast: &crate::ast::Ast,
    scopes: &ScopeTree,
    prepared: Option<&crate::preprocessor::PreparedSource>,
    root_source: Option<crate::source::SourceId>,
    locations: &SymbolLocationContext<'_>,
    cancellation: &AnalysisCancellationToken,
) -> Option<Vec<WorkspaceSymbolEntry>> {
    let root_scope = scopes.scope(scopes.root())?;
    let root_container_name = locations
        .root_uri
        .to_file_path()
        .ok()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| locations.root_uri.to_string());
    let mut entries = Vec::new();
    for symbol in &root_scope.symbols {
        if cancellation.is_cancelled() {
            return None;
        }
        if entries.len() >= MAX_SYMBOLS_PER_ROOT {
            break;
        }
        let kind = match symbol.kind {
            SymbolKind::Function => LspSymbolKind::FUNCTION,
            SymbolKind::GlobalVariable => LspSymbolKind::VARIABLE,
            SymbolKind::Parameter | SymbolKind::Local => continue,
        };
        let Some(location) =
            workspace_symbol_location(symbol.span, prepared, root_source, locations)
        else {
            continue;
        };
        entries.push(WorkspaceSymbolEntry {
            root_uri: locations.root_uri.clone(),
            name: symbol.name.clone(),
            kind,
            location,
            container_name: root_container_name.clone(),
        });
    }

    // LSL states and event handlers are AST declarations but not lexical
    // ScopeTree bindings. Include them in navigation without changing semantic
    // lookup or merging any state/event declarations across roots.
    for item in &ast.items {
        if cancellation.is_cancelled() {
            return None;
        }
        let TopLevel::State(state) = item else {
            continue;
        };
        if !state.name_missing && !state.name.is_empty() {
            if entries.len() >= MAX_SYMBOLS_PER_ROOT {
                break;
            }
            if let Some(location) =
                workspace_symbol_location(state.name_span, prepared, root_source, locations)
            {
                entries.push(WorkspaceSymbolEntry {
                    root_uri: locations.root_uri.clone(),
                    name: state.name.clone(),
                    kind: LspSymbolKind::NAMESPACE,
                    location,
                    container_name: root_container_name.clone(),
                });
            }
        }
        for event in &state.events {
            if cancellation.is_cancelled() {
                return None;
            }
            if entries.len() >= MAX_SYMBOLS_PER_ROOT {
                break;
            }
            if event.name.is_empty() {
                continue;
            }
            let Some(location) =
                workspace_symbol_location(event.name_span, prepared, root_source, locations)
            else {
                continue;
            };
            entries.push(WorkspaceSymbolEntry {
                root_uri: locations.root_uri.clone(),
                name: event.name.clone(),
                kind: LspSymbolKind::EVENT,
                location,
                container_name: format!("{}::{}", root_container_name, state.name),
            });
        }
        if entries.len() >= MAX_SYMBOLS_PER_ROOT {
            break;
        }
    }
    entries.sort_by(|left, right| {
        left.name
            .to_lowercase()
            .cmp(&right.name.to_lowercase())
            .then_with(|| left.name.cmp(&right.name))
            .then_with(|| left.location.uri.as_str().cmp(right.location.uri.as_str()))
            .then_with(|| {
                (
                    left.location.range.start.line,
                    left.location.range.start.character,
                )
                    .cmp(&(
                        right.location.range.start.line,
                        right.location.range.start.character,
                    ))
            })
    });
    Some(entries)
}

fn workspace_symbol_location(
    span: Span,
    prepared: Option<&crate::preprocessor::PreparedSource>,
    root_source: Option<crate::source::SourceId>,
    locations: &SymbolLocationContext<'_>,
) -> Option<Location> {
    if let (Some(prepared), Some(root_source)) = (prepared, root_source) {
        let prepared_span = prepared.prepared_span(span).ok()?;
        let resolved = prepared.map().resolve_span(prepared_span).ok()?;
        let source_span = resolved.primary();
        let source_file = locations
            .source_files
            .iter()
            .find(|file| file.id() == source_span.source())?;
        let uri = if source_span.source() == root_source {
            locations.root_uri.clone()
        } else {
            let path = source_file.canonical_path()?;
            locations
                .open_paths
                .get(&normalize_path(path))
                .cloned()
                .or_else(|| Url::from_file_path(path).ok())?
        };
        return Some(Location {
            uri,
            range: source_span_to_range(source_file.text(), source_span).ok()?,
        });
    }

    let root_source = root_source?;
    let source_file = locations
        .source_files
        .iter()
        .find(|file| file.id() == root_source)?;
    Some(Location {
        uri: locations.root_uri.clone(),
        range: span_to_range(source_file.text(), span).ok()?,
    })
}

/// Resolve every root-source segment covered by an AST/prepared span.
///
/// Scope bodies can cross removed preprocessor directives or included source
/// segments. `ResolvedSpan::primary()` alone is only one contiguous origin
/// run; its related spans retain the other runs, which are needed to identify
/// the active lexical scope at later cursor positions in the same body.
fn map_index_spans(
    prepared: Option<&crate::preprocessor::PreparedSource>,
    root_source: Option<crate::source::SourceId>,
    span: Span,
) -> Vec<Span> {
    let (Some(prepared), Some(root_source)) = (prepared, root_source) else {
        return vec![span];
    };
    let Ok(prepared_span) = prepared.prepared_span(span) else {
        return Vec::new();
    };
    let Ok(resolved) = prepared.map().resolve_span(prepared_span) else {
        return Vec::new();
    };
    let mut mapped = Vec::new();
    for source_span in std::iter::once(resolved.primary()).chain(resolved.related().iter().copied())
    {
        if source_span.source() != root_source {
            continue;
        }
        if let Ok(rendered) = prepared.map().render_span(source_span) {
            if !mapped.contains(&rendered) {
                mapped.push(rendered);
            }
        }
    }
    mapped
}

/// Return the declaration's visibility start in the open root buffer.
///
/// For a macro-expanded declaration the primary source location can be the
/// macro definition. The root invocation is retained in the provenance chain,
/// so the latest root location marks when the declaration becomes visible.
/// Included-file declarations have no root location and return `None`; they
/// are visible throughout the including root.
fn map_index_declaration_start(
    prepared: Option<&crate::preprocessor::PreparedSource>,
    root_source: Option<crate::source::SourceId>,
    span: Span,
) -> Option<usize> {
    let (Some(prepared), Some(root_source)) = (prepared, root_source) else {
        return Some(span.start);
    };
    let prepared_span = prepared.prepared_span(span).ok()?;
    let resolved = prepared.map().resolve_span(prepared_span).ok()?;
    std::iter::once(resolved.primary())
        .chain(resolved.related().iter().copied())
        .filter(|source_span| source_span.source() == root_source)
        .map(|source_span| source_span.start())
        .max()
}

/// Resolve an AST/prepared span to a span in the open root source. Without a
/// prepared map (the Legacy-only path), AST offsets already address the root.
fn map_index_span(
    prepared: Option<&crate::preprocessor::PreparedSource>,
    root_source: Option<crate::source::SourceId>,
    span: Span,
) -> Option<Span> {
    let (Some(prepared), Some(root_source)) = (prepared, root_source) else {
        return Some(span);
    };
    let prepared_span = prepared.prepared_span(span).ok()?;
    let resolved = prepared.map().resolve_span(prepared_span).ok()?;
    let source_span = resolved.primary();
    (source_span.source() == root_source)
        .then(|| prepared.map().render_span(source_span).ok())
        .flatten()
}

fn push_symbol_occurrence(
    occurrences: &mut Vec<SymbolOccurrence>,
    occurrence_indices: &mut HashMap<(usize, usize), usize>,
    occurrence: SymbolOccurrence,
) {
    let key = (occurrence.span.start, occurrence.span.end);
    if let Some(index) = occurrence_indices.get(&key).copied() {
        let existing = &mut occurrences[index];
        if existing.definition.is_none() && occurrence.definition.is_some() {
            *existing = occurrence;
        }
        return;
    }
    occurrence_indices.insert(key, occurrences.len());
    occurrences.push(occurrence);
}

fn handle_request(
    request: lsp_server::Request,
    state: &ServerState,
    completion_snippet_support: bool,
    code_action_quickfix_support: bool,
    code_action_is_preferred_support: bool,
    workspace_edit_document_changes: bool,
) -> Response {
    let lsp_server::Request { id, method, params } = request;
    if method == "workspace/symbol" {
        let params = match serde_json::from_value::<WorkspaceSymbolParams>(params) {
            Ok(params) => params,
            Err(error) => {
                return Response {
                    id,
                    result: None,
                    error: Some(ResponseError {
                        code: lsp_server::ErrorCode::InvalidParams as i32,
                        message: format!("invalid workspace symbol parameters: {error}"),
                        data: None,
                    }),
                };
            }
        };
        let symbols = workspace_symbols_at(state, &params.query);
        return Response {
            id,
            result: Some(serde_json::to_value(symbols).unwrap_or(Value::Null)),
            error: None,
        };
    }
    if method == "textDocument/codeAction" {
        let params = match serde_json::from_value::<CodeActionParams>(params) {
            Ok(params) => params,
            Err(error) => {
                return Response {
                    id,
                    result: None,
                    error: Some(ResponseError {
                        code: lsp_server::ErrorCode::InvalidParams as i32,
                        message: format!("invalid code action parameters: {error}"),
                        data: None,
                    }),
                };
            }
        };
        let actions = code_actions_at(
            state,
            &params,
            code_action_quickfix_support,
            code_action_is_preferred_support,
            workspace_edit_document_changes,
        );
        return Response {
            id,
            result: Some(serde_json::to_value(actions).unwrap_or(Value::Null)),
            error: None,
        };
    }
    if method != "textDocument/hover"
        && method != "textDocument/definition"
        && method != "textDocument/completion"
    {
        return Response {
            id,
            result: None,
            error: Some(ResponseError {
                code: lsp_server::ErrorCode::MethodNotFound as i32,
                message: format!("unsupported request: {method}"),
                data: None,
            }),
        };
    }
    let params = match serde_json::from_value::<TextDocumentPositionParams>(params) {
        Ok(params) => params,
        Err(error) => {
            return Response {
                id,
                result: None,
                error: Some(ResponseError {
                    code: lsp_server::ErrorCode::InvalidParams as i32,
                    message: format!("invalid text document position: {error}"),
                    data: None,
                }),
            };
        }
    };

    let result = match method.as_str() {
        "textDocument/hover" => {
            serde_json::to_value(hover_at(state, &params)).unwrap_or(Value::Null)
        }
        "textDocument/definition" => {
            serde_json::to_value(definition_at(state, &params)).unwrap_or(Value::Null)
        }
        "textDocument/completion" => {
            serde_json::to_value(completion_at(state, &params, completion_snippet_support))
                .unwrap_or(Value::Null)
        }
        _ => Value::Null,
    };
    Response {
        id,
        result: Some(result),
        error: None,
    }
}

fn code_actions_at(
    state: &ServerState,
    params: &CodeActionParams,
    quickfix_support: bool,
    is_preferred_support: bool,
    document_changes_support: bool,
) -> Vec<CodeActionOrCommand> {
    if !quickfix_support
        || !document_changes_support
        || params
            .context
            .only
            .as_ref()
            .is_some_and(|kinds| !kinds.contains(&CodeActionKind::QUICKFIX))
    {
        return Vec::new();
    }
    let uri = &params.text_document.uri;
    let Some(document) = state.documents.get(uri) else {
        return Vec::new();
    };

    // Fixes can originate from any current root analysis that includes this
    // document. The document's own version and revision are checked separately
    // from the root cache's snapshot so an include edit cannot reuse stale fixes.
    let mut matching_fixes = Vec::new();
    for (root_uri, cached) in &state.symbols_by_root {
        let Some(root_document) = state.documents.get(root_uri) else {
            continue;
        };
        if cached.version != root_document.version || cached.revision != root_document.revision {
            continue;
        }
        for anchored in &cached.fixes {
            if &anchored.uri == uri
                && anchored.version == document.version
                && anchored.revision == document.revision
            {
                matching_fixes.push(anchored);
            }
        }
    }

    let mut actions = Vec::new();
    let mut emitted = HashSet::new();

    for requested in &params.context.diagnostics {
        for anchored in &matching_fixes {
            // The fix must belong to this exact open document snapshot.
            if &anchored.uri != uri
                || anchored.version != document.version
                || anchored.revision != document.revision
            {
                continue;
            }
            if anchored.fix.safety != FixSafety::Safe
                || !diagnostic_matches(&anchored.diagnostic, requested)
                || crate::fix::validate_fix_structure(&anchored.fix).is_err()
            {
                continue;
            }
            let mut edits = Vec::with_capacity(anchored.fix.edits.len());
            let mut failed = false;
            for edit in &anchored.fix.edits {
                let Ok(range) = span_to_range(&document.text, edit.span) else {
                    failed = true;
                    break;
                };
                edits.push(OneOf::Left(TextEdit::new(range, edit.replacement.clone())));
            }
            if failed || edits.is_empty() {
                continue;
            }
            // Deterministic edit order independent of rule traversal order.
            edits.sort_by_key(|edit| match edit {
                OneOf::Left(edit) => (
                    edit.range.start.line,
                    edit.range.start.character,
                    edit.range.end.line,
                    edit.range.end.character,
                ),
                OneOf::Right(_) => (u32::MAX, u32::MAX, u32::MAX, u32::MAX),
            });
            let workspace_edit = WorkspaceEdit {
                document_changes: Some(DocumentChanges::Edits(vec![TextDocumentEdit {
                    text_document: OptionalVersionedTextDocumentIdentifier::new(
                        uri.clone(),
                        document.version,
                    ),
                    edits,
                }])),
                ..Default::default()
            };
            let action = CodeActionOrCommand::CodeAction(CodeAction {
                title: anchored.fix.title.clone(),
                kind: Some(CodeActionKind::QUICKFIX),
                diagnostics: Some(vec![anchored.diagnostic.clone()]),
                edit: Some(workspace_edit),
                is_preferred: is_preferred_support.then_some(true),
                ..Default::default()
            });
            let key = serde_json::to_string(&action).unwrap_or_default();
            if emitted.insert(key) {
                actions.push(action);
            }
        }
    }
    actions
}

/// A requested code-action diagnostic must match the diagnostic the fix was
/// published with. This prevents an unrelated or forged diagnostic from
/// activating a fix for a different finding at the same position.
fn diagnostic_matches(published: &LspDiagnostic, requested: &LspDiagnostic) -> bool {
    published.code == requested.code
        && published.range == requested.range
        && published.message == requested.message
        && published.source == requested.source
}

#[allow(deprecated)] // lsp-types 0.95 retains this field for LSP 3.15 compatibility.
fn workspace_symbols_at(state: &ServerState, query: &str) -> Vec<SymbolInformation> {
    let mut roots: Vec<_> = state.workspace_symbols_by_root.keys().collect();
    roots.sort_by(|left, right| left.as_str().cmp(right.as_str()));

    let query = query.trim().to_lowercase();
    let mut matches = Vec::new();
    let mut scanned = 0usize;
    for root_uri in roots {
        let Some(document) = state.documents.get(root_uri) else {
            continue;
        };
        let Some(cached) = state.workspace_symbols_by_root.get(root_uri) else {
            continue;
        };
        if cached.version != document.version || cached.revision != document.revision {
            continue;
        }
        for entry in &cached.entries {
            if scanned >= MAX_WORKSPACE_SYMBOL_SCAN {
                break;
            }
            scanned += 1;
            let Some(score) = workspace_symbol_match_score(&entry.name, &query) else {
                continue;
            };
            matches.push((score, entry));
        }
        if scanned >= MAX_WORKSPACE_SYMBOL_SCAN {
            break;
        }
    }

    matches.sort_by(|(left_score, left), (right_score, right)| {
        left_score
            .cmp(right_score)
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
            .then_with(|| left.name.cmp(&right.name))
            .then_with(|| left.root_uri.as_str().cmp(right.root_uri.as_str()))
            .then_with(|| left.location.uri.as_str().cmp(right.location.uri.as_str()))
            .then_with(|| {
                (
                    left.location.range.start.line,
                    left.location.range.start.character,
                    left.location.range.end.line,
                    left.location.range.end.character,
                )
                    .cmp(&(
                        right.location.range.start.line,
                        right.location.range.start.character,
                        right.location.range.end.line,
                        right.location.range.end.character,
                    ))
            })
    });

    matches
        .into_iter()
        .take(MAX_WORKSPACE_SYMBOL_RESULTS)
        .map(|(_, entry)| SymbolInformation {
            name: entry.name.clone(),
            kind: entry.kind,
            tags: None,
            deprecated: None,
            location: entry.location.clone(),
            container_name: Some(entry.container_name.clone()),
        })
        .collect()
}

/// Case-insensitive fuzzy matching with deterministic preference for exact,
/// prefix and contiguous matches. The returned gap count breaks fuzzy ties.
fn workspace_symbol_match_score(name: &str, query: &str) -> Option<(u8, usize)> {
    if query.is_empty() {
        return Some((4, 0));
    }
    let name = name.to_lowercase();
    if name == query {
        return Some((0, 0));
    }
    if name.starts_with(query) {
        return Some((1, name.len().saturating_sub(query.len())));
    }
    if let Some(position) = name.find(query) {
        return Some((2, position));
    }

    let mut chars = name.chars();
    let mut gaps = 0usize;
    for needle in query.chars() {
        let mut found = false;
        for candidate in chars.by_ref() {
            if candidate == needle {
                found = true;
                break;
            }
            gaps = gaps.saturating_add(1);
        }
        if !found {
            return None;
        }
    }
    Some((3, gaps))
}

fn current_cached_symbols<'a>(
    state: &'a ServerState,
    uri: &Url,
) -> Option<(&'a DocumentState, &'a CachedScriptSymbols)> {
    let document = state.documents.get(uri)?;
    let cached = state.symbols_by_root.get(uri)?;
    (cached.version == document.version && cached.revision == document.revision)
        .then_some((document, cached))
}

fn current_symbol_index<'a>(
    state: &'a ServerState,
    uri: &Url,
) -> Option<(&'a DocumentState, &'a ScriptSymbolIndex)> {
    let (document, cached) = current_cached_symbols(state, uri)?;
    Some((document, cached.index.as_ref()))
}

fn hover_at(state: &ServerState, params: &TextDocumentPositionParams) -> Option<Hover> {
    let uri = &params.text_document.uri;
    let (document, index) = current_symbol_index(state, uri)?;
    let offset = position_to_offset(&document.text, params.position).ok()??;
    let occurrence = symbol_occurrence_at(index, offset)?;
    let range = span_to_range(&document.text, occurrence.span).ok()?;
    Some(Hover {
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value: occurrence.hover.clone(),
        }),
        range: Some(range),
    })
}

fn definition_at(state: &ServerState, params: &TextDocumentPositionParams) -> Option<Location> {
    let uri = &params.text_document.uri;
    let (document, index) = current_symbol_index(state, uri)?;
    let offset = position_to_offset(&document.text, params.position).ok()??;
    let definition = symbol_occurrence_at(index, offset)?.definition?;
    Some(Location {
        uri: uri.clone(),
        range: span_to_range(&document.text, definition).ok()?,
    })
}

fn completion_at(
    state: &ServerState,
    params: &TextDocumentPositionParams,
    snippet_support: bool,
) -> Option<CompletionResponse> {
    let uri = &params.text_document.uri;
    let (document, index) = current_symbol_index(state, uri)?;
    let offset = position_to_offset(&document.text, params.position).ok()??;
    if !is_code_position(&document.text, offset) {
        return Some(CompletionResponse::Array(Vec::new()));
    }

    let replacement = identifier_replacement_span(&document.text, offset);
    let prefix = &document.text[replacement.start..offset];
    let range = span_to_range(&document.text, replacement).ok()?;
    if is_after_component_separator(&document.text, replacement.start) {
        return Some(CompletionResponse::Array(Vec::new()));
    }
    let has_open_paren = document.text[replacement.end..]
        .trim_start()
        .starts_with('(');
    let mut items = Vec::new();
    let mut seen_user_names = HashSet::new();

    // Pick the innermost scope whose range maps to the currently open root
    // buffer. If preprocessing makes a range non-contiguous or maps it to an
    // include, fall back to the root scope rather than guessing.
    let current_scope = index
        .scope_ranges
        .iter()
        .filter(|((start, end), _)| *start <= offset && offset < *end)
        .min_by_key(|((start, end), scope)| (end.saturating_sub(*start), scope.index()))
        .map(|(_, scope)| *scope)
        .unwrap_or_else(|| index.scope_tree.root());

    // Walk the active lexical scope and its parents. The nearest declaration
    // wins for a duplicate name, matching the analyzer's lexical scope model.
    let mut scope_id = current_scope;
    while let Some(scope) = index.scope_tree.scope(scope_id) {
        for symbol in scope.symbols.iter().rev() {
            if !symbol.name.starts_with(prefix) {
                continue;
            }
            if symbol.kind != SymbolKind::Function
                && index
                    .symbol_declaration_starts
                    .get(&(scope_id.index(), symbol.span.start, symbol.span.end))
                    .is_some_and(|declaration_start| *declaration_start > offset)
            {
                continue;
            }
            if !seen_user_names.insert(symbol.name.clone()) {
                continue;
            }
            if symbol.kind == SymbolKind::Function {
                let detail = index
                    .function_signatures
                    .get(&symbol.span.start)
                    .cloned()
                    .unwrap_or_else(|| format!("function {}", symbol.name));
                let (insert_text, insert_text_format) = if has_open_paren {
                    (symbol.name.clone(), InsertTextFormat::PLAIN_TEXT)
                } else if snippet_support {
                    (
                        index
                            .function_snippets
                            .get(&symbol.span.start)
                            .cloned()
                            .unwrap_or_else(|| format!("{}()", symbol.name)),
                        InsertTextFormat::SNIPPET,
                    )
                } else {
                    (
                        index
                            .function_plain_calls
                            .get(&symbol.span.start)
                            .cloned()
                            .unwrap_or_else(|| format!("{}()", symbol.name)),
                        InsertTextFormat::PLAIN_TEXT,
                    )
                };
                items.push(make_completion_item(
                    &symbol.name,
                    CompletionItemKind::FUNCTION,
                    detail,
                    insert_text,
                    range,
                    insert_text_format,
                    0,
                ));
            } else {
                let detail = format!(
                    "{} {}",
                    symbol.type_name.as_deref().unwrap_or("value"),
                    symbol.name
                );
                items.push(make_completion_item(
                    &symbol.name,
                    CompletionItemKind::VARIABLE,
                    detail,
                    symbol.name.clone(),
                    range,
                    InsertTextFormat::PLAIN_TEXT,
                    1,
                ));
            }
        }
        let Some(parent) = scope.parent else {
            break;
        };
        scope_id = parent;
    }

    // Built-in metadata is selected by the same TargetProfile as analysis.
    // OSSL functions are included for OpenSim targets, but are labeled because
    // simulator availability still depends on region permissions.
    let target_catalog = builtins::catalog_for_target(index.scope_tree.target());
    for (name, signatures) in index.scope_tree.builtin_functions() {
        if !name.starts_with(prefix) || seen_user_names.contains(name) {
            continue;
        }
        let is_ossl = target_catalog.ossl_functions.contains_key(name);
        for (overload, signature) in signatures.iter().enumerate() {
            let signature_text = format_builtin_signature_plain(signature);
            let detail = if is_ossl {
                format!("OSSL · {signature_text} · availability depends on region policy")
            } else {
                signature_text
            };
            let (insert_text, insert_text_format) = if has_open_paren {
                (name.clone(), InsertTextFormat::PLAIN_TEXT)
            } else if snippet_support {
                (
                    function_call_snippet(
                        name,
                        signature
                            .parameters
                            .iter()
                            .map(|parameter| parameter.name.as_str()),
                    ),
                    InsertTextFormat::SNIPPET,
                )
            } else {
                (
                    function_call_plain(
                        name,
                        signature
                            .parameters
                            .iter()
                            .map(|parameter| parameter.name.as_str()),
                    ),
                    InsertTextFormat::PLAIN_TEXT,
                )
            };
            let mut item = make_completion_item(
                name,
                CompletionItemKind::FUNCTION,
                detail,
                insert_text,
                range,
                insert_text_format,
                if is_ossl { 3 } else { 2 },
            );
            item.sort_text = Some(format!(
                "{:02}_{}_{}",
                if is_ossl { 3 } else { 2 },
                name,
                overload
            ));
            items.push(item);
        }
    }

    for (name, signature) in index.scope_tree.builtin_events() {
        if name.starts_with(prefix) {
            items.push(make_completion_item(
                name,
                CompletionItemKind::EVENT,
                format!("event {}", format_builtin_signature_plain(signature)),
                name.clone(),
                range,
                InsertTextFormat::PLAIN_TEXT,
                4,
            ));
        }
    }

    for (name, constant) in index.scope_tree.builtin_constants() {
        if name.starts_with(prefix) {
            items.push(make_completion_item(
                name,
                CompletionItemKind::CONSTANT,
                format!(
                    "{} {} = {}",
                    constant.type_name, constant.name, constant.value
                ),
                name.clone(),
                range,
                InsertTextFormat::PLAIN_TEXT,
                5,
            ));
        }
    }

    for keyword in [
        "default", "state", "if", "else", "for", "while", "do", "jump", "return", "integer",
        "float", "string", "key", "list", "vector", "rotation", "void",
    ] {
        if keyword.starts_with(prefix) {
            items.push(make_completion_item(
                keyword,
                CompletionItemKind::KEYWORD,
                "LSL keyword or type".to_owned(),
                keyword.to_owned(),
                range,
                InsertTextFormat::PLAIN_TEXT,
                6,
            ));
        }
    }

    items.sort_by(|left, right| {
        left.sort_text
            .cmp(&right.sort_text)
            .then_with(|| left.label.cmp(&right.label))
            .then_with(|| left.detail.cmp(&right.detail))
    });
    Some(CompletionResponse::Array(items))
}

fn make_completion_item(
    label: &str,
    kind: CompletionItemKind,
    detail: String,
    new_text: String,
    range: Range,
    insert_text_format: InsertTextFormat,
    priority: u8,
) -> CompletionItem {
    let mut item = CompletionItem::new_simple(label.to_owned(), detail);
    item.kind = Some(kind);
    item.filter_text = Some(label.to_owned());
    item.sort_text = Some(format!("{priority:02}_{label}"));
    item.text_edit = Some(CompletionTextEdit::Edit(TextEdit { range, new_text }));
    item.insert_text_format = Some(insert_text_format);
    item
}

fn function_call_snippet<'a>(name: &str, parameters: impl Iterator<Item = &'a str>) -> String {
    let arguments = parameters
        .enumerate()
        .map(|(index, parameter)| format!("${{{}:{}}}", index + 1, parameter))
        .collect::<Vec<_>>()
        .join(", ");
    format!("{name}({arguments})")
}

fn function_call_plain<'a>(name: &str, parameters: impl Iterator<Item = &'a str>) -> String {
    format!("{name}({})", parameters.collect::<Vec<_>>().join(", "))
}

fn byte_span(start: usize, end: usize) -> Span {
    // The span is used only for its byte offsets by SourceMap. LSP range
    // rendering recalculates coordinates from the open document text.
    Span {
        start,
        end,
        line: 1,
        column: 1,
        end_line: 1,
        end_column: 1,
    }
}

fn identifier_replacement_span(text: &str, offset: usize) -> Span {
    let bytes = text.as_bytes();
    let mut start = offset;
    while start > 0 && is_identifier_byte(bytes[start - 1]) {
        start -= 1;
    }
    let mut end = offset;
    while end < bytes.len() && is_identifier_byte(bytes[end]) {
        end += 1;
    }
    byte_span(start, end)
}

fn is_after_component_separator(text: &str, offset: usize) -> bool {
    text[..offset]
        .chars()
        .rev()
        .find(|character| !character.is_whitespace())
        == Some('.')
}

fn is_identifier_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Return whether the cursor is in source code rather than a comment or string.
/// This deliberately scans only to the requested byte offset.
fn is_code_position(text: &str, offset: usize) -> bool {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mode {
        Code,
        String,
        LineComment,
        BlockComment,
    }

    let bytes = text.as_bytes();
    let mut mode = Mode::Code;
    let mut index = 0;
    while index < offset {
        match mode {
            Mode::Code if bytes[index] == b'/' && bytes.get(index + 1) == Some(&b'/') => {
                mode = Mode::LineComment;
                index += 2;
            }
            Mode::Code if bytes[index] == b'/' && bytes.get(index + 1) == Some(&b'*') => {
                mode = Mode::BlockComment;
                index += 2;
            }
            Mode::Code if bytes[index] == b'"' => {
                mode = Mode::String;
                index += 1;
            }
            Mode::Code => index += 1,
            Mode::String if bytes[index] == b'\\' => {
                index = (index + 2).min(offset);
            }
            Mode::String if bytes[index] == b'"' => {
                mode = Mode::Code;
                index += 1;
            }
            Mode::String => index += 1,
            Mode::LineComment if bytes[index] == b'\n' || bytes[index] == b'\r' => {
                mode = Mode::Code;
                index += 1;
            }
            Mode::LineComment => index += 1,
            Mode::BlockComment if bytes[index] == b'*' && bytes.get(index + 1) == Some(&b'/') => {
                mode = Mode::Code;
                index += 2;
            }
            Mode::BlockComment => index += 1,
        }
    }
    mode == Mode::Code
}

fn format_builtin_signature_plain(signature: &Signature) -> String {
    let parameters = signature
        .parameters
        .iter()
        .map(|parameter| format!("{} {}", parameter.type_name, parameter.name))
        .collect::<Vec<_>>()
        .join(", ");
    format!("{} {}({parameters})", signature.return_type, signature.name)
}

fn symbol_occurrence_at(index: &ScriptSymbolIndex, offset: usize) -> Option<&SymbolOccurrence> {
    index
        .occurrences
        .iter()
        .find(|occurrence| occurrence.span.start <= offset && offset < occurrence.span.end)
}

fn hover_for_user_symbol(function_signatures: &HashMap<usize, String>, symbol: &Symbol) -> String {
    let declaration = if symbol.kind == SymbolKind::Function {
        function_signatures
            .get(&symbol.span.start)
            .cloned()
            .unwrap_or_else(|| format!("function {}", symbol.name))
    } else {
        format!(
            "{} {}",
            symbol.type_name.as_deref().unwrap_or("value"),
            symbol.name
        )
    };
    format!("```lsl\n{declaration}\n```")
}

fn hover_for_builtin(scopes: &ScopeTree, name: &str) -> Option<String> {
    if let Some(signatures) = scopes.builtin_functions().get(name) {
        let rendered = signatures
            .iter()
            .map(format_builtin_signature)
            .collect::<Vec<_>>()
            .join("\n\n");
        if !rendered.is_empty() {
            return Some(rendered);
        }
    }
    if let Some(signature) = scopes.builtin_events().get(name) {
        return Some(format_builtin_signature(signature));
    }
    scopes.builtin_constants().get(name).map(|constant| {
        format!(
            "```lsl\n{} {} = {}\n```",
            constant.type_name, constant.name, constant.value
        )
    })
}

fn format_builtin_signature(signature: &Signature) -> String {
    let parameters = signature
        .parameters
        .iter()
        .map(|parameter| format!("{} {}", parameter.type_name, parameter.name))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "```lsl\n{} {}({})\n```",
        signature.return_type, signature.name, parameters
    )
}

/// Convert an LSP UTF-16 line/character pair into a UTF-8 byte offset.
///
/// A position inside a surrogate pair or beyond the source is not a valid
/// token location and returns `None`. CR, LF and CRLF mirror the forward
/// conversion used for diagnostics.
fn position_to_offset(text: &str, position: Position) -> Result<Option<usize>, String> {
    let mut line = 0u32;
    let mut character = 0u32;
    let mut previous_was_cr = false;
    for (offset, current) in text.char_indices() {
        if !(previous_was_cr && current == '\n')
            && line == position.line
            && character == position.character
        {
            return Ok(Some(offset));
        }
        match current {
            '\r' => {
                line = line.saturating_add(1);
                character = 0;
                previous_was_cr = true;
            }
            '\n' => {
                if !previous_was_cr {
                    line = line.saturating_add(1);
                    character = 0;
                }
                previous_was_cr = false;
            }
            _ => {
                if line == position.line {
                    let next = character.saturating_add(current.len_utf16() as u32);
                    if position.character < next {
                        return Ok(None);
                    }
                    character = next;
                }
                previous_was_cr = false;
            }
        }
        if line > position.line {
            return Ok(None);
        }
    }
    Ok((line == position.line && character == position.character).then_some(text.len()))
}

fn source_dependencies(
    root_uri: &Url,
    files: &[Arc<SourceFile>],
    include_dependencies: &HashSet<PathBuf>,
) -> HashSet<PathBuf> {
    let mut dependencies = HashSet::new();
    if let Ok(root_path) = root_uri.to_file_path() {
        dependencies.insert(normalize_path(&root_path));
        dependencies.insert(normalize_lexical_path(&root_path));
    }
    // The manager stores both canonical targets and post-unlink path
    // identities for symlink aliases. Do not canonicalize these again here.
    dependencies.extend(include_dependencies.iter().cloned());
    for source in files {
        if source.kind() != SourceFileKind::Included {
            continue;
        }
        let path = source
            .canonical_path()
            .cloned()
            .unwrap_or_else(|| PathBuf::from(source.display_name()));
        dependencies.insert(normalize_path(&path));
    }
    dependencies
}

fn uri_for_open_source(
    source: &SourceFile,
    open_paths: &HashMap<PathBuf, Url>,
    open_documents: &HashMap<Url, DocumentState>,
) -> Option<Url> {
    let path = source
        .canonical_path()
        .cloned()
        .or_else(|| Some(PathBuf::from(source.display_name())))?;
    let uri = open_paths.get(&normalize_path(&path))?.clone();
    let document = open_documents.get(&uri)?;
    (document.text.as_ref() == source.text()).then_some(uri)
}

fn normalize_path(path: &Path) -> PathBuf {
    normalize_local_path(path)
}

fn span_to_range(text: &str, span: Span) -> Result<Range, String> {
    let start = offset_to_position(text, span.start)?;
    let end = offset_to_position(text, span.end)?;
    Ok(Range { start, end })
}

fn source_span_to_range(text: &str, span: SourceSpan) -> Result<Range, String> {
    let start = offset_to_position(text, span.start())?;
    let end = offset_to_position(text, span.end())?;
    Ok(Range { start, end })
}

/// Convert a UTF-8 byte offset to an LSP UTF-16 line/character position.
///
/// NeoLint's internal spans are byte offsets. This conversion handles LF,
/// lone CR, CRLF and supplementary Unicode characters without relying on the
/// diagnostic's scalar-value column count.
fn offset_to_position(text: &str, offset: usize) -> Result<Position, String> {
    if offset > text.len() || !text.is_char_boundary(offset) {
        return Err(format!("invalid UTF-8 byte offset {offset}"));
    }
    let mut line = 0u32;
    let mut character = 0u32;
    let mut previous_was_cr = false;
    for current in text[..offset].chars() {
        match current {
            '\r' => {
                line = line.saturating_add(1);
                character = 0;
                previous_was_cr = true;
            }
            '\n' => {
                if !previous_was_cr {
                    line = line.saturating_add(1);
                    character = 0;
                }
                previous_was_cr = false;
            }
            _ => {
                character = character.saturating_add(current.len_utf16() as u32);
                previous_was_cr = false;
            }
        }
    }
    Ok(Position { line, character })
}

fn map_severity(severity: Severity) -> DiagnosticSeverity {
    match severity {
        Severity::Error => DiagnosticSeverity::ERROR,
        Severity::Warning => DiagnosticSeverity::WARNING,
        Severity::Info => DiagnosticSeverity::INFORMATION,
    }
}

fn publish_for_root(
    connection: &Connection,
    state: &mut ServerState,
    root_uri: &Url,
    mut diagnostics: RootDiagnostics,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    diagnostics.entry(root_uri.clone()).or_default();
    let affected_uris =
        replace_root_diagnostics(&mut state.published_by_root, root_uri.clone(), diagnostics);
    publish_aggregated_diagnostics(connection, state, affected_uris)
}

fn clear_root_diagnostics(
    connection: &Connection,
    state: &mut ServerState,
    root_uri: &Url,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let mut affected_uris = remove_root_diagnostics(&mut state.published_by_root, root_uri);
    if affected_uris.is_empty() {
        affected_uris.insert(root_uri.clone());
    }
    let mut affected_uris: Vec<_> = affected_uris.into_iter().collect();
    affected_uris.sort_by(|left, right| left.as_str().cmp(right.as_str()));

    for uri in affected_uris {
        // The document being closed must be cleared even if another open root
        // still has a cached include diagnostic for it. Other shared include
        // URIs are republished from the remaining roots below.
        let diagnostics = if &uri == root_uri {
            Vec::new()
        } else {
            aggregate_diagnostics(&uri, &state.published_by_root)
        };
        publish_diagnostics(connection, state, &uri, diagnostics)?;
    }
    Ok(())
}

/// Replace one root's diagnostic snapshot and return every URI whose aggregate
/// may have changed. Other roots' snapshots remain untouched.
fn replace_root_diagnostics(
    published_by_root: &mut HashMap<Url, RootDiagnostics>,
    root_uri: Url,
    diagnostics: RootDiagnostics,
) -> HashSet<Url> {
    let previous = published_by_root
        .insert(root_uri.clone(), diagnostics)
        .unwrap_or_default();
    let mut affected_uris: HashSet<_> = previous.into_keys().collect();
    if let Some(current) = published_by_root.get(&root_uri) {
        affected_uris.extend(current.keys().cloned());
    }
    affected_uris
}

/// Remove a root snapshot and return the URIs whose aggregate must be
/// republished from any roots that still reference them.
fn remove_root_diagnostics(
    published_by_root: &mut HashMap<Url, RootDiagnostics>,
    root_uri: &Url,
) -> HashSet<Url> {
    published_by_root
        .remove(root_uri)
        .map(|diagnostics| diagnostics.into_keys().collect())
        .unwrap_or_default()
}

/// Merge the diagnostic snapshots from all roots for one source URI.
/// Roots and affected URIs are sorted so publication order is deterministic.
/// Exact duplicates are collapsed when the same included finding is produced
/// by more than one root; distinct root-context findings are preserved.
fn aggregate_diagnostics(
    uri: &Url,
    published_by_root: &HashMap<Url, RootDiagnostics>,
) -> Vec<LspDiagnostic> {
    let mut roots: Vec<_> = published_by_root.iter().collect();
    roots.sort_by(|(left, _), (right, _)| left.as_str().cmp(right.as_str()));

    let mut aggregate = Vec::new();
    for (_, diagnostics_by_uri) in roots {
        if let Some(diagnostics) = diagnostics_by_uri.get(uri) {
            for diagnostic in diagnostics {
                if !aggregate.contains(diagnostic) {
                    aggregate.push(diagnostic.clone());
                }
            }
        }
    }
    aggregate
}

fn publish_aggregated_diagnostics(
    connection: &Connection,
    state: &ServerState,
    affected_uris: HashSet<Url>,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let mut affected_uris: Vec<_> = affected_uris.into_iter().collect();
    affected_uris.sort_by(|left, right| left.as_str().cmp(right.as_str()));

    for uri in affected_uris {
        let diagnostics = aggregate_diagnostics(&uri, &state.published_by_root);
        publish_diagnostics(connection, state, &uri, diagnostics)?;
    }
    Ok(())
}

fn publish_diagnostics(
    connection: &Connection,
    state: &ServerState,
    uri: &Url,
    diagnostics: Vec<LspDiagnostic>,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let version = state.documents.get(uri).map(|document| document.version);
    let params = PublishDiagnosticsParams {
        uri: uri.clone(),
        diagnostics,
        version,
    };
    connection.sender.send(Message::Notification(Notification {
        method: "textDocument/publishDiagnostics".to_owned(),
        params: serde_json::to_value(params)?,
    }))?;
    Ok(())
}

fn send_show_message(
    connection: &Connection,
    message_type: MessageType,
    message: &str,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    connection.sender.send(Message::Notification(Notification {
        method: "window/showMessage".to_owned(),
        params: json!({ "type": message_type, "message": message }),
    }))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn closing_an_untracked_document_does_not_remove_other_open_documents() {
        let tracked = Url::parse("file:///tmp/open.lsl").unwrap();
        let unrelated = Url::parse("file:///tmp/ignored.txt").unwrap();
        let mut documents = Arc::new(HashMap::from([(
            tracked.clone(),
            DocumentState {
                text: Arc::from("default {}"),
                version: 1,
                revision: 1,
            },
        )]));

        assert!(!remove_tracked_document(&mut documents, &unrelated));
        assert!(documents.contains_key(&tracked));
        assert!(remove_tracked_document(&mut documents, &tracked));
        assert!(documents.is_empty());
    }

    #[test]
    fn utf16_positions_handle_multibyte_and_surrogate_pairs() {
        let text = "aé🙂\r\nб";
        assert_eq!(offset_to_position(text, 0).unwrap(), Position::new(0, 0));
        assert_eq!(offset_to_position(text, 1).unwrap(), Position::new(0, 1));
        assert_eq!(offset_to_position(text, 3).unwrap(), Position::new(0, 2));
        assert_eq!(offset_to_position(text, 7).unwrap(), Position::new(0, 4));
        assert_eq!(offset_to_position(text, 9).unwrap(), Position::new(1, 0));
        assert_eq!(offset_to_position(text, 11).unwrap(), Position::new(1, 1));
    }

    #[test]
    fn utf16_positions_handle_lone_cr_and_lf() {
        let text = "first\rsecond\nthird";
        assert_eq!(offset_to_position(text, 6).unwrap(), Position::new(1, 0));
        assert_eq!(offset_to_position(text, 13).unwrap(), Position::new(2, 0));
    }

    #[test]
    fn utf16_positions_convert_back_to_utf8_offsets() {
        let text = "aé🙂\r\nб";
        assert_eq!(
            position_to_offset(text, Position::new(0, 0)).unwrap(),
            Some(0)
        );
        assert_eq!(
            position_to_offset(text, Position::new(0, 1)).unwrap(),
            Some(1)
        );
        assert_eq!(
            position_to_offset(text, Position::new(0, 2)).unwrap(),
            Some(3)
        );
        assert_eq!(
            position_to_offset(text, Position::new(0, 4)).unwrap(),
            Some(7)
        );
        assert_eq!(
            position_to_offset(text, Position::new(1, 0)).unwrap(),
            Some(9)
        );
        assert_eq!(
            position_to_offset(text, Position::new(1, 1)).unwrap(),
            Some(11)
        );
        // UTF-16 column 3 is between the two code units of the emoji.
        assert_eq!(position_to_offset(text, Position::new(0, 3)).unwrap(), None);
        assert_eq!(position_to_offset(text, Position::new(2, 0)).unwrap(), None);
        assert_eq!(
            position_to_offset("first\rsecond\nthird", Position::new(1, 0)).unwrap(),
            Some(6)
        );
        assert_eq!(
            position_to_offset("first\rsecond\nthird", Position::new(2, 0)).unwrap(),
            Some(13)
        );
    }

    #[test]
    fn rejects_offsets_outside_source_or_inside_utf8_scalar() {
        assert!(offset_to_position("é", 1).is_err());
        assert!(offset_to_position("é", 3).is_err());
    }

    #[test]
    fn ignores_stale_document_versions() {
        let uri = Url::parse("file:///tmp/hello.lsl").unwrap();
        let mut state = ServerState {
            workspace_folders: Vec::new(),
            known_workspace_folders: HashSet::new(),
            open_documents: HashSet::new(),
            project_roots: HashSet::new(),
            config_path: None,
            configuration_errors_by_root: HashMap::new(),
            documents: HashMap::from([(
                uri.clone(),
                DocumentState {
                    text: Arc::from("newer"),
                    version: 8,
                    revision: 1,
                },
            )])
            .into(),
            published_by_root: HashMap::new(),
            symbols_by_root: HashMap::new(),
            workspace_symbols_by_root: HashMap::new(),
            dependencies_by_root: HashMap::new(),
            dependency_tracking_incomplete_by_root: HashSet::new(),
            next_revision: 1,
            workspace_revision: 0,
        };
        let stale_version = 7;
        let document = Arc::make_mut(&mut state.documents).get_mut(&uri).unwrap();
        if is_newer_version(document.version, stale_version) {
            document.text = Arc::from("older");
            document.version = stale_version;
        }
        assert_eq!(document.text.as_ref(), "newer");
        assert_eq!(document.version, 8);
        assert!(is_newer_version(8, 9));
        assert!(!is_newer_version(9, 9));
    }

    #[test]
    fn document_text_and_document_maps_are_shared_by_analysis_snapshots() {
        let uri = Url::parse("file:///tmp/shared.lsl").unwrap();
        let text: Arc<str> = Arc::from("default { state_entry() {} }");
        let documents = Arc::new(HashMap::from([(
            uri.clone(),
            DocumentState {
                text: Arc::clone(&text),
                version: 1,
                revision: 1,
            },
        )]));

        let first_snapshot = Arc::clone(&documents);
        let second_snapshot = Arc::clone(&documents);

        assert!(Arc::ptr_eq(&first_snapshot, &second_snapshot));
        assert!(Arc::ptr_eq(
            &first_snapshot.get(&uri).unwrap().text,
            &second_snapshot.get(&uri).unwrap().text
        ));

        // An edit gets a new immutable buffer and a new map snapshot. Existing
        // tasks keep the exact previous text they were scheduled with.
        let mut updated_documents = Arc::clone(&documents);
        let updated = Arc::make_mut(&mut updated_documents);
        updated.get_mut(&uri).unwrap().text = Arc::from("new contents");
        updated.get_mut(&uri).unwrap().revision = 2;

        assert_eq!(
            first_snapshot.get(&uri).unwrap().text.as_ref(),
            "default { state_entry() {} }"
        );
        assert_eq!(
            updated_documents.get(&uri).unwrap().text.as_ref(),
            "new contents"
        );
        assert!(!Arc::ptr_eq(&documents, &updated_documents));
    }

    #[test]
    fn pending_analysis_is_coalesced_per_root_without_starving_other_roots() {
        let uri_a = Url::parse("file:///tmp/a.lsl").unwrap();
        let uri_b = Url::parse("file:///tmp/b.lsl").unwrap();
        let make_task = |uri: &Url, version, revision| AnalysisTask {
            root_uri: uri.clone(),
            root_version: version,
            root_revision: revision,
            workspace_revision: 0,
            open_documents: HashSet::from([uri.clone()]),
            documents: HashMap::from([(
                uri.clone(),
                DocumentState {
                    text: Arc::from(format!("version {version}")),
                    version,
                    revision,
                },
            )])
            .into(),
            config: LintConfig::default(),
            configuration_dependencies: HashSet::new(),
        };
        let mut pending = PendingAnalyses::default();

        assert!(enqueue_pending(&mut pending, make_task(&uri_a, 1, 1)));
        assert!(enqueue_pending(&mut pending, make_task(&uri_b, 1, 2)));
        assert!(enqueue_pending(&mut pending, make_task(&uri_a, 2, 3)));
        assert_eq!(pending.tasks.len(), 2);
        assert_eq!(
            pending.order,
            VecDeque::from([uri_a.clone(), uri_b.clone()])
        );
        assert_eq!(pending.tasks.get(&uri_a).unwrap().root_version, 2);

        pending.stopped = true;
        assert!(!enqueue_pending(&mut pending, make_task(&uri_a, 3, 4)));
        assert_eq!(pending.tasks.get(&uri_a).unwrap().root_version, 2);
    }

    #[test]
    fn analysis_result_validates_only_root_and_actual_dependency_revisions() {
        let root_uri = Url::parse("file:///tmp/root.lsl").unwrap();
        let include_uri = Url::parse("file:///tmp/shared.inc").unwrap();
        let unrelated_uri = Url::parse("file:///tmp/unrelated.lsl").unwrap();
        let mut state = ServerState {
            workspace_folders: Vec::new(),
            known_workspace_folders: HashSet::new(),
            open_documents: HashSet::new(),
            project_roots: HashSet::new(),
            config_path: None,
            configuration_errors_by_root: HashMap::new(),
            documents: HashMap::from([
                (
                    root_uri.clone(),
                    DocumentState {
                        text: Arc::from("root"),
                        version: 4,
                        revision: 10,
                    },
                ),
                (
                    include_uri.clone(),
                    DocumentState {
                        text: Arc::from("include"),
                        version: 7,
                        revision: 11,
                    },
                ),
                (
                    unrelated_uri.clone(),
                    DocumentState {
                        text: Arc::from("unrelated"),
                        version: 2,
                        revision: 12,
                    },
                ),
            ])
            .into(),
            published_by_root: HashMap::new(),
            symbols_by_root: HashMap::new(),
            workspace_symbols_by_root: HashMap::new(),
            dependencies_by_root: HashMap::new(),
            dependency_tracking_incomplete_by_root: HashSet::new(),
            next_revision: 12,
            workspace_revision: 0,
        };
        let result = AnalysisResult {
            root_uri: root_uri.clone(),
            root_version: 4,
            root_revision: 10,
            workspace_revision: 0,
            dependencies: HashSet::from([
                normalize_path(&root_uri.to_file_path().unwrap()),
                normalize_path(&include_uri.to_file_path().unwrap()),
            ]),
            dependencies_complete: true,
            dependency_revisions: HashMap::from([
                (
                    normalize_path(&root_uri.to_file_path().unwrap()),
                    HashMap::from([(root_uri.clone(), 10)]),
                ),
                (
                    normalize_path(&include_uri.to_file_path().unwrap()),
                    HashMap::from([(include_uri.clone(), 11)]),
                ),
            ]),
            diagnostics: Ok(HashMap::new()),
            symbols: None,
            fixes: Vec::new(),
        };

        assert!(analysis_snapshot_is_current(&state, &result));

        // An unrelated editor buffer may change or close without invalidating
        // a root that does not depend on it.
        Arc::make_mut(&mut state.documents)
            .get_mut(&unrelated_uri)
            .unwrap()
            .revision = 13;
        assert!(analysis_snapshot_is_current(&state, &result));
        Arc::make_mut(&mut state.documents).remove(&unrelated_uri);
        assert!(analysis_snapshot_is_current(&state, &result));

        // Editing or closing a dependency invalidates the root result.
        Arc::make_mut(&mut state.documents)
            .get_mut(&include_uri)
            .unwrap()
            .revision = 14;
        assert!(!analysis_snapshot_is_current(&state, &result));
        Arc::make_mut(&mut state.documents)
            .get_mut(&include_uri)
            .unwrap()
            .revision = 11;
        Arc::make_mut(&mut state.documents).remove(&include_uri);
        assert!(!analysis_snapshot_is_current(&state, &result));
        Arc::make_mut(&mut state.documents).insert(
            include_uri.clone(),
            DocumentState {
                text: Arc::from("include"),
                version: 7,
                revision: 11,
            },
        );

        // A dependency that was not open when the task started is captured as
        // `None`; opening it while analysis is running invalidates the result.
        let unopened_include = Url::parse("file:///tmp/new-include.inc").unwrap();
        let mut result_with_closed_dep = result;
        let unopened_path = normalize_path(&unopened_include.to_file_path().unwrap());
        result_with_closed_dep
            .dependencies
            .insert(unopened_path.clone());
        result_with_closed_dep
            .dependency_revisions
            .insert(unopened_path, HashMap::new());
        assert!(analysis_snapshot_is_current(
            &state,
            &result_with_closed_dep
        ));
        Arc::make_mut(&mut state.documents).insert(
            unopened_include,
            DocumentState {
                text: Arc::from("new include"),
                version: 1,
                revision: 15,
            },
        );
        assert!(!analysis_snapshot_is_current(
            &state,
            &result_with_closed_dep
        ));

        // Root closure always invalidates the result, independently of the
        // dependency map.
        Arc::make_mut(&mut state.documents).remove(&root_uri);
        assert!(!analysis_snapshot_is_current(
            &state,
            &result_with_closed_dep
        ));
    }

    #[test]
    fn workspace_revision_rejects_pre_operation_results() {
        let root_uri = Url::parse("file:///tmp/file-operation-race.lsl").unwrap();
        let mut state = ServerState {
            workspace_folders: Vec::new(),
            known_workspace_folders: HashSet::new(),
            open_documents: HashSet::new(),
            project_roots: HashSet::new(),
            config_path: None,
            configuration_errors_by_root: HashMap::new(),
            documents: HashMap::from([(
                root_uri.clone(),
                DocumentState {
                    text: Arc::from("default { state_entry() {} }"),
                    version: 1,
                    revision: 1,
                },
            )])
            .into(),
            published_by_root: HashMap::new(),
            symbols_by_root: HashMap::new(),
            workspace_symbols_by_root: HashMap::new(),
            dependencies_by_root: HashMap::new(),
            dependency_tracking_incomplete_by_root: HashSet::new(),
            next_revision: 1,
            workspace_revision: 7,
        };
        let result = AnalysisResult {
            root_uri,
            root_version: 1,
            root_revision: 1,
            workspace_revision: 7,
            dependencies: HashSet::new(),
            dependencies_complete: true,
            dependency_revisions: HashMap::new(),
            diagnostics: Ok(HashMap::new()),
            symbols: None,
            fixes: Vec::new(),
        };

        assert!(analysis_snapshot_is_current(&state, &result));
        // Document versions and dependency signatures stay exactly the same;
        // only the workspace filesystem generation changes.
        state.workspace_revision += 1;
        assert!(
            !analysis_snapshot_is_current(&state, &result),
            "a result created before a file operation must never be published"
        );
    }

    #[test]
    fn pending_and_running_roots_are_visible_for_file_operation_requeue() {
        let pending_uri = Url::parse("file:///tmp/pending.lsl").unwrap();
        let running_uri = Url::parse("file:///tmp/running.lsl").unwrap();
        let make_task = |uri: &Url| AnalysisTask {
            root_uri: uri.clone(),
            root_version: 1,
            root_revision: 1,
            workspace_revision: 3,
            open_documents: HashSet::from([uri.clone()]),
            documents: HashMap::from([(
                uri.clone(),
                DocumentState {
                    text: Arc::from("default { state_entry() {} }"),
                    version: 1,
                    revision: 1,
                },
            )])
            .into(),
            config: LintConfig::default(),
            configuration_dependencies: HashSet::new(),
        };
        let pending = PendingAnalyses {
            tasks: HashMap::from([(pending_uri.clone(), make_task(&pending_uri))]),
            order: VecDeque::from([pending_uri.clone()]),
            running: Some(RunningAnalysis {
                root_uri: running_uri.clone(),
                cancellation: AnalysisCancellationToken::new(),
            }),
            stopped: false,
            closed: Vec::new(),
        };

        assert_eq!(
            pending_and_running_roots(&pending),
            HashSet::from([pending_uri, running_uri])
        );
    }

    #[test]
    fn incomplete_dependency_tracking_invalidates_on_any_local_document_change() {
        let root_uri = Url::parse("file:///tmp/incomplete-root.lsl").unwrap();
        let include_uri = Url::parse("file:///tmp/incomplete.inc").unwrap();
        let unrelated_uri = Url::parse("file:///tmp/unrelated.inc").unwrap();
        let mut state = ServerState {
            workspace_folders: Vec::new(),
            known_workspace_folders: HashSet::new(),
            open_documents: HashSet::new(),
            project_roots: HashSet::new(),
            config_path: None,
            configuration_errors_by_root: HashMap::new(),
            documents: HashMap::from([
                (
                    root_uri.clone(),
                    DocumentState {
                        text: Arc::from("root"),
                        version: 1,
                        revision: 1,
                    },
                ),
                (
                    include_uri.clone(),
                    DocumentState {
                        text: Arc::from("include"),
                        version: 1,
                        revision: 2,
                    },
                ),
                (
                    unrelated_uri.clone(),
                    DocumentState {
                        text: Arc::from("unrelated"),
                        version: 1,
                        revision: 3,
                    },
                ),
            ])
            .into(),
            published_by_root: HashMap::new(),
            symbols_by_root: HashMap::new(),
            workspace_symbols_by_root: HashMap::new(),
            dependencies_by_root: HashMap::from([(
                root_uri.clone(),
                HashSet::from([normalize_path(&root_uri.to_file_path().unwrap())]),
            )]),
            dependency_tracking_incomplete_by_root: HashSet::from([root_uri.clone()]),
            next_revision: 3,
            workspace_revision: 0,
        };

        assert_eq!(
            affected_roots_for_document(&state, &unrelated_uri),
            vec![root_uri.clone()]
        );

        let dependencies = state.dependencies_by_root[&root_uri].clone();
        let snapshot = dependency_revision_snapshot(&dependencies, &state.documents, false);
        let result = AnalysisResult {
            root_uri: root_uri.clone(),
            root_version: 1,
            root_revision: 1,
            workspace_revision: 0,
            dependencies,
            dependencies_complete: false,
            dependency_revisions: snapshot,
            diagnostics: Ok(HashMap::new()),
            symbols: None,
            fixes: Vec::new(),
        };
        assert!(analysis_snapshot_is_current(&state, &result));

        Arc::make_mut(&mut state.documents)
            .get_mut(&unrelated_uri)
            .unwrap()
            .revision = 4;
        assert!(
            !analysis_snapshot_is_current(&state, &result),
            "an incomplete dependency index must guard the full open-document snapshot"
        );
    }

    #[cfg(unix)]
    #[test]
    fn dependency_snapshot_tracks_all_open_uri_aliases_for_a_local_path() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let workspace = std::env::temp_dir().join(format!("neolint-lsp-path-alias-{unique}"));
        fs::create_dir_all(&workspace).unwrap();
        let real_path = workspace.join("shared.inc");
        let alias_path = workspace.join("shared-alias.inc");
        fs::write(&real_path, "integer shared = 1;\n").unwrap();
        std::os::unix::fs::symlink(&real_path, &alias_path).unwrap();

        let root_uri = Url::from_file_path(workspace.join("root.lsl")).unwrap();
        let canonical_uri = Url::from_file_path(&real_path).unwrap();
        let alias_uri = Url::from_file_path(&alias_path).unwrap();
        let path = normalize_path(&real_path);
        let documents = HashMap::from([
            (
                root_uri.clone(),
                DocumentState {
                    text: Arc::from("root"),
                    version: 1,
                    revision: 1,
                },
            ),
            (
                canonical_uri.clone(),
                DocumentState {
                    text: Arc::from("include"),
                    version: 1,
                    revision: 2,
                },
            ),
        ]);
        let dependencies = HashSet::from([path.clone()]);
        let snapshot = dependency_revision_snapshot(&dependencies, &documents, true);
        assert_eq!(snapshot[&path], HashMap::from([(canonical_uri.clone(), 2)]));

        let mut with_alias = documents;
        with_alias.insert(
            alias_uri.clone(),
            DocumentState {
                text: Arc::from("include alias"),
                version: 1,
                revision: 3,
            },
        );
        let alias_snapshot = dependency_revision_snapshot(&dependencies, &with_alias, true);
        assert_eq!(
            alias_snapshot[&path],
            HashMap::from([(canonical_uri, 2), (alias_uri, 3)])
        );
        fs::remove_dir_all(workspace).unwrap();
    }

    #[test]
    fn affected_roots_are_only_roots_that_depend_on_the_changed_document() {
        let root_a = Url::parse("file:///tmp/a.lsl").unwrap();
        let root_b = Url::parse("file:///tmp/b.lsl").unwrap();
        let root_c = Url::parse("file:///tmp/c.lsl").unwrap();
        let shared = Url::parse("file:///tmp/shared.inc").unwrap();
        let private_a = Url::parse("file:///tmp/a-only.inc").unwrap();
        let documents = HashMap::from([
            (
                root_a.clone(),
                DocumentState {
                    text: Arc::from("a"),
                    version: 1,
                    revision: 1,
                },
            ),
            (
                root_b.clone(),
                DocumentState {
                    text: Arc::from("b"),
                    version: 1,
                    revision: 2,
                },
            ),
            (
                root_c.clone(),
                DocumentState {
                    text: Arc::from("c"),
                    version: 1,
                    revision: 3,
                },
            ),
        ]);
        let state = ServerState {
            workspace_folders: Vec::new(),
            known_workspace_folders: HashSet::new(),
            open_documents: HashSet::new(),
            project_roots: HashSet::new(),
            config_path: None,
            configuration_errors_by_root: HashMap::new(),
            documents: Arc::new(documents),
            published_by_root: HashMap::new(),
            symbols_by_root: HashMap::new(),
            workspace_symbols_by_root: HashMap::new(),
            dependencies_by_root: HashMap::from([
                (
                    root_a.clone(),
                    HashSet::from([
                        normalize_path(&root_a.to_file_path().unwrap()),
                        normalize_path(&shared.to_file_path().unwrap()),
                        normalize_path(&private_a.to_file_path().unwrap()),
                    ]),
                ),
                (
                    root_b.clone(),
                    HashSet::from([
                        normalize_path(&root_b.to_file_path().unwrap()),
                        normalize_path(&shared.to_file_path().unwrap()),
                    ]),
                ),
                (
                    root_c.clone(),
                    HashSet::from([normalize_path(&root_c.to_file_path().unwrap())]),
                ),
            ]),
            dependency_tracking_incomplete_by_root: HashSet::new(),
            next_revision: 3,
            workspace_revision: 0,
        };

        assert_eq!(
            affected_roots_for_document(&state, &shared),
            vec![root_a.clone(), root_b.clone()]
        );
        assert_eq!(
            affected_roots_for_document(&state, &root_c),
            vec![root_c.clone()]
        );
        assert_eq!(affected_roots_for_document(&state, &root_a), vec![root_a]);
    }

    #[test]
    fn folder_operations_invalidate_include_dependencies_below_the_folder() {
        let root_uri = Url::parse("file:///tmp/project/main.lsl").unwrap();
        let folder_uri = Url::parse("file:///tmp/project/includes").unwrap();
        let nested_include = PathBuf::from("/tmp/project/includes/nested/shared.inc");
        let state = ServerState {
            workspace_folders: Vec::new(),
            known_workspace_folders: HashSet::new(),
            open_documents: HashSet::new(),
            project_roots: HashSet::new(),
            config_path: None,
            configuration_errors_by_root: HashMap::new(),
            documents: Arc::new(HashMap::from([(
                root_uri.clone(),
                DocumentState {
                    text: Arc::from("root"),
                    version: 1,
                    revision: 1,
                },
            )])),
            published_by_root: HashMap::new(),
            symbols_by_root: HashMap::new(),
            workspace_symbols_by_root: HashMap::new(),
            dependencies_by_root: HashMap::from([(
                root_uri.clone(),
                HashSet::from([
                    normalize_path(&root_uri.to_file_path().unwrap()),
                    normalize_path(&nested_include),
                ]),
            )]),
            dependency_tracking_incomplete_by_root: HashSet::new(),
            next_revision: 1,
            workspace_revision: 0,
        };

        assert_eq!(
            affected_roots_for_document(&state, &folder_uri),
            vec![root_uri]
        );
    }

    #[test]
    fn folder_operations_match_lexical_paths_below_symlinked_directories() {
        let root_uri = Url::parse("file:///tmp/project/main.lsl").unwrap();
        let folder_uri = Url::parse("file:///tmp/project/include-alias").unwrap();
        let lexical_include = PathBuf::from("/tmp/project/include-alias/nested/shared.inc");
        let state = ServerState {
            workspace_folders: Vec::new(),
            known_workspace_folders: HashSet::new(),
            open_documents: HashSet::new(),
            project_roots: HashSet::new(),
            config_path: None,
            configuration_errors_by_root: HashMap::new(),
            documents: Arc::new(HashMap::from([(
                root_uri.clone(),
                DocumentState {
                    text: Arc::from("root"),
                    version: 1,
                    revision: 1,
                },
            )])),
            published_by_root: HashMap::new(),
            symbols_by_root: HashMap::new(),
            workspace_symbols_by_root: HashMap::new(),
            dependencies_by_root: HashMap::from([(
                root_uri.clone(),
                HashSet::from([
                    normalize_path(&root_uri.to_file_path().unwrap()),
                    normalize_lexical_path(&lexical_include),
                ]),
            )]),
            dependency_tracking_incomplete_by_root: HashSet::new(),
            next_revision: 1,
            workspace_revision: 0,
        };

        assert_eq!(
            affected_roots_for_document(&state, &folder_uri),
            vec![root_uri]
        );
    }

    #[test]
    fn dependency_changes_cancel_only_an_active_affected_root() {
        let uri_a = Url::parse("file:///tmp/a.lsl").unwrap();
        let uri_b = Url::parse("file:///tmp/b.lsl").unwrap();
        let documents = Arc::new(HashMap::from([
            (
                uri_a.clone(),
                DocumentState {
                    text: Arc::from("a2"),
                    version: 2,
                    revision: 2,
                },
            ),
            (
                uri_b.clone(),
                DocumentState {
                    text: Arc::from("b2"),
                    version: 2,
                    revision: 3,
                },
            ),
        ]));
        let cancellation = AnalysisCancellationToken::new();
        let mut pending = PendingAnalyses {
            running: Some(RunningAnalysis {
                root_uri: uri_a.clone(),
                cancellation: cancellation.clone(),
            }),
            ..PendingAnalyses::default()
        };
        let make = |uri: &Url| {
            make_analysis_task(
                uri.clone(),
                Arc::clone(&documents),
                HashSet::from([uri.clone()]),
                LintConfig::default(),
                HashSet::new(),
                0,
            )
            .unwrap()
        };

        // Editing an unrelated root does not interrupt the active analysis.
        assert!(schedule_pending_tasks(&mut pending, vec![make(&uri_b)]));
        assert!(!cancellation.is_cancelled());
        assert_eq!(pending.order, VecDeque::from([uri_b.clone()]));

        // A shared dependency change targets both roots and cancels the active
        // one; its replacement occupies the queued position exactly once.
        assert!(schedule_pending_tasks(
            &mut pending,
            vec![make(&uri_a), make(&uri_b)]
        ));
        assert!(cancellation.is_cancelled());
        assert_eq!(
            pending.order,
            VecDeque::from([uri_b.clone(), uri_a.clone()])
        );
        assert_eq!(pending.tasks.get(&uri_a).unwrap().root_version, 2);
    }

    fn test_diagnostic(message: &str) -> LspDiagnostic {
        LspDiagnostic {
            range: Range::new(Position::new(0, 0), Position::new(0, 1)),
            severity: Some(DiagnosticSeverity::WARNING),
            code: Some(lsp_types::NumberOrString::String("SEM999".to_owned())),
            source: Some(SERVER_NAME.to_owned()),
            message: message.to_owned(),
            ..Default::default()
        }
    }

    #[test]
    fn removing_one_root_preserves_diagnostics_shared_by_another_root() {
        let root_a = Url::parse("file:///workspace/a.lsl").unwrap();
        let root_b = Url::parse("file:///workspace/b.lsl").unwrap();
        let shared = Url::parse("file:///workspace/shared.inc").unwrap();
        let diagnostic_a = test_diagnostic("finding from root A");
        let diagnostic_b = test_diagnostic("finding from root B");
        let mut published_by_root = HashMap::from([
            (
                root_a.clone(),
                HashMap::from([(shared.clone(), vec![diagnostic_a.clone()])]),
            ),
            (
                root_b.clone(),
                HashMap::from([(shared.clone(), vec![diagnostic_b.clone()])]),
            ),
        ]);

        // Root A is reanalyzed and no longer includes the shared source.
        let affected =
            replace_root_diagnostics(&mut published_by_root, root_a.clone(), HashMap::new());
        assert!(affected.contains(&shared));
        assert_eq!(
            aggregate_diagnostics(&shared, &published_by_root),
            vec![diagnostic_b.clone()]
        );

        // Restore root A's old snapshot and test closing it independently.
        replace_root_diagnostics(
            &mut published_by_root,
            root_a.clone(),
            HashMap::from([(shared.clone(), vec![diagnostic_a])]),
        );
        let affected = remove_root_diagnostics(&mut published_by_root, &root_a);
        assert!(affected.contains(&shared));
        assert_eq!(
            aggregate_diagnostics(&shared, &published_by_root),
            vec![diagnostic_b]
        );

        // Only the last root removing the include clears the URI's diagnostics.
        let affected = remove_root_diagnostics(&mut published_by_root, &root_b);
        assert!(affected.contains(&shared));
        assert!(aggregate_diagnostics(&shared, &published_by_root).is_empty());
    }

    #[test]
    fn aggregation_is_deterministic_and_deduplicates_identical_findings() {
        let root_a = Url::parse("file:///workspace/a.lsl").unwrap();
        let root_b = Url::parse("file:///workspace/b.lsl").unwrap();
        let shared = Url::parse("file:///workspace/shared.inc").unwrap();
        let duplicate = test_diagnostic("same finding");
        let distinct = test_diagnostic("different context");
        let published_by_root = HashMap::from([
            (
                root_b,
                HashMap::from([(shared.clone(), vec![distinct.clone(), duplicate.clone()])]),
            ),
            (
                root_a,
                HashMap::from([(shared.clone(), vec![duplicate.clone()])]),
            ),
        ]);

        assert_eq!(
            aggregate_diagnostics(&shared, &published_by_root),
            vec![duplicate, distinct]
        );
    }

    #[test]
    fn source_dependencies_include_every_loaded_include_not_only_diagnostic_sources() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let workspace = std::env::temp_dir().join(format!("neolint-lsp-dependencies-{unique}"));
        fs::create_dir_all(&workspace).unwrap();
        let root_path = workspace.join("root.lsl");
        let include_path = workspace.join("shared.inc");
        fs::write(&include_path, "integer helper = 1;\n").unwrap();
        let root_uri = Url::from_file_path(&root_path).unwrap();
        let mut run = AnalysisRun::new().unwrap();
        let unit_index = run
            .add_preprocessed_text(
                root_path.to_str().unwrap(),
                "#include \"shared.inc\"\ndefault { state_entry() {} }\n",
                PreprocessSettings::full(),
            )
            .unwrap();
        let unit = run.unit(unit_index).unwrap();
        let dependencies = source_dependencies(
            &root_uri,
            unit.manager().files(),
            unit.manager().include_dependencies(),
        );
        assert!(dependencies.contains(&normalize_path(&root_uri.to_file_path().unwrap())));
        assert!(dependencies.contains(&normalize_path(&include_path)));
        fs::remove_dir_all(workspace).unwrap();
    }

    #[test]
    fn open_document_analysis_uses_the_configured_engine_and_publishes_root_diagnostics() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("neolint-lsp-analysis-{unique}"));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("script.lsl");
        let uri = Url::from_file_path(&path).unwrap();
        let text = "default { state_entry() { integer value = ; } }";
        let document = DocumentState {
            text: Arc::from(text),
            version: 4,
            revision: 1,
        };
        let open_documents = HashMap::from([(
            uri.clone(),
            DocumentState {
                text: Arc::from(text),
                version: 4,
                revision: 1,
            },
        )]);

        let actual = analyze_document(
            &uri,
            &document,
            &LintConfig::default(),
            &open_documents,
            &AnalysisCancellationToken::new(),
        )
        .unwrap();
        assert!(actual
            .dependencies
            .contains(&normalize_path(&uri.to_file_path().unwrap())));
        let actual_diagnostics = actual.diagnostics.get(&uri).unwrap();
        assert!(!actual_diagnostics.is_empty());
        assert!(actual_diagnostics
            .iter()
            .all(|diagnostic| diagnostic.source.as_deref() == Some(SERVER_NAME)));

        // The LSP adapter must expose the same rule codes and source ranges as
        // the configured public analysis API, not an independent lint path.
        let mut run = AnalysisRun::new().unwrap();
        let unit_index = run.add_prepared_text(path.to_str().unwrap(), text).unwrap();
        let expected = run
            .unit(unit_index)
            .unwrap()
            .analyze_with_config(&LintConfig::default(), &EngineAnalysisOptions::default())
            .unwrap();
        let expected_ranges: Vec<_> = expected
            .diagnostics()
            .iter()
            .map(|diagnostic| {
                (
                    diagnostic.diagnostic().code,
                    span_to_range(text, diagnostic.diagnostic().span).unwrap(),
                )
            })
            .collect();
        let actual_ranges: Vec<_> = actual_diagnostics
            .iter()
            .map(|diagnostic| {
                let code = match diagnostic.code.as_ref().unwrap() {
                    lsp_types::NumberOrString::String(code) => code.as_str(),
                    lsp_types::NumberOrString::Number(number) => {
                        panic!("unexpected numeric code {number}")
                    }
                };
                (code, diagnostic.range)
            })
            .collect();
        assert_eq!(actual_ranges, expected_ranges);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn workspace_root_is_the_last_include_fallback_for_preprocessed_documents() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("neolint-lsp-workspace-{unique}"));
        fs::create_dir_all(root.join("includes")).unwrap();
        fs::write(
            root.join(".neolint.conf"),
            "preprocess = true\ninclude_dir = includes\n",
        )
        .unwrap();
        let document = root.join("main.lsl");
        fs::write(&document, "default {}\n").unwrap();
        let (config, dependencies) =
            load_document_config(&document, Some(&root), None, &HashMap::new()).unwrap();
        assert!(dependencies.contains(&normalize_path(&root.join(".neolint.conf"))));
        assert_eq!(
            config.include_dirs(),
            &[root.join("includes"), normalize_path(&root)]
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn project_defaults_apply_to_external_editor_copies_but_script_overlays_do_not() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("neolint-lsp-project-config-{unique}"));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("main.lsl"), "default {}\n").unwrap();
        fs::write(root.join("temporary-copy.lsl"), "default {}\n").unwrap();
        fs::write(root.join("project.conf"), "severity.SEM041 = error\n").unwrap();
        fs::write(root.join("script.conf"), "disable = SEM041\n").unwrap();
        fs::write(
            root.join("neolint.project"),
            "config = project.conf\nscript = main.lsl\nscript_config = main.lsl => script.conf\n",
        )
        .unwrap();

        let (listed, listed_dependencies) =
            load_document_config(&root.join("main.lsl"), Some(&root), None, &HashMap::new())
                .unwrap();
        let (external, external_dependencies) = load_document_config(
            &root.join("temporary-copy.lsl"),
            Some(&root),
            None,
            &HashMap::new(),
        )
        .unwrap();
        assert!(listed.display_suppression().is_suppressed("SEM041"));
        assert!(!external.display_suppression().is_suppressed("SEM041"));
        assert!(listed_dependencies.contains(&normalize_path(&root.join("script.conf"))));
        assert!(!external_dependencies.contains(&normalize_path(&root.join("script.conf"))));
        assert!(external_dependencies.contains(&normalize_path(&root.join("project.conf"))));

        fs::write(root.join("editor-overlay.conf"), "disable = SEM044\n").unwrap();
        let (with_overlay, overlay_dependencies) = load_document_config(
            &root.join("main.lsl"),
            Some(&root),
            Some(Path::new("editor-overlay.conf")),
            &HashMap::new(),
        )
        .unwrap();
        assert!(with_overlay.display_suppression().is_suppressed("SEM044"));
        assert!(overlay_dependencies.contains(&normalize_path(&root.join("editor-overlay.conf"))));

        // A relative extension path has no stable base for an outside document
        // in a multi-root workspace; an absolute path remains globally usable.
        let (outside_without_base, outside_dependencies) = load_document_config(
            &root.join("temporary-copy.lsl"),
            None,
            Some(Path::new("editor-overlay.conf")),
            &HashMap::new(),
        )
        .unwrap();
        assert!(!outside_without_base
            .display_suppression()
            .is_suppressed("SEM044"));
        assert!(outside_dependencies.is_empty());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn config_include_paths_are_resolved_relative_to_the_config_file() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("neolint-lsp-config-{unique}"));
        fs::create_dir_all(root.join("includes")).unwrap();
        let config_path = root.join(".neolint.conf");
        fs::write(&config_path, "preprocess = true\ninclude_dir = includes\n").unwrap();
        let config = load_config_file(&config_path).unwrap();
        assert!(config.preprocess_enabled());
        assert_eq!(config.include_dirs(), &[root.join("includes")]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn config_validation_matches_cli_include_and_target_requirements() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("neolint-lsp-validation-{unique}"));
        fs::create_dir_all(root.join("includes")).unwrap();
        let document = root.join("main.lsl");
        fs::write(&document, "default {}\n").unwrap();
        fs::write(root.join("plain.conf"), "include_dir = includes\n").unwrap();
        let no_preprocess = load_document_config(
            &document,
            None,
            Some(&root.join("plain.conf")),
            &HashMap::new(),
        )
        .unwrap_err();
        assert!(
            no_preprocess.contains("include directories require"),
            "{no_preprocess}"
        );

        fs::write(
            root.join("missing.conf"),
            "preprocess = true\ninclude_dir = missing\n",
        )
        .unwrap();
        let missing = load_document_config(
            &document,
            None,
            Some(&root.join("missing.conf")),
            &HashMap::new(),
        )
        .unwrap_err();
        assert!(
            missing.contains("cannot access include directory"),
            "{missing}"
        );

        fs::write(
            root.join("legacy-target.conf"),
            "engine = legacy\ntarget = opensim-yengine\n",
        )
        .unwrap();
        let legacy_target = load_document_config(
            &document,
            None,
            Some(&root.join("legacy-target.conf")),
            &HashMap::new(),
        )
        .unwrap_err();
        assert!(
            legacy_target.contains("target profiles require"),
            "{legacy_target}"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn lsl_document_filter_accepts_only_local_lsl_files() {
        assert!(is_lsl_document(
            &Url::parse("file:///tmp/script.lsl").unwrap()
        ));
        assert!(!is_lsl_document(
            &Url::parse("file:///tmp/script.luau").unwrap()
        ));
        assert!(!is_lsl_document(
            &Url::parse("untitled:script.lsl").unwrap()
        ));
    }

    fn temp_root(prefix: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("neolint-lsp-{prefix}-{unique}"));
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn bounded_project_source_reader_accepts_exact_limit_and_rejects_one_more_byte() {
        let root = temp_root("bounded-project-read");
        let path = root.join("source.lsl");
        fs::write(&path, "1234").unwrap();
        assert_eq!(read_bounded_utf8(&path, 4, "project root").unwrap(), "1234");
        fs::write(&path, "12345").unwrap();
        let error = read_bounded_utf8(&path, 4, "project root").unwrap_err();
        assert!(
            error.contains("exceeds the 4 byte indexing limit"),
            "{error}"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn bounded_project_source_reader_rejects_invalid_utf8() {
        let root = temp_root("bounded-project-utf8");
        let path = root.join("source.lsl");
        fs::write(&path, [0xff, 0xfe]).unwrap();
        let error = read_bounded_utf8(&path, 4, "project root").unwrap_err();
        assert!(error.contains("not valid UTF-8"), "{error}");
        fs::remove_dir_all(root).unwrap();
    }

    fn document_at(_uri: &Url, text: &str, version: i32, revision: u64) -> DocumentState {
        DocumentState {
            text: Arc::from(text),
            version,
            revision,
        }
    }

    fn incremental_analysis(
        cache: &mut IncrementalAstCache,
        uri: &Url,
        documents: &HashMap<Url, DocumentState>,
        config: &LintConfig,
    ) -> (AnalyzedDocument, crate::ast::reuse::AstReuseStats) {
        let environment = AstCacheEnvironment::from_config(config);
        let mut reuse = cache.checkout(uri, &environment);
        let document = documents.get(uri).expect("root document");
        let mut analysis = analyze_document_with_reuse(
            uri,
            document,
            config,
            documents,
            &documents.keys().cloned().collect(),
            &AnalysisCancellationToken::new(),
            reuse.as_mut().and_then(Arc::get_mut),
            true,
        )
        .expect("incremental analysis");
        let stats = analysis
            .parse
            .as_ref()
            .map_or_else(Default::default, |product| product.stats);
        if let Some(product) = analysis.parse.take() {
            if let Some(source) = product.source {
                cache.store(uri, environment, source, product.stats);
            }
        }
        (analysis, stats)
    }

    fn full_analysis(
        uri: &Url,
        documents: &HashMap<Url, DocumentState>,
        config: &LintConfig,
    ) -> AnalyzedDocument {
        analyze_document_with_reuse(
            uri,
            documents.get(uri).expect("root document"),
            config,
            documents,
            &documents.keys().cloned().collect(),
            &AnalysisCancellationToken::new(),
            None,
            false,
        )
        .expect("full analysis")
    }

    fn assert_index_equivalent(actual: &ScriptSymbolIndex, expected: &ScriptSymbolIndex) {
        assert_eq!(
            actual.occurrences, expected.occurrences,
            "occurrences differ"
        );
        assert_eq!(
            actual.scope_ranges, expected.scope_ranges,
            "scope ranges differ"
        );
        assert_eq!(
            actual.symbol_declaration_starts, expected.symbol_declaration_starts,
            "declaration starts differ"
        );
        assert_eq!(
            actual.function_signatures, expected.function_signatures,
            "function signatures differ"
        );
        assert_eq!(
            actual.function_snippets, expected.function_snippets,
            "function snippets differ"
        );
        assert_eq!(
            actual.function_plain_calls, expected.function_plain_calls,
            "plain calls differ"
        );
        assert!(
            actual.scope_tree == expected.scope_tree,
            "scope tree differs"
        );
    }

    fn assert_analysis_equivalent(actual: &AnalyzedDocument, expected: &AnalyzedDocument) {
        assert_eq!(actual.diagnostics, expected.diagnostics);
        assert_eq!(actual.dependencies, expected.dependencies);
        assert_eq!(actual.dependencies_complete, expected.dependencies_complete);
        assert_index_equivalent(&actual.symbols, &expected.symbols);
    }

    fn state_for_analysis(
        uri: &Url,
        document: &DocumentState,
        analysis: &AnalyzedDocument,
    ) -> ServerState {
        ServerState {
            workspace_folders: Vec::new(),
            known_workspace_folders: HashSet::new(),
            open_documents: HashSet::new(),
            project_roots: HashSet::new(),
            config_path: None,
            configuration_errors_by_root: HashMap::new(),
            documents: Arc::new(HashMap::from([(uri.clone(), document.clone())])),
            published_by_root: HashMap::new(),
            symbols_by_root: HashMap::from([(
                uri.clone(),
                CachedScriptSymbols {
                    version: document.version,
                    revision: document.revision,
                    index: Arc::clone(&analysis.symbols),
                    fixes: analysis.fixes.clone(),
                },
            )]),
            workspace_symbols_by_root: HashMap::new(),
            dependencies_by_root: HashMap::new(),
            dependency_tracking_incomplete_by_root: HashSet::new(),
            next_revision: 1,
            workspace_revision: 0,
        }
    }

    fn editor_digest(uri: &Url, document: &DocumentState, analysis: &AnalyzedDocument) -> String {
        let state = state_for_analysis(uri, document, analysis);
        let mut digest = Vec::new();
        for occurrence in analysis.symbols.occurrences.iter().take(8) {
            let offset = occurrence.span.start;
            let Ok(position) = offset_to_position(&document.text, offset) else {
                continue;
            };
            let params = TextDocumentPositionParams {
                text_document: lsp_types::TextDocumentIdentifier { uri: uri.clone() },
                position,
            };
            digest.push(json!(hover_at(&state, &params)));
            digest.push(json!(definition_at(&state, &params)));
            digest.push(json!(completion_at(&state, &params, true)));
        }
        for anchored in analysis.fixes.iter().take(4) {
            let params = CodeActionParams {
                text_document: lsp_types::TextDocumentIdentifier { uri: uri.clone() },
                range: anchored.diagnostic.range,
                context: lsp_types::CodeActionContext {
                    diagnostics: vec![anchored.diagnostic.clone()],
                    ..Default::default()
                },
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
            };
            digest.push(json!(code_actions_at(&state, &params, true, true, true)));
        }
        serde_json::to_string(&digest).unwrap()
    }

    #[test]
    fn incremental_ast_reuse_matches_full_analysis_across_edits() {
        let root = temp_root("incremental-edits");
        let uri = Url::from_file_path(root.join("main.lsl")).unwrap();
        let mut cache = IncrementalAstCache::default();
        let config = LintConfig::default();
        let revisions = [
            "integer counter;\ninteger threshold = 2;\n\ninteger bump(integer value) { return value + 1; }\n\nstring label() { return \"value\"; }\n\ndefault {\n    state_entry() {\n        counter = bump(counter);\n        llSetText(label(), <1.0, 1.0, 1.0>, 1.0);\n    }\n}\n",
            "integer counter;\ninteger threshold = 2;\n\ninteger bump(integer value) { return value + counter; }\n\nstring label() { return \"value\"; }\n\ndefault {\n    state_entry() {\n        counter = bump(counter);\n        llSetText(label(), <1.0, 1.0, 1.0>, 1.0);\n    }\n}\n",
            "integer counter;\ninteger threshold = 2;\ninteger extra;\n\ninteger bump(integer value) { return value + counter; }\n\nstring label() { return \"value\"; }\n\ndefault {\n    state_entry() {\n        counter = bump(counter);\n        llSetText(label(), <1.0, 1.0, 1.0>, 1.0);\n    }\n}\n",
            "integer counter;\ninteger threshold = 2;\ninteger extra;\n\ninteger bump(integer value) { return value + counter; }\n\nstring label() { return \"value\"; }\n\ninteger helper(integer value) { return value; }\n\ndefault {\n    state_entry() {\n        counter = helper(bump(counter));\n        llSetText(label(), <1.0, 1.0, 1.0>, 1.0);\n    }\n}\n",
            "integer counter;\ninteger threshold = 2;\ninteger extra;\n\ninteger bump(integer value) { return value + ; }\n\nstring label() { return \"value\"; }\n\ninteger helper(integer value) { return value; }\n\ndefault {\n    state_entry() {\n        counter = helper(bump(counter));\n        llSetText(label(), <1.0, 1.0, 1.0>, 1.0);\n    }\n}\n",
            "integer counter;\ninteger threshold = 2;\ninteger extra;\n\ninteger bump(integer value) { return value * counter; }\n\nstring label() { return \"label\"; }\n\ndefault {\n    state_entry() {\n        counter = helper(bump(counter));\n        llSetText(label(), <1.0, 1.0, 1.0>, 1.0);\n    }\n}\n",
            "integer total_counter;\ninteger threshold = 2;\ninteger extra;\n\ninteger bump(integer value) { integer doubled = value * 2; return doubled + total_counter; }\n\nstring label() { return \"label\"; }\n\ndefault {\n    state_entry() {\n        integer local = bump(total_counter);\n        total_counter = local;\n        llSetText(label(), <1.0, 1.0, 1.0>, 1.0);\n    }\n}\n\nstate idle {\n    state_entry() { total_counter = 0; }\n}\n",
            "integer total_counter;\ninteger threshold = 2;\n\ninteger bump(integer value) { integer doubled = value * 2; return doubled + total_counter; }\n\ndefault {\n    state_entry() {\n        integer local = bump(total_counter);\n        total_counter = local;\n    }\n}\n",
        ];
        for (index, text) in revisions.iter().enumerate() {
            let documents = HashMap::from([(
                uri.clone(),
                document_at(&uri, text, (index + 1) as i32, (index + 1) as u64),
            )]);
            let (incremental, stats) = incremental_analysis(&mut cache, &uri, &documents, &config);
            let full = full_analysis(&uri, &documents, &config);
            assert_analysis_equivalent(&incremental, &full);
            assert!(
                editor_digest(&uri, documents.get(&uri).unwrap(), &incremental)
                    == editor_digest(&uri, documents.get(&uri).unwrap(), &full),
                "editor behaviour differed at revision {index}"
            );
            if (1..=3).contains(&index) {
                assert!(
                    stats.fragments_reused > 0,
                    "revision {index} should reuse unchanged top-level items: {:?}",
                    stats
                );
            }
            assert!(cache.retained_entries() <= 1);
            assert!(
                cache.retained_fragments() <= incremental::MAX_FRAGMENTS_PER_ROOT,
                "fragment count must stay bounded"
            );
        }
        assert!(cache.stats().hits >= 4);
        documents_forget(&mut cache, &uri);
        assert_eq!(cache.retained_entries(), 0);
        fs::remove_dir_all(root).unwrap();
    }

    fn documents_forget(cache: &mut IncrementalAstCache, uri: &Url) {
        cache.close_root(uri);
    }

    #[test]
    fn incremental_ast_reuse_relocates_fragments_after_line_insertions() {
        let root = temp_root("incremental-shift");
        let uri = Url::from_file_path(root.join("main.lsl")).unwrap();
        let mut cache = IncrementalAstCache::default();
        let config = LintConfig::default();
        let base = "integer counter;\n\ninteger bump(integer value) { return value + counter; }\n\ndefault {\n    state_entry() { counter = bump(1); }\n}\n";
        let documents = HashMap::from([(uri.clone(), document_at(&uri, base, 1, 1))]);
        incremental_analysis(&mut cache, &uri, &documents, &config);

        // Insert lines before every retained item without changing them.
        let shifted = format!("// header\n// description\n\ninteger seeded = 0;\n\n{base}");
        let documents = HashMap::from([(uri.clone(), document_at(&uri, &shifted, 2, 2))]);
        let (incremental, stats) = incremental_analysis(&mut cache, &uri, &documents, &config);
        let full = full_analysis(&uri, &documents, &config);
        assert_analysis_equivalent(&incremental, &full);
        assert!(
            stats.fragments_reused >= 3,
            "shifted unchanged items should be relocated and reused: {:?}",
            stats
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn incremental_ast_reuse_matches_full_analysis_with_includes_and_macros() {
        let root = temp_root("incremental-includes");
        let includes = root.join("includes");
        fs::create_dir_all(&includes).unwrap();
        let root_path = root.join("main.lsl");
        let include_path = includes.join("shared.inc");
        let root_uri = Url::from_file_path(&root_path).unwrap();
        let include_uri = Url::from_file_path(&include_path).unwrap();

        let mut config = LintConfig::default();
        config.set_preprocess(true);
        config.set_include_dirs(vec![includes.clone()]);

        let root_text = "#include \"shared.inc\"\n\ninteger local() { return SHARED_VALUE; }\n\ndefault { state_entry() { llOwnerSay((string)local()); } }\n";
        let versions = [
            "#define SHARED_VALUE 1\ninteger shared_counter;\n",
            "#define SHARED_VALUE 2\ninteger shared_counter;\n",
            "#define SHARED_VALUE 2\ninteger shared_counter;\ninteger added;\n",
            "#define SHARED_VALUE 3\ninteger added;\n",
        ];
        let mut cache = IncrementalAstCache::default();
        for (index, include_text) in versions.iter().enumerate() {
            // The included buffer is unsaved and supplied only as an overlay, so
            // the analysis must use the current overlay rather than disk text.
            fs::write(&include_path, "#define SHARED_VALUE 0\n").unwrap();
            let documents = HashMap::from([
                (root_uri.clone(), document_at(&root_uri, root_text, 1, 1)),
                (
                    include_uri.clone(),
                    document_at(&include_uri, include_text, 1, (index + 1) as u64),
                ),
            ]);
            let (incremental, _) = incremental_analysis(&mut cache, &root_uri, &documents, &config);
            let full = full_analysis(&root_uri, &documents, &config);
            assert_analysis_equivalent(&incremental, &full);
            assert_eq!(incremental.dependencies, full.dependencies);
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn incremental_ast_reuse_recomputes_target_and_rule_configuration() {
        let root = temp_root("incremental-config");
        let uri = Url::from_file_path(root.join("main.lsl")).unwrap();
        let mut cache = IncrementalAstCache::default();
        let text = "integer value = 0;\n\ndefault { state_entry() { if (value = 1) { llOwnerSay((string)value); } } }\n";
        let documents = HashMap::from([(uri.clone(), document_at(&uri, text, 1, 1))]);
        let base = LintConfig::default();
        incremental_analysis(&mut cache, &uri, &documents, &base);

        let mut configured = LintConfig::default();
        configured.set_target(crate::target::TargetProfile::parse("opensim-yengine").unwrap());
        configured.set_severity("SEM041", Severity::Error).unwrap();
        let (incremental, stats) = incremental_analysis(&mut cache, &uri, &documents, &configured);
        let full = full_analysis(&uri, &documents, &configured);
        assert_analysis_equivalent(&incremental, &full);
        // The AST did not change, so fragments may be reused; target-dependent
        // semantics and the editor index were still recomputed.
        let _ = stats;
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn incremental_ast_reuse_preserves_legacy_and_compare_output() {
        let root = temp_root("incremental-engines");
        let uri = Url::from_file_path(root.join("main.lsl")).unwrap();
        let text = "integer counter;\ninteger bump(integer value) { return value + 1; }\ndefault {\n state_entry() { counter = bump(counter); llSetText(\"x\", <1,1,1>, 1.0); }\n}\n";
        for engine in [
            AnalysisEngine::Legacy,
            AnalysisEngine::Ast,
            AnalysisEngine::Compare,
        ] {
            let mut cache = IncrementalAstCache::default();
            let mut config = LintConfig::default();
            config.set_engine(engine);
            for revision in 1..=3 {
                let revised = format!("{text}// revision {revision}\n");
                let documents = HashMap::from([(
                    uri.clone(),
                    document_at(&uri, &revised, revision, revision as u64),
                )]);
                let (incremental, _) = incremental_analysis(&mut cache, &uri, &documents, &config);
                let full = full_analysis(&uri, &documents, &config);
                assert_analysis_equivalent(&incremental, &full);
                assert!(
                    incremental.symbols.occurrences == full.symbols.occurrences,
                    "editor occurrences differ for {engine:?}"
                );
            }
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn incremental_ast_reuse_invalidates_when_firestorm_gates_change() {
        let root = temp_root("incremental-gates");
        let uri = Url::from_file_path(root.join("main.lsl")).unwrap();
        let mut cache = IncrementalAstCache::default();
        let mut firestorm = LintConfig::default();
        firestorm.set_preprocess(true);
        firestorm.set_dialect(crate::preprocessor::PreprocessDialect::Firestorm);

        // `#define USE_SWITCHES` latches the Firestorm switch parser gate even
        // though the LSP configuration is unchanged.
        let with_gate = "#define USE_SWITCHES\ninteger value = 1;\n\ndefault { state_entry() { switch(value) { case 1: value = 2; } } }\n";
        let without_gate = "integer value = 1;\n\ndefault { state_entry() { switch(value) { case 1: value = 2; } } }\n";
        for (revision, text) in [(1u64, with_gate), (2, without_gate), (3, with_gate)] {
            let documents = HashMap::from([(
                uri.clone(),
                document_at(&uri, text, revision as i32, revision),
            )]);
            let (incremental, _) = incremental_analysis(&mut cache, &uri, &documents, &firestorm);
            let full = full_analysis(&uri, &documents, &firestorm);
            assert_analysis_equivalent(&incremental, &full);
        }
        assert_eq!(cache.stats().environment_invalidations, 0);

        // A dialect change changes the preprocessing environment and drops the
        // retained parse outright.
        let mut lsl = LintConfig::default();
        lsl.set_preprocess(true);
        let documents = HashMap::from([(uri.clone(), document_at(&uri, with_gate, 4, 4))]);
        let (incremental, _) = incremental_analysis(&mut cache, &uri, &documents, &lsl);
        let full = full_analysis(&uri, &documents, &lsl);
        assert_analysis_equivalent(&incremental, &full);
        assert_eq!(cache.stats().environment_invalidations, 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn incremental_ast_reuse_does_not_commit_cancelled_work() {
        let root = temp_root("incremental-cancel");
        let uri = Url::from_file_path(root.join("main.lsl")).unwrap();
        let document = document_at(&uri, "default { state_entry() {} }\n", 1, 1);
        let documents = HashMap::from([(uri.clone(), document.clone())]);
        let cancellation = AnalysisCancellationToken::new();
        cancellation.cancel();
        let result = analyze_document_with_reuse(
            &uri,
            &document,
            &LintConfig::default(),
            &documents,
            &documents.keys().cloned().collect(),
            &cancellation,
            None,
            true,
        );
        assert!(matches!(result, Err(AnalyzeDocumentError::Cancelled)));
        fs::remove_dir_all(root).unwrap();
    }
}
