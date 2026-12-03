//! Den owns focus and drafts; the Pi subprocess owns the conversation.
use crate::{
    document::Document,
    editing::{
        Command, Input, Mode, Placement,
        panes::{Axis, PiCommand},
        selection::SelectionKind,
    },
    workspace::{
        DocumentId, DocumentView, Effect, Workspace,
        pi::{self, PiEvent, PiRequest, PiUpdate},
    },
};

use super::{Position, position_after_render};

#[derive(Default)]
pub(in crate::workspace) struct Pi {
    generation: u64,
    state: State,
    transcript: Option<DocumentId>,
    cached: Option<Box<Document>>,
    draft: Option<DocumentId>,
    parked_draft: String,
    submission: Option<Submission>,
    quit: Option<Quit>,
    models_pending: bool,
    model: Option<pi::PiModel>,
    session_name: Option<String>,
    thinking: Option<String>,
    stats: Option<pi::PiSessionStats>,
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
}

impl Workspace {
    pub(super) fn pi_command(&mut self, command: PiCommand) -> Option<Effect> {
        let request = match command {
            PiCommand::Open(session) => return self.open_pi(session),
            PiCommand::Prompt => {
                self.open_pi_draft(true);
                return None;
            }
            PiCommand::Sessions => {
                if !self.can_resume_pi() {
                    return None;
                }
                let directory = self.pi_directory()?;
                return self.start_pi_sessions_picker(directory);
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
                    self.message = "Send or clear the Pi draft before closing the session".into();
                    return None;
                }
                self.pi.state = State::Closing;
                PiRequest::Close
            }
            PiCommand::Close if self.pi.state == State::Disconnected => {
                self.message = "No Pi session is attached; Ctrl-s will not send".into();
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

    fn open_pi(&mut self, session: Option<String>) -> Option<Effect> {
        if self.pi.state != State::Disconnected {
            if session.is_some() {
                self.message = "Use :piclose before opening another Pi session".into();
            } else {
                self.show_pi_transcript();
            }
            return None;
        }
        if !self.can_resume_pi() {
            return None;
        }
        let directory = self.pi_directory()?;
        let document = match pi::starting() {
            Ok(document) => document,
            Err(error) => {
                self.message = format!("Cannot open Pi transcript: {error}");
                return None;
            }
        };
        self.pi.cached = Some(Box::new(document));
        if !self.show_pi_transcript() {
            self.pi.cached = None;
            return None;
        }
        self.pi.generation = self.pi.generation.wrapping_add(1);
        self.pi.state = State::Starting;
        self.open_pi_draft(false);
        Some(Effect::Pi(PiRequest::Open {
            generation: self.pi.generation,
            directory,
            session,
        }))
    }

    fn can_resume_pi(&mut self) -> bool {
        if self.pi.state != State::Disconnected {
            self.message = "Use :piclose before opening another Pi session".into();
            return false;
        }
        if self.has_pi_draft() {
            self.message =
                "Clear or copy the detached Pi draft before starting another session".into();
            return false;
        }
        true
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

    fn open_pi_draft(&mut self, enter: bool) {
        if let Some(id) = self.pi.draft
            && self.focus_buffer_window(id)
        {
            if enter {
                self.execute(Command::EnterInsert(Placement::LineEnd));
            }
            return;
        }
        if !self.document.is_pi() && !self.show_pi_transcript() {
            return;
        }
        let transcript = self.active_pane();
        let Some(tree) = self.panes.split_tree(Axis::Rows) else {
            if enter {
                self.message = "Resize the Pi window, then use :piprompt".into();
            }
            return;
        };
        let id = self.pi_draft_buffer();
        let position = self.panes.documents[&id].position;
        self.split_pane(tree, id, position.into());
        self.resize_pane(Axis::Rows, |height| height.min(6));
        if enter {
            self.execute(Command::EnterInsert(Placement::LineEnd));
        } else {
            self.focus_existing_pane(transcript);
        }
        self.prepare_active_viewport();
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

    pub(super) fn has_pi_draft(&self) -> bool {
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
            Input::Control('s') => Some(self.send_pi_prompt()),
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
            self.message = "Pi is still working; the draft was kept".into();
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
        if matches!(self.pi.state, State::Disconnected | State::Closing)
            || self.document.is_pi_draft()
        {
            self.message = "Open :pi and select text outside its draft".into();
            return;
        }
        let Some(selection) = self.view.selection else {
            return;
        };
        if selection.kind == SelectionKind::Blockwise {
            self.message = "Use characterwise or linewise selection for a Pi annotation".into();
            return;
        }
        let range = selection.range(&self.document, self.view.cursor);
        if range.is_empty() || range.len() >= pi::MAX_DRAFT_BYTES {
            self.message = "Select nonempty text that fits the Pi draft".into();
            return;
        }
        let line = self.document.line_of(range.start) + 1;
        let source = self
            .document
            .local_source_path()
            .map_or_else(|| "Selected text".into(), |path| path.display().to_string());
        let text = self.document.slice(range);
        let mut draft = self.pi_draft_text();
        if !draft.is_empty() {
            draft.push_str("\n\n");
        }
        draft.push_str(&annotation(&source, line, &text));
        if draft.len() > pi::MAX_DRAFT_BYTES {
            self.message = "Annotation does not fit the Pi draft".into();
            return;
        }
        let id = self.pi_draft_buffer();
        self.update_pi_buffer(id, Document::from_pi_draft(&draft), true);
        self.take_selection();
        self.message = "Annotation added to the Pi draft; nothing sent".into();
    }

    pub fn finish_pi(&mut self, update: PiUpdate) {
        if update.generation != self.pi.generation {
            return;
        }
        match update.event {
            PiEvent::View(document) => {
                self.pi.cached = Some(document);
                self.flush_pi_view();
            }
            PiEvent::Ready => self.pi.state = State::Idle,
            PiEvent::Busy => {
                self.pi.state = State::Running;
                self.pi.quit = None;
            }
            PiEvent::Model(model) => self.pi.model = model,
            PiEvent::SessionInfo { name, thinking } => {
                self.pi.session_name = name;
                self.pi.thinking = thinking;
            }
            PiEvent::SessionStats(stats) => self.pi.stats = stats,
            PiEvent::Models(result) => {
                self.pi.models_pending = false;
                self.finish_pi_models_picker(update.generation, result);
            }
            PiEvent::Accepted => match self.pi.submission.take() {
                Some(Submission::Parked) => self.pi.parked_draft.clear(),
                Some(Submission::Buffer(id, revision))
                    if self
                        .document_by_id(id)
                        .is_some_and(|doc| doc.revision() == revision) =>
                {
                    self.update_pi_buffer(id, Document::from_pi_draft(""), true);
                }
                _ => {}
            },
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
                    pi::PiAction::Close | pi::PiAction::Quit => {
                        self.pi.state = State::Idle;
                        self.pi.quit = None;
                    }
                    pi::PiAction::ListModels => {
                        self.pi.models_pending = false;
                        self.finish_pi_models_picker(
                            update.generation,
                            Err("Could not request the Pi model list".into()),
                        );
                    }
                    pi::PiAction::SetModel(_) | pi::PiAction::Abort | pi::PiAction::Shutdown => {}
                }
                self.message = "Pi command could not be sent; draft kept".into();
            }
            PiEvent::Notice(message) => self.message = message,
            PiEvent::Ended(error) => {
                self.pi.state = State::Disconnected;
                self.pi.model = None;
                self.pi.session_name = None;
                self.pi.thinking = None;
                self.pi.stats = None;
                if std::mem::take(&mut self.pi.models_pending) {
                    self.finish_pi_models_picker(
                        update.generation,
                        Err("Pi disconnected while listing models".into()),
                    );
                }
                self.pi.submission = None;
                let quit = self.pi.quit.take().is_some() && error.is_none();
                self.message =
                    error.unwrap_or_else(|| "Pi session closed; history stays in Pi".into());
                if quit {
                    self.quit_panes(false, true);
                }
            }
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
        if let Some(id) = self
            .pi
            .transcript
            .filter(|&id| self.document_by_id(id).is_some())
        {
            if self.document_by_id(id).is_some_and(|old| {
                old.snapshot() == document.snapshot()
                    && old.rendered_markdown() == document.rendered_markdown()
            }) {
                return;
            }
            self.update_pi_buffer(id, *document, false);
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
        let following: Vec<_> = if old.is_pi() && self.panes.layout_known {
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
                    let visible = if width == 0 {
                        false
                    } else if self.pane_wraps(pane) {
                        let tail = |layout: &crate::workspace::wrap::Layout| {
                            layout
                                .rows
                                .last()
                                .is_some_and(|row| row.start.line == last && row.last)
                        };
                        view.prepared_wrap(old, id, area).map_or_else(
                            || tail(&view.wrapped_rows(old, width, height, 0, true)),
                            tail,
                        )
                    } else {
                        last.checked_sub(view.top_line)
                            .is_some_and(|row| row < height)
                    };
                    visible.then_some(pane)
                })
                .collect()
        } else {
            Vec::new()
        };
        next.resume_after_revision(old.revision());
        let position = |pos: Position, follow: bool| {
            if reset {
                return Position::default();
            }
            let mut mapped = position_after_render(pos, old, &next);
            if mapped.top_line == pos.top_line {
                mapped.wrap_top = pos.wrap_top;
            }
            if follow {
                mapped.cursor = super::normal_offset(&next, next.line_end(next.line_count() - 1));
            }
            mapped
        };
        for (&pane, stored) in self
            .panes
            .views
            .iter_mut()
            .filter(|(_, stored)| stored.document == id)
        {
            stored.view =
                DocumentView::from(position((&stored.view).into(), following.contains(&pane)));
        }
        if active {
            self.view = DocumentView::from(position(
                (&self.view).into(),
                following.contains(&self.active_pane()),
            ));
            self.document = next;
            self.prepare_active_viewport();
        } else {
            let parked = self
                .panes
                .documents
                .get(&id)
                .map(|slot| position(slot.position, false));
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

    pub(super) fn pi_running(&self) -> bool {
        matches!(
            self.pi.state,
            State::Starting | State::Running | State::Closing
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

fn annotation(source: &str, line: usize, text: &str) -> String {
    let source: String = source
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let fenced = "~".repeat(
        text.split(|ch| ch != '~')
            .map(str::len)
            .max()
            .unwrap_or_default()
            .saturating_add(1)
            .max(3),
    );
    let newline = if text.ends_with('\n') { "" } else { "\n" };
    format!("Annotation from {source}:{line}:\n\n{fenced}\n{text}{newline}{fenced}\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::rendered_markdown::render_conversation;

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
