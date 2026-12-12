//! Den owns focus and drafts; the Pi subprocess owns the conversation.
use crate::{
    document::{Document, rendered_markdown::PiBlock},
    editing::{
        Command, Input, Mode, Placement,
        panes::{Axis, PiCommand},
    },
    workspace::{
        DocumentId, DocumentView, Effect, Workspace,
        pi::{self, PiEvent, PiRequest, PiResume, PiUpdate},
    },
};

use super::{
    MarkdownPosition, Position,
    agent_draft::{AgentChoice, Destination},
    position_after_render,
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

const MAX_HELD_DRAFTS: usize = 64;

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum DraftKey {
    New(PathBuf),
    File(PathBuf),
    Id(PathBuf, String),
}

impl DraftKey {
    fn requested(directory: &Path, session: Option<&str>) -> Self {
        match session {
            None => Self::New(directory.to_owned()),
            Some(name) if name.contains('/') || name.ends_with(".jsonl") => {
                Self::File(directory.join(name))
            }
            Some(id) => Self::Id(directory.to_owned(), id.to_owned()),
        }
    }
}

#[derive(Default)]
pub(in crate::workspace) struct Pi {
    generation: u64,
    state: State,
    transcript: Option<DocumentId>,
    cached: Option<Box<Document>>,
    reset_transcript: bool,
    draft: Option<DocumentId>,
    parked_draft: String,
    draft_key: Option<DraftKey>,
    held: BTreeMap<DraftKey, String>,
    switch_draft: Option<String>,
    session_file: Option<PathBuf>,
    submitted: bool,
    submission: Option<Submission>,
    quit: Option<Quit>,
    models_pending: bool,
    model: Option<pi::PiModel>,
    session_name: Option<String>,
    thinking: Option<String>,
    stats: Option<pi::PiSessionStats>,
}

#[derive(Clone, Copy)]
struct PiViewport {
    follows_tail: bool,
    caret_row: Option<usize>,
    width: u16,
    wraps: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Quit {
    Requested,
    Sent,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Submission {
    Buffer(DocumentId, u64),
    Parked,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum State {
    #[default]
    Disconnected,
    Starting,
    Idle,
    Running,
    Closing,
    Switching,
}

impl Workspace {
    pub(super) fn pi_command(&mut self, command: PiCommand) -> Option<Effect> {
        let request = match command {
            PiCommand::Open(session) => return self.open_pi(session),
            PiCommand::Prompt => {
                if self.focus_pi_draft() {
                    self.execute(Command::EnterInsert(Placement::LineEnd));
                }
                return None;
            }
            PiCommand::Tools => return self.change_pi_tools(None),
            PiCommand::Sessions => {
                let directory = self.pi_directory()?;
                return self.start_pi_sessions_picker(directory);
            }
            PiCommand::Name(name) => {
                if name.is_empty() || name.len() > 256 || name.chars().any(char::is_control) {
                    self.message =
                        "Use :piname NAME (up to 256 bytes, no control characters)".into();
                    return None;
                }
                if self.pi.state != State::Idle || self.pi.submission.is_some() {
                    self.message = "Attach an idle Pi session to name it".into();
                    return None;
                }
                PiRequest::Name(name)
            }
            PiCommand::Model => {
                if self.pi.state != State::Idle
                    || self.pi.submission.is_some()
                    || self.pi.models_pending
                {
                    self.message = "Attach an idle Pi session to choose a model".into();
                    return None;
                }
                self.start_pi_models_picker();
                self.pi.models_pending = true;
                PiRequest::ListModels
            }
            PiCommand::Abort if matches!(self.pi.state, State::Starting | State::Running) => {
                PiRequest::Abort
            }
            PiCommand::Abort => {
                self.message = "No Pi turn to abort".into();
                return None;
            }
            PiCommand::Close if self.pi.state == State::Idle && self.pi.submission.is_none() => {
                if self.has_pi_draft() {
                    self.agent_choice = Some(AgentChoice::ClosePi);
                    return None;
                }
                self.pi.state = State::Closing;
                PiRequest::Close
            }
            PiCommand::Close if self.pi.state == State::Disconnected => {
                self.message = "No Pi session is attached".into();
                return None;
            }
            PiCommand::Close => {
                self.message = "Wait for Pi to settle, or use :piabort".into();
                return None;
            }
            PiCommand::Annotate => return None,
        };
        Some(Effect::Pi(request))
    }

    pub(super) fn select_pi_model(
        &mut self,
        generation: u64,
        model: &pi::PiModel,
    ) -> Option<Effect> {
        if self.pi.generation != generation
            || self.pi.state != State::Idle
            || self.pi.submission.is_some()
        {
            self.message = "Pi session changed or is working; model unchanged".into();
            return None;
        }
        Some(Effect::Pi(PiRequest::SetModel(model.clone())))
    }

    pub(in crate::workspace) fn pi_tool_key(&self) -> Option<u64> {
        let line = self.document.line_start(self.cursor_line());
        let folds = &self.document.rendered_markdown()?.pi_folds;
        let index = folds
            .binary_search_by_key(&line, |&(offset, _)| offset)
            .ok()?;
        Some(folds[index].1)
    }

    pub(in crate::workspace) fn change_pi_tools(&mut self, key: Option<u64>) -> Option<Effect> {
        if matches!(
            self.pi.state,
            State::Disconnected | State::Closing | State::Switching
        ) {
            self.message = "Attach a Pi session to change tool display".into();
            return None;
        }
        Some(Effect::Pi(PiRequest::Tools(key)))
    }

    fn open_pi(&mut self, session: Option<String>) -> Option<Effect> {
        let attached = self.pi.state != State::Disconnected;
        if attached && session.is_none() {
            self.focus_pi_draft();
            return None;
        }
        if attached && (self.pi.state != State::Idle || self.pi.submission.is_some()) {
            self.message = "Wait for Pi to settle before switching sessions".into();
            return None;
        }
        if self.has_pi_draft() && self.pi.held.len() >= MAX_HELD_DRAFTS {
            self.message = "Pi draft storage full; clear or send the current draft first".into();
            return None;
        }
        let directory = self.pi_directory()?;
        match (attached, session) {
            (true, Some(session)) => {
                self.focus_pi_draft();
                self.pi.switch_draft = Some(self.pi_draft_text());
                self.pi.state = State::Switching;
                self.message = "Switching Pi sessions…".into();
                Some(Effect::Pi(PiRequest::Switch(PiResume {
                    directory,
                    session,
                })))
            }
            (_, session) => self.start_pi(directory, session, true).map(Effect::Pi),
        }
    }

    fn start_pi(
        &mut self,
        directory: std::path::PathBuf,
        session: Option<String>,
        focus: bool,
    ) -> Option<PiRequest> {
        let document = match pi::starting() {
            Ok(document) => document,
            Err(error) => {
                self.message = format!("Cannot open Pi transcript: {error}");
                return None;
            }
        };
        self.pi.cached = Some(Box::new(document));
        self.pi.reset_transcript = true;
        if focus && !self.show_pi_transcript() {
            self.pi.cached = None;
            return None;
        }
        self.pi.generation = self.pi.generation.wrapping_add(1);
        self.pi.state = State::Starting;
        if let Some(key) = self.pi.draft_key.take()
            && self.has_pi_draft()
        {
            self.pi.held.insert(key, self.pi_draft_text());
        }
        let key = DraftKey::requested(&directory, session.as_deref());
        let draft = self.pi.held.remove(&key).unwrap_or_default();
        self.pi.draft_key = Some(key);
        self.pi.session_file = None;
        self.pi.submitted = false;
        // Never allow undo to cross a conversation boundary.
        self.replace_pi_draft(draft);
        if focus {
            self.focus_pi_draft();
        }
        Some(PiRequest::Open {
            generation: self.pi.generation,
            directory,
            session,
        })
    }

    fn pi_directory(&mut self) -> Option<std::path::PathBuf> {
        let directory = self
            .git_project_directory()
            .map(|path| crate::project_path::checkout(path).unwrap_or_else(|| path.to_owned()));
        if directory.is_none() {
            self.message = "Cannot resolve a working directory for Pi".into();
        }
        directory
    }

    pub(super) fn resume_pi_session(&mut self, path: &std::path::Path) -> Option<Effect> {
        let Some(path) = path.to_str() else {
            self.message = "Pi session path is not valid UTF-8".into();
            return None;
        };
        self.open_pi(Some(path.to_owned()))
    }

    fn show_pi_transcript(&mut self) -> bool {
        self.flush_pi_view();
        if let Some(id) = self.pi.transcript
            && self.focus_buffer_window(id)
        {
            return true;
        }
        let reuse = self.document.is_empty()
            && !self.document.is_dirty()
            && self.document.path().is_none()
            && self.document.read_only_reason().is_none()
            && !self.document.is_pi_draft()
            && self.pane_count() == 1;
        if !reuse && !self.can_add_tab() {
            return false;
        }
        let Some(id) = self
            .pi
            .transcript
            .filter(|&id| self.document_by_id(id).is_some())
        else {
            self.message = "No Pi transcript available; open :pi".into();
            return false;
        };
        if reuse {
            self.switch_window_buffer(id);
        } else {
            self.open_tab_for(id);
        }
        true
    }

    fn focus_pi_draft(&mut self) -> bool {
        if let Some(id) = self.pi.draft
            && self.focus_buffer_window(id)
        {
            return true;
        }
        if !self.document.is_pi() && !self.show_pi_transcript() {
            return false;
        }
        let Some(tree) = self.panes.split_tree(Axis::Rows) else {
            self.message = "Resize the Pi window, then use :piprompt".into();
            return false;
        };
        let id = self.pi_draft_buffer();
        let position = self.panes.documents[&id].position;
        self.split_pane(tree, id, position.into());
        self.resize_pane(Axis::Rows, |height| height.min(6));
        self.prepare_active_viewport();
        true
    }

    fn pi_draft_buffer(&mut self) -> DocumentId {
        if let Some(id) = self
            .pi
            .draft
            .filter(|&id| self.document_by_id(id).is_some())
        {
            return id;
        }
        let draft = Document::from_pi_draft(&std::mem::take(&mut self.pi.parked_draft));
        let id = self.register_open_document(draft, false).0;
        self.pi.draft = Some(id);
        if self.pi.submission == Some(Submission::Parked) {
            self.pi.submission = Some(Submission::Buffer(
                id,
                self.panes.documents[&id].document.revision(),
            ));
        }
        id
    }

    pub(super) fn close_pi_draft(&mut self, discard: bool) -> Option<Effect> {
        if self.pi.state != State::Idle || self.pi.submission.is_some() {
            self.message = "Pi is no longer idle; draft kept".into();
            return None;
        }
        if discard {
            self.replace_pi_draft(String::new());
        }
        self.pi.state = State::Closing;
        Some(Effect::Pi(PiRequest::Close))
    }

    fn replace_pi_draft(&mut self, text: String) {
        if let Some(id) = self.pi.draft {
            self.update_pi_buffer(id, Document::from_pi_draft(&text), true);
        } else {
            self.pi.parked_draft = text;
        }
    }

    // Pi resolves IDs (including prefixes) to native paths. A fresh chat has
    // no resumable file until a prompt has been accepted.
    fn identify_pi_draft(&mut self, path: PathBuf) {
        self.pi.session_file = Some(path.clone());
        let key = DraftKey::File(path);
        if (!self.pi.submitted && matches!(self.pi.draft_key, Some(DraftKey::New(_))))
            || self.pi.draft_key.as_ref() == Some(&key)
        {
            return;
        }
        if self.pi.held.contains_key(&key) && self.has_pi_draft() {
            self.message =
                "Pi draft already edited; resume by file path to recover the other draft".into();
            return;
        }
        if let Some(text) = self.pi.held.remove(&key) {
            self.replace_pi_draft(text);
            self.message = "Restored Pi draft from memory".into();
        }
        self.pi.draft_key = Some(key);
    }

    pub(super) fn has_unsent_pi_drafts(&self) -> bool {
        self.has_pi_draft() || !self.pi.held.is_empty()
    }

    fn has_pi_draft(&self) -> bool {
        self.pi
            .draft
            .and_then(|id| self.document_by_id(id))
            .map_or_else(|| !self.pi.parked_draft.is_empty(), |doc| !doc.is_empty())
    }

    fn pi_draft_text(&self) -> String {
        self.pi
            .draft
            .and_then(|id| self.document_by_id(id))
            .map_or_else(
                || self.pi.parked_draft.clone(),
                |doc| doc.snapshot().to_string(),
            )
    }

    pub(super) fn park_pi_document(&mut self, id: DocumentId, document: Document) {
        if document.is_pi_draft() {
            if self.pi.submission == Some(Submission::Buffer(id, document.revision())) {
                self.pi.submission = Some(Submission::Parked);
            }
            self.pi.draft = None;
            self.pi.parked_draft = document.snapshot().to_string();
        } else if self.pi.transcript == Some(id) {
            self.pi.transcript = None;
            if self.pi.cached.is_none() {
                self.pi.cached = Some(Box::new(document));
            }
        }
    }

    pub(in crate::workspace) fn pi_draft_input(&mut self, input: &Input) -> Option<Option<Effect>> {
        if !self.document.is_pi_draft() {
            return None;
        }
        match input {
            Input::Control('y' | '\r') => Some(self.send_pi_prompt()),
            Input::Control('c') => {
                self.modal.cancel_pending();
                if self.modal.mode() != Mode::Normal {
                    self.execute(Command::LeaveInsert);
                }
                if let Some(id) = self.pi.transcript {
                    self.focus_buffer_window(id);
                }
                Some(None)
            }
            _ => None,
        }
    }

    fn send_pi_prompt(&mut self) -> Option<Effect> {
        if self.pi.state == State::Disconnected {
            self.message = "Pi is disconnected; the draft was kept".into();
            return None;
        }
        if self.pi.state != State::Idle || self.pi.submission.is_some() {
            self.message = "Hold until idle: the draft was kept; press Ctrl-y when ready".into();
            return None;
        }
        self.cancel_search();
        self.modal.cancel_pending();
        if self.modal.mode() != Mode::Normal {
            self.execute(Command::LeaveInsert);
        }
        let text = self.document.snapshot().to_string();
        if text.trim().is_empty() {
            return None;
        }
        self.pi.submission = Some(Submission::Buffer(
            self.active_document_id(),
            self.document.revision(),
        ));
        self.pi.state = State::Running;
        if let Some(id) = self.pi.transcript {
            self.focus_buffer_window(id);
        }
        Some(Effect::Pi(PiRequest::Send(text)))
    }

    pub(super) fn annotate_pi_selection(&mut self) {
        if matches!(
            self.pi.state,
            State::Disconnected | State::Closing | State::Switching
        ) || self.document.is_pi_draft()
        {
            self.message = "Open :pi and select text outside its draft".into();
            return;
        }
        self.quote_selection(Destination::Pi, self.pi_draft_text().len());
    }

    pub(super) fn append_pi_annotation(&mut self, quote: &str) {
        if matches!(
            self.pi.state,
            State::Disconnected | State::Closing | State::Switching
        ) {
            self.message = "Pi session changed; annotation canceled".into();
            return;
        }
        let mut draft = self.pi_draft_text();
        if !draft.is_empty() {
            draft.push_str("\n\n");
        }
        draft.push_str(quote);
        if draft.len() > pi::MAX_DRAFT_BYTES {
            self.message = "Annotation does not fit the Pi draft".into();
            return;
        }
        let id = self.pi_draft_buffer();
        self.update_pi_buffer(id, Document::from_pi_draft(&draft), true);
        self.take_selection();
        self.message = "Annotation added to the Pi draft; nothing sent".into();
    }

    pub fn finish_pi(&mut self, update: PiUpdate) -> Option<PiRequest> {
        if update.generation != self.pi.generation {
            return None;
        }
        match update.event {
            PiEvent::View(document) => {
                self.pi.cached = Some(document);
                self.flush_pi_view();
            }
            PiEvent::Ready if self.pi.state != State::Switching => self.pi.state = State::Idle,
            PiEvent::Busy if self.pi.state != State::Switching => {
                self.pi.state = State::Running;
                self.pi.quit = None;
            }
            PiEvent::Ready | PiEvent::Busy => {}
            PiEvent::Model(model) => self.pi.model = model,
            PiEvent::SessionFile(path) => self.identify_pi_draft(path),
            PiEvent::SessionInfo { name, thinking } => {
                self.pi.session_name = name;
                self.pi.thinking = thinking;
            }
            PiEvent::SessionStats(stats) => self.pi.stats = stats,
            PiEvent::Models(result) => {
                self.pi.models_pending = false;
                self.finish_pi_models_picker(update.generation, result);
            }
            PiEvent::Accepted => {
                self.pi.submitted = true;
                if let Some(path) = self.pi.session_file.take() {
                    self.identify_pi_draft(path);
                }
                match self.pi.submission.take() {
                    Some(Submission::Parked) => self.pi.parked_draft.clear(),
                    Some(Submission::Buffer(id, revision))
                        if self
                            .document_by_id(id)
                            .is_some_and(|doc| doc.revision() == revision) =>
                    {
                        self.update_pi_buffer(id, Document::from_pi_draft(""), true);
                    }
                    _ => {}
                }
            }
            PiEvent::Rejected(error) => {
                self.pi.submission = None;
                self.message = format!("Pi rejected the prompt: {error}. Draft kept.");
            }
            PiEvent::DispatchFailed(action) => {
                match action {
                    pi::PiAction::Send(_) => {
                        self.pi.submission = None;
                        self.pi.state = State::Idle;
                    }
                    pi::PiAction::Close | pi::PiAction::Switch(_) | pi::PiAction::Quit => {
                        self.pi.state = State::Idle;
                        self.pi.switch_draft = None;
                        self.pi.quit = None;
                    }
                    pi::PiAction::ListModels => {
                        self.pi.models_pending = false;
                        self.finish_pi_models_picker(
                            update.generation,
                            Err("Could not request the Pi model list".into()),
                        );
                    }
                    pi::PiAction::Name(_) => {
                        self.message = "Pi session could not be named; try again".into();
                        return None;
                    }
                    pi::PiAction::Tools(_) => {
                        self.message = "Pi tool display could not be changed; try again".into();
                        return None;
                    }
                    pi::PiAction::SetModel(_) | pi::PiAction::Abort | pi::PiAction::Shutdown => {}
                }
                self.message = "Pi command could not be sent; draft kept".into();
            }
            PiEvent::Notice(message) => self.message = message,
            PiEvent::SwitchRefused { reason, busy } => {
                self.pi.switch_draft = None;
                self.pi.state = if busy { State::Running } else { State::Idle };
                self.message = reason;
            }
            PiEvent::SwitchClosed(target) => {
                let original = self.pi.switch_draft.take();
                self.disconnect_pi();
                // The user can keep editing while the old process runs shutdown hooks.
                if original != Some(self.pi_draft_text()) {
                    self.message = "Pi switch canceled: the original session closed and your new draft was kept".into();
                } else {
                    return self.start_pi(target.directory, Some(target.session), false);
                }
            }
            PiEvent::Ended(error) => {
                let quit = self.pi.quit.is_some() && error.is_none();
                self.disconnect_pi();
                self.message =
                    error.unwrap_or_else(|| "Pi session closed; history stays in Pi".into());
                if quit {
                    self.quit_panes(false, true);
                }
            }
        }
        None
    }

    fn disconnect_pi(&mut self) {
        self.pi.state = State::Disconnected;
        self.pi.switch_draft = None;
        self.pi.model = None;
        self.pi.session_name = None;
        self.pi.thinking = None;
        self.pi.stats = None;
        self.pi.submission = None;
        self.pi.quit = None;
        if std::mem::take(&mut self.pi.models_pending) {
            self.finish_pi_models_picker(
                self.pi.generation,
                Err("Pi disconnected while listing models".into()),
            );
        }
    }

    pub fn flush_pi_view(&mut self) {
        let focused = self.document.is_pi();
        if focused
            && (self.modal.mode() != Mode::Normal
                || self.picker.is_some()
                || self.prompt.is_some()
                || self.quickfix_focused())
        {
            return;
        }
        let Some(document) = self.pi.cached.take() else {
            return;
        };
        let reset = std::mem::take(&mut self.pi.reset_transcript);
        if let Some(id) = self
            .pi
            .transcript
            .filter(|&id| self.document_by_id(id).is_some())
        {
            if !reset
                && self.document_by_id(id).is_some_and(|old| {
                    old.snapshot() == document.snapshot()
                        && old.rendered_markdown() == document.rendered_markdown()
                })
            {
                return;
            }
            self.update_pi_buffer(id, *document, reset);
        } else {
            self.pi.transcript = Some(self.register_open_document(*document, false).0);
        }
    }

    fn update_pi_buffer(&mut self, id: DocumentId, mut next: Document, reset: bool) {
        let active = id == self.active_document_id();
        let old = if active {
            &self.document
        } else {
            let Some(slot) = self.panes.documents.get(&id) else {
                return;
            };
            &slot.document
        };
        let folding = old
            .rendered_markdown()
            .zip(next.rendered_markdown())
            .is_some_and(|(old, next)| old.pi_tool_layout != next.pi_tool_layout);
        let viewports: Vec<_> = if old.is_pi() && self.panes.layout_known {
            self.panes
                .areas()
                .into_iter()
                .filter_map(|(pane, area)| {
                    if self.pane_document_id(pane) != Some(id) || area.height == 0 {
                        return None;
                    }
                    let view = if pane == self.active_pane() {
                        &self.view
                    } else {
                        &self.panes.views.get(&pane)?.view
                    };
                    let width = crate::workspace::viewport::text_width(old, area.width);
                    let last = old.line_count() - 1;
                    let height = usize::from(area.height);
                    if width == 0 {
                        return None;
                    }
                    let wraps = self.pane_wraps(pane);
                    let (at_tail, caret_row) = if wraps {
                        let measure = |layout: &crate::workspace::wrap::Layout| {
                            (
                                layout
                                    .rows
                                    .last()
                                    .is_some_and(|row| row.start.line == last && row.last),
                                Some(layout.caret_row),
                            )
                        };
                        view.prepared_wrap(old, id, area).map_or_else(
                            || measure(&view.wrapped_rows(old, width, height, 0, true)),
                            measure,
                        )
                    } else {
                        (
                            last.checked_sub(view.top_line)
                                .is_some_and(|row| row < height),
                            old.line_of(view.cursor)
                                .checked_sub(view.top_line)
                                .filter(|&row| row < height),
                        )
                    };
                    Some((
                        pane,
                        PiViewport {
                            follows_tail: at_tail,
                            caret_row,
                            width: area.width,
                            wraps,
                        },
                    ))
                })
                .collect()
        } else {
            Vec::new()
        };
        next.resume_after_revision(old.revision());
        let position = |pos: Position, viewport: Option<PiViewport>| {
            if reset {
                return Position::default();
            }
            if folding {
                let mut mapped = position_after_pi_fold(pos, old, &next);
                if let Some(PiViewport {
                    caret_row: Some(row),
                    width,
                    wraps,
                    ..
                }) = viewport
                {
                    let width = crate::workspace::viewport::text_width(&next, width);
                    if wraps && width > 0 {
                        let top = crate::workspace::wrap::top_for(&next, mapped.cursor, width, row);
                        mapped.top_line = top.line;
                        mapped.wrap_top = Some(top);
                    } else if !wraps {
                        mapped.top_line = next.line_of(mapped.cursor).saturating_sub(row);
                    }
                }
                return mapped;
            }
            let mut mapped = position_after_render(pos, old, &next);
            if mapped.top_line == pos.top_line {
                mapped.wrap_top = pos.wrap_top;
            }
            let anchored = old.rendered_markdown().and_then(|markdown| {
                let line = old.line_start(old.line_of(pos.cursor));
                let index = markdown
                    .pi_folds
                    .binary_search_by_key(&line, |&(offset, _)| offset)
                    .ok()?;
                let key = markdown.pi_folds[index].1;
                next.rendered_markdown()?
                    .pi_folds
                    .iter()
                    .find(|&&(_, candidate)| candidate == key)
            });
            if let Some(&(offset, _)) = anchored {
                mapped.cursor = offset;
            } else if viewport.is_some_and(|viewport| viewport.follows_tail) {
                mapped.cursor = super::normal_offset(&next, next.line_end(next.line_count() - 1));
            }
            mapped
        };
        let viewport_for = |id| {
            viewports
                .iter()
                .find(|(pane, _)| *pane == id)
                .map(|&(_, viewport)| viewport)
        };
        for (&pane, stored) in self
            .panes
            .views
            .iter_mut()
            .filter(|(_, stored)| stored.document == id)
        {
            stored.view = DocumentView::from(position((&stored.view).into(), viewport_for(pane)));
        }
        if active {
            self.view = DocumentView::from(position(
                (&self.view).into(),
                viewport_for(self.active_pane()),
            ));
            self.document = next;
            self.prepare_active_viewport();
        } else {
            let parked = self
                .panes
                .documents
                .get(&id)
                .map(|slot| position(slot.position, None));
            if let Some(position) = parked
                && let Some(slot) = self.panes.documents.get_mut(&id)
            {
                slot.position = position;
                slot.document = next;
            }
        }
    }

    pub(crate) fn pi_model(&self) -> Option<&pi::PiModel> {
        self.pi.model.as_ref()
    }

    pub(crate) fn pi_session_stats(&self) -> Option<&pi::PiSessionStats> {
        self.pi.stats.as_ref()
    }

    pub(crate) fn pi_session_name(&self) -> Option<&str> {
        self.pi.session_name.as_deref()
    }

    pub(crate) fn pi_thinking(&self) -> Option<&str> {
        self.pi.thinking.as_deref()
    }

    pub(crate) fn pi_draft_hint(&self) -> &'static str {
        match self.pi.state {
            State::Running | State::Starting => "Hold until idle",
            State::Idle if self.pi.submission.is_none() => "Ctrl-y sends",
            State::Disconnected => "Disconnected",
            _ => "Draft held",
        }
    }

    pub(super) fn pi_running(&self) -> bool {
        matches!(
            self.pi.state,
            State::Starting | State::Running | State::Closing | State::Switching
        )
    }

    pub(super) fn begin_pi_quit(&mut self) -> bool {
        if self.pi.state != State::Idle {
            return false;
        }
        self.pi.state = State::Closing;
        self.pi.quit = Some(Quit::Requested);
        true
    }

    pub fn take_pi_quit_request(&mut self) -> Option<PiRequest> {
        if self.pi.quit != Some(Quit::Requested) {
            return None;
        }
        self.pi.quit = Some(Quit::Sent);
        Some(PiRequest::Quit)
    }
}

// A line number is not an anchor: folding an earlier tool can insert or remove
// arbitrary screen rows without changing the message the reader is on.
fn position_after_pi_fold(position: Position, old: &Document, next: &Document) -> Position {
    let (Some(old_markdown), Some(next_markdown)) =
        (old.rendered_markdown(), next.rendered_markdown())
    else {
        return position_after_render(position, old, next);
    };
    let old_blocks = &old_markdown.pi_blocks;
    let new_blocks = &next_markdown.pi_blocks;
    let remap = |offset: usize| {
        let index = old_blocks
            .partition_point(|&(start, _)| start <= offset)
            .checked_sub(1)?;
        let (old_start, block) = old_blocks[index];
        let exact = new_blocks
            .iter()
            .position(|&(_, candidate)| block == candidate);
        let target = exact.or_else(|| {
            new_blocks
                .iter()
                .position(|&(_, candidate)| match (block, candidate) {
                    (PiBlock::Tool { turn, .. }, PiBlock::Summary(group))
                    | (PiBlock::Summary(group), PiBlock::Tool { turn, .. }) => turn == group,
                    _ => false,
                })
        })?;
        let start = new_blocks[target].0;
        match block {
            PiBlock::Tool { foldable: true, .. } | PiBlock::Summary(_) => Some(start),
            _ if exact.is_none() => Some(start),
            _ => {
                let end = new_blocks
                    .get(target + 1)
                    .map_or(next.len(), |&(start, _)| start);
                Some(start + (offset - old_start).min(end.saturating_sub(start + 1)))
            }
        }
    };
    let mut anchor = MarkdownPosition::remember(position, old);
    let fallback = position_after_render(position, old, next);
    anchor.cursor = super::normal_offset(next, remap(anchor.cursor).unwrap_or(fallback.cursor));
    anchor.top = remap(anchor.top).unwrap_or_else(|| next.line_start(fallback.top_line));
    anchor.restore(next)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::rendered_markdown::{render_conversation, render_pi_sections};

    #[test]
    fn switching_tool_display_keeps_wrapped_prose_position_and_document_column() {
        let reply = format!(
            "{}target 🦀 column {}",
            "wrapped prose ".repeat(12),
            "later prose ".repeat(20)
        );
        let tool = PiBlock::Tool {
            key: 33,
            turn: 32,
            foldable: true,
        };
        let render = |generation, block, contents| {
            render_pi_sections(
                [
                    (Some(PiBlock::Message(32)), "the first question"),
                    (Some(block), contents),
                    (Some(PiBlock::Message(64)), reply.as_str()),
                ],
                generation,
            )
            .unwrap()
        };
        let tool_text = format!("Tool header\n\n{}", "output row\n\n".repeat(30));
        let mut w = Workspace::new(render(0, tool, &tool_text));
        w.layout_panes(42, 9);
        let target =
            |document: &Document| document.snapshot().to_string().find("🦀 column").unwrap();
        w.view.cursor = target(&w.document);
        w.prepare_active_viewport();
        let row = |w: &Workspace| {
            w.view
                .prepared_wrap(&w.document, w.active_document_id(), w.active_pane_area())
                .unwrap()
                .caret_row
        };
        let before = row(&w);
        w.update_pi_buffer(
            w.active_document_id(),
            render(1, PiBlock::Summary(32), "Summary"),
            false,
        );
        assert_eq!(w.view.cursor, target(&w.document));
        assert_eq!(row(&w), before);
        w.update_pi_buffer(w.active_document_id(), render(2, tool, "Short tool"), false);
        assert_eq!(w.view.cursor, target(&w.document));
        assert_eq!(row(&w), before);
    }

    #[test]
    fn tool_details_land_on_header_or_summary_and_summary_opens_at_first_tool() {
        let tool = PiBlock::Tool {
            key: 33,
            turn: 32,
            foldable: true,
        };
        let other_tool = PiBlock::Tool {
            key: 65,
            turn: 64,
            foldable: true,
        };
        let render = |generation, block, contents| {
            render_pi_sections(
                [
                    (Some(other_tool), "Unrelated tool"),
                    (Some(PiBlock::Message(32)), "question"),
                    (Some(block), contents),
                    (Some(PiBlock::Message(96)), "answer"),
                ],
                generation,
            )
            .unwrap()
        };
        let mut w = Workspace::new(render(0, tool, "Tool header\n\nLong output after header"));
        w.layout_panes(100, 25); // Tail visible; this must not follow it on a fold.
        w.view.cursor = w
            .document
            .snapshot()
            .to_string()
            .find("after header")
            .unwrap();
        w.update_pi_buffer(w.active_document_id(), render(1, tool, "Short tool"), false);
        assert_eq!(
            w.document.snapshot().to_string().find("Short tool"),
            Some(w.view.cursor)
        );
        w.update_pi_buffer(
            w.active_document_id(),
            render(2, PiBlock::Summary(32), "Correct summary"),
            false,
        );
        assert_eq!(
            w.document.snapshot().to_string().find("Correct summary"),
            Some(w.view.cursor)
        );
        w.update_pi_buffer(
            w.active_document_id(),
            render(3, tool, "First tool for this turn"),
            false,
        );
        assert_eq!(
            w.document
                .snapshot()
                .to_string()
                .find("First tool for this turn"),
            Some(w.view.cursor)
        );
    }

    #[test]
    fn follows_visible_tail_without_requiring_caret_on_last_line() {
        let mut w = Workspace::new(render_conversation(["# Old\n\nLast message"]).unwrap());
        w.layout_panes(48, 8);
        assert_eq!(w.view.cursor, 0);
        let next = render_conversation(["# Old\n\nLast message", "new reply ".repeat(90).as_str()])
            .unwrap();
        w.update_pi_buffer(w.active_document_id(), next, false);
        let last = w.document.line_count() - 1;
        assert_eq!(
            w.view.cursor,
            super::super::normal_offset(&w.document, w.document.line_end(last))
        );
        let layout = w
            .view
            .prepared_wrap(&w.document, w.active_document_id(), w.active_pane_area())
            .unwrap();
        assert!(
            layout
                .rows
                .last()
                .is_some_and(|row| row.start.line == last && row.last)
        );
    }

    #[test]
    fn keeps_scrollback_when_only_the_start_of_the_last_wrapped_line_is_visible() {
        let body = "wrapping words ".repeat(100);
        let mut w = Workspace::new(render_conversation([&*body]).unwrap());
        w.layout_panes(40, 8);
        assert_eq!(w.document.line_count(), 1);
        let before = w.view.wrap_top;
        let next = render_conversation([&*body, "new reply"]).unwrap();
        w.update_pi_buffer(w.active_document_id(), next, false);
        assert_eq!(w.view.cursor, 0);
        assert!(w.view.wrap_top == before);
        let layout = w
            .view
            .prepared_wrap(&w.document, w.active_document_id(), w.active_pane_area())
            .unwrap();
        assert!(layout.rows.iter().all(|row| row.start.line == 0));

        w.handle(Input::Char('G'));
        w.handle(Input::Char('$'));
        let next = render_conversation([&*body, "new reply", "resumed following"]).unwrap();
        w.update_pi_buffer(w.active_document_id(), next, false);
        assert_eq!(
            w.document.line_of(w.view.cursor),
            w.document.line_count() - 1
        );
    }
}
