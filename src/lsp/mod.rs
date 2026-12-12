//! Language tooling. Protocol and subprocess work stay outside workspace semantics.
mod call;
mod completion;
mod diagnostics;
mod hover;
pub(crate) mod occurrences;
mod progress;
mod refactor;
mod semantic;
mod symbols;
#[cfg(test)]
mod tests;
mod transport;
pub use completion::{CompletionRequest, CompletionResponse, StartupRetry};
pub use diagnostics::{Diagnostics, Events};
pub use progress::Progress;
pub(crate) use refactor::{
    RefactorBase, RefactorFile, RefactorKind, RefactorPlan, RefactorResult, RefactorSource,
    read_refactor_disk,
};
pub use refactor::{RefactorRequest, RefactorResponse};
pub use semantic::{SemanticRequest, SemanticResponse};
pub use symbols::{SymbolOutline, SymbolScope};

use crate::{angular, document::Document, editing::LookupKind};
use crop::{Rope, RopeSlice};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Read},
    ops::Range,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};
use tokio::{
    process::Command,
    sync::{oneshot, watch},
    time::timeout,
};
use transport::Connection;

pub(crate) const MAX_SOURCE: usize = 8 * 1024 * 1024;
const MAX_TARGETS: usize = 256;
const MAX_SYNC_BYTES: usize = 32 * 1024 * 1024;
const MAX_SYNC_DOCUMENTS: usize = 128;
const PREVIEW_CONTEXT: usize = 6;
const PREVIEW_BYTES: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    Rust,
    Python,
    JsTs,
    Angular,
}

impl Language {
    pub fn for_path(path: &Path) -> Option<Self> {
        match path.extension()?.to_str()? {
            "rs" => Some(Self::Rust),
            "py" | "pyi" => Some(Self::Python),
            "js" | "jsx" | "ts" | "tsx" => Some(Self::JsTs),
            "html" => Some(Self::Angular),
            _ => None,
        }
    }

    fn id(self, path: &Path) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Python => "python",
            Self::Angular if Self::for_path(path) == Some(Self::Angular) => "html",
            Self::Angular => "typescript",
            Self::JsTs => match path.extension().and_then(|ext| ext.to_str()) {
                Some("jsx") => "javascriptreact",
                Some("ts") => "typescript",
                Some("tsx") => "typescriptreact",
                _ => "javascript",
            },
        }
    }

    fn command(self) -> (&'static str, &'static [&'static str]) {
        match self {
            Self::Rust => ("rust-analyzer", &[]),
            Self::Python => ("ty", &["server"]),
            Self::JsTs => ("typescript-language-server", &["--stdio"]),
            Self::Angular => ("ngserver", &["--stdio"]),
        }
    }

    async fn root(self, path: &Path) -> io::Result<PathBuf> {
        match self {
            Self::Rust => cargo_root(path).await,
            Self::Python => blocking_root(path, |directory| Ok(python_root(directory))).await,
            Self::Angular => {
                blocking_root(path, |directory| {
                    angular::workspace_root(directory)
                        .map(Path::to_owned)
                        .ok_or_else(|| {
                            io::Error::new(
                                io::ErrorKind::Unsupported,
                                "HTML file is not in an Angular workspace (angular.json)",
                            )
                        })
                })
                .await
            }
            Self::JsTs => {
                blocking_root(path, |directory| {
                    js_ts_root(directory).ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "TypeScript server is disabled in Deno projects",
                        )
                    })
                })
                .await
            }
        }
    }
}

async fn blocking_root(
    path: &Path,
    resolve: fn(&Path) -> io::Result<PathBuf>,
) -> io::Result<PathBuf> {
    let directory = path
        .parent()
        .ok_or_else(|| io::Error::other("no source directory"))?
        .to_owned();
    tokio::task::spawn_blocking(move || resolve(&directory))
        .await
        .map_err(io::Error::other)?
}

fn python_root(directory: &Path) -> PathBuf {
    const MARKERS: &[&str] = &[
        "ty.toml",
        "pyproject.toml",
        "setup.py",
        "setup.cfg",
        "requirements.txt",
        "Pipfile",
        ".git",
    ];
    directory
        .ancestors()
        .find(|dir| MARKERS.iter().any(|marker| dir.join(marker).exists()))
        .unwrap_or(directory)
        .to_owned()
}

