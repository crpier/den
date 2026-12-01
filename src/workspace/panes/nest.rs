//! One attached Nest conversation and its local drafts per Den instance.
use std::{
    collections::BTreeMap,
    path::PathBuf,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use crate::{
    document::Document,
    editing::{
        Command, Input, Mode,
        panes::{Axis, NestCommand},
    },
    workspace::{
        DocumentId, DocumentView, Effect, PaneId, Workspace,
        nest::{Connection, NestReply, NestRequest, Operation, Outcome},
    },
};

use super::Position;

#[derive(Default)]
pub(in crate::workspace) struct Nest {
    connection: Option<Connection>,
    serial: u64,
    pending: Option<Pending>,
    attached: Option<u64>,
    transcript: bool,
    checkout: Option<PathBuf>,
    drafts: BTreeMap<u64, String>,
    sends: BTreeMap<u64, SendAttempt>,
    creates: BTreeMap<PathBuf, String>,
    next_poll: Option<Instant>,
}

struct SendAttempt {
    request: String,
    text: String,
}

struct Pending {
    origin: (PaneId, DocumentId, u64),
    action: Action,
}

enum Action {
    Show,
    Create(PathBuf),
    Poll {
        conversation: u64,
        document: DocumentId,
    },
    Send(u64),
}

impl Workspace {
    pub(crate) fn is_nest_conversation_pane(&self, pane: PaneId) -> bool {
        self.nest.transcript
            && self
                .pane_document_id(pane)
                .and_then(|id| self.document_by_id(id))
                .is_some_and(Document::is_nest)
    }

    fn nest_pane(&self, matches: fn(&Document) -> bool) -> Option<PaneId> {
        self.panes.ids().into_iter().find(|&pane| {
            self.pane_document_id(pane)
                .and_then(|id| self.document_by_id(id))
                .is_some_and(matches)
        })
    }

    fn nest_draft_id(&self) -> Option<DocumentId> {
        self.open_documents()
            .find_map(|(id, doc)| doc.is_nest_draft().then_some(id))
    }

    fn open_nest_draft_window(&mut self, enter: bool) {
        if let Some(pane) = self.nest_pane(Document::is_nest_draft) {
            if enter {
                self.focus_existing_pane(pane);
            }
        } else {
            if !self.document.is_nest() {
                let Some(pane) = self.nest_pane(Document::is_nest) else {
                    self.message = "Open the Nest transcript before opening its prompt".into();
                    return;
                };
                self.focus_existing_pane(pane);
            }
            let transcript = self.active_pane();
            let Some(tree) = self.panes.split_tree(Axis::Rows) else {
                self.message = "Resize the Nest window, then use :nestprompt".into();
                return;
            };
            let draft = self.nest_draft_id().unwrap_or_else(|| {
                let text = self
                    .nest
                    .attached
                    .and_then(|id| self.nest.drafts.get(&id))
                    .map_or("", String::as_str);
                self.register_open_document(Document::from_nest_draft(text), false)
                    .0
            });
            let position = self.panes.documents[&draft].position;
            self.split_pane(tree, draft, position.into());
            self.resize_pane(Axis::Rows, |height| height.min(6));
            if !enter {
                self.focus_existing_pane(transcript);
            }
        }
        if enter {
            self.execute(Command::EnterInsert(crate::editing::Placement::LineEnd));
        }
        self.prepare_active_viewport();
    }

    pub(super) fn park_nest_draft(&mut self) {
        if let Some(text) = self
            .nest_draft_id()
            .and_then(|id| self.document_by_id(id))
            .map(|doc| doc.snapshot().to_string())
        {
            self.keep_nest_draft(text);
        }
    }

    fn replace_nest_draft(&mut self, text: &str) {
        let Some(id) = self.nest_draft_id() else {
            return;
        };
        let Some(old) = self.document_by_id(id) else {
            return;
        };
        let mut next = Document::from_nest_draft(text);
        next.resume_after_revision(old.revision());
        if id == self.active_document_id() {
            self.modal.leave_insert();
            self.document = next;
            self.view = DocumentView::default();
        } else if let Some(slot) = self.panes.documents.get_mut(&id) {
            slot.document = next;
            slot.position = Position::default();
        }
        for pane in self
            .panes
            .views
            .values_mut()
            .filter(|pane| pane.document == id)
        {
            pane.view = DocumentView::default();
        }
    }

    pub(in crate::workspace) fn nest_draft_input(
        &mut self,
        input: &Input,
    ) -> Option<Option<Effect>> {
        if !self.document.is_nest_draft() {
            return None;
        }
        match input {
            Input::Control('s') if self.nest.transcript => {
                self.cancel_search();
                self.modal.cancel_pending();
                if self.modal.mode() != Mode::Normal {
                    self.execute(Command::LeaveInsert);
                }
                let text = self.document.snapshot().to_string();
                Some(self.send_nest_prompt(text))
            }
            Input::Control('s') => {
                self.message = "Attach a Nest conversation before sending".into();
                Some(None)
            }
            Input::Control('c') => {
                if self.modal.mode() != Mode::Normal {
                    self.execute(Command::LeaveInsert);
                }
                if let Some(pane) = self.nest_pane(Document::is_nest) {
                    self.focus_existing_pane(pane);
                }
                Some(None)
            }
            _ => None,
        }
    }

    pub(super) fn nest_command(&mut self, command: NestCommand) -> Option<Effect> {
        if self.prompt_limit.is_some() || self.quickfix_focused() {
            return None;
        }
        if self
            .nest
            .pending
            .as_ref()
            .is_some_and(|pending| !matches!(pending.action, Action::Poll { .. }))
        {
            self.message = "A Nest request is already in progress".into();
            return None;
        }
        self.invalidate_macro_recording();
        if let Some(path) = self.document.path().and_then(|path| path.parent()) {
            self.nest.checkout = Some(path.to_owned());
        }
        let (action, operation) = match command {
            NestCommand::Sessions => (Action::Show, Operation::Sessions),
            NestCommand::Attach(id) => (Action::Show, Operation::Open(id)),
            NestCommand::Create(path) => {
                let checkout = path
                    .or_else(|| self.nest.checkout.clone())
                    .or_else(|| std::env::current_dir().ok());
                let Some(checkout) = checkout.and_then(|path| std::path::absolute(path).ok())
                else {
                    self.message = "Use :nestnew with a Git checkout path".into();
                    return None;
                };
                let request = self
                    .nest
                    .creates
                    .entry(checkout.clone())
                    .or_insert_with(|| request_id(self.nest.serial))
                    .clone();
                (
                    Action::Create(checkout.clone()),
                    Operation::Create { checkout, request },
                )
            }
            NestCommand::Prompt => {
                if !self.nest.transcript || self.nest.attached.is_none() {
                    self.message = "Open a Nest conversation first (:nest)".into();
                    return None;
                }
                self.open_nest_draft_window(true);
                return None;
            }
        };
        self.message = "Connecting to Nest…".into();
        Some(Effect::Nest(self.nest_request(action, operation)))
    }

    pub(super) fn keep_nest_draft(&mut self, text: String) {
        if let Some(id) = self.nest.attached {
            if text.is_empty() {
                self.nest.drafts.remove(&id);
            } else {
                self.nest.drafts.insert(id, text);
            }
        }
    }

    fn send_nest_prompt(&mut self, text: String) -> Option<Effect> {
        let id = self.nest.attached?;
        self.keep_nest_draft(text.clone());
        if text.trim().is_empty() {
            return None;
        }
        if self
            .nest
            .pending
            .as_ref()
            .is_some_and(|pending| !matches!(pending.action, Action::Poll { .. }))
        {
            self.message = "Nest request still in progress; draft kept".into();
            return None;
        }
        let attempt = self.nest.sends.entry(id).or_insert_with(|| SendAttempt {
            request: request_id(self.nest.serial),
            text: text.clone(),
        });
        if attempt.text != text {
            self.message = "Delivery uncertain; restore the original draft before retrying".into();
            return None;
        }
        let operation = Operation::Send {
            id,
            request: attempt.request.clone(),
            text,
        };
        self.message = "Sending Nest prompt…".into();
        Some(Effect::Nest(self.nest_request(Action::Send(id), operation)))
    }

    fn nest_request(&mut self, action: Action, operation: Operation) -> NestRequest {
        self.nest.serial += 1;
        self.nest.pending = Some(Pending {
            origin: (
                self.active_pane(),
                self.active_document_id(),
                self.document.revision(),
            ),
            action,
        });
        NestRequest {
            serial: self.nest.serial,
            connection: self.nest.connection.clone(),
            operation,
        }
    }

    pub fn next_nest_update(&mut self, now: Instant) -> Option<NestRequest> {
        let id = self.nest.attached?;
        if !self.nest.transcript
            || self.nest.pending.is_some()
            || self.nest.next_poll.is_some_and(|due| now < due)
        {
            return None;
        }
        let document = self.visible_nest_document()?;
        if document == self.active_document_id() && !self.can_refresh_focused_nest() {
            return None;
        }
        Some(self.nest_request(
            Action::Poll {
                conversation: id,
                document,
            },
            Operation::Poll(id),
        ))
    }

    fn visible_nest_document(&self) -> Option<DocumentId> {
        self.panes
            .areas()
            .into_iter()
            .filter_map(|(pane, _)| self.pane_document_id(pane))
            .find(|&id| self.document_by_id(id).is_some_and(Document::is_nest))
    }

    fn can_refresh_focused_nest(&self) -> bool {
        self.modal.mode() == Mode::Normal && self.picker.is_none() && !self.quickfix_focused()
    }

    pub fn finish_nest(&mut self, reply: NestReply) {
        if reply.serial != self.nest.serial {
            return;
        }
        let Some(pending) = self.nest.pending.take() else {
            return;
        };
        if self.nest.connection.is_none() {
            self.nest.connection = reply.connection;
        }
        let same_target = pending.origin
            == (
                self.active_pane(),
                self.active_document_id(),
                self.document.revision(),
            )
            && self.modal.mode() == Mode::Normal
            && self.picker.is_none()
            && !self.quickfix_focused();
        self.nest.next_poll = Some(Instant::now() + Duration::from_secs(2));
        let outcome = match reply.result {
            Ok(outcome) => outcome,
            Err(error) => {
                if let Action::Send(id) = pending.action
                    && matches!(
                        error.as_str(),
                        "Nest returned HTTP 400"
                            | "Nest returned HTTP 403"
                            | "Nest returned HTTP 404"
                            | "Nest returned HTTP 409"
                            | "Nest returned HTTP 422"
                    )
                {
                    self.nest.sends.remove(&id);
                }
                if same_target {
                    self.message = match pending.action {
                        Action::Send(_) => format!("{error}; draft kept (Ctrl-s retries)"),
                        Action::Poll { .. } if self.document.is_nest() => {
                            format!("{error}; showing last Nest snapshot")
                        }
                        Action::Poll { .. } => self.message.clone(),
                        _ => format!("{error}; retry with the same Nest command"),
                    };
                }
                return;
            }
        };
        if let Action::Create(path) = &pending.action {
            self.nest.creates.remove(path);
        }
        match (pending.action, outcome) {
            (Action::Send(id), Outcome::Sent) => {
                self.park_nest_draft();
                if let Some(sent) = self.nest.sends.remove(&id)
                    && self.nest.drafts.get(&id) == Some(&sent.text)
                    && (!self.document.is_nest_draft() || same_target)
                {
                    self.nest.drafts.remove(&id);
                    self.replace_nest_draft("");
                }
                self.nest.next_poll = None;
                if same_target {
                    self.message = "Nest prompt accepted".into();
                }
            }
            (
                Action::Poll {
                    conversation,
                    document: target,
                },
                Outcome::Transcript { id, document, busy },
            ) if id == conversation
                && self.visible_nest_document() == Some(target)
                && (target != self.active_document_id() || self.can_refresh_focused_nest()) =>
            {
                if busy {
                    self.nest.next_poll = Some(Instant::now() + Duration::from_millis(800));
                }
                self.display_nest(document, false);
            }
            (Action::Show, Outcome::Sessions(document)) if same_target => {
                self.focus_transcript_from_draft();
                self.nest.transcript = false;
                self.display_nest(document, true);
                if let Some(pane) = self.nest_pane(Document::is_nest_draft) {
                    self.remove_pane(pane);
                }
                self.message.clear();
            }
            (Action::Show | Action::Create(_), Outcome::Transcript { id, document, .. })
                if same_target =>
            {
                self.focus_transcript_from_draft();
                if self.nest.attached != Some(id) {
                    self.park_nest_draft();
                    let draft = self.nest.drafts.get(&id).cloned().unwrap_or_default();
                    self.replace_nest_draft(&draft);
                }
                self.nest.attached = Some(id);
                self.nest.transcript = true;
                self.display_nest(document, true);
                self.message = format!("Attached to Nest #{id}");
                self.open_nest_draft_window(false);
            }
            _ => {}
        }
    }

    fn focus_transcript_from_draft(&mut self) {
        if self.document.is_nest_draft()
            && let Some(pane) = self.nest_pane(Document::is_nest)
        {
            self.focus_existing_pane(pane);
        }
    }

    fn display_nest(&mut self, mut document: Document, reset: bool) {
        let existing = self
            .open_documents()
            .find_map(|(id, doc)| doc.is_nest().then_some(id));
        let Some(id) = existing else {
            let (id, _) = self.register_open_document(document, false);
            self.switch_window_buffer(id);
            return;
        };
        if !reset
            && self.document_by_id(id).is_some_and(|old| {
                old.snapshot() == document.snapshot()
                    && old.rendered_markdown() == document.rendered_markdown()
            })
        {
            return;
        }
        let active = id == self.active_document_id();
        if let Some(old) = self.document_by_id(id) {
            document.resume_after_revision(old.revision());
        }
        let position = |view: Position, old: &Document| {
            if reset {
                return Position::default();
            }
            let following = old.line_of(view.cursor) + 1 == old.line_count();
            let mut mapped = super::position_after_render(view, old, &document);
            if following {
                mapped.cursor = document.line_start(document.line_count() - 1);
            }
            mapped
        };
        let old = if active {
            self.view = position(Position::from(&self.view), &self.document).into();
            &mut self.document
        } else if let Some(slot) = self.panes.documents.get_mut(&id) {
            slot.position = position(slot.position, &slot.document);
            &mut slot.document
        } else {
            return;
        };
        for pane in self
            .panes
            .views
            .values_mut()
            .filter(|pane| pane.document == id)
        {
            pane.view = position(Position::from(&pane.view), old).into();
        }
        *old = document;
        if !active && reset {
            self.switch_window_buffer(id);
        } else if active {
            self.prepare_active_viewport();
        }
    }
}

fn request_id(serial: u64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("den-{}-{now}-{serial}", std::process::id())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::rendered_markdown::render_nest;

    #[test]
    fn multiline_draft_uses_an_independent_window_and_only_sends_on_ctrl_s() {
        let mut w = Workspace::new(Document::from_text("file"));
        w.layout_panes(80, 14);
        let Some(Effect::Nest(request)) = w.nest_command(NestCommand::Attach(7)) else {
            panic!("expected attach")
        };
        w.finish_nest(NestReply {
            serial: request.serial,
            connection: None,
            result: Ok(Outcome::Transcript {
                id: 7,
                document: render_nest(["# Conversation\n\nRead this **transcript**."]).unwrap(),
                busy: false,
            }),
        });
        let transcript = w.active_pane();
        let areas = w.layout_panes(80, 14);
        assert_eq!(areas.len(), 2);
        assert!(areas[0].1.y < areas[1].1.y);
        assert!(w.handle(Input::Enter).is_none());
        assert_ne!(w.active_pane(), transcript);
        assert!(w.document.is_nest_draft());
        w.handle(Input::Paste("first".into()));
        assert!(w.handle(Input::Enter).is_none());
        w.handle(Input::Paste("second\nthird".into()));
        assert_eq!(w.document.snapshot().to_string(), "first\nsecond\nthird");
        let draft = w.active_document_id();
        assert!(w.handle(Input::Control('c')).is_none());
        assert_eq!(w.active_pane(), transcript);
        assert_eq!(
            w.document_by_id(draft).unwrap().snapshot().to_string(),
            "first\nsecond\nthird"
        );
        w.handle(Input::Enter);
        w.handle(Input::Escape);
        w.handle(Input::Char('Q'));
        assert_eq!(w.pane_count(), 1);
        assert_eq!(w.active_pane(), transcript);
        w.handle(Input::Enter);
        assert_eq!(w.pane_count(), 2);
        assert_eq!(w.document.snapshot().to_string(), "first\nsecond\nthird");
        let Some(Effect::Nest(request)) = w.handle(Input::Control('s')) else {
            panic!("expected a send")
        };
        assert!(
            matches!(request.operation, Operation::Send { ref text, .. } if text == "first\nsecond\nthird")
        );
        w.handle(Input::Char('A'));
        w.handle(Input::Paste(" while sending".into()));
        w.finish_nest(NestReply {
            serial: request.serial,
            connection: None,
            result: Ok(Outcome::Sent),
        });
        assert_eq!(
            w.document.snapshot().to_string(),
            "first\nsecond\nthird while sending"
        );
    }
}
