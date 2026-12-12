//! Application scheduling for LSP work. The client owns server lifecycle; the
//! workspace and syntax modules still decide whether replies can apply.
use den::{
    lsp::{
        Client, CompletionRequest, CompletionResponse, Events, Language, LookupRequest,
        LookupResponse, Progress, RefactorRequest, RefactorResponse, SemanticResponse,
        StartupRetry, SymbolOutline,
    },
    syntax::Syntax,
    workspace::{DocumentId, Effect, OpenDocument, Workspace},
};
use std::{
    future::{Future, pending},
    time::{Duration, Instant},
};
use tokio::{
    sync::{oneshot, watch},
    task::{JoinError, JoinHandle},
};

const SYNC_DELAY: Duration = Duration::from_millis(120);
const COMPLETION_DELAY: Duration = Duration::from_millis(55);
const OUTLINE_DELAY: Duration = Duration::from_millis(240);
const OCCURRENCE_PREVIEW_DELAY: Duration = Duration::from_millis(150);
const QUIT_GRACE: Duration = Duration::from_millis(300);

type EventStream = watch::Receiver<Events>;
type Task = JoinHandle<(Box<Client>, Reply)>;

pub(super) struct LspRuntime {
    worker: Worker,
    event_streams: watch::Receiver<Option<EventStream>>,
    event_stream: Option<EventStream>,
    events: Events,
    events_changed: bool,
    warmup_focus: Option<DocumentId>,
    warmup_attempted: bool,
    sync_after: Instant,
    outline_after: Instant,
    occurrence_preview_after: Instant,
    lookup: Option<LookupRequest>,
    refactor: Option<RefactorRequest>,
    completion: Option<(CompletionRequest, Instant)>,
    startup_retry: Option<StartupRetry>,
    deadline: Option<Instant>,
    semantic_refresh: Option<watch::Receiver<()>>,
    outline_ready: Option<watch::Receiver<Option<bool>>>,
}

enum Worker {
    Idle(Box<Client>),
    Running { task: Task, kind: Work },
    Stopped,
}

enum Work {
    Other,
    Occurrence {
        id: u64,
        preview: bool,
        cancel: Option<oneshot::Sender<()>>,
    },
    Semantic {
        target: (DocumentId, u64),
        cancel: oneshot::Sender<()>,
    },
    Outline {
        target: (DocumentId, u64),
        cancel: oneshot::Sender<()>,
    },
    Completion {
        id: u64,
        cancel: Option<oneshot::Sender<()>>,
    },
}

enum Reply {
    Warmed {
        document: DocumentId,
        warning: Option<String>,
    },
    Synced,
    Lookup(LookupResponse),
    Refactor(RefactorResponse),
    Completion(CompletionResponse),
    Semantic(SemanticResponse),
    Outline(Option<SymbolOutline>),
}

pub(super) struct Event(Wake);

enum Wake {
    Deadline,
    SemanticRefresh,
    OutlineReady,
    ServerChanged,
    EventsChanged { closed: bool },
    RetryReady(bool),
    Job(Result<(Box<Client>, Reply), JoinError>),
}

impl LspRuntime {
    pub(super) fn new() -> Self {
        let client = Box::<Client>::default();
        Self {
            event_streams: client.event_streams(),
            worker: Worker::Idle(client),
            event_stream: None,
            events: Events::default(),
            events_changed: false,
            warmup_focus: None,
            warmup_attempted: false,
            sync_after: Instant::now(),
            outline_after: Instant::now() + OUTLINE_DELAY,
            occurrence_preview_after: Instant::now() + OCCURRENCE_PREVIEW_DELAY,
            lookup: None,
            refactor: None,
            completion: None,
            startup_retry: None,
            deadline: None,
            semantic_refresh: None,
            outline_ready: None,
        }
    }

    pub(super) fn before_draw(&mut self, workspace: &mut Workspace) -> &Progress {
        let document = workspace.active_document_id();
        if self.warmup_focus != Some(document) {
            self.warmup_focus = Some(document);
            self.warmup_attempted = false;
        }
        if std::mem::take(&mut self.events_changed) {
            self.events = self
                .event_stream
                .as_mut()
                .filter(|stream| stream.has_changed().is_ok())
                .map_or_else(Events::default, |stream| stream.borrow_and_update().clone());
            workspace.update_diagnostics(&self.events.diagnostics);
        }
        &self.events.progress
    }