fn js_ts_root(directory: &Path) -> Option<PathBuf> {
    let nearest = |markers: &[&str]| {
        directory
            .ancestors()
            .find(|dir| markers.iter().any(|marker| dir.join(marker).exists()))
    };
    let project = nearest(&[
        "package-lock.json",
        "yarn.lock",
        "pnpm-lock.yaml",
        "bun.lockb",
        "bun.lock",
        ".git",
    ])
    .or_else(|| nearest(&["tsconfig.json", "jsconfig.json", "package.json"]));
    let deno = nearest(&["deno.json", "deno.jsonc"]);
    let deno_lock = nearest(&["deno.lock"]);
    if deno.is_some_and(|deno| project.is_none_or(|project| deno.starts_with(project)))
        || deno_lock.is_some_and(|lock| {
            project.is_none_or(|project| lock != project && lock.starts_with(project))
        })
    {
        return None;
    }
    Some(project.unwrap_or(directory).to_owned())
}

#[derive(Clone)]
pub struct Source {
    pub(crate) path: PathBuf,
    pub(crate) text: Rope,
    pub(crate) revision: u64,
    pub(crate) dirty: bool,
}

impl Source {
    pub(crate) fn from_document(document: &Document) -> Option<Self> {
        let path = document.path()?;
        Language::for_path(path)?;
        Some(Self {
            path: path.to_owned(),
            text: document.snapshot(),
            revision: document.revision(),
            dirty: document.is_dirty(),
        })
    }
}

pub struct LookupRequest {
    pub(crate) id: u64,
    pub(crate) kind: LookupKind,
    pub(crate) source: Source,
    pub(crate) other_sources: Vec<Source>,
    pub(crate) cursor: usize,
}

impl LookupRequest {
    pub fn occurrence_id(&self) -> Option<u64> {
        self.kind.is_occurrence().then_some(self.id)
    }

    pub fn is_occurrence_preview(&self) -> bool {
        self.kind == LookupKind::OccurrencePreview
    }
}

pub struct LookupResponse {
    pub(crate) id: u64,
    pub(crate) result: Result<LookupResult, String>,
}

pub(crate) enum LookupResult {
    OccurrenceRing(Vec<Range<usize>>),
    Targets(Vec<LookupTarget>),
    Hover(String),
}

pub(crate) struct LookupTarget {
    pub path: PathBuf,
    pub label: String,
    pub line: usize,
    pub column: usize,
    pub revision: Option<u64>,
    pub symbol: Option<(u8, usize)>,
    first_line: usize,
    complete_line: bool,
    context: Vec<String>,
}

impl LookupTarget {
    fn new(
        path: PathBuf,
        label: String,
        text: &Rope,
        revision: Option<u64>,
        line: usize,
        column: usize,
    ) -> Self {
        let first_line = line.saturating_sub(PREVIEW_CONTEXT);
        let context = (first_line..=line + PREVIEW_CONTEXT)
            .map_while(|line| line_text(text, line))
            .map(|line| {
                let mut end = PREVIEW_BYTES.min(line.byte_len());
                while !line.is_char_boundary(end) {
                    end -= 1;
                }
                line.byte_slice(..end).to_string()
            })
            .collect();
        Self {
            path,
            label,
            line,
            column,
            revision,
            symbol: None,
            first_line,
            complete_line: line_text(text, line).is_some_and(|row| row.byte_len() <= PREVIEW_BYTES),
            context,
        }
    }

    pub(crate) fn complete_line(&self) -> Option<&str> {
        self.complete_line.then(|| self.text())
    }

    pub(crate) fn text(&self) -> &str {
        &self.context[self.line - self.first_line]
    }

    pub(crate) fn preview(&self, rows: usize) -> impl Iterator<Item = (usize, &str, bool)> {
        let first = self.line.saturating_sub(rows / 2).max(self.first_line);
        self.context
            .iter()
            .enumerate()
            .skip(first - self.first_line)
            .take(rows)
            .map(|(i, text)| {
                (
                    self.first_line + i + 1,
                    text.as_str(),
                    self.first_line + i == self.line,
                )
            })
    }
}

type EventStreams = watch::Sender<Option<watch::Receiver<Events>>>;
// Each server can index an entire project. Bound retained processes independently
// of the number of open buffers; evict the least recently used one first.
const MAX_SERVERS: usize = 4;

#[derive(Default)]
pub struct Client {
    server: Option<Server>,
    parked: Vec<Server>,
    events: EventStreams,
}

impl Client {
    /// Subscribe independently of the client, even while it is busy starting or requesting work.
    pub fn event_streams(&self) -> watch::Receiver<Option<watch::Receiver<Events>>> {
        self.events.subscribe()
    }

