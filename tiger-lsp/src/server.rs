//! The main loop of the language server.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Result;
use crossbeam_channel::{Receiver, Sender, at, never, select, unbounded};
use lsp_server::{Connection, ErrorCode, Message, Notification, Request, RequestId, Response};
use lsp_types::notification::{
    Cancel, DidChangeTextDocument, DidCloseTextDocument, DidOpenTextDocument, DidSaveTextDocument,
    LogMessage, Notification as _, PublishDiagnostics, ShowMessage,
};
use lsp_types::request::{
    CodeActionRequest, Completion, GotoDefinition, HoverRequest, InlayHintRefreshRequest,
    InlayHintRequest, Request as _, SemanticTokensFullRequest, SemanticTokensRefresh,
};
use lsp_types::{
    CancelParams, CodeActionKind, CodeActionOptions, CodeActionParams,
    CodeActionProviderCapability, CompletionOptions, CompletionParams, Diagnostic,
    DidChangeTextDocumentParams, DidCloseTextDocumentParams, DidOpenTextDocumentParams,
    DidSaveTextDocumentParams, GotoDefinitionParams, HoverParams, HoverProviderCapability,
    InitializeParams, InitializeResult, InlayHintParams, Location, LogMessageParams, MarkupKind,
    MessageType, NumberOrString, OneOf, PublishDiagnosticsParams, Range, SemanticTokensFullOptions,
    SemanticTokensOptions, SemanticTokensParams, ServerCapabilities, ServerInfo, ShowMessageParams,
    TextDocumentPositionParams, TextDocumentSyncKind, TextDocumentSyncOptions,
    TextDocumentSyncSaveOptions, Uri,
};

use crate::actions::quick_fixes;
use crate::check::{
    self, Completions, Definition, Event, EventKind, Highlight, Place, Question, Report, ScopeHint,
    SymbolInfo, Worker,
};
use crate::completion::{Typed, completion_list, context, named_scopes};
use crate::definition::{location, place};
use crate::diagnostics::{Support, from_reports};
use crate::documents::Documents;
use crate::highlight::{Highlighting, analyze, legend};
use crate::hints::inlay_hints;
use crate::hover::hover;
use crate::mods::{containing_mod, find_mods};
use crate::uri::{path_to_uri, uri_to_path};

/// How long to wait for more changes before starting a check.
const CHANGE_DELAY: Duration = Duration::from_millis(30);
/// Stop canceling checks if there was no complete one for this long, so that there are still new
/// results for other files while the user keeps typing.
const MAX_INCOMPLETE: Duration = Duration::from_secs(2);

#[derive(Debug)]
pub struct Config {
    /// Path to the vic3-tiger executable.
    pub tiger: PathBuf,
    pub tiger_args: Vec<OsString>,
    /// Only check when a file is saved, and ignore unsaved changes.
    pub save_only: bool,
    /// Don't let tiger keep data in memory to show the problems in the open file sooner.
    pub low_memory: bool,
}

