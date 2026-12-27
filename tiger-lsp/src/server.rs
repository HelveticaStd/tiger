//! The main loop of the language server.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Result;
use crossbeam_channel::{Receiver, Sender, at, never, select, unbounded};
use lsp_server::{Connection, ErrorCode, Message, Notification, Response};
use lsp_types::notification::{
    DidChangeTextDocument, DidCloseTextDocument, DidOpenTextDocument, DidSaveTextDocument,
    LogMessage, Notification as _, PublishDiagnostics, ShowMessage,
};
use lsp_types::{
    Diagnostic, DidChangeTextDocumentParams, DidCloseTextDocumentParams, DidOpenTextDocumentParams,
    DidSaveTextDocumentParams, InitializeParams, InitializeResult, LogMessageParams, MessageType,
    PublishDiagnosticsParams, ServerCapabilities, ServerInfo, ShowMessageParams,
    TextDocumentSyncKind, TextDocumentSyncOptions, TextDocumentSyncSaveOptions, Uri,
};

use crate::check::{Event, EventKind, Report, Request, Worker};
use crate::diagnostics::from_reports;
use crate::documents::Documents;
use crate::mods::{containing_mod, find_mods};
use crate::uri::uri_to_path;

/// How long to wait for more changes before starting a check.
const CHANGE_DELAY: Duration = Duration::from_millis(300);
/// Replace the tiger process after this many checks, because it never frees the files it loads.
/// Each check adds 100 to 250 MB, depending on how many languages are loaded.
const MAX_REQUESTS: usize = 4;

#[derive(Debug)]
pub struct Config {
    /// Path to the vic3-tiger executable.
    pub tiger: PathBuf,
    pub tiger_args: Vec<OsString>,
    /// Only check when a file is saved, and ignore unsaved changes.
    pub save_only: bool,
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
            ..ServerCapabilities::default()
        },
        server_info: Some(ServerInfo {
            name: env!("CARGO_PKG_NAME").to_owned(),
            version: Some(env!("CARGO_PKG_VERSION").to_owned()),
        }),
    };
    connection.initialize_finish(id, serde_json::to_value(result)?)?;

    let with_related = params
        .capabilities
        .text_document
        .as_ref()
        .and_then(|caps| caps.publish_diagnostics.as_ref())
        .and_then(|caps| caps.related_information)
        .unwrap_or(false);
    let (event_sender, event_receiver) = unbounded();
    let mut server = Server {
        connection,
        config,
        with_related,
        folders: workspace_folders(&params),
        documents: Documents::default(),
        mods: BTreeMap::new(),
        worker: None,
        workers_started: 0,
        running: None,
        events: event_sender,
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
    /// Use a new tiger process for the next check.
    fresh: bool,
    /// The files that the editor currently has diagnostics for.
    published: BTreeSet<Uri>,
    /// The error from the latest check, to avoid showing the same one after every change.
    error: Option<String>,
}

/// A check that is in progress.
#[derive(Debug)]
struct Running {
    root: PathBuf,
    /// The versions of the open files when the check started.
    versions: BTreeMap<PathBuf, i32>,
}

struct Server<'a> {
    connection: &'a Connection,
    config: Config,
    /// Whether the editor supports related locations in diagnostics.
    with_related: bool,
    folders: Vec<PathBuf>,
    /// This stays empty if unsaved changes are ignored.
    documents: Documents,
    mods: BTreeMap<PathBuf, ModState>,
    /// The process for the mod that was checked last. There is only one, since it uses a lot of
    /// memory, and all CPU cores during a check.
    worker: Option<Worker>,
    workers_started: u64,
    running: Option<Running>,
    events: Sender<Event>,
}