    pub fn needs_diagnostic_sync(&self, sources: &[Source]) -> bool {
        self.server
            .as_ref()
            .filter(|server| !server.connection.closed())
            .is_some_and(|server| {
                let wanted = bounded_sources(server, sources);
                wanted.len() != server.synced.len()
                    || wanted.iter().any(|source| {
                        server
                            .synced
                            .get(&source.path)
                            .is_none_or(|state| state.revision != source.revision)
                    })
            })
    }

    pub async fn sync_diagnostics(&mut self, sources: Vec<Source>) {
        if let Some(server) = &mut self.server {
            let wanted = server.bounded_sources(&sources).await;
            if !matches!(
                timeout(Duration::from_secs(2), server.sync(wanted.into_iter())).await,
                Ok(Ok(()))
            ) {
                self.discard_server();
            }
        }
    }

    fn discard_server(&mut self) {
        self.server = None;
        self.events.send_replace(None);
    }

    pub fn needs_warmup(&self, path: &Path) -> bool {
        Language::for_path(path).is_some_and(|language| {
            self.server
                .as_ref()
                .is_none_or(|server| !server.matches_directory(language, path.parent()))
        })
    }

    /// Route the focused buffer to a server in the background, reusing a warm one when possible.
    pub async fn warm(&mut self, path: &Path) -> Result<(), String> {
        match timeout(Duration::from_secs(8), self.server_for(path)).await {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(error)) if error.kind() == io::ErrorKind::Unsupported => Ok(()),
            Ok(Err(error)) => Err(error.to_string()),
            Err(_) => Err("language server startup timed out".into()),
        }
    }

    pub async fn lookup(
        &mut self,
        request: LookupRequest,
        cancel: Option<oneshot::Receiver<()>>,
    ) -> LookupResponse {
        let id = request.id;
        let (_, _, binding) = lookup_protocol(request.kind);
        let result =
            match timeout(Duration::from_secs(30), self.lookup_inner(request, cancel)).await {
                Ok(Ok(results)) => Ok(results),
                Ok(Err(error)) => {
                    // A protocol/I/O error may leave an incomplete frame or invalid sync state.
                    if !matches!(
                        error.kind(),
                        io::ErrorKind::Interrupted
                            | io::ErrorKind::InvalidInput
                            | io::ErrorKind::Unsupported
                    ) {
                        self.discard_server();
                    }
                    Err(error.to_string())
                }
                Err(_) => {
                    self.discard_server();
                    Err(format!("language server timed out; try {binding} again"))
                }
            };
        LookupResponse { id, result }
    }

    async fn server_for(&mut self, path: &Path) -> io::Result<&mut Server> {
        let language = Language::for_path(path).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "no language server for this file",
            )
        })?;
        let directory = path
            .parent()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no source directory"))?;
        if !self
            .server
            .as_ref()
            .is_some_and(|server| server.matches_directory(language, Some(directory)))
        {
            self.parked.retain(|server| !server.connection.closed());
            // Cache only each server's last source directory. New directories
            // still resolve their exact root (a nested project may differ).
            let root = match self
                .parked
                .iter()
                .find(|server| server.matches_directory(language, Some(directory)))
            {
                Some(server) => server.root.clone(),
                None => language.root(path).await.map_err(|error| {
                    if error.kind() == io::ErrorKind::Unsupported {
                        error
                    } else {
                        io::Error::new(io::ErrorKind::InvalidInput, error)
                    }
                })?,
            };
            let matches = |server: &Server| {
                server.language == language && server.root == root && !server.connection.closed()
            };
            if !self.server.as_ref().is_some_and(matches) {
                let warm = self
                    .parked
                    .iter()
                    .position(matches)
                    .map(|index| self.parked.remove(index));
                if let Some(previous) = self
                    .server
                    .take()
                    .filter(|server| !server.connection.closed())
                {
                    self.parked.push(previous);
                }
                self.server = Some(if let Some(server) = warm {
                    self.events
                        .send_replace(Some(server.connection.events.subscribe()));
                    server
                } else {
                    self.events.send_replace(None);
                    if self.parked.len() == MAX_SERVERS {
                        self.parked.remove(0).shutdown().await;
                    }
                    Server::start(language, root, &self.events).await?
                });
            }
            self.server.as_mut().unwrap().directory = directory.to_owned();
        }
        Ok(self.server.as_mut().unwrap())
    }

    pub fn can_preview_occurrences(&self, path: &Path, revision: u64) -> bool {
        self.server.as_ref().is_some_and(|server| {
            !server.connection.closed()
                && server.owns(path)
                && server.lookups.contains(&LookupKind::References)
                && server
                    .synced
                    .get(path)
                    .is_some_and(|doc| doc.revision == revision)
        })
    }

    async fn lookup_inner(
        &mut self,
        request: LookupRequest,
        mut cancel: Option<oneshot::Receiver<()>>,
    ) -> io::Result<LookupResult> {
        let occurrence = request.kind.is_occurrence();
        let preview = request.is_occurrence_preview();
        let source = request.source;
        if occurrence && (cancel.is_none() || source.text.byte_len() > occurrences::MAX_BYTES) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid occurrence request",
            ));
        }
        let server = self.server_for(&source.path).await?;
        let (method, _, binding) = lookup_protocol(request.kind);
        let capability = if occurrence {
            LookupKind::References
        } else {
            request.kind
        };
        if !server.lookups.contains(&capability) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("language server does not support {binding}"),
            ));
        }
        if server.indexing && !preview {
            if let Some(cancel) = &mut cancel {
                tokio::select! {
                    biased;
                    _ = cancel => return Err(occurrences::canceled()),
                    result = server.connection.ready() => result?,
                }
            } else {
                server.connection.ready().await?;
            }
            server.indexing = false;
        }
        if !server.serves(&source.path) {
            return Err(io::Error::other(
                "source is outside the language server workspace",
            ));
        }
        let uri = file_uri(&source.path);
        let sources: Vec<_> = std::iter::once(source)
            .chain(request.other_sources)
            .filter(|source| server.serves(&source.path))
            .collect();
        if sources[0].text.byte_len() > MAX_SOURCE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "source is too large to sync",
            ));
        }
        if !preview {
            let wanted = server.bounded_sources(&sources).await;
            if let Some(cancel) = &mut cancel {
                if cancel.try_recv().is_ok() {
                    return Err(occurrences::canceled());
                }
                // Do not cancel a partially written sync frame on input.
                timeout(Duration::from_secs(2), server.sync(wanted.into_iter())).await??;
            } else {
                server.sync(wanted.into_iter()).await?;
            }
        }
        let encoding = server.encoding;
        let mut params = json!({"textDocument": {"uri": uri}});
        if request.kind != LookupKind::Symbols {
            params["position"] = encoding.position(&sources[0].text, request.cursor);
        }
        if occurrence {
            params["context"] = json!({"includeDeclaration": true});
            let mut cancel = cancel.expect("occurrence lookups have a cancellation receiver");
            let wait = if preview {
                Duration::from_millis(500)
            } else {
                Duration::from_secs(2)
            };
            let reply =
                occurrences::request(&mut server.connection, method, params, &mut cancel, wait)
                    .await?;
            return tokio::task::spawn_blocking(move || {
                occurrences::ring(&sources[0], &uri, encoding, request.cursor, reply)
                    .map(LookupResult::OccurrenceRing)
            })
            .await
            .map_err(io::Error::other)?;
        }
        if request.kind == LookupKind::References {
            params["context"] = json!({"includeDeclaration": false});
        }
        let mut retries = 2;
        let reply = loop {
            match server.connection.request(method, params.clone()).await {
                Err(error) if error.kind() == io::ErrorKind::Interrupted && retries > 0 => {
                    retries -= 1;
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                result => break result?,
            }
        };
        if request.kind == LookupKind::Hover {
            return Ok(LookupResult::Hover(hover::text(&reply)));
        }
        let root = server.root.clone();
        tokio::task::spawn_blocking(move || {
            let targets = if request.kind == LookupKind::Symbols {
                symbols::resolve(&sources[0], encoding, reply)
            } else {
                resolve(root, encoding, &sources, reply)
            }?;
            Ok(LookupResult::Targets(targets))
        })
        .await
        .map_err(io::Error::other)?
    }

    pub async fn shutdown(&mut self) {
        self.events.send_replace(None);
        let mut tasks = tokio::task::JoinSet::new();
        for server in self.server.take().into_iter().chain(self.parked.drain(..)) {
            tasks.spawn(server.shutdown());
        }
        while tasks.join_next().await.is_some() {}
    }
}