    pub(super) fn input(&mut self, now: Instant) {
        self.sync_after = now + SYNC_DELAY;
        self.outline_after = now + OUTLINE_DELAY;
        self.occurrence_preview_after = now + OCCURRENCE_PREVIEW_DELAY;
        self.lookup = None;
    }

    pub(super) fn lookup(&mut self, request: LookupRequest) {
        self.lookup = Some(request);
        self.cancel_background();
    }

    pub(super) fn refactor(&mut self, request: RefactorRequest) {
        self.refactor = Some(request);
        self.cancel_background();
    }

    pub(super) fn completion(&mut self, request: CompletionRequest, now: Instant) {
        let delay = if request.is_resolve() {
            Duration::ZERO
        } else {
            COMPLETION_DELAY
        };
        self.completion = Some((request, now + delay));
    }

    /// Run after drawing (including the first frame) and before waiting for events.
    pub(super) fn schedule(
        &mut self,
        workspace: &mut Workspace,
        syntax: &mut Syntax,
        now: Instant,
    ) {
        self.deadline = None;
        self.semantic_refresh = None;
        self.outline_ready = None;
        self.discard_stale_work(workspace, syntax);
        self.start_foreground_or_warmup(workspace);

        if let Worker::Idle(client) = &mut self.worker
            && let Some(refresh) = client.semantic_refresh()
            && refresh.has_changed().unwrap_or(false)
        {
            refresh.borrow_and_update();
            syntax.refresh_semantics(|path| client.can_highlight(path));
        }
        if let Some((_, deadline)) = self.completion.as_ref() {
            if now < *deadline {
                self.deadline = Some(*deadline);
            } else {
                self.cancel_background();
                self.start_completion(workspace);
            }
        }
        let Worker::Idle(client) = &self.worker else {
            return;
        };
        if self.completion.is_none()
            && let Some(request) = syntax.next_semantic_request(|path| client.can_highlight(path))
        {
            let (cancel, canceled) = oneshot::channel();
            let kind = Work::Semantic {
                target: request.target(),
                cancel,
            };
            let sources = workspace.lsp_sources();
            self.start(kind, move |mut client| async move {
                let response = client.semantic_tokens(request, sources, canceled).await;
                (client, Reply::Semantic(response))
            });
            return;
        }
        // Completion debounce suppresses semantic work, not diagnostic sync.
        let sources = workspace.lsp_sources();
        if client.needs_diagnostic_sync(&sources) {
            if now >= self.sync_after {
                self.start(Work::Other, move |mut client| async move {
                    client.sync_diagnostics(sources).await;
                    (client, Reply::Synced)
                });
                return;
            }
            self.wake_at(self.sync_after);
        }
        if self.completion.is_none()
            && let Worker::Idle(client) = &self.worker
            && let Some(deadline) = syntax.semantic_deadline(|path| client.can_highlight(path))
        {
            self.wake_at(deadline);
        }
        if self.completion.is_none()
            && let Worker::Idle(client) = &self.worker
            && let Some((path, revision)) = workspace.breadcrumb_target()
            && client.can_outline(path, revision)
        {
            let waiting = client
                .outline_readiness()
                .filter(|ready| *ready.borrow() == Some(false));
            if let Some(mut ready) = waiting {
                // Register the idle wake even if indexing finishes between this
                // check and the event loop's next receive.
                if *ready.borrow_and_update() == Some(false) {
                    self.outline_ready = Some(ready);
                } else {
                    self.wake_at(now);
                }
            } else if now >= self.outline_after {
                if let Some(source) = workspace.breadcrumb_source() {
                    let document = workspace.active_document_id();
                    let (cancel, canceled) = oneshot::channel();
                    self.start(
                        Work::Outline {
                            target: (document, revision),
                            cancel,
                        },
                        move |mut client| async move {
                            let outline = client.symbol_outline(document, source, canceled).await;
                            (client, Reply::Outline(outline))
                        },
                    );
                    return;
                }
            } else {
                self.wake_at(self.outline_after);
            }
        }
        if self.completion.is_none()
            && let Worker::Idle(client) = &self.worker
            && let Some((path, revision)) = workspace.occurrence_preview_target()
            && client.can_preview_occurrences(path, revision)
        {
            if let Some(mut ready) = client.outline_readiness()
                && *ready.borrow_and_update() == Some(false)
            {
                self.outline_ready = Some(ready);
            } else if now < self.occurrence_preview_after {
                self.wake_at(self.occurrence_preview_after);
            } else if let Some(request) = workspace.request_occurrence_preview() {
                self.start_lookup(request);
                return;
            }
        }
        if let Worker::Idle(client) = &mut self.worker {
            self.semantic_refresh = client.semantic_refresh().cloned();
        }
    }