impl Server<'_> {
    fn main_loop(&mut self, events: &Receiver<Event>) -> Result<()> {
        loop {
            self.start_due_check()?;
            let next_due = self.mods.values().filter_map(|state| state.due).min();
            let timer = match next_due {
                Some(due) if self.running.is_none() => at(due),
                _ => never(),
            };
            select! {
                recv(self.connection.receiver) -> message => match message {
                    Ok(Message::Request(request)) => {
                        if self.connection.handle_shutdown(&request)? {
                            return Ok(());
                        }
                        let error = format!("unsupported request {}", request.method);
                        let code = ErrorCode::MethodNotFound as i32;
                        let response = Response::new_err(request.id, code, error);
                        self.connection.sender.send(response.into())?;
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

    fn handle(&mut self, notification: Notification) -> Result<()> {
        let params = notification.params;
        match notification.method.as_str() {
            DidOpenTextDocument::METHOD => {
                let document =
                    serde_json::from_value::<DidOpenTextDocumentParams>(params)?.text_document;
                let Some(path) = uri_to_path(&document.uri) else { return Ok(()) };
                self.set_document(&path, document.version, document.text);
                if let Some(root) = self.mod_of(&path) {
                    if !self.mods.contains_key(&root) {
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
                        self.schedule(root, CHANGE_DELAY);
                    }
                }
            }
            DidSaveTextDocument::METHOD => {
                let params: DidSaveTextDocumentParams = serde_json::from_value(params)?;
                if let Some(path) = uri_to_path(&params.text_document.uri)
                    && let Some(root) = self.mod_of(&path)
                {
                    self.schedule(root.clone(), Duration::ZERO);
                    self.mods.entry(root).or_default().fresh = true;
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
            _ => (),
        }
        Ok(())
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

    /// Start a check if one is due and there is none in progress.
    fn start_due_check(&mut self) -> Result<()> {
        while self.running.is_none() {
            let now = Instant::now();
            let is_due = |state: &ModState| state.due.is_some_and(|due| due <= now);
            let Some((root, state)) = self.mods.iter_mut().find(|(_, state)| is_due(state)) else {
                break;
            };
            state.due = None;
            let fresh = std::mem::take(&mut state.fresh);
            let root = root.clone();
            if let Err(error) = self.start_check(root.clone(), fresh) {
                self.report_error(&root, format!("{error:#}"))?;
            }
        }
        Ok(())
    }

    fn start_check(&mut self, root: PathBuf, fresh: bool) -> Result<()> {
        let reusable =
            |worker: &Worker| !fresh && worker.root == root && worker.requests < MAX_REQUESTS;
        let mut worker = match self.worker.take() {
            Some(worker) if reusable(&worker) => worker,
            old => {
                // Stop the old process first, to free its memory.
                drop(old);
                self.workers_started += 1;
                Worker::start(
                    self.workers_started,
                    &self.config.tiger,
                    &self.config.tiger_args,
                    root.clone(),
                    self.events.clone(),
                )?
            }
        };
        worker.request(&Request { unsaved: self.documents.unsaved() })?;
        self.worker = Some(worker);
        self.running = Some(Running { root, versions: self.documents.versions() });
        Ok(())
    }

    fn handle_event(&mut self, event: Event) -> Result<()> {
        let is_current = self.worker.as_ref().is_some_and(|worker| worker.id == event.worker);
        match event.kind {
            EventKind::Log(message) => {
                self.notify::<LogMessage>(LogMessageParams { typ: MessageType::LOG, message })?;
            }
            // Ignore what remains from processes that were replaced.
            _ if !is_current => (),
            EventKind::Response(response) => {
                if let Some(running) = self.running.take() {
                    match serde_json::from_slice::<Vec<Report>>(&response) {
                        Ok(reports) => {
                            let files = from_reports(&reports, self.with_related);
                            self.publish(&running, files)?;
                        }
                        Err(error) => {
                            let message = format!("could not read the vic3-tiger reports: {error}");
                            self.report_error(&running.root, message)?;
                        }
                    }
                }
            }
            EventKind::Exited(stderr) => {
                let worker = self.worker.take();
                if let Some(running) = self.running.take()
                    && let Some(worker) = worker
                {
                    self.report_error(&running.root, worker.failure(&stderr))?;
                }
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
            self.notify::<PublishDiagnostics>(PublishDiagnosticsParams::new(
                uri,
                diagnostics,
                version,
            ))?;
        }
        self.mods.entry(running.root.clone()).or_default().published = published;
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