async fn cargo_root(path: &Path) -> io::Result<PathBuf> {
    let directory = path
        .parent()
        .ok_or_else(|| io::Error::other("no Rust source directory"))?;
    let output = timeout(
        Duration::from_secs(3),
        Command::new("cargo")
            .args(["locate-project", "--workspace", "--message-format", "plain"])
            .current_dir(directory)
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| io::Error::other("Cargo workspace lookup timed out"))?
    .map_err(|error| crate::workspace::tool_start_error("cargo", Some(directory), error))?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr);
        return Err(io::Error::other(format!(
            "cannot find Cargo workspace: {}",
            message
                .lines()
                .next()
                .unwrap_or("cargo locate-project failed")
        )));
    }
    let manifest = output.stdout.strip_suffix(b"\n").unwrap_or(&output.stdout);
    let manifest = PathBuf::from(OsStr::from_bytes(manifest));
    manifest
        .parent()
        .filter(|_| manifest.is_absolute())
        .map(Path::to_owned)
        .ok_or_else(|| io::Error::other("Cargo did not return a workspace manifest path"))
}

fn bounded_sources<'a>(server: &Server, sources: &'a [Source]) -> Vec<&'a Source> {
    let mut bytes = 0;
    sources
        .iter()
        .filter(|source| {
            let size = source.text.byte_len();
            if !server.serves(&source.path) || size > MAX_SOURCE || bytes + size > MAX_SYNC_BYTES {
                return false;
            }
            bytes += size;
            true
        })
        .take(MAX_SYNC_DOCUMENTS)
        .collect()
}

