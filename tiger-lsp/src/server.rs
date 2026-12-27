//! The main loop of the language server.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use anyhow::{Error, Result};
use crossbeam_channel::{Receiver, Sender, select, unbounded};
use lsp_server::{Connection, ErrorCode, Message, Notification, Response};
use lsp_types::notification::{
    DidOpenTextDocument, DidSaveTextDocument, LogMessage, Notification as _, PublishDiagnostics,
    ShowMessage,
};
use lsp_types::{
    Diagnostic, DidOpenTextDocumentParams, DidSaveTextDocumentParams, InitializeParams,
    InitializeResult, LogMessageParams, MessageType, PublishDiagnosticsParams, ServerCapabilities,
    ServerInfo, ShowMessageParams, TextDocumentSyncKind, TextDocumentSyncOptions,
    TextDocumentSyncSaveOptions, Uri,
};

use crate::check::{Check, Output};
use crate::diagnostics::from_reports;
use crate::mods::{containing_mod, find_mods};
use crate::uri::uri_to_path;

/// Serve one editor until it disconnects or asks to shut down.
pub fn run(connection: &Connection, tiger: PathBuf, tiger_args: Vec<OsString>) -> Result<()> {
    let (id, params) = connection.initialize_start()?;
    let params: InitializeParams = serde_json::from_value(params)?;
    let result = InitializeResult {
        capabilities: ServerCapabilities {
            text_document_sync: Some(
                TextDocumentSyncOptions {
                    open_close: Some(true),
                    // Tiger reads the files from disk, so unsaved changes are not needed.
                    change: Some(TextDocumentSyncKind::NONE),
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
    let (done_sender, done_receiver) = unbounded();
    let mut server = Server {
        connection,
        tiger,
        tiger_args,
        with_related,
        folders: workspace_folders(&params),
        mods: BTreeMap::new(),
        running: None,
        done: done_sender,
    };
    server.check_only_mod()?;
    server.main_loop(&done_receiver)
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
    /// Files have changed since the start of the latest check.
    needs_check: bool,
    /// The files that the editor currently has diagnostics for.
    published: BTreeSet<Uri>,
    /// The error from the latest check, to avoid showing the same one after every save.
    error: Option<String>,
}

struct Server<'a> {
    connection: &'a Connection,
    tiger: PathBuf,
    tiger_args: Vec<OsString>,
    /// Whether the editor supports related locations in diagnostics.
    with_related: bool,
    folders: Vec<PathBuf>,
    mods: BTreeMap<PathBuf, ModState>,
    /// Only one check runs at a time, since each one uses all CPU cores and a lot of memory.
    running: Option<Check>,
    done: Sender<Output>,
}

impl Server<'_> {
    fn main_loop(&mut self, done: &Receiver<Output>) -> Result<()> {
        loop {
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
                recv(done) -> output => self.finish_check(&output?)?,
            }
        }
    }

    fn handle(&mut self, notification: Notification) -> Result<()> {
        match notification.method.as_str() {
            DidOpenTextDocument::METHOD => {
                let params: DidOpenTextDocumentParams =
                    serde_json::from_value(notification.params)?;
                if let Some(root) = self.mod_of(&params.text_document.uri)
                    && !self.mods.contains_key(&root)
                {
                    self.request_check(root)?;
                }
            }
            DidSaveTextDocument::METHOD => {
                let params: DidSaveTextDocumentParams =
                    serde_json::from_value(notification.params)?;
                if let Some(root) = self.mod_of(&params.text_document.uri) {
                    self.request_check(root)?;
                }
            }
            _ => (),
        }
        Ok(())
    }

    /// Find the mod that a document is part of. Mods outside the workspace are left out, because
    /// those are usually only opened to look something up.
    fn mod_of(&self, uri: &Uri) -> Option<PathBuf> {
        let root = containing_mod(&uri_to_path(uri)?)?;
        let in_workspace = |folder: &PathBuf| root.starts_with(folder) || folder.starts_with(&root);
        (self.folders.is_empty() || self.folders.iter().any(in_workspace)).then_some(root)
    }

    /// Check the mod in the workspace right away if there is only one. If there are more, each one
    /// is checked when one of its files is opened.
    fn check_only_mod(&mut self) -> Result<()> {
        let found: BTreeSet<_> = self.folders.iter().flat_map(|folder| find_mods(folder)).collect();
        if found.len() == 1 {
            for root in found {
                self.request_check(root)?;
            }
        }
        Ok(())
    }

    fn request_check(&mut self, root: PathBuf) -> Result<()> {
        self.mods.entry(root).or_default().needs_check = true;
        self.start_next_check()
    }

    fn start_next_check(&mut self) -> Result<()> {
        while self.running.is_none() {
            let Some((root, state)) = self.mods.iter_mut().find(|(_, state)| state.needs_check)
            else {
                break;
            };
            state.needs_check = false;
            let root = root.clone();
            match Check::start(&self.tiger, &self.tiger_args, root.clone(), self.done.clone()) {
                Ok(check) => self.running = Some(check),
                Err(error) => self.report_error(&root, &error)?,
            }
        }
        Ok(())
    }

    fn finish_check(&mut self, output: &Output) -> Result<()> {
        if let Some(check) = self.running.take() {
            self.notify::<LogMessage>(LogMessageParams {
                typ: MessageType::LOG,
                message: output.stderr.trim().to_owned(),
            })?;
            let root = check.root.clone();
            match check.finish(output) {
                Ok(reports) => self.publish(&root, from_reports(&reports, self.with_related))?,
                Err(error) => self.report_error(&root, &error)?,
            }
        }
        self.start_next_check()
    }

    /// Replace all the diagnostics of the mod.
    fn publish(&mut self, root: &Path, files: BTreeMap<Uri, Vec<Diagnostic>>) -> Result<()> {
        let state = self.mods.entry(root.to_path_buf()).or_default();
        state.error = None;
        let old = std::mem::replace(&mut state.published, files.keys().cloned().collect());
        for uri in old {
            if !files.contains_key(&uri) {
                self.notify::<PublishDiagnostics>(PublishDiagnosticsParams::new(
                    uri,
                    Vec::new(),
                    None,
                ))?;
            }
        }
        for (uri, diagnostics) in files {
            self.notify::<PublishDiagnostics>(PublishDiagnosticsParams::new(
                uri,
                diagnostics,
                None,
            ))?;
        }
        Ok(())
    }

    /// Tell the user why a check failed. The diagnostics of the previous check are kept.
    fn report_error(&mut self, root: &Path, error: &Error) -> Result<()> {
        let message = format!("{error:#}");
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