/// Serve one editor until it disconnects or asks to shut down.
pub fn run(connection: &Connection, config: Config) -> Result<()> {
    let (id, params) = connection.initialize_start()?;
    let params: InitializeParams = serde_json::from_value(params)?;
    let change =
        if config.save_only { TextDocumentSyncKind::NONE } else { TextDocumentSyncKind::FULL };
    let result = InitializeResult {
        capabilities: ServerCapabilities {
            text_document_sync: Some(
                TextDocumentSyncOptions {
                    open_close: Some(true),
                    change: Some(change),
                    save: Some(TextDocumentSyncSaveOptions::Supported(true)),
                    ..TextDocumentSyncOptions::default()
                }
                .into(),
            ),
            inlay_hint_provider: Some(OneOf::Left(true)),
            definition_provider: Some(OneOf::Left(true)),
            hover_provider: Some(HoverProviderCapability::Simple(true)),
            code_action_provider: Some(CodeActionProviderCapability::Options(CodeActionOptions {
                code_action_kinds: Some(vec![CodeActionKind::QUICKFIX]),
                ..CodeActionOptions::default()
            })),
            semantic_tokens_provider: Some(
                SemanticTokensOptions {
                    legend: legend(),
                    full: Some(SemanticTokensFullOptions::Bool(true)),
                    ..SemanticTokensOptions::default()
                }
                .into(),
            ),
            completion_provider: Some(CompletionOptions {
                trigger_characters: Some(
                    [".", ":", "|", "[", "(", "'"].map(str::to_owned).to_vec(),
                ),
                ..CompletionOptions::default()
            }),
            ..ServerCapabilities::default()
        },
        server_info: Some(ServerInfo {
            name: env!("CARGO_PKG_NAME").to_owned(),
            version: Some(env!("CARGO_PKG_VERSION").to_owned()),
        }),
    };
    connection.initialize_finish(id, serde_json::to_value(result)?)?;

    let diagnostic_caps = params
        .capabilities
        .text_document
        .as_ref()
        .and_then(|caps| caps.publish_diagnostics.as_ref());
    let diagnostic_support = Support {
        related: diagnostic_caps.and_then(|caps| caps.related_information).unwrap_or(false),
        tags: diagnostic_caps.is_some_and(|caps| caps.tag_support.is_some()),
    };
    // The formats are in order of preference
    let hover_markup = params
        .capabilities
        .text_document
        .as_ref()
        .and_then(|caps| caps.hover.as_ref()?.content_format.as_ref()?.first().cloned())
        .unwrap_or(MarkupKind::PlainText);
    let can_refresh_hints = params
        .capabilities
        .workspace
        .as_ref()
        .and_then(|caps| caps.inlay_hint.as_ref())
        .and_then(|caps| caps.refresh_support)
        .unwrap_or(false);
    let can_refresh_highlighting = params
        .capabilities
        .workspace
        .as_ref()
        .and_then(|caps| caps.semantic_tokens.as_ref())
        .and_then(|caps| caps.refresh_support)
        .unwrap_or(false);
    let (event_sender, event_receiver) = unbounded();
    let mut server = Server {
        connection,
        config,
        diagnostic_support,
        hover_markup,
        can_refresh_hints,
        can_refresh_highlighting,
        folders: workspace_folders(&params),
        documents: Documents::default(),
        mods: BTreeMap::new(),
        worker: None,
        workers_started: 0,
        running: VecDeque::new(),
        incomplete_since: None,
        indexing: VecDeque::new(),
        indexed: None,
        query_requests: BTreeMap::new(),
        completing: BTreeMap::new(),
        highlighting: BTreeMap::new(),
        queries: 0,
        syntax_worker: None,
        syntax_running: VecDeque::new(),
        events: event_sender,
        hint_requests: Vec::new(),
        refreshes: 0,
    };
    server.check_only_mod();
    server.main_loop(&event_receiver)
}

fn workspace_folders(params: &InitializeParams) -> Vec<PathBuf> {
    if let Some(folders) = &params.workspace_folders {
        return folders.iter().filter_map(|folder| uri_to_path(&folder.uri)).collect();
    }
    // Older editors only send this
    #[allow(deprecated)]
    params.root_uri.iter().filter_map(uri_to_path).collect()
}

/// What the server knows about one mod.
#[derive(Debug, Default)]
struct ModState {
    /// When to start the next check, if there were changes since the start of the latest one.
    due: Option<Instant>,
    /// The file that was opened, changed or saved last. It is checked before the others.
    latest: Option<PathBuf>,
    /// The files that the editor currently has diagnostics for.
    published: BTreeSet<Uri>,
    /// The scope types from the latest check, by full path.
    scopes: BTreeMap<PathBuf, Vec<ScopeHint>>,
    /// The error from the latest check, to avoid showing the same one after every change.
    error: Option<String>,
}

/// A check that is in progress.
#[derive(Debug)]
struct Running {
    root: PathBuf,
    /// The open file that is checked before the others.
    first: Option<PathBuf>,
    /// The versions of the open files when the check started.
    versions: BTreeMap<PathBuf, i32>,
    /// The contents of the open files when the check started.
    texts: BTreeMap<PathBuf, String>,
}

/// A check of the syntax of one version of a file.
#[derive(Debug)]
struct SyntaxCheck {
    root: PathBuf,
    path: PathBuf,
    version: i32,
}