struct Synced {
    revision: u64,
    end: Value,
}

fn lookup_protocol(kind: LookupKind) -> (&'static str, &'static str, &'static str) {
    match kind {
        LookupKind::Hover => ("textDocument/hover", "hoverProvider", "K"),
        LookupKind::Definition => ("textDocument/definition", "definitionProvider", "gd"),
        LookupKind::References => ("textDocument/references", "referencesProvider", "grr"),
        LookupKind::OccurrencePreview | LookupKind::Occurrences { .. } => (
            "textDocument/references",
            "referencesProvider",
            "Ctrl-n/Ctrl-p",
        ),
        LookupKind::Implementations => (
            "textDocument/implementation",
            "implementationProvider",
            "gri",
        ),
        LookupKind::Symbols => (
            "textDocument/documentSymbol",
            "documentSymbolProvider",
            "grs",
        ),
    }
}

struct Server {
    language: Language,
    root: PathBuf,
    directory: PathBuf,
    lookups: Vec<LookupKind>,
    connection: Connection,
    encoding: Encoding,
    incremental: bool,
    indexing: bool,
    semantic: Option<Arc<semantic::Legend>>,
    completion: Option<completion::Provider>,
    rename: bool,
    quick_fixes: bool,
    synced: HashMap<PathBuf, Synced>,
    excluded_directories: HashSet<PathBuf>,
}

fn supports_provider(value: &Value) -> bool {
    matches!(value, Value::Bool(true) | Value::Object(_))
}

impl Server {
    fn matches_directory(&self, language: Language, directory: Option<&Path>) -> bool {
        self.language == language
            && directory == Some(self.directory.as_path())
            && !self.connection.closed()
    }

    async fn shutdown(mut self) {
        let _ = timeout(Duration::from_millis(400), async {
            self.connection.request("shutdown", Value::Null).await?;
            self.connection.notify("exit", Value::Null).await?;
            self.connection.wait().await
        })
        .await;
    }

    fn owns(&self, path: &Path) -> bool {
        Language::for_path(path) == Some(self.language) && self.serves(path)
    }

    fn serves(&self, path: &Path) -> bool {
        let language_matches = Language::for_path(path) == Some(self.language)
            || self.language == Language::Angular
                && path.extension().is_some_and(|ext| ext == "ts");
        language_matches
            && path.starts_with(&self.root)
            && path
                .parent()
                .is_none_or(|dir| dir == self.directory || !self.excluded_directories.contains(dir))
    }

