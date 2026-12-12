//! Den owns focus and drafts; the Pi subprocess owns the conversation.
use crate::{
    document::{Document, rendered_markdown::PiBlock},
    editing::{
        Command, Input, Mode, Placement,
        panes::{Axis, PiCommand},
        registers::RegisterValue,
    },
    workspace::{
        DocumentId, DocumentView, Effect, Routing, Workspace,
        pi::{self, PiEvent, PiRequest, PiResume, PiUpdate},
    },
};

use super::{
    MarkdownPosition, PaneId, Position,
    agent_draft::{AgentChoice, Destination},
    position_after_render,
    tabs::TabId,
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

mod annotations;
mod commands;
mod controls;
mod delivery;
pub(super) mod file_reference;
pub(in crate::workspace) mod history;
mod navigation;
mod questions;
mod queue;
mod session_info;
mod stash;

pub(crate) use delivery::PiQueueKind;
use delivery::{Delivery, PiQueueRow, draft_document, draft_snapshot, empty_draft};

pub(crate) use questions::PiQuestionView;
pub(crate) use queue::{PiQueuePanel, PiQueueRowLabel};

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
    directory: Option<PathBuf>,
    transcript: Option<DocumentId>,
    cached: Option<Box<Document>>,
    tab: Option<TabId>,
    reading_pane: Option<PaneId>,
    interaction: questions::Interaction,
    commands: commands::Catalog,
    annotation: Option<Box<annotations::AnnotationOverlay>>,
    reset_transcript: bool,
    result: Option<DocumentId>,
    draft: Option<DocumentId>,
    parked_draft: Option<RegisterValue>,
    draft_key: Option<DraftKey>,
    held: BTreeMap<DraftKey, RegisterValue>,
    switch_draft: Option<RegisterValue>,
    session_file: Option<PathBuf>,
    history: history::History,
    submitted: bool,
    submission: Option<Submission>,
    submission_snapshot: Option<(PiQueueRow, bool)>,
    delivery: Delivery,
    queue: queue::Queue,
    quit: Option<Quit>,
    models_pending: bool,
    thinking_pending: bool,
    selection_epoch: u64,
    model: Option<pi::PiModel>,
    session_id: Option<String>,
    session_info: Option<DocumentId>,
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
            PiCommand::Commands => return self.start_pi_commands(),
            PiCommand::ToggleThinking => return self.toggle_pi_thinking(),
            PiCommand::Find => {
                self.find_pi_exchange();
                return None;
            }
            PiCommand::Queue => {
                self.toggle_pi_queue();
                return None;
            }
            PiCommand::History(action) => return self.pi_history_command(action),
            PiCommand::Question => {
                self.show_pi_question();
                return None;
            }
            PiCommand::SessionInfo => {
                self.show_pi_session_info();
                return None;
            }
            PiCommand::Sessions => {
                let directory = self.pi_directory()?;
                return self.start_pi_sessions_picker(directory);
            }
            PiCommand::Rename => {
                self.seed_pi_rename(None);
                return None;
            }
            PiCommand::New => return self.pi_control(pi::PiControl::New),
            PiCommand::Thinking => return self.pi_control(pi::PiControl::ListThinking),
            PiCommand::CycleThinking => return self.pi_control(pi::PiControl::CycleThinking),
            PiCommand::CycleModel => return self.pi_control(pi::PiControl::CycleModel),
            PiCommand::Name(name) => {
                if name.is_empty() || name.len() > 256 || name.chars().any(char::is_control) {
                    self.message =
                        "Use :piname NAME (up to 256 bytes, no control characters)".into();
                    return None;
                }
                if !self.pi_can_change_settings() {
                    self.message = "Attach an idle Pi session to name it".into();
                    return None;
                }
                PiRequest::Name(name)
            }
            PiCommand::Model => {
                if !self.pi_can_change_settings() {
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
            PiCommand::Compact(instructions) => {
                return self.schedule_pi_compaction(instructions).map(Effect::Pi);
            }
            PiCommand::Close if self.pi_can_close() => {
                if self.has_pi_draft() {
                    self.renew_confirmation();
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
            PiCommand::PasteImage => {
                return self.attach_pi_image(crate::workspace::ImageSource::Clipboard);
            }
            PiCommand::AttachImage(path) => {
                return self.attach_pi_image(crate::workspace::ImageSource::File(path));
            }
            PiCommand::ChooseImage => {
                self.choose_pi_attachment();
                return None;
            }
            PiCommand::Annotate => return None,
            PiCommand::Stash => {
                self.stash_pi_draft();
                return None;
            }
        };
        Some(Effect::Pi(request))
    }

    pub(super) fn select_pi_model(&mut self, epoch: u64, model: &pi::PiModel) -> Option<Effect> {
        if self.pi.selection_epoch != epoch || !self.pi_can_change_settings() {
            self.message = "Pi session changed or is working; model unchanged".into();
            return None;
        }
        Some(Effect::Pi(PiRequest::SetModel(model.clone())))
    }

    pub(in crate::workspace) fn change_pi_tools(&mut self, key: Option<u64>) -> Option<Effect> {
        if self.pi_history_focused() {
            self.change_pi_history_display(pi::transcript::SavedDisplay::Tools(key));
            return None;
        }
        if matches!(
            self.pi.state,
            State::Disconnected | State::Closing | State::Switching
        ) {
            self.message = "Attach a Pi session to change tool display".into();
            return None;
        }
        if key.is_some() {
            self.view.pi_reading = true;
        }
        Some(Effect::Pi(PiRequest::Tools(key)))
    }

    fn open_pi(&mut self, session: Option<String>) -> Option<Effect> {
        let attached = self.pi.state != State::Disconnected;
        if attached && session.is_none() {
            self.focus_pi_draft();
            return None;
        }
        if attached && !self.pi_can_close() {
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
                if self.is_pi_tab() {
                    self.focus_pi_draft();
                }
                self.pi.switch_draft = Some(self.pi_draft_value());
                self.pi.state = State::Switching;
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
        if focus {
            if !self.show_pi_transcript() {
                self.pi.cached = None;
                return None;
            }
        } else {
            self.flush_pi_view();
        }
        self.pi.generation = self.pi.generation.wrapping_add(1);
        self.pi.selection_epoch = self.pi.selection_epoch.wrapping_add(1);
        self.pi.state = State::Starting;
        // On resume Pi resolves IDs and uses the saved cwd, not the spawn cwd.
        self.pi.directory = session.is_none().then(|| directory.clone());
        if let Some(key) = self.pi.draft_key.take()
            && self.has_pi_draft()
        {
            self.pi.held.insert(key, self.pi_draft_value());
        }
        let key = DraftKey::requested(&directory, session.as_deref());
        let draft = self.pi.held.remove(&key).unwrap_or_else(empty_draft);
        self.pi.draft_key = Some(key);
        self.pi.session_file = None;
        self.pi.submitted = false;
        // Never allow undo to cross a conversation boundary.
        if self.pi.draft == Some(self.active_document_id()) {
            self.leave_pi_view_editing();
        }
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

    pub(in crate::workspace) fn attached_pi_generation(&self) -> Option<u64> {
        matches!(
            self.pi.state,
            State::Starting | State::Idle | State::Running
        )
        .then_some(self.pi.generation)
    }

    pub(in crate::workspace) fn attached_pi_directory(&self) -> Option<&Path> {
        self.attached_pi_generation()?;
        self.pi.directory.as_deref()
    }

    fn pi_directory(&mut self) -> Option<std::path::PathBuf> {
        let directory = self.project_facts().pi_project_directory();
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

    pub(crate) fn is_pi_tab(&self) -> bool {
        self.pi.tab == Some(self.active_tab_id())
    }

    fn focus_pi_window(&mut self, document: DocumentId) -> bool {
        if !self.is_pi_tab() {
            return false;
        }
        let Some(pane) = self
            .panes
            .ids()
            .into_iter()
            .find(|&pane| self.pane_document_id(pane) == Some(document))
        else {
            return false;
        };
        self.leave_quickfix_window();
        if pane != self.active_pane() {
            self.focus_existing_pane(pane);
        }
        true
    }

    fn show_pi_transcript(&mut self) -> bool {
        self.flush_pi_view();
        let Some(id) = self
            .pi
            .transcript
            .filter(|&id| self.document_by_id(id).is_some())
        else {
            self.message = "No Pi transcript available; open :pi".into();
            return false;
        };
        if let Some(tab) = self.pi.tab
            && self.focus_tab(tab)
        {
            if !self.focus_pi_window(id) && !self.restore_pi_reading_pane(id) {
                return false;
            }
            self.pi.reading_pane = Some(self.active_pane());
            return true;
        }
        let reuse = self.document.is_empty()
            && !self.document.is_dirty()
            && self.document.path().is_none()
            && self.document.read_only_reason().is_none()
            && !self.document.is_pi_draft()
            && self.pane_count() == 1;
        if reuse {
            self.switch_window_buffer(id);
        } else if self.can_add_tab() {
            self.open_tab_for(id);
        } else {
            return false;
        }
        self.pi.tab = Some(self.active_tab_id());
        self.pi.reading_pane = Some(self.active_pane());
        true
    }

    fn restore_pi_reading_pane(&mut self, transcript: DocumentId) -> bool {
        self.leave_quickfix_window();
        let windows = self.panes.ids();
        let active = self.active_pane();
        let can_show = |&pane: &PaneId| self.pane_document_id(pane) != self.pi.draft;
        let pane = self
            .pi
            .reading_pane
            .filter(|pane| windows.contains(pane))
            .filter(can_show)
            .or_else(|| can_show(&active).then_some(active))
            .or_else(|| windows.into_iter().find(can_show));
        if let Some(pane) = pane {
            if pane != self.active_pane() {
                self.focus_existing_pane(pane);
            }
            self.switch_window_buffer(transcript);
        } else {
            // The reader was closed manually. Reopen it without replacing the draft.
            let Some(tree) = self.panes.split_tree(Axis::Rows) else {
                self.message =
                    "Resize the Pi window to show the transcript next to the draft".into();
                return false;
            };
            let position = self.panes.documents[&transcript].position;
            self.split_pane(tree, transcript, position.into());
        }
        true
    }

    fn open_pi_reading_snapshot(&mut self, id: DocumentId) {
        if self.is_pi_tab() {
            self.pi.reading_pane = Some(self.active_pane());
        }
        self.switch_window_buffer(id);
    }

    fn focus_pi_draft(&mut self) -> bool {
        if let Some(tab) = self.pi.tab
            && self.focus_tab(tab)
            && let Some(id) = self.pi.draft
            && self.focus_pi_window(id)
        {
            return true;
        }
        if !self.show_pi_transcript() {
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
        let draft = draft_document(&self.pi.parked_draft.take().unwrap_or_else(empty_draft));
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
        if !self.pi_can_close() {
            self.message = "Pi is no longer idle; draft kept".into();
            return None;
        }
        if discard {
            self.replace_pi_draft(empty_draft());
        }
        self.pi.state = State::Closing;
        Some(Effect::Pi(PiRequest::Close))
    }

    fn replace_pi_draft(&mut self, value: RegisterValue) {
        if let Some(id) = self.pi.draft {
            self.update_pi_buffer(id, draft_document(&value), true);
        } else {
            self.pi.parked_draft = Some(value);
        }
    }

    // Pi resolves IDs (including prefixes) to native paths. A fresh chat has
    // no resumable file until a prompt has been accepted.
    fn identify_pi_draft(&mut self, path: PathBuf) {
        if self
            .pi
            .session_file
            .as_ref()
            .is_some_and(|previous| previous != &path)
        {
            self.retire_pi_session_views();
        }
        self.pi.session_file = Some(path.clone());
        let key = DraftKey::File(path);
        // A fresh in-process session has no previous draft to restore.
        if self.pi.draft_key.is_none() {
            self.pi.draft_key = Some(key);
            return;
        }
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
        self.has_pi_draft() || !self.pi.held.is_empty() || !self.pi.delivery.recovery.is_empty()
    }

    fn has_pi_draft(&self) -> bool {
        self.pi_draft_len() != 0
    }

    fn pi_draft_len(&self) -> usize {
        self.pi
            .draft
            .and_then(|id| self.document_by_id(id))
            .map_or_else(
                || {
                    self.pi
                        .parked_draft
                        .as_ref()
                        .map_or(0, |value| value.text().len())
                },
                Document::len,
            )
    }

    fn pi_draft_value(&self) -> RegisterValue {
        self.pi
            .draft
            .and_then(|id| self.document_by_id(id))
            .map_or_else(
                || self.pi.parked_draft.clone().unwrap_or_else(empty_draft),
                draft_snapshot,
            )
    }

    fn pi_draft_text(&self) -> String {
        self.pi_draft_value().text().to_owned()
    }

    pub(super) fn park_pi_document(&mut self, id: DocumentId, document: Document) {
        if document.is_pi_draft() {
            if self.pi.submission == Some(Submission::Buffer(id, document.revision())) {
                self.pi.submission = Some(Submission::Parked);
            }
            self.pi.draft = None;
            self.pi.parked_draft = Some(draft_snapshot(&document));
        } else if self.pi.transcript == Some(id) {
            self.pi.transcript = None;
            if self.pi.cached.is_none() {
                self.pi.cached = Some(Box::new(document));
            }
        }
    }

    pub(in crate::workspace) fn pi_draft_input(&mut self, input: &Input) -> Routing {
        if !self.document.is_pi_draft() {
            return Routing::PassThrough;
        }
        match input {
            Input::Control('y' | '\r') => Routing::handled(self.send_pi_prompt(false)),
            Input::Control('g') => Routing::handled(self.send_pi_prompt(true)),
            Input::Control('c') => {
                self.modal.cancel_pending();
                if self.modal.mode() != Mode::Normal {
                    self.execute(Command::LeaveInsert);
                }
                self.show_pi_transcript();
                Routing::Handled
            }
            _ => Routing::PassThrough,
        }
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
        self.quote_selection(
            Destination::Pi {
                generation: self.pi.generation,
            },
            self.pi_draft_len(),
        );
    }

    pub fn finish_pi(&mut self, update: PiUpdate) -> Option<PiRequest> {
        if update.generation != self.pi.generation || self.pi.state == State::Disconnected {
            return None;
        }
        match update.event {
            PiEvent::View(document) => {
                self.pi.cached = Some(document);
                self.flush_pi_view();
            }
            PiEvent::Ready => {
                self.pi_ready();
                self.pi.interaction.retry = None;
                return self.next_pi_delivery();
            }
            PiEvent::Busy if self.pi.state != State::Switching => {
                self.pi.state = State::Running;
                self.pi.quit = None;
            }
            PiEvent::Busy => {}
            PiEvent::Model(model) => self.pi.model = model,
            PiEvent::SessionFile(path) => self.identify_pi_draft(path),
            PiEvent::SessionWorkingDirectory(path) => self.pi.directory = Some(path),
            PiEvent::HistoryLeaf { request, result } => {
                self.finish_pi_history_leaf(request, result)
            }
            PiEvent::SessionInfo { id, name, thinking } => {
                self.pi.session_id = id;
                self.pi.session_name = name;
                self.pi.thinking = thinking;
                return self.discover_pi_commands_on_attach();
            }
            PiEvent::Commands { request, result } => {
                self.finish_pi_command_discovery(request, result)
            }
            PiEvent::SessionStats(stats) => self.pi.stats = stats,
            PiEvent::Models(result) => {
                self.pi.models_pending = false;
                self.finish_pi_models_picker(self.pi.selection_epoch, result);
            }
            PiEvent::ThinkingLevels(result) => self.finish_pi_thinking(result),
            PiEvent::FreshSession { previous_file } => {
                self.finish_pi_fresh_session(previous_file);
                self.update_pi_commands_picker();
            }
            PiEvent::Queue {
                steering,
                follow_up,
            } => self.pi.delivery.remote(steering, follow_up),
            PiEvent::Delivered { id, result } => self.complete_pi_submission(Some(id), result),
            PiEvent::FollowUpDeferred(id) => self.pi_follow_up_deferred(id),
            PiEvent::CompactChecked { id, result } => {
                return self
                    .pi_compact_checked(id, result)
                    .or_else(|| self.next_pi_delivery());
            }
            PiEvent::CompactDeferred(id) => self.pi_compact_deferred(id),
            PiEvent::CompactFinished { id, result } => self.pi_compact_finished(id, result),
            PiEvent::ContextCompacted {
                estimated,
                window,
                automatic,
            } => self.pi_context_compacted(estimated, window, automatic),
            PiEvent::Accepted => self.complete_pi_submission(None, Ok(())),
            PiEvent::Rejected(error) => self.complete_pi_submission(None, Err(error)),
            PiEvent::DispatchFailed(action) => {
                match action {
                    pi::PiAction::Deliver(delivery) => {
                        self.complete_pi_submission(
                            Some(delivery.id),
                            Err("Pi could not receive the request".into()),
                        );
                        if delivery.kind != pi::PiDeliveryKind::Steer {
                            self.pi_ready();
                        }
                        return self.next_pi_delivery();
                    }
                    pi::PiAction::CompactCheck { id, .. } => {
                        self.pi_compact_checked(
                            id,
                            Err("Pi could not receive the idle check".into()),
                        );
                        return self.next_pi_delivery();
                    }
                    pi::PiAction::Compact { id, .. } => {
                        self.pi_compact_finished(
                            id,
                            Err("Pi could not receive the request".into()),
                        );
                        self.pi_ready();
                        return self.next_pi_delivery();
                    }
                    pi::PiAction::Send(_) => {
                        self.complete_pi_submission(
                            None,
                            Err("Pi could not receive the request".into()),
                        );
                        self.pi_ready();
                        return self.next_pi_delivery();
                    }
                    pi::PiAction::Close | pi::PiAction::Switch(_) | pi::PiAction::Quit => {
                        self.pi.state = State::Idle;
                        self.pi.switch_draft = None;
                        self.pi.quit = None;
                    }
                    pi::PiAction::ListModels => {
                        self.pi.models_pending = false;
                        self.finish_pi_models_picker(
                            self.pi.selection_epoch,
                            Err("Could not request the Pi model list".into()),
                        );
                    }
                    pi::PiAction::Control(control) => {
                        self.pi_control_dispatch_failed(control);
                        return None;
                    }
                    pi::PiAction::Name(_) => {
                        self.message = "Pi session could not be named; try again".into();
                        return None;
                    }
                    pi::PiAction::DiscoverCommands(request) => {
                        self.finish_pi_command_discovery(
                            request,
                            Err("Pi could not receive the request".into()),
                        );
                        return None;
                    }
                    pi::PiAction::HistoryLeaf { request, .. } => {
                        self.finish_pi_history_leaf(
                            request,
                            Err("Pi could not receive the request".into()),
                        );
                        return None;
                    }
                    pi::PiAction::Tools(_) | pi::PiAction::ToggleThinking => {
                        self.message =
                            "Pi transcript display could not be changed; try again".into();
                        return None;
                    }
                    pi::PiAction::Reply(reply) => {
                        self.pi_reply_dispatch_failed(reply);
                        return None;
                    }
                    pi::PiAction::SetModel(_) | pi::PiAction::Abort | pi::PiAction::Shutdown => {}
                }
                self.message = "Pi command could not be sent; draft kept".into();
            }
            PiEvent::Notice(message) => self.message = message,
            PiEvent::Feedback { level, message } => self.pi_feedback(level, message),
            PiEvent::ExtensionStatus { key, text } => self.pi.interaction.set_status(key, text),
            PiEvent::Retry {
                active,
                level,
                message,
            } => {
                let retrying = active.is_some();
                self.pi.interaction.retry = active;
                if retrying {
                    self.record_pi_feedback(level, &message);
                } else {
                    self.pi_feedback(level, message);
                }
            }
            PiEvent::Question(question) if self.pi.state != State::Disconnected => {
                self.receive_pi_question(question)
            }
            PiEvent::Question(_) => {}
            PiEvent::QuestionClosed {
                sequence,
                timed_out,
            } => self.close_pi_question(sequence, timed_out),
            PiEvent::CloseRefused { reason, busy } => {
                self.pi.state = if busy { State::Running } else { State::Idle };
                self.pi.quit = None;
                self.message = reason;
            }
            PiEvent::SwitchRefused { reason, busy } => {
                self.pi.switch_draft = None;
                self.pi.state = if busy { State::Running } else { State::Idle };
                self.message = reason;
            }
            PiEvent::SwitchClosed(target) => {
                let original = self.pi.switch_draft.take();
                self.disconnect_pi();
                // The user can keep editing while the old process runs shutdown hooks.
                if original != Some(self.pi_draft_value()) {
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

    fn retire_pi_session_views(&mut self) {
        self.retire_pi_history();
        if let Some(id) = self.pi.result.take() {
            self.retire_pi_snapshot(id);
        }
        if let Some(id) = self.pi.session_info.take() {
            self.retire_pi_snapshot(id);
        }
    }

    fn retire_pi_snapshot(&mut self, id: DocumentId) {
        let focused = self.active_document_id() == id;
        if focused {
            self.leave_pi_view_editing();
        }
        // If the live buffer was explicitly closed, recover its cached view only
        // when there is a snapshot window to refill.
        if self.pi.tab.is_some()
            && self.pi.transcript.is_none()
            && (focused || self.panes.tabs.parked_view_for(id).is_some())
        {
            self.flush_pi_view();
        }
        let replacement = self.pi.tab.zip(self.pi.transcript);
        let active = replacement
            .filter(|&(tab, _)| tab == self.active_tab_id())
            .map(|(_, document)| document);
        self.unload_buffer_in_active_tab(id, active);
        self.unload_buffer_in_parked_tabs(id, replacement);
        self.drop_parked_buffer(id);
    }

    fn leave_pi_view_editing(&mut self) {
        self.modal.cancel_pending();
        if matches!(self.modal.mode(), Mode::Insert | Mode::Visual(_)) {
            self.execute(Command::LeaveInsert);
        }
    }

    fn disconnect_pi(&mut self) {
        self.retire_pi_session_views();
        self.clear_pi_question();
        self.pi.interaction = questions::Interaction::default();
        self.pi.state = State::Disconnected;
        self.pi.commands = commands::Catalog::default();
        self.update_pi_commands_picker();
        self.pi.switch_draft = None;
        self.pi.model = None;
        self.pi.session_id = None;
        self.pi.session_name = None;
        self.pi.thinking = None;
        self.pi.stats = None;
        self.disconnect_pi_delivery();
        self.pi.quit = None;
        self.finish_pi_thinking(Err("Pi disconnected while listing thinking levels".into()));
        if std::mem::take(&mut self.pi.models_pending) {
            self.finish_pi_models_picker(
                self.pi.selection_epoch,
                Err("Pi disconnected while listing models".into()),
            );
        }
    }

    pub fn flush_pi_view(&mut self) {
        let focused = Some(self.active_document_id()) == self.pi.transcript;
        if focused
            && !self.pi.reset_transcript
            && (!self.modal.is_idle_normal()
                || self.picker.is_some()
                || self.prompt.is_some()
                || self.pi_question_input_sequence().is_some()
                || self.pi_history_waiting_here()
                || self.quickfix_focused())
        {
            return;
        }
        let Some(document) = self.pi.cached.take() else {
            return;
        };
        let reset = std::mem::take(&mut self.pi.reset_transcript);
        if focused && reset {
            self.dismiss_search_for_context_change();
            self.leave_pi_view_editing();
        }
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
                    let area = self.document_area(pane, area);
                    if self.pane_document_id(pane) != Some(id) || area.height == 0 {
                        return None;
                    }
                    let view = if pane == self.active_pane() {
                        &self.view
                    } else {
                        &self.panes.tabs.view(pane)?.view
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
                            follows_tail: at_tail && !view.pi_reading,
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
            let mut mapped = position_after_pi_render(pos, old, &next, folding);
            if folding {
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
        for (pane, window) in self.panes.tabs.windows_mut() {
            if let Some(stored) = window
                .parked
                .as_mut()
                .filter(|stored| stored.document == id)
            {
                stored.view =
                    DocumentView::from(position((&stored.view).into(), viewport_for(pane)));
            }
            if let Some(bookmark) = window.memory.markdown.get_mut(&id) {
                *bookmark =
                    MarkdownPosition::remember(position(bookmark.restore(old), None), &next);
            }
            if let Some(alternate) = window
                .memory
                .alternate
                .as_mut()
                .filter(|alternate| alternate.document == id)
            {
                alternate.position = position(alternate.position, None);
            }
        }
        if reset {
            self.panes.jumps.unload(id, old);
        } else if folding
            || old
                .rendered_markdown()
                .zip(next.rendered_markdown())
                .is_some_and(|(old, next)| old.pi_blocks != next.pi_blocks)
        {
            self.panes.jumps.translate(id, |cursor| {
                position(
                    Position {
                        cursor,
                        ..Position::default()
                    },
                    None,
                )
                .cursor
            });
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

    pub(in crate::workspace) fn active_pi_session_path(&self) -> Option<&std::path::Path> {
        self.pi.session_file.as_deref()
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
            State::Running => "Ctrl-y queues · Ctrl-g steers",
            State::Starting => "Starting Pi…",
            State::Idle if self.pi_busy_delivery() => "Ctrl-y queues",
            State::Idle => "Ctrl-y sends",
            State::Disconnected => "Disconnected",
            _ => "Draft held",
        }
    }

    pub(super) fn pi_running(&self) -> bool {
        matches!(
            self.pi.state,
            State::Starting | State::Running | State::Closing | State::Switching
        ) || (self.pi.state == State::Idle && self.pi_busy_delivery())
    }

    pub(super) fn begin_pi_quit(&mut self) -> bool {
        if !self.pi_can_close() {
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

// Both streamed results and explicit folds can insert rows before the reader.
fn position_after_pi_render(
    position: Position,
    old: &Document,
    next: &Document,
    folding: bool,
) -> Position {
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
        if exact.is_none()
            && let PiBlock::Message(key) = block
            && let Some(summary) = next_markdown.pi_summary_for_hidden_message(key)
        {
            return Some(summary);
        }
        let target = exact.or_else(|| {
            new_blocks
                .iter()
                .position(|&(_, candidate)| match (block, candidate) {
                    (PiBlock::Tool { turn, .. }, PiBlock::Summary(group))
                    | (PiBlock::Summary(group), PiBlock::Tool { turn, .. }) => turn == group,
                    (PiBlock::Tool { key, .. }, PiBlock::Tool { key: other, .. }) => key == other,
                    _ => false,
                })
        })?;
        let start = new_blocks[target].0;
        if exact.is_none() {
            return Some(start);
        }
        let end = new_blocks
            .get(target + 1)
            .map_or(next.len(), |&(start, _)| start);
        let relative = offset - old_start;
        if matches!(
            block,
            PiBlock::Tool { .. }
                | PiBlock::Summary(_)
                | PiBlock::Thinking(_)
                | PiBlock::Compaction(_)
        ) {
            let old_end = old_blocks
                .get(index + 1)
                .map_or(old.len(), |&(start, _)| start);
            let old_header = old.line_of(old_start);
            let header = next.line_of(start);
            // Live status text may change width without moving detail text.
            if old.line_of(offset) == old_header {
                return Some(start + relative.min(next.line_end(header) - start));
            }
            if folding
                && (old_end - old_start != end - start
                    || old.snapshot().byte_slice(old_start..old_end)
                        != next.snapshot().byte_slice(start..end))
            {
                return Some(start);
            }
            let body_start = next.line_start(header + 1);
            let body_offset = offset.saturating_sub(old.line_start(old_header + 1));
            return Some((body_start + body_offset).min(end.saturating_sub(1).max(start)));
        }
        Some(start + relative.min(end.saturating_sub(start + 1)))
    };
    let mut anchor = MarkdownPosition::remember(position, old);
    let mut fallback = position_after_render(position, old, next);
    if fallback.top_line == position.top_line {
        fallback.wrap_top = position.wrap_top;
    }
    anchor.cursor = super::normal_offset(next, remap(anchor.cursor).unwrap_or(fallback.cursor));
    if let Some(top) = remap(anchor.top) {
        anchor.top = top;
        anchor.restore(next)
    } else {
        Position {
            cursor: anchor.cursor,
            ..fallback
        }
    }
}

#[cfg(test)]
mod lifecycle_tests;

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
    fn refresh_clamps_the_reader_to_a_whole_grapheme_in_a_shortened_block() {
        let render = |prefix, text| {
            render_pi_sections([(None, prefix), (Some(PiBlock::Message(32)), text)], 0).unwrap()
        };
        let mut w = Workspace::new(render("Pi", "a longer assistant reply"));
        w.layout_panes(48, 8);
        w.handle(Input::Char('G'));
        w.handle(Input::Char('$'));
        assert_eq!(w.document.slice(w.view.cursor..w.document.len()), "y");

        let next = render("Pi\n\nEarlier activity", "a 👩‍💻");
        w.update_pi_buffer(w.active_document_id(), next, false);
        let start = w.document.snapshot().to_string().find('👩').unwrap();
        assert_eq!(w.view.cursor, start);
        w.handle(Input::Char('h'));
        assert_eq!(w.view.cursor, start - 1);
        w.handle(Input::Char('l'));
        assert_eq!(w.view.cursor, start);
    }

    #[test]
    fn follows_visible_tail_without_requiring_caret_on_last_line() {
        let mut w = Workspace::new(render_conversation(["# Old\n\nLast message"]).unwrap());
        w.layout_panes(48, 8);
        assert_eq!(w.view.cursor, 0);
        let reply = "new reply ".repeat(90);
        let next =
            render_conversation(["# Old\n\nLast message", &reply, "*Pi is working…*"]).unwrap();
        w.update_pi_buffer(w.active_document_id(), next, false);
        let last = w.document.line_count() - 1;
        let start = w.document.snapshot().to_string().find('…').unwrap();
        assert_eq!(w.view.cursor, start);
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