    fn discard_stale_work(&mut self, workspace: &Workspace, syntax: &Syntax) {
        let stale = match &self.worker {
            Worker::Running {
                kind: Work::Semantic { target, .. },
                ..
            } => !syntax.semantic_is_current(*target),
            Worker::Running {
                kind: Work::Outline { target, .. },
                ..
            } => {
                *target
                    != (
                        workspace.active_document_id(),
                        workspace.document.revision(),
                    )
            }
            _ => false,
        };
        if stale {
            self.cancel_background();
        }
        if let Worker::Running {
            kind: Work::Occurrence { id, cancel, .. },
            ..
        } = &mut self.worker
            && !workspace.occurrence_lookup_pending(*id)
            && let Some(cancel) = cancel.take()
        {
            let _ = cancel.send(());
        }
        if self
            .completion
            .as_ref()
            .is_some_and(|(request, _)| !workspace.completion_pending(request.id()))
        {
            self.completion = None;
        }
        if self
            .startup_retry
            .as_ref()
            .is_some_and(|retry| !workspace.completion_pending(retry.id()))
        {
            self.startup_retry = None;
        }
        if let Worker::Running {
            kind: Work::Completion { id, cancel },
            ..
        } = &mut self.worker
            && (self.lookup.is_some() || !workspace.completion_pending(*id))
            && let Some(cancel) = cancel.take()
        {
            let _ = cancel.send(());
        }
        if self
            .refactor
            .as_ref()
            .is_some_and(|request| !workspace.refactor_pending(request.id()))
        {
            self.refactor = None;
        }
    }

    fn start_foreground_or_warmup(&mut self, workspace: &Workspace) {
        let Worker::Idle(client) = &self.worker else {
            return;
        };
        if let Some(request) = self.refactor.take() {
            self.start(Work::Other, move |mut client| async move {
                let response = client.refactor(request).await;
                (client, Reply::Refactor(response))
            });
        } else if let Some(request) = self.lookup.take() {
            if request
                .occurrence_id()
                .is_none_or(|id| workspace.occurrence_lookup_pending(id))
            {
                self.start_lookup(request);
            }
        } else if !self.warmup_attempted
            && let Some(path) = workspace
                .document
                .path()
                .filter(|path| client.needs_warmup(path))
        {
            self.warmup_attempted = true;
            let path = path.to_owned();
            let document = workspace.active_document_id();
            self.start(Work::Other, move |mut client| async move {
                let result = client.warm(&path).await;
                // Preserve implicit-startup feedback for standalone Rust files.
                let warning = result.err().filter(|message| {
                    matches!(
                        Language::for_path(&path),
                        Some(Language::Python | Language::Angular)
                    ) || message.contains("not found on PATH; :health ")
                });
                (client, Reply::Warmed { document, warning })
            });
        }
    }

    fn start_lookup(&mut self, request: LookupRequest) {
        let (work, canceled) = if let Some(id) = request.occurrence_id() {
            let (cancel, canceled) = oneshot::channel();
            (
                Work::Occurrence {
                    id,
                    preview: request.is_occurrence_preview(),
                    cancel: Some(cancel),
                },
                Some(canceled),
            )
        } else {
            (Work::Other, None)
        };
        self.start(work, move |mut client| async move {
            let response = client.lookup(request, canceled).await;
            (client, Reply::Lookup(response))
        });
    }