struct Server<'a> {
    connection: &'a Connection,
    config: Config,
    diagnostic_support: Support,
    /// The format that the editor prefers for hover texts.
    hover_markup: MarkupKind,
    /// Whether the server can ask the editor to request the inlay hints again.
    can_refresh_hints: bool,
    /// Whether the server can ask the editor to request the highlighting again.
    can_refresh_highlighting: bool,
    folders: Vec<PathBuf>,
    /// This stays empty if unsaved changes are ignored.
    documents: Documents,
    mods: BTreeMap<PathBuf, ModState>,
    /// The process for the mod that was checked last. There is only one, since it uses a lot of
    /// memory, and all CPU cores during a check.
    worker: Option<Worker>,
    workers_started: u64,
    /// The checks that the worker hasn't responded to, oldest first. Each one cancels those before it.
    running: VecDeque<Running>,
    /// When the latest complete check was done, or when the first check after it started if there
    /// were none in progress. It is `None` if `running` is empty.
    incomplete_since: Option<Instant>,
    /// The contents of the open files in complete checks that `worker` can't answer queries about
    /// yet, oldest first.
    indexing: VecDeque<BTreeMap<PathBuf, String>>,
    /// The contents of the open files in the check that `worker` uses to answer queries.
    indexed: Option<BTreeMap<PathBuf, String>>,
    /// The editor's requests that `worker` hasn't answered, by the id of the query.
    query_requests: BTreeMap<u64, RequestId>,
    /// What was typed for the requests that are completions, by the id of the query.
    completing: BTreeMap<u64, Typed>,
    /// The files for the requests that are for highlighting, by the id of the query.
    highlighting: BTreeMap<u64, Highlighting>,
    queries: u64,
    /// The process that checks the syntax of open files, which doesn't have to wait for `worker`.
    syntax_worker: Option<Worker>,
    /// The files that `syntax_worker` hasn't responded to, oldest first.
    syntax_running: VecDeque<SyntaxCheck>,
    events: Sender<Event>,
    /// The requests for inlay hints that are waiting for a check.
    hint_requests: Vec<HintRequest>,
    /// The number of times that the editor was asked to refresh something.
    refreshes: i32,
}

#[derive(Debug)]
struct HintRequest {
    id: RequestId,
    path: PathBuf,
    range: Range,
}