    async fn bounded_sources<'a>(&mut self, sources: &'a [Source]) -> Vec<&'a Source> {
        let mut wanted = bounded_sources(self, sources);
        let resolve = match self.language {
            Language::JsTs => js_ts_root,
            Language::Angular => |dir: &Path| angular::workspace_root(dir).map(Path::to_owned),
            _ => return wanted,
        };
        // A nested workspace can share our path prefix but not our server.
        let directories: HashSet<PathBuf> = wanted
            .iter()
            .filter_map(|source| source.path.parent())
            .filter(|dir| *dir != self.directory)
            .map(Path::to_owned)
            .collect();
        if directories.is_empty() {
            return wanted;
        }
        let root = self.root.clone();
        let excluded = tokio::task::spawn_blocking(move || {
            directories
                .into_iter()
                .filter(|dir| resolve(dir).as_ref() != Some(&root))
                .collect::<Vec<_>>()
        })
        .await;
        let Ok(excluded) = excluded else {
            wanted.retain(|source| source.path.parent() == Some(&self.directory));
            return wanted;
        };
        // Keep the sync scheduler from repeatedly trying excluded open buffers.
        // Only retain exclusions for directories still present in this snapshot.
        self.excluded_directories.retain(|dir| {
            sources
                .iter()
                .any(|source| source.path.parent() == Some(dir))
        });
        self.excluded_directories.extend(excluded);
        wanted.retain(|source| self.serves(&source.path));
        wanted
    }

    async fn start(language: Language, root: PathBuf, events: &EventStreams) -> io::Result<Self> {
        let mut connection = Connection::spawn(language, &root, events)?;
        let options = match language {
            Language::Rust => json!({"checkOnSave": false}),
            Language::Python | Language::Angular => json!({}),
            Language::JsTs => json!({"hostInfo": "den"}),
        };
        let uri = file_uri(&root);
        let name = root
            .file_name()
            .unwrap_or(root.as_os_str())
            .to_string_lossy();
        let response = connection
            .request(
                "initialize",
                json!({
                    "processId": std::process::id(), "rootUri": uri,
                    "workspaceFolders": [{"uri": uri, "name": name}],
                    "clientInfo": {"name": "den"},
                    "initializationOptions": options,
                    "capabilities": {
                        "general": {"positionEncodings": ["utf-16", "utf-8", "utf-32"]},
                        "experimental": {"serverStatusNotification": true},
                        "window": {"workDoneProgress": true},
                        "textDocument": {
                            "definition": {"linkSupport": true},
                            "hover": {"contentFormat": ["markdown", "plaintext"]},
                            "implementation": {"linkSupport": true},
                            "documentSymbol": {"hierarchicalDocumentSymbolSupport": true},
                            "completion": {"contextSupport": true, "completionItem": {
                                // rust-analyzer gates resolveProvider on a recognized lazy field,
                                // independently of its additionalTextEdits auto-import switch.
                                // Tags don't affect Den's completion display or acceptance.
                                "resolveSupport": {"properties": ["additionalTextEdits", "tags"]},
                                "snippetSupport": true, "insertReplaceSupport": true, "labelDetailsSupport": true,
                                "documentationFormat": ["plaintext", "markdown"]
                            }},
                            "publishDiagnostics": {"versionSupport": true},
                            "rename": {"dynamicRegistration": false},
                            "codeAction": {"codeActionLiteralSupport": {"codeActionKind": {"valueSet": ["quickfix"]}}},
                            "semanticTokens": semantic::capability(),
                        },
                        "workspace": {
                            "workspaceFolders": true, "configuration": true,
                            "workspaceEdit": {"documentChanges": true, "resourceOperations": [], "failureHandling": "transactional"},
                            "semanticTokens": {"refreshSupport": true},
                        },
                    }
                }),
            )
            .await
            .map_err(|error| {
                if language == Language::Angular {
                    io::Error::new(error.kind(), format!("ngserver: {error}. Check TypeScript and @angular/language-service in this project's node_modules"))
                } else {
                    error
                }
            })?;
        let capabilities = &response["capabilities"];
        let encoding = match capabilities["positionEncoding"].as_str() {
            None | Some("utf-16") => Encoding::Utf16,
            Some("utf-8") => Encoding::Utf8,
            Some("utf-32") => Encoding::Utf32,
            _ => {
                return Err(io::Error::other(
                    "unsupported language server position encoding",
                ));
            }
        };
        let lookups: Vec<_> = [
            LookupKind::Definition,
            LookupKind::References,
            LookupKind::Implementations,
            LookupKind::Symbols,
            LookupKind::Hover,
        ]
        .into_iter()
        .filter(|&kind| {
            matches!(
                capabilities[lookup_protocol(kind).1],
                Value::Bool(true) | Value::Object(_)
            )
        })
        .collect();
        if !lookups.contains(&LookupKind::Definition) {
            return Err(io::Error::other(
                "language server does not provide definitions",
            ));
        }
        let sync = &capabilities["textDocumentSync"];
        let incremental = match sync.as_u64().or_else(|| sync["change"].as_u64()) {
            Some(1) => false,
            Some(2) => true,
            _ => {
                return Err(io::Error::other(
                    "language server does not support document synchronization",
                ));
            }
        };
        let semantic = semantic::Legend::parse(&capabilities["semanticTokensProvider"], language)
            .map(Arc::new);
        let completion = completion::Provider::parse(&capabilities["completionProvider"]);
        connection.notify("initialized", json!({})).await?;
        Ok(Self {
            language,
            directory: root.clone(),
            root,
            lookups,
            connection,
            encoding,
            incremental,
            indexing: language == Language::Rust,
            semantic,
            completion,
            rename: supports_provider(&capabilities["renameProvider"]),
            quick_fixes: supports_provider(&capabilities["codeActionProvider"]),
            synced: HashMap::new(),
            excluded_directories: HashSet::new(),
        })
    }

    async fn sync(&mut self, sources: impl Iterator<Item = &Source>) -> io::Result<()> {
        let mut bytes = 0;
        let mut wanted = HashMap::new();
        for source in sources {
            let size = source.text.byte_len();
            if size > MAX_SOURCE
                || bytes + size > MAX_SYNC_BYTES
                || wanted.len() == MAX_SYNC_DOCUMENTS
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "too much unsaved source to sync",
                ));
            }
            bytes += size;
            wanted.insert(source.path.as_path(), source);
        }
        let closing: Vec<_> = self
            .synced
            .keys()
            .filter(|path| !wanted.contains_key(path.as_path()))
            .cloned()
            .collect();
        for path in closing {
            self.connection
                .events
                .send_if_modified(|events| events.diagnostics.close(&path));
            self.connection
                .notify(
                    "textDocument/didClose",
                    json!({"textDocument":{"uri":file_uri(&path)}}),
                )
                .await?;
            self.synced.remove(&path);
        }
        for source in wanted.into_values() {
            // Monotonic on a path, even if this revision was not sent while it was hidden.
            let version = source.revision + 1;
            if let Some(state) = self.synced.get_mut(&source.path) {
                if state.revision == source.revision {
                    continue;
                }
                let mut change = json!({"text": source.text.to_string()});
                if self.incremental {
                    change["range"] =
                        json!({"start": {"line": 0, "character": 0}, "end": state.end});
                }
                self.connection.events.send_if_modified(|events| {
                    events.diagnostics.track(source, version, self.encoding);
                    false // A sync is not a diagnostic publication.
                });
                self.connection
                    .notify(
                        "textDocument/didChange",
                        json!({
                            "textDocument": {"uri": file_uri(&source.path), "version": version},
                            "contentChanges": [change],
                        }),
                    )
                    .await?;
                state.revision = source.revision;
                state.end = self.encoding.position(&source.text, source.text.byte_len());
            } else {
                self.connection.events.send_if_modified(|events| {
                    events.diagnostics.track(source, version, self.encoding);
                    false
                });
                self.connection
                    .notify(
                        "textDocument/didOpen",
                        json!({
                            "textDocument": {"uri": file_uri(&source.path), "version": version,
                            "languageId": self.language.id(&source.path), "text": source.text.to_string() }
                        }),
                    )
                    .await?;
                self.synced.insert(
                    source.path.clone(),
                    Synced {
                        revision: source.revision,
                        end: self.encoding.position(&source.text, source.text.byte_len()),
                    },
                );
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum Encoding {
    Utf8,
    Utf16,
    Utf32,
}

#[derive(Deserialize)]
struct Position {
    line: usize,
    character: usize,
}

impl Encoding {
    fn width(self, ch: char) -> usize {
        match self {
            Self::Utf8 => ch.len_utf8(),
            Self::Utf16 => ch.len_utf16(),
            Self::Utf32 => 1,
        }
    }
    fn position(self, text: &Rope, cursor: usize) -> Value {
        let line = text.line_of_byte(cursor);
        let start = if line == text.line_len() {
            text.byte_len()
        } else {
            text.byte_of_line(line)
        };
        let character = text
            .byte_slice(start..cursor)
            .chunks()
            .flat_map(str::chars)
            .map(|ch| self.width(ch))
            .sum::<usize>();
        json!({ "line": line, "character": character })
    }
    fn byte_column(self, line: RopeSlice<'_>, character: usize) -> Option<usize> {
        self.offset_in_line(line, character, true)
    }
    fn exact_byte_column(self, line: RopeSlice<'_>, character: usize) -> Option<usize> {
        self.offset_in_line(line, character, false)
    }
    fn offset_in_line(self, line: RopeSlice<'_>, character: usize, clamp: bool) -> Option<usize> {
        let (mut units, mut at) = (0, 0);
        for ch in line.chunks().flat_map(str::chars) {
            if units == character {
                return Some(at);
            }
            units += self.width(ch);
            if units > character {
                return None;
            }
            at += ch.len_utf8();
        }
        (clamp || units == character).then_some(at)
    }
}

#[derive(Deserialize)]
struct Start {
    start: Position,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Target {
    Link {
        #[serde(rename = "targetUri")]
        uri: String,
        #[serde(rename = "targetSelectionRange")]
        range: Start,
    },
    Location {
        uri: String,
        range: Start,
    },
}

fn resolve(
    root: PathBuf,
    encoding: Encoding,
    sources: &[Source],
    reply: Value,
) -> io::Result<Vec<LookupTarget>> {
    let entries = match reply {
        Value::Null => return Ok(vec![]),
        Value::Array(entries) if entries.len() <= MAX_TARGETS => entries,
        Value::Array(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "too many navigation locations",
            ));
        }
        entry => vec![entry],
    };
    let mut seen = HashSet::new();
    let loaded: HashMap<_, _> = sources
        .iter()
        .map(|source| (source.path.as_path(), source))
        .collect();
    // Locations can come from outside the workspace (e.g. standard library).
    // Cache only the current disk file so many results cannot retain many large copies.
    let mut disk: Option<(PathBuf, Rope)> = None;
    let mut results = Vec::new();
    for entry in entries {
        let target = serde_json::from_value::<Target>(entry).map_err(io::Error::other)?;
        let (uri, Start { start }) = match target {
            Target::Link { uri, range } | Target::Location { uri, range } => (uri, range),
        };
        let Some(path) = uri_path(&uri) else { continue };
        let path = path.canonicalize().unwrap_or(path);
        let (text, revision) = if let Some(source) = loaded.get(path.as_path()) {
            (&source.text, Some(source.revision))
        } else {
            if disk.as_ref().is_none_or(|(cached, _)| *cached != path) {
                let Ok(text) = read_source(&path) else {
                    continue;
                };
                disk = Some((path.clone(), text));
            }
            (&disk.as_ref().unwrap().1, None)
        };
        let Some(line) = line_text(text, start.line) else {
            continue;
        };
        let Some(column) = encoding.byte_column(line, start.character) else {
            continue;
        };
        if !seen.insert((path.clone(), start.line, column)) {
            continue;
        }
        let label = path
            .strip_prefix(&root)
            .unwrap_or(&path)
            .display()
            .to_string();
        results.push(LookupTarget::new(
            path, label, text, revision, start.line, column,
        ));
    }
    Ok(results)
}

fn line_text(text: &Rope, line: usize) -> Option<RopeSlice<'_>> {
    if line < text.line_len() {
        Some(text.line(line))
    } else if line == text.line_len()
        && (text.byte_len() == 0 || text.byte(text.byte_len() - 1) == b'\n')
    {
        Some(text.byte_slice(text.byte_len()..))
    } else {
        None
    }
}