    fn start_completion(&mut self, workspace: &mut Workspace) {
        let Worker::Idle(client) = &self.worker else {
            return;
        };
        let Some((request, _)) = self.completion.take() else {
            return;
        };
        if !client.can_complete(request.path()) {
            let _ = workspace.finish_completion(request.unavailable());
            return;
        }
        let (cancel, canceled) = oneshot::channel();
        let kind = Work::Completion {
            id: request.id(),
            cancel: Some(cancel),
        };
        let sources = workspace.lsp_sources();
        self.start(kind, move |mut client| async move {
            let response = client.complete(request, sources, canceled).await;
            (client, Reply::Completion(response))
        });
    }

    fn start<F>(&mut self, kind: Work, run: impl FnOnce(Box<Client>) -> F)
    where
        F: Future<Output = (Box<Client>, Reply)> + Send + 'static,
    {
        let Worker::Idle(client) = std::mem::replace(&mut self.worker, Worker::Stopped) else {
            unreachable!("LSP work is only launched while the client is idle");
        };
        self.worker = Worker::Running {
            task: tokio::spawn(run(client)),
            kind,
        };
    }

    fn cancel_background(&mut self) {
        if let Worker::Running {
            kind:
                Work::Occurrence {
                    preview: true,
                    cancel,
                    ..
                },
            ..
        } = &mut self.worker
            && let Some(cancel) = cancel.take()
        {
            let _ = cancel.send(());
        }
        if let Worker::Running { kind, .. } = &mut self.worker
            && matches!(kind, Work::Semantic { .. } | Work::Outline { .. })
            && let Work::Semantic { cancel, .. } | Work::Outline { cancel, .. } =
                std::mem::replace(kind, Work::Other)
        {
            let _ = cancel.send(());
        }
    }

    fn wake_at(&mut self, deadline: Instant) {
        self.deadline = Some(
            self.deadline
                .map_or(deadline, |previous| previous.min(deadline)),
        );
    }