impl Server<'_> {
    fn main_loop(&mut self, events: &Receiver<Event>) -> Result<()> {
        loop {
            self.start_due_check()?;
            self.answer_hint_requests()?;
            let timer = self.next_check().map_or_else(never, |(due, _)| at(due));
            select! {
                recv(self.connection.receiver) -> message => match message {
                    Ok(Message::Request(request)) => {
                        if self.connection.handle_shutdown(&request)? {
                            return Ok(());
                        }
                        self.handle_request(request)?;
                    }
                    Ok(Message::Notification(notification)) => self.handle(notification)?,
                    Ok(Message::Response(_)) => (),
                    // The editor has disconnected
                    Err(_) => return Ok(()),
                },
                recv(events) -> event => self.handle_event(event?)?,
                recv(timer) -> _ => (),
            }
        }
    }

    // The enum constructors are not generic enough to pass them without a closure.
    #[allow(clippy::redundant_closure)]
    fn handle_request(&mut self, request: Request) -> Result<()> {
        if request.method == InlayHintRequest::METHOD {
            let params: InlayHintParams = serde_json::from_value(request.params)?;
            let path = uri_to_path(&params.text_document.uri).unwrap_or_default();
            self.hint_requests.push(HintRequest { id: request.id, path, range: params.range });
            return Ok(());
        }
        if request.method == GotoDefinition::METHOD {
            let params: GotoDefinitionParams = serde_json::from_value(request.params)?;
            let at = params.text_document_position_params;
            return self.query(request.id, &at, |place| Question::Definition(place));
        }
        if request.method == Completion::METHOD {
            let params: CompletionParams = serde_json::from_value(request.params)?;
            return self.complete(request.id, &params.text_document_position);
        }
        if request.method == HoverRequest::METHOD {
            let params: HoverParams = serde_json::from_value(request.params)?;
            let at = params.text_document_position_params;
            return self.query(request.id, &at, |place| Question::Hover(place));
        }
        if request.method == SemanticTokensFullRequest::METHOD {
            let params: SemanticTokensParams = serde_json::from_value(request.params)?;
            return self.highlight(request.id, &params.text_document.uri);
        }
        if request.method == CodeActionRequest::METHOD {
            let params: CodeActionParams = serde_json::from_value(request.params)?;
            return self.answer_code_action(request.id, params);
        }
        let error = format!("unsupported request {}", request.method);
        self.respond(Response::new_err(request.id, ErrorCode::MethodNotFound as i32, error))
    }

    /// Answer the requests for inlay hints, except for mods that still have to be checked. Not all
    /// editors can be told to refresh the hints, so an answer from before the check could stay on
    /// the screen.
    fn answer_hint_requests(&mut self) -> Result<()> {
        for request in std::mem::take(&mut self.hint_requests) {
            let root = self.mod_of(&request.path);
            let state = root.as_ref().and_then(|root| self.mods.get(root));
            let is_running = self.running.iter().any(|r| Some(&r.root) == root.as_ref());
            if is_running || state.is_some_and(|state| state.due.is_some()) {
                self.hint_requests.push(request);
                continue;
            }
            let hints = state.and_then(|state| state.scopes.get(&request.path));
            let hints = hints.map_or_else(Vec::new, |hints| {
                if let Some(text) = self.documents.text(&request.path) {
                    inlay_hints(hints, text, request.range)
                } else {
                    let text = fs::read_to_string(&request.path).unwrap_or_default();
                    inlay_hints(hints, &text, request.range)
                }
            });
            self.respond(Response::new_ok(request.id, hints))?;
        }
        Ok(())
    }

    fn answer_code_action(&self, id: RequestId, params: CodeActionParams) -> Result<()> {
        let wants_fixes = params.context.only.is_none_or(|kinds| {
            kinds.contains(&CodeActionKind::QUICKFIX) || kinds.contains(&CodeActionKind::EMPTY)
        });
        if !wants_fixes {
            return self.respond(Response::new_ok(id, ()));
        }
        let uri = params.text_document.uri;
        let path = uri_to_path(&uri).unwrap_or_default();
        // The editor may not have moved its diagnostics along with the text, so prefer the ones here.
        let diagnostics = self.documents.diagnostics(&path).unwrap_or(params.context.diagnostics);
        let saved;
        let text = if let Some(text) = self.documents.text(&path) {
            text
        } else {
            saved = read_saved(&path);
            &saved
        };
        self.respond(Response::new_ok(id, quick_fixes(&uri, text, diagnostics, params.range)))
    }
    /// Ask `worker` about what is at a position.
    fn query(
        &mut self,
        id: RequestId,
        at: &TextDocumentPositionParams,
        question: for<'a> fn(Place<'a>) -> Question<'a>,
    ) -> Result<()> {
        let path = uri_to_path(&at.text_document.uri).unwrap_or_default();
        let root = self.mod_of(&path);
        let worker = self.worker.as_mut().filter(|worker| Some(&worker.root) == root.as_ref());
        let (Some(worker), Some(indexed)) = (worker, &self.indexed) else {
            return self.respond(Response::new_ok(id, ()));
        };
        let saved;
        let text = if let Some(text) = self.documents.text(&path) {
            text
        } else {
            saved = read_saved(&path);
            &saved
        };
        let checked = indexed.get(&path).map(String::as_str);
        self.queries += 1;
        let question = question(place(&path, text, checked, at.position));
        worker.request(&check::Query { id: self.queries, question })?;
        self.query_requests.insert(self.queries, id);
        Ok(())
    }

    fn complete(&mut self, id: RequestId, at: &TextDocumentPositionParams) -> Result<()> {
        let path = uri_to_path(&at.text_document.uri).unwrap_or_default();
        let root = self.mod_of(&path);
        let indexed = self.indexed.as_ref();
        let checked = indexed.and_then(|texts| texts.get(&path)).map(String::as_str);
        let text = self.documents.text(&path);
        let found = text.and_then(|text| context(&path, text, checked, at.position));
        let (Some(text), Some((typed, context))) = (text, found) else {
            return self.respond(Response::new_ok(id, ()));
        };
        if let Some(found) = named_scopes(text, &typed) {
            return self.respond(Response::new_ok(id, completion_list(found, &typed)));
        }
        let worker = self.worker.as_mut().filter(|worker| Some(&worker.root) == root.as_ref());
        let Some(worker) = worker.filter(|_| indexed.is_some()) else {
            return self.respond(Response::new_ok(id, ()));
        };
        self.queries += 1;
        let question = Question::Completion(context);
        worker.request(&check::Query { id: self.queries, question })?;
        self.query_requests.insert(self.queries, id);
        self.completing.insert(self.queries, typed);
        Ok(())
    }

    fn answer_completion(&mut self, query: u64, found: Completions) -> Result<()> {
        let typed = self.completing.remove(&query);
        let id = self.query_requests.remove(&query);
        let (Some(id), Some(typed)) = (id, typed) else { return Ok(()) };
        self.respond(Response::new_ok(id, completion_list(found, &typed)))
    }

    fn highlight(&mut self, id: RequestId, uri: &Uri) -> Result<()> {
        let path = uri_to_path(uri).unwrap_or_default();
        let root = self.mod_of(&path);
        let worker = self.worker.as_mut().filter(|worker| Some(&worker.root) == root.as_ref());
        // If there is no index yet, then the editor is asked to refresh when there is.
        let (Some(worker), Some(indexed)) = (worker, &self.indexed) else {
            return self.respond(Response::new_ok(id, ()));
        };
        let saved;
        let text = if let Some(text) = self.documents.text(&path) {
            text
        } else {
            saved = read_saved(&path);
            &saved
        };
        let checked = indexed.get(&path).map(String::as_str);
        let Some((highlighting, script)) = analyze(&path, text, checked) else {
            return self.respond(Response::new_ok(id, ()));
        };
        self.queries += 1;
        let question = Question::Highlight(script);
        worker.request(&check::Query { id: self.queries, question })?;
        self.query_requests.insert(self.queries, id);
        self.highlighting.insert(self.queries, highlighting);
        Ok(())
    }

    fn answer_highlight(&mut self, query: u64, found: &[Highlight]) -> Result<()> {
        let highlighting = self.highlighting.remove(&query);
        let id = self.query_requests.remove(&query);
        let (Some(id), Some(highlighting)) = (id, highlighting) else { return Ok(()) };
        self.respond(Response::new_ok(id, highlighting.finish(found)))
    }

    fn answer_definition(&mut self, query: u64, found: &[Definition]) -> Result<()> {
        // It's not there if the request was canceled
        let Some(id) = self.query_requests.remove(&query) else { return Ok(()) };
        let locations: Vec<Location> =
            found.iter().filter_map(|definition| self.current_location(definition)).collect();
        self.respond(Response::new_ok(id, locations))
    }

    /// Return where a definition is now, if its file was edited since the check.
    fn current_location(&self, definition: &Definition) -> Option<Location> {
        let saved;
        let current = if let Some(text) = self.documents.text(&definition.path) {
            text
        } else {
            saved = read_saved(&definition.path);
            &saved
        };
        let indexed = self.indexed.as_ref();
        let checked = indexed.and_then(|texts| texts.get(&definition.path));
        location(definition, checked.map_or(current, String::as_str), current)
    }

    fn answer_hover(&mut self, query: u64, mut symbols: Vec<SymbolInfo>) -> Result<()> {
        let Some(id) = self.query_requests.remove(&query) else { return Ok(()) };
        for definition in symbols.iter_mut().flat_map(|symbol| &mut symbol.definitions) {
            // Other files are rarely edited between checks, and reading them all can be slow.
            if definition.line > 0
                && self.documents.text(&definition.path).is_some()
                && let Some(location) = self.current_location(definition)
            {
                definition.line = location.range.start.line + 1;
            }
        }
        self.respond(Response::new_ok(id, hover(&symbols, &self.hover_markup)))
    }

    /// Do this when `worker` has stopped.
    fn forget_index(&mut self) -> Result<()> {
        self.indexing.clear();
        self.completing.clear();
        self.highlighting.clear();
        self.indexed = None;
        for (_, id) in std::mem::take(&mut self.query_requests) {
            self.respond(Response::new_ok(id, ()))?;
        }
        Ok(())
    }

    fn cancel(&mut self, id: NumberOrString) -> Result<()> {
        let id = match id {
            NumberOrString::Number(id) => RequestId::from(id),
            NumberOrString::String(id) => RequestId::from(id),
        };
        let hint = self.hint_requests.iter().position(|request| request.id == id);
        let query = self.query_requests.iter().find(|(_, request)| **request == id);
        let query = query.map(|(&query, _)| query);
        // Other requests have already been answered
        if hint.is_some() || query.is_some() {
            hint.map(|index| self.hint_requests.remove(index));
            query.map(|query| self.query_requests.remove(&query));
            let code = ErrorCode::RequestCanceled as i32;
            self.respond(Response::new_err(id, code, "canceled".to_owned()))?;
        }
        Ok(())
    }

    fn respond(&self, response: Response) -> Result<()> {
        self.connection.sender.send(response.into())?;
        Ok(())
    }

    fn handle(&mut self, notification: Notification) -> Result<()> {
        let params = notification.params;
        match notification.method.as_str() {
            DidOpenTextDocument::METHOD => {
                let document =
                    serde_json::from_value::<DidOpenTextDocumentParams>(params)?.text_document;
                let Some(path) = uri_to_path(&document.uri) else { return Ok(()) };
                self.set_document(&path, document.version, document.text);
                self.record_saved_text(&path);
                if let Some(root) = self.mod_of(&path) {
                    self.check_syntax(&root, &path);
                    let is_new = !self.mods.contains_key(&root);
                    self.mods.entry(root.clone()).or_default().latest = Some(path.clone());
                    if is_new {
                        self.schedule(root, Duration::ZERO);
                    } else if self.documents.is_unsaved(&path) {
                        self.schedule(root, CHANGE_DELAY);
                    }
                }
            }
            DidChangeTextDocument::METHOD => {
                let mut params: DidChangeTextDocumentParams = serde_json::from_value(params)?;
                // Each change has the full text, because the server asked for that.
                if let Some(path) = uri_to_path(&params.text_document.uri)
                    && let Some(change) = params.content_changes.pop()
                    && !self.config.save_only
                {
                    self.set_document(&path, params.text_document.version, change.text);
                    if let Some(root) = self.mod_of(&path) {
                        self.check_syntax(&root, &path);
                        self.mods.entry(root.clone()).or_default().latest = Some(path);
                        self.schedule(root, CHANGE_DELAY);
                    }
                }
            }
            DidSaveTextDocument::METHOD => {
                let params: DidSaveTextDocumentParams = serde_json::from_value(params)?;
                if let Some(path) = uri_to_path(&params.text_document.uri)
                    && let Some(root) = self.mod_of(&path)
                {
                    self.mods.entry(root.clone()).or_default().latest = Some(path);
                    self.schedule(root, Duration::ZERO);
                }
            }
            DidCloseTextDocument::METHOD => {
                let params: DidCloseTextDocumentParams = serde_json::from_value(params)?;
                if let Some(path) = uri_to_path(&params.text_document.uri) {
                    let discarded = self.documents.is_unsaved(&path);
                    self.documents.close(&path);
                    if discarded && let Some(root) = self.mod_of(&path) {
                        self.schedule(root, CHANGE_DELAY);
                    }
                }
            }
            Cancel::METHOD => {
                self.cancel(serde_json::from_value::<CancelParams>(params)?.id)?;
            }
            _ => (),
        }
        Ok(())
    }

    /// Remember what a file contained in the checks that started before it was opened. Those used the
    /// contents on disk.
    fn record_saved_text(&mut self, path: &Path) {
        if self.documents.text(path).is_none() {
            return;
        }
        let saved = read_saved(path);
        let running = self.running.iter_mut().map(|running| &mut running.texts);
        for texts in running.chain(&mut self.indexing).chain(&mut self.indexed) {
            texts.entry(path.to_owned()).or_insert_with(|| saved.clone());
        }
    }

    fn set_document(&mut self, path: &Path, version: i32, text: String) {
        if !self.config.save_only {
            self.documents.set(path.to_owned(), version, text);
        }
    }

    /// Find the mod that a file is part of. Mods outside the workspace are left out, because
    /// those are usually only opened to look something up.
    fn mod_of(&self, path: &Path) -> Option<PathBuf> {
        let root = containing_mod(path)?;
        let in_workspace = |folder: &PathBuf| root.starts_with(folder) || folder.starts_with(&root);
        (self.folders.is_empty() || self.folders.iter().any(in_workspace)).then_some(root)
    }

    /// Check the mod in the workspace right away if there is only one. If there are more, each one
    /// is checked when one of its files is opened.
    fn check_only_mod(&mut self) {
        let found: BTreeSet<_> = self.folders.iter().flat_map(|folder| find_mods(folder)).collect();
        if found.len() == 1 {
            for root in found {
                self.schedule(root, Duration::ZERO);
            }
        }
    }

    /// Check the mod after the delay, instead of at the time that was scheduled before.
    fn schedule(&mut self, root: PathBuf, delay: Duration) {
        self.mods.entry(root).or_default().due = Some(Instant::now() + delay);
    }

    /// Return the time and the mod of the next check that can be started. A check of the same mod can
    /// be canceled for it, but a check of another mod can't.
    fn next_check(&self) -> Option<(Instant, &PathBuf)> {
        let can_cancel = self.incomplete_since.is_none_or(|since| since.elapsed() < MAX_INCOMPLETE);
        let can_start = |root: &PathBuf| match self.running.back() {
            None => true,
            Some(running) => running.root == *root && can_cancel,
        };
        self.mods
            .iter()
            .filter(|(root, _)| can_start(root))
            .filter_map(|(root, state)| Some((state.due?, root)))
            .min()
    }

    /// Start the checks that are due.
    fn start_due_check(&mut self) -> Result<()> {
        while let Some((due, root)) = self.next_check()
            && due <= Instant::now()
        {
            let root = root.clone();
            self.mods.entry(root.clone()).or_default().due = None;
            if let Err(error) = self.start_check(root.clone()) {
                self.report_error(&root, format!("{error:#}"))?;
            }
        }
        Ok(())
    }

    fn start_check(&mut self, root: PathBuf) -> Result<()> {
        let mut worker = match self.worker.take() {
            Some(worker) if worker.root == root => worker,
            old => {
                // Stop the old process first, to free its memory.
                drop(old);
                self.forget_index()?;
                self.workers_started += 1;
                let mut args = self.config.tiger_args.clone();
                if self.config.low_memory {
                    args.push("--low-memory".into());
                }
                Worker::start(
                    self.workers_started,
                    "--serve",
                    &self.config.tiger,
                    &args,
                    root.clone(),
                    self.events.clone(),
                )?
            }
        };
        let latest = self.mods.get(&root).and_then(|state| state.latest.clone());
        let first = latest.filter(|path| self.documents.version(path).is_some());
        let unsaved = self.documents.unsaved();
        worker.request(&check::Request { unsaved, first: first.as_deref() })?;
        self.worker = Some(worker);
        if self.running.is_empty() {
            self.incomplete_since = Some(Instant::now());
        }
        let (versions, texts) = (self.documents.versions(), self.documents.texts());
        self.running.push_back(Running { root, first, versions, texts });
        Ok(())
    }

    /// Check the syntax of an open file right away. If this fails then the check of the mod will too,
    /// so there's no need to report it.
    fn check_syntax(&mut self, root: &Path, path: &Path) {
        let Some(version) = self.documents.version(path) else { return };
        let Some(contents) = self.documents.text(path) else { return };
        if self.syntax_worker.as_ref().is_none_or(|worker| worker.root != root) {
            self.workers_started += 1;
            self.syntax_running.clear();
            self.syntax_worker = Worker::start(
                self.workers_started,
                "--serve-syntax",
                &self.config.tiger,
                &self.config.tiger_args,
                root.to_path_buf(),
                self.events.clone(),
            )
            .ok();
        }
        if let Some(worker) = &mut self.syntax_worker
            && worker.request(&check::SyntaxRequest { path, contents }).is_ok()
        {
            let (root, path) = (root.to_path_buf(), path.to_path_buf());
            self.syntax_running.push_back(SyntaxCheck { root, path, version });
        }
    }

    fn handle_syntax_event(&mut self, event: EventKind) -> Result<()> {
        match event {
            EventKind::Log(_) => (),
            EventKind::Response(response) => {
                let Some(SyntaxCheck { root, path, version }) = self.syntax_running.pop_front()
                else {
                    return Ok(());
                };
                // Another response will follow if the file has changed
                if self.documents.version(&path) == Some(version)
                    && let Ok(reports) = serde_json::from_slice::<Vec<Report>>(&response)
                    && let Some(uri) = path_to_uri(&path)
                {
                    let mut files = from_reports(&reports, self.diagnostic_support);
                    let syntax = files.remove(&uri).unwrap_or_default();
                    if let Some(diagnostics) = self.documents.set_syntax(&path, syntax) {
                        self.mods.entry(root).or_default().published.insert(uri.clone());
                        let params = PublishDiagnosticsParams::new(uri, diagnostics, Some(version));
                        self.notify::<PublishDiagnostics>(params)?;
                    }
                }
            }
            EventKind::Exited(_) => {
                self.syntax_worker = None;
                self.syntax_running.clear();
            }
        }
        Ok(())
    }

    fn handle_event(&mut self, event: Event) -> Result<()> {
        if self.syntax_worker.as_ref().is_some_and(|worker| worker.id == event.worker) {
            return self.handle_syntax_event(event.kind);
        }
        let is_current = self.worker.as_ref().is_some_and(|worker| worker.id == event.worker);
        match event.kind {
            EventKind::Log(message) => {
                self.notify::<LogMessage>(LogMessageParams { typ: MessageType::LOG, message })?;
            }
            // Ignore what remains from processes that were replaced.
            _ if !is_current => (),
            EventKind::Response(response) => {
                let response = serde_json::from_slice::<Option<check::Response>>(&response);
                match response {
                    Ok(Some(check::Response::Preview { preview })) => {
                        return self.publish_preview(&preview);
                    }
                    Ok(Some(check::Response::Indexed { indexed })) => {
                        if indexed {
                            self.indexed = self.indexing.pop_front();
                            self.refresh_highlighting()?;
                        }
                        return Ok(());
                    }
                    Ok(Some(check::Response::Definitions { id, definitions })) => {
                        return self.answer_definition(id, &definitions);
                    }
                    Ok(Some(check::Response::Symbols { id, symbols })) => {
                        return self.answer_hover(id, symbols);
                    }
                    Ok(Some(check::Response::Completions { id, completions })) => {
                        return self.answer_completion(id, completions);
                    }
                    Ok(Some(check::Response::Highlights { id, highlights })) => {
                        return self.answer_highlight(id, &highlights);
                    }
                    _ => (),
                }
                if let Some(running) = self.running.pop_front() {
                    match response {
                        Ok(Some(check::Response::Complete { reports, scopes })) => {
                            self.incomplete_since = (!self.running.is_empty()).then(Instant::now);
                            let files = from_reports(&reports, self.diagnostic_support);
                            self.publish(&running, files)?;
                            self.update_scopes(&running.root, scopes)?;
                            self.indexing.push_back(running.texts);
                        }
                        // The check was canceled, or the response was handled above
                        Ok(_) => (),
                        Err(error) => {
                            let message =
                                format!("could not read the vic3-tiger response: {error}");
                            self.report_error(&running.root, message)?;
                        }
                    }
                }
            }
            EventKind::Exited(stderr) => {
                let worker = self.worker.take();
                self.incomplete_since = None;
                self.forget_index()?;
                if let Some(running) = std::mem::take(&mut self.running).pop_front()
                    && let Some(worker) = worker
                {
                    self.report_error(&running.root, worker.failure(&stderr))?;
                }
            }
        }
        Ok(())
    }

    /// Update the diagnostics for the first file of the oldest check.
    fn publish_preview(&mut self, reports: &[Report]) -> Result<()> {
        if let Some(Running { root, first: Some(path), texts, .. }) = self.running.front()
            && let Some(version) = self.documents.version(path)
            && let Some(checked) = texts.get(path)
            && let Some(uri) = path_to_uri(path)
        {
            let found =
                from_reports(reports, self.diagnostic_support).remove(&uri).unwrap_or_default();
            if let Some(diagnostics) = self.documents.add_preview(path, checked, found) {
                self.mods.entry(root.clone()).or_default().published.insert(uri.clone());
                let params = PublishDiagnosticsParams::new(uri, diagnostics, Some(version));
                self.notify::<PublishDiagnostics>(params)?;
            }
        }
        Ok(())
    }

    /// Replace the diagnostics of the mod, except in files that changed during the check. Those
    /// are checked again soon, and until then the old diagnostics are as good as the new ones.
    fn publish(
        &mut self,
        running: &Running,
        mut files: BTreeMap<Uri, Vec<Diagnostic>>,
    ) -> Result<()> {
        let state = self.mods.entry(running.root.clone()).or_default();
        state.error = None;
        let old = std::mem::take(&mut state.published);
        let mut published: BTreeSet<Uri> = files.keys().cloned().collect();
        for uri in &old {
            // An empty list removes the diagnostics
            files.entry(uri.clone()).or_default();
        }
        for (uri, diagnostics) in files {
            let path = uri_to_path(&uri);
            let version = path.as_ref().and_then(|path| self.documents.version(path));
            let checked = path.as_ref().and_then(|path| running.versions.get(path)).copied();
            if version.is_some() && checked.is_some() && version != checked {
                if old.contains(&uri) {
                    published.insert(uri);
                } else {
                    published.remove(&uri);
                }
                continue;
            }
            if let Some(path) = &path {
                self.documents.set_checked(path, &diagnostics);
            }
            self.notify::<PublishDiagnostics>(PublishDiagnosticsParams::new(
                uri,
                diagnostics,
                version,
            ))?;
        }
        self.mods.entry(running.root.clone()).or_default().published = published;
        Ok(())
    }

    fn update_scopes(
        &mut self,
        root: &Path,
        scopes: BTreeMap<PathBuf, Vec<ScopeHint>>,
    ) -> Result<()> {
        let state = self.mods.entry(root.to_path_buf()).or_default();
        state.scopes = scopes;
        // Do this even if they are the same, because editing the text can remove hints.
        if self.can_refresh_hints {
            self.refreshes += 1;
            let method = InlayHintRefreshRequest::METHOD.to_owned();
            let request = Request::new(self.refreshes.into(), method, ());
            self.connection.sender.send(request.into())?;
        }
        Ok(())
    }

    fn refresh_highlighting(&mut self) -> Result<()> {
        if self.can_refresh_highlighting {
            self.refreshes += 1;
            let method = SemanticTokensRefresh::METHOD.to_owned();
            let request = Request::new(self.refreshes.into(), method, ());
            self.connection.sender.send(request.into())?;
        }
        Ok(())
    }

    /// Tell the user why a check failed. The diagnostics of the previous check are kept.
    fn report_error(&mut self, root: &Path, message: String) -> Result<()> {
        let state = self.mods.entry(root.to_path_buf()).or_default();
        if state.error.as_ref() != Some(&message) {
            state.error = Some(message.clone());
            self.notify::<ShowMessage>(ShowMessageParams { typ: MessageType::ERROR, message })?;
        }
        Ok(())
    }

    fn notify<N: lsp_types::notification::Notification>(&self, params: N::Params) -> Result<()> {
        let notification = Notification::new(N::METHOD.to_owned(), params);
        self.connection.sender.send(notification.into())?;
        Ok(())
    }
}

/// Return the contents on disk, like an editor would show them.
fn read_saved(path: &Path) -> String {
    let text = fs::read_to_string(path).unwrap_or_default();
    text.trim_start_matches('\u{feff}').replace('\r', "")
}