fn read_source(path: &Path) -> io::Result<Rope> {
    use rustix::fs::{Mode, OFlags, open};
    // A server can return arbitrary paths. In particular, a pipe must not block this read.
    let file = File::from(open(
        path,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > MAX_SOURCE as u64 {
        return Err(io::Error::other(
            "definition target is not a supported regular file",
        ));
    }
    let mut text = String::new();
    file.take(MAX_SOURCE as u64 + 1).read_to_string(&mut text)?;
    if text.len() > MAX_SOURCE {
        return Err(io::Error::other("definition source is too large"));
    }
    Ok(Rope::from(text.as_str()))
}

fn file_uri(path: &Path) -> String {
    use std::fmt::Write;
    let mut uri = String::from("file://");
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            write!(uri, "%{byte:02X}").unwrap();
        }
    }
    uri
}

fn uri_path(uri: &str) -> Option<PathBuf> {
    let path = uri.strip_prefix("file://")?;
    let path = path.strip_prefix("localhost").unwrap_or(path);
    if !path.starts_with('/') || path.contains(['#', '?']) {
        return None;
    }
    let mut bytes = path.bytes();
    let mut decoded = Vec::new();
    while let Some(byte) = bytes.next() {
        let byte = if byte == b'%' {
            (bytes.next()? as char).to_digit(16)? as u8 * 16
                + (bytes.next()? as char).to_digit(16)? as u8
        } else {
            byte
        };
        if byte == 0 {
            return None;
        }
        decoded.push(byte);
    }
    Some(PathBuf::from(OsString::from_vec(decoded)))
}