    /// Wait without taking ownership of a task or retry. The frontend may select
    /// an unrelated event and drop this wait before polling it again.
    pub(super) async fn receive(&mut self) -> Event {
        let wake = tokio::select! {
            _ = async {
                match self.deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline.into()).await,
                    None => pending().await,
                }
            } => Wake::Deadline,
            ready = async {
                match &mut self.startup_retry {
                    Some(retry) => retry.wait().await,
                    None => pending().await,
                }
            } => Wake::RetryReady(ready),
            Ok(()) = self.event_streams.changed() => Wake::ServerChanged,
            closed = async {
                match &mut self.event_stream {
                    Some(stream) => stream.changed().await.is_err(),
                    None => pending().await,
                }
            } => Wake::EventsChanged { closed },
            Ok(()) = async {
                match &mut self.semantic_refresh {
                    Some(refresh) => refresh.changed().await,
                    None => pending().await,
                }
            } => Wake::SemanticRefresh,
            Ok(()) = async {
                match &mut self.outline_ready {
                    Some(ready) => ready.changed().await,
                    None => pending().await,
                }
            } => Wake::OutlineReady,
            reply = async {
                match &mut self.worker {
                    Worker::Running { task, .. } => task.await,
                    _ => pending().await,
                }
            } => Wake::Job(reply),
        };
        Event(wake)
    }

    pub(super) fn finish(
        &mut self,
        Event(wake): Event,
        workspace: &mut Workspace,
        syntax: &mut Syntax,
        now: Instant,
    ) -> Option<OpenDocument> {
        match wake {
            Wake::Deadline | Wake::SemanticRefresh | Wake::OutlineReady => {}
            Wake::ServerChanged => {
                self.event_stream = self.event_streams.borrow_and_update().clone();
                self.events_changed = true;
            }
            Wake::EventsChanged { closed } => {
                if closed {
                    self.event_stream = None;
                }
                self.events_changed = true;
            }
            Wake::RetryReady(ready) => {
                let request = self.startup_retry.take()?.into_request();
                if workspace.completion_pending(request.id()) {
                    if ready {
                        self.completion = Some((request, now));
                    } else {
                        let _ = workspace.finish_completion(request.unavailable());
                    }
                }
            }
            Wake::Job(result) => {
                let Ok((client, reply)) = result else {
                    self.worker = Worker::Stopped;
                    return None;
                };
                self.worker = Worker::Idle(client);
                match reply {
                    Reply::Warmed { document, warning } => {
                        if document == workspace.active_document_id()
                            && let Some(warning) = warning
                        {
                            workspace.message = warning;
                        }
                    }
                    Reply::Synced => {}
                    Reply::Lookup(response) => {
                        if let Some(Effect::Open(request)) = workspace.finish_lookup(response) {
                            return Some(request);
                        }
                    }
                    Reply::Refactor(response) => workspace.finish_refactor(response),
                    Reply::Completion(response) => {
                        self.startup_retry = workspace.finish_completion(response)
                    }
                    Reply::Semantic(response) => syntax.finish_semantic(response),
                    Reply::Outline(Some(outline)) => workspace.finish_symbol_outline(outline),
                    Reply::Outline(None) => {}
                }
            }
        }
        None
    }

    /// Let cancellable background work return the client before closing other jobs.
    pub(super) async fn quiesce(&mut self) {
        let Worker::Running { task, kind } = &mut self.worker else {
            return;
        };
        let work = std::mem::replace(kind, Work::Other);
        let graceful = !matches!(work, Work::Other);
        let cancel = match work {
            Work::Semantic { cancel, .. } | Work::Outline { cancel, .. } => Some(cancel),
            Work::Completion { cancel, .. } | Work::Occurrence { cancel, .. } => cancel,
            Work::Other => None,
        };
        if let Some(cancel) = cancel {
            let _ = cancel.send(());
        }
        if !graceful {
            task.abort();
        }
        match tokio::time::timeout(QUIT_GRACE, &mut *task).await {
            Ok(Ok((client, _))) => self.worker = Worker::Idle(client),
            Ok(Err(_)) => self.worker = Worker::Stopped,
            Err(_) => {
                task.abort();
                let _ = task.await;
                self.worker = Worker::Stopped;
            }
        }
    }

    pub(super) async fn shutdown(self) {
        if let Worker::Idle(mut client) = self.worker {
            client.shutdown().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use den::{document::Document, editing::Input};
    use std::task::Poll;

    #[test]
    fn replacement_completion_waits_for_its_own_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("main.rs");
        std::fs::write(&path, "").unwrap();
        let mut workspace = Workspace::open(&path).unwrap();
        let mut syntax = Syntax::default();
        let mut runtime = LspRuntime::new();
        runtime.before_draw(&mut workspace);
        // Model a failed warmup: after dispatch, the unavailable client
        // answers locally, without a server or wall-clock wait.
        runtime.warmup_attempted = true;
        let now = Instant::now();
        workspace.handle(Input::Char('i'));
        let Some(Effect::Completion(first)) = workspace.handle(Input::Char('H')) else {
            panic!("expected a Rust completion request");
        };
        runtime.completion(first, now);
        let Some(Effect::Completion(second)) = workspace.handle(Input::Char('a')) else {
            panic!("expected a replacement request");
        };
        let id = second.id();
        runtime.completion(second, now + Duration::from_millis(15));

        runtime.schedule(&mut workspace, &mut syntax, now + Duration::from_millis(55));
        assert!(workspace.completion_pending(id));
        runtime.schedule(&mut workspace, &mut syntax, now + Duration::from_millis(70));
        assert!(!workspace.completion_pending(id));
    }

    #[tokio::test]
    async fn an_unrelated_event_does_not_lose_the_job_reply() {
        let mut workspace = Workspace::new(Document::from_text(""));
        let mut syntax = Syntax::default();
        let mut runtime = LspRuntime::new();
        let document = workspace.active_document_id();
        let (release, released) = oneshot::channel();
        runtime.start(Work::Other, move |client| async move {
            released.await.unwrap();
            let reply = Reply::Warmed {
                document,
                warning: Some("warmup result".into()),
            };
            (client, reply)
        });
        {
            let mut wait = std::pin::pin!(runtime.receive());
            std::future::poll_fn(|cx| {
                assert!(wait.as_mut().poll(cx).is_pending());
                Poll::Ready(())
            })
            .await;
        }
        release.send(()).unwrap();
        let event = tokio::time::timeout(Duration::from_secs(1), runtime.receive())
            .await
            .unwrap();
        assert!(
            runtime
                .finish(event, &mut workspace, &mut syntax, Instant::now())
                .is_none()
        );
        assert_eq!(workspace.message, "warmup result");
    }
}
