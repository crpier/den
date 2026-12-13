//! One attached Nest conversation and its local drafts per Den instance.
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use crate::{
    document::Document,
    editing::{
        Command, Input, Mode,
        panes::{Axis, NestCommand},
    },
    workspace::{
        DocumentId, DocumentView, Effect, PaneId, Routing, Workspace,
        nest::{
            ChoiceValue, Connection, ForkAction, ForkPoint, ForkReceipt, NestReply, NestRequest,
            Operation, Outcome, PromptMode, PromptState, TrackedPrompt,
        },
    },
};

use super::{
    Position,
    agent_draft::{Destination, DraftBudget},
};

const TRACKED_PROMPT_LIMIT: usize = 8;

#[derive(Default)]
pub(in crate::workspace) struct Nest {
    connection: Option<Connection>,
    serial: u64,
    pending: Option<Pending>,
    attached: Option<u64>,
    transcript: bool,
    checkout: Option<PathBuf>,
    drafts: BTreeMap<u64, String>,
    sends: BTreeMap<u64, TrackedPrompt>,
    prompts: BTreeMap<u64, Vec<TrackedPrompt>>,
    creates: BTreeMap<PathBuf, String>,
    next_poll: Option<Instant>,
    identity: String,
    fork: Option<ForkIntent>,
    fork_annotation: Option<(u64, String)>,
}

struct ForkIntent {
    source: u64,
    request: String,
    point: ForkPoint,
    annotation: Option<String>,
    next_check: Option<Instant>,
}

struct Pending {
    origin: (PaneId, DocumentId, u64),
    may_land: bool,
    action: Action,
}

enum Action {
    Show,
    Choices {
        source: u64,
        fork: bool,
    },
    Fork(ForkAction),
    Create(PathBuf),
    Poll {
        conversation: u64,
        document: DocumentId,
    },
    Send(u64),
    Withdraw {
        id: u64,
        number: u64,
        edit: bool,
    },
}

impl Workspace {
    pub(in crate::workspace) fn release_nest_navigation(&mut self, input: &Input) -> bool {
        let Some(pending) = &mut self.nest.pending else {
            return false;
        };
        if !pending.may_land
            || !matches!(
                pending.action,
                Action::Show
                    | Action::Choices { .. }
                    | Action::Create(_)
                    | Action::Fork(ForkAction::Create)
            )
        {
            return false;
        }
        pending.may_land = false;
        let cancel = matches!(input, Input::Escape | Input::Control('c'));
        if cancel {
            self.message = "Nest navigation canceled; remote work may still finish".into();
        }
        cancel
    }

    pub(crate) fn nest_identity(&self) -> &str {
        if self.nest.transcript {
            &self.nest.identity
        } else {
            ""
        }
    }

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

    pub(super) fn has_unsent_nest_drafts(&mut self) -> bool {
        self.park_nest_draft();
        !self.nest.drafts.is_empty()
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
            .tabs
            .views_mut()
            .filter(|pane| pane.document == id)
        {
            pane.view = DocumentView::default();
        }
    }

    pub(in crate::workspace) fn nest_draft_input(&mut self, input: &Input) -> Routing {
        if !self.document.is_nest_draft() {
            return Routing::PassThrough;
        }
        match input {
            Input::Control(key @ ('y' | '\r' | 'g')) if self.nest.transcript => {
                if self.finish_agent_draft_edit().is_err() {
                    return Routing::Handled;
                }
                let text = self.document.snapshot().to_string();
                let mode = if *key != 'g' {
                    PromptMode::FollowUp
                } else {
                    PromptMode::Steer
                };
                Routing::handled(self.send_nest_prompt(text, mode))
            }
            Input::Control('y' | '\r' | 'g') => {
                self.message = "Attach a Nest conversation before sending".into();
                Routing::Handled
            }
            Input::Control('c') => {
                if self.modal.mode() != Mode::Normal {
                    self.execute(Command::LeaveInsert);
                }
                if let Some(pane) = self.nest_pane(Document::is_nest) {
                    self.focus_existing_pane(pane);
                }
                Routing::Handled
            }
            _ => Routing::PassThrough,
        }
    }

    pub(super) fn nest_command(&mut self, command: NestCommand) -> Option<Effect> {
        if self.quickfix_focused() {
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
            NestCommand::Attach(id) => (Action::Show, self.nest_view(id)),
            NestCommand::Branches | NestCommand::Fork => {
                let Some(source) = self.nest.attached.filter(|_| {
                    self.nest.transcript
                        && (self.document.is_nest() || self.document.is_nest_draft())
                }) else {
                    self.message = "Focus an attached Nest transcript or draft first".into();
                    return None;
                };
                let fork = command == NestCommand::Fork;
                if fork && self.nest.fork.is_some() {
                    self.message =
                        "Fork already pending; use :nestforkretry or :nestforkcancel".into();
                    return None;
                }
                (
                    Action::Choices { source, fork },
                    Operation::Choices {
                        id: source,
                        fork,
                        before: None,
                    },
                )
            }
            NestCommand::ForkCancel => {
                return self.nest_fork_request(ForkAction::Cancel).map(Effect::Nest);
            }
            NestCommand::ForkRetry => {
                return self.nest_fork_request(ForkAction::Retry).map(Effect::Nest);
            }
            NestCommand::ForkQuote => {
                let Some((id, quote)) = self.nest.fork_annotation.clone() else {
                    self.message = "No canceled fork annotation to recover".into();
                    return None;
                };
                if self.nest.attached != Some(id) || !self.nest.transcript {
                    self.message = format!("Attach Nest #{id} before recovering its annotation");
                } else if self.append_nest_annotation(id, &quote) {
                    self.nest.fork_annotation = None;
                }
                return None;
            }
            NestCommand::Annotate { fork } => return self.annotate_nest_selection(fork),
            NestCommand::Edit(number) => return self.withdraw_nest_prompt(number, true),
            NestCommand::Cancel(number) => return self.withdraw_nest_prompt(number, false),
            NestCommand::Create(path) => {
                let checkout = path
                    .or_else(|| self.nest.checkout.clone())
                    .or_else(|| self.project_facts().launch_directory().map(Path::to_owned));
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

    pub(super) fn accept_nest_choice(
        &mut self,
        source: Option<u64>,
        choice: ChoiceValue,
    ) -> Option<Effect> {
        let Some(source) = source else {
            return match choice {
                ChoiceValue::Branch(id) => self.nest_command(NestCommand::Attach(id)),
                _ => None,
            };
        };
        if self.nest.attached != Some(source) || !self.nest.transcript {
            self.message = "Nest branch selection is no longer current".into();
            return None;
        }
        if let Some(pending) = &self.nest.pending
            && !matches!(pending.action, Action::Poll { .. })
        {
            self.message = "A Nest request is already in progress".into();
            return None;
        }
        match choice {
            ChoiceValue::Branch(id) => {
                if id == source {
                    self.message.clear();
                    return None;
                }
                self.nest_command(NestCommand::Attach(id))
            }
            ChoiceValue::Fork(point) => self.begin_nest_fork(source, point, None),
            ChoiceValue::Older(before) => Some(Effect::Nest(self.nest_request(
                Action::Choices { source, fork: true },
                Operation::Choices {
                    id: source,
                    fork: true,
                    before: Some(before),
                },
            ))),
        }
    }

    fn begin_nest_fork(
        &mut self,
        source: u64,
        point: ForkPoint,
        annotation: Option<String>,
    ) -> Option<Effect> {
        if self.nest.fork.is_some() {
            self.message = "Fork already pending; use :nestforkretry or :nestforkcancel".into();
            return None;
        }
        self.nest.fork = Some(ForkIntent {
            source,
            request: request_id(self.nest.serial),
            point,
            annotation,
            next_check: None,
        });
        self.nest_fork_request(ForkAction::Create).map(Effect::Nest)
    }

    fn nest_fork_request(&mut self, action: ForkAction) -> Option<NestRequest> {
        let Some(intent) = &self.nest.fork else {
            self.message = "No pending Nest fork".into();
            return None;
        };
        let operation = Operation::Fork {
            id: intent.source,
            request: intent.request.clone(),
            point: intent.point,
            action,
        };
        if action != ForkAction::Check {
            self.message = format!("Contacting Nest for fork from #{}…", intent.source);
        }
        Some(self.nest_request(Action::Fork(action), operation))
    }

    fn annotate_nest_selection(&mut self, fork: bool) -> Option<Effect> {
        let Some(id) = self.nest.attached.filter(|_| self.nest.transcript) else {
            self.message = "Attach a Nest branch before adding an annotation".into();
            return None;
        };
        if self.document.is_nest_draft() {
            self.message = "Select text outside the Nest draft".into();
            return None;
        }
        if fork && (self.nest.fork.is_some() || self.nest.fork_annotation.is_some()) {
            self.message =
                "Finish the pending fork or recover its annotation with :nestforkquote first"
                    .into();
            return None;
        }
        self.park_nest_draft();
        let used = if fork {
            0
        } else {
            self.nest.drafts.get(&id).map_or(0, String::len)
        };
        self.quote_selection(Destination::Nest { id, fork }, used)
    }

    pub(super) fn apply_nest_annotation(
        &mut self,
        id: u64,
        fork: bool,
        quote: String,
    ) -> Option<Effect> {
        if self.nest.attached != Some(id) || !self.nest.transcript {
            self.message = "Nest conversation changed; annotation canceled".into();
            return None;
        }
        if fork {
            self.take_selection();
            return self.begin_nest_fork(id, ForkPoint::Tip, Some(quote));
        }
        if self.append_nest_annotation(id, &quote) {
            self.take_selection();
        }
        None
    }

    fn append_nest_annotation(&mut self, id: u64, quote: &str) -> bool {
        self.park_nest_draft();
        let existing = self.nest.drafts.get(&id).map_or("", String::as_str);
        let Some(suffix) = DraftBudget::for_nest(existing.len()).append_text(quote) else {
            self.message = "Annotation does not fit the current Nest draft".into();
            return false;
        };
        let draft = [existing, &suffix].concat();
        self.replace_nest_draft(&draft);
        self.keep_nest_draft(draft);
        self.message = format!("Annotation added to Nest #{id} draft; nothing sent");
        true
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

    fn send_nest_prompt(&mut self, text: String, mode: PromptMode) -> Option<Effect> {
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
        let prompts = self.nest.prompts.entry(id).or_default();
        if prompts.len() == TRACKED_PROMPT_LIMIT {
            if let Some(oldest_placed) = prompts
                .iter()
                .position(|prompt| prompt.state == PromptState::Placed)
            {
                prompts.remove(oldest_placed);
            } else {
                self.message = "Nest queue is full; edit or cancel an item first".into();
                return None;
            }
        }
        let attempt = self.nest.sends.entry(id).or_insert_with(|| TrackedPrompt {
            number: self.nest.serial + 1,
            request: request_id(self.nest.serial),
            text: text.clone(),
            mode,
            state: PromptState::Checking,
            entry: None,
        });
        if attempt.text != text || attempt.mode != mode {
            self.message = format!(
                "Delivery uncertain; retry the original {} text with the same shortcut",
                attempt.mode.label()
            );
            return None;
        }
        let operation = Operation::Send {
            id,
            request: attempt.request.clone(),
            text,
            mode,
        };
        self.message = format!("Sending Nest {}…", mode.label());
        Some(Effect::Nest(self.nest_request(Action::Send(id), operation)))
    }

    fn nest_view(&self, id: u64) -> Operation {
        Operation::View {
            id,
            prompts: self.nest.prompts.get(&id).cloned().unwrap_or_default(),
        }
    }

    fn withdraw_nest_prompt(&mut self, number: u64, edit: bool) -> Option<Effect> {
        if !self.nest.transcript || !(self.document.is_nest() || self.document.is_nest_draft()) {
            self.message = "Focus the Nest transcript or draft first".into();
            return None;
        }
        let id = self.nest.attached?;
        let Some(prompt) = self
            .nest
            .prompts
            .get(&id)
            .and_then(|prompts| prompts.iter().find(|prompt| prompt.number == number))
        else {
            self.message = format!("No Nest queue item #{number} in this conversation");
            return None;
        };
        match prompt.state {
            PromptState::Placed => {
                self.message =
                    format!("Nest #{number} was already placed; cannot edit or cancel it");
                return None;
            }
            PromptState::Recoverable => {
                self.finish_nest_withdrawal(id, number, edit, true);
                return None;
            }
            _ => {}
        }
        let request = prompt.request.clone();
        if edit && !self.nest_draft_empty() {
            self.message = "Clear the current Nest draft before editing a queue item".into();
            return None;
        }
        self.message = format!("Withdrawing Nest queue item #{number}…");
        Some(Effect::Nest(self.nest_request(
            Action::Withdraw { id, number, edit },
            Operation::Withdraw { id, request },
        )))
    }

    fn nest_draft_empty(&mut self) -> bool {
        self.park_nest_draft();
        self.nest
            .attached
            .and_then(|id| self.nest.drafts.get(&id))
            .is_none()
    }

    fn tracked_nest_prompt(&mut self, id: u64, number: u64) -> Option<&mut TrackedPrompt> {
        self.nest
            .prompts
            .get_mut(&id)?
            .iter_mut()
            .find(|prompt| prompt.number == number)
    }

    fn finish_nest_withdrawal(&mut self, id: u64, number: u64, edit: bool, same_target: bool) {
        let restore = edit && same_target && self.nest_draft_empty();
        let Some(prompts) = self.nest.prompts.get_mut(&id) else {
            return;
        };
        let Some(index) = prompts.iter().position(|prompt| prompt.number == number) else {
            return;
        };
        if edit && !restore {
            prompts[index].state = PromptState::Recoverable;
            if same_target {
                self.message =
                    format!("Nest #{number} withdrawn; clear the draft and use :nestedit {number}");
            }
        } else {
            let prompt = prompts.remove(index);
            if restore {
                self.replace_nest_draft(&prompt.text);
                self.keep_nest_draft(prompt.text);
                self.open_nest_draft_window(true);
                self.message = format!(
                    "Nest #{number} withdrawn; edit and resend as {}",
                    prompt.mode.label()
                );
            } else if same_target {
                self.message = format!("Nest queue item #{number} canceled");
            }
        }
        self.nest.next_poll = None;
    }

    fn nest_request(&mut self, action: Action, operation: Operation) -> NestRequest {
        self.nest.serial += 1;
        self.nest.pending = Some(Pending {
            origin: (
                self.active_pane(),
                self.active_document_id(),
                self.document.revision(),
            ),
            may_land: true,
            action,
        });
        NestRequest {
            serial: self.nest.serial,
            connection: self.nest.connection.clone(),
            operation,
        }
    }

    pub fn next_nest_update(&mut self, now: Instant) -> Option<NestRequest> {
        if self.nest.pending.is_none()
            && self
                .nest
                .fork
                .as_ref()
                .and_then(|intent| intent.next_check)
                .is_some_and(|due| now >= due)
        {
            return self.nest_fork_request(ForkAction::Check);
        }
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
            self.nest_view(id),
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
        let same_target = pending.may_land
            && pending.origin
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
                if let Action::Fork(action) = pending.action {
                    if let Some(intent) = &mut self.nest.fork {
                        if action == ForkAction::Check {
                            intent.next_check = Some(Instant::now() + Duration::from_secs(3));
                        } else if error == "Nest returned HTTP 422" && action != ForkAction::Cancel
                        {
                            self.nest.fork_annotation = intent
                                .annotation
                                .take()
                                .map(|quote| (intent.source, quote))
                                .or_else(|| self.nest.fork_annotation.take());
                            self.nest.fork = None;
                            self.message = if self.nest.fork_annotation.is_some() {
                                "Nest rejected the fork boundary; annotation kept (:nestforkquote)"
                            } else {
                                "Nest rejected that fork boundary; choose another"
                            }
                            .into();
                            return;
                        } else {
                            self.message =
                                format!("{error}; fork not confirmed. Use :nestforkretry");
                        }
                    }
                    return;
                }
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
                if let Action::Withdraw { id, number, .. } = pending.action
                    && error == "Nest returned HTTP 409"
                    && let Some(prompt) = self.tracked_nest_prompt(id, number)
                {
                    prompt.state = PromptState::Placed;
                    self.nest.next_poll = None;
                }
                if same_target {
                    self.message = match pending.action {
                        Action::Send(_) => {
                            format!("{error}; draft kept (same send shortcut retries)")
                        }
                        Action::Withdraw { number, .. } if error == "Nest returned HTTP 409" => {
                            format!("Nest #{number} was already placed; cannot edit or cancel it")
                        }
                        Action::Withdraw { number, .. } => {
                            format!("{error}; withdrawal of #{number} not confirmed")
                        }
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
            (Action::Choices { source, fork }, Outcome::Choices(choices))
                if same_target && self.nest.attached == Some(source) =>
            {
                self.message.clear();
                self.picker = Some(crate::workspace::picker::Picker::nest_choices(
                    Some(source),
                    fork,
                    choices,
                ));
            }
            (Action::Fork(action), Outcome::Fork(receipt, attach)) => {
                self.finish_nest_fork(action, receipt, same_target, attach.map(|outcome| *outcome))
            }
            (Action::Send(id), Outcome::Sent) => {
                self.park_nest_draft();
                if let Some(sent) = self.nest.sends.remove(&id) {
                    if self.nest.drafts.get(&id) == Some(&sent.text)
                        && self
                            .document_by_id(pending.origin.1)
                            .is_some_and(|doc| doc.revision() == pending.origin.2)
                    {
                        self.nest.drafts.remove(&id);
                        self.replace_nest_draft("");
                    }
                    if same_target {
                        self.message =
                            format!("Nest {} #{} accepted", sent.mode.label(), sent.number);
                    }
                    self.nest.prompts.entry(id).or_default().push(sent);
                }
                self.nest.next_poll = None;
            }
            (Action::Withdraw { id, number, edit }, Outcome::Withdrawn(receipt)) => {
                if receipt.withdrawn() {
                    self.finish_nest_withdrawal(id, number, edit, same_target);
                } else {
                    if let Some(prompt) = self.tracked_nest_prompt(id, number) {
                        receipt.apply(prompt);
                    }
                    self.nest.next_poll = None;
                    if same_target {
                        self.message = format!(
                            "Nest #{number}: withdrawal not confirmed; check the transcript"
                        );
                    }
                }
            }
            (
                Action::Poll {
                    conversation,
                    document: target,
                },
                Outcome::Transcript {
                    id,
                    document,
                    busy,
                    prompts,
                    identity,
                },
            ) if id == conversation
                && self.visible_nest_document() == Some(target)
                && (target != self.active_document_id() || self.can_refresh_focused_nest()) =>
            {
                self.nest.identity = identity;
                self.nest.prompts.insert(id, prompts);
                if busy {
                    self.nest.next_poll = Some(Instant::now() + Duration::from_millis(800));
                }
                self.display_nest(*document, false);
            }
            (Action::Show, Outcome::Sessions(choices)) if same_target => {
                self.message.clear();
                self.picker = Some(crate::workspace::picker::Picker::nest_choices(
                    None, false, choices,
                ));
            }
            (Action::Show | Action::Create(_), outcome @ Outcome::Transcript { .. })
                if same_target =>
            {
                self.attach_nest(outcome, true)
            }
            (Action::Create(_), Outcome::Transcript { id, .. }) => {
                self.message = format!("Nest session #{id} created · :nest {id} to attach");
            }
            _ => {}
        }
    }

    fn finish_nest_fork(
        &mut self,
        action: ForkAction,
        receipt: ForkReceipt,
        owns_context: bool,
        attach: Option<Outcome>,
    ) {
        let Some(mut intent) = self.nest.fork.take() else {
            return;
        };
        match receipt {
            ForkReceipt::Queued => {
                let source = intent.source;
                match action {
                    ForkAction::Check => {}
                    ForkAction::Retry => {
                        self.message =
                            format!("Still queued: fork from #{source} · :nestforkcancel")
                    }
                    ForkAction::Cancel => {
                        self.message = format!(
                            "Fork from #{source} is still queued; cancellation not confirmed"
                        )
                    }
                    ForkAction::Create => {
                        self.message = format!("Fork from #{source} queued · :nestforkcancel")
                    }
                }
                intent.next_check = Some(Instant::now() + Duration::from_secs(3));
                self.nest.fork = Some(intent);
            }
            ForkReceipt::Cancelled { reason } => {
                if let Some(annotation) = intent.annotation {
                    self.nest.fork_annotation = Some((intent.source, annotation));
                    self.message =
                        format!("Nest fork canceled ({reason}); annotation kept (:nestforkquote)");
                } else {
                    self.message = format!("Nest fork canceled: {reason}");
                }
            }
            ForkReceipt::Forked { branch, .. } => {
                if let Some(quote) = intent.annotation {
                    self.nest.drafts.entry(branch).or_insert(quote);
                }
                let child_load_failed = action == ForkAction::Create && attach.is_none();
                if let Some(attach) = attach.filter(|_| {
                    owns_context
                        && self.nest.attached == Some(intent.source)
                        && self.visible_nest_document().is_some()
                }) {
                    let nest_focus = self.document.is_nest() || self.document.is_nest_draft();
                    self.attach_nest(attach, nest_focus);
                } else if child_load_failed {
                    self.message =
                        format!("Nest branch #{branch} created but not loaded · :nest {branch}");
                } else {
                    self.message = format!("Nest branch #{branch} ready · :nestbranches");
                }
            }
        }
    }

    fn attach_nest(&mut self, outcome: Outcome, focus_nest: bool) {
        let Outcome::Transcript {
            id,
            document,
            prompts,
            identity,
            ..
        } = outcome
        else {
            return;
        };
        if focus_nest {
            self.focus_transcript_from_draft();
        }
        if self.nest.attached != Some(id) {
            self.park_nest_draft();
            let draft = self.nest.drafts.get(&id).cloned().unwrap_or_default();
            self.replace_nest_draft(&draft);
        }
        self.nest.prompts.insert(id, prompts);
        self.nest.attached = Some(id);
        self.nest.transcript = true;
        self.nest.identity = identity;
        self.display_nest(*document, true);
        self.message = format!("Attached to Nest #{id}");
        if focus_nest {
            self.open_nest_draft_window(false);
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
            .tabs
            .views_mut()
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
    use crate::{
        document::rendered_markdown::render_nest,
        workspace::{Command, PaneCommand},
    };

    fn attached() -> Workspace {
        attached_with_transcript("# Conversation\n\nRead this **transcript**.")
    }

    fn attached_with_transcript(text: &str) -> Workspace {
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
                document: Box::new(render_nest([text]).unwrap()),
                busy: false,
                prompts: Vec::new(),
                identity: "#7 Root".into(),
            }),
        });
        w
    }

    #[test]
    fn oversized_nest_quote_offers_a_multibyte_excerpt_that_fills_the_draft() {
        let limit = crate::workspace::nest::MAX_DRAFT_BYTES;
        let mut w = attached_with_transcript("🦀é界 and the rest of the response");
        let excerpt = "Annotation from Nest branch #7 · rendered transcript line 1 (excerpt):\n\n~~~\n🦀é\n~~~\n\n";
        let original = "x".repeat(limit - "\n\n".len() - excerpt.len());
        w.replace_nest_draft(&original);
        assert_unsent_nest_keys(&mut w, "ggVG na");
        assert_eq!(
            w.agent_choice_rows().unwrap(),
            ["Nest quote won't fit", "e Excerpt from start", "Esc Cancel"]
        );
        assert_eq!(w.nest.drafts[&7], original);
        assert_unsent_nest_keys(&mut w, "e");
        let expected = format!("{original}\n\n{excerpt}");
        assert_eq!(w.nest.drafts[&7], expected);
        assert_eq!(w.nest.drafts[&7].len(), limit);
        assert!(w.document.is_nest());
        let draft = w.document_by_id(w.nest_draft_id().unwrap()).unwrap();
        assert_eq!(draft.snapshot().to_string(), expected);
        assert!(draft.rich_spans().is_empty());
    }

    #[test]
    fn oversized_nest_quote_offers_an_exact_fit_reference_and_warns_about_unsaved_edits() {
        let limit = crate::workspace::nest::MAX_DRAFT_BYTES;
        let mut w = attached();
        let path = PathBuf::from("/den-fixture/é.rs");
        let reference = format!("File: {}:1-1\n", path.display());
        let original = "x".repeat(limit - "\n\n".len() - reference.len());
        w.replace_nest_draft(&original);
        w.pane_command(PaneCommand::NewTab(None));
        let source = Document::from_file_snapshot(path, "é".repeat(100), None);
        let id = w.register_open_document(source, true).0;
        w.show_document(id, None);
        assert_unsent_nest_keys(&mut w, "i!\x1bggV na");
        assert_eq!(
            w.agent_choice_rows().unwrap(),
            [
                "Nest quote won't fit",
                "r File and lines only",
                "r omits unsaved edits!",
                "Esc Cancel"
            ]
        );
        assert_eq!(w.nest.drafts[&7], original);
        assert_unsent_nest_keys(&mut w, "r");
        assert_eq!(w.nest.drafts[&7], format!("{original}\n\n{reference}"));
        assert_eq!(w.nest.drafts[&7].len(), limit);
        assert_eq!(w.active_document_id(), id);
        assert!(w.document.is_dirty());
    }

    fn assert_unsent_nest_keys(w: &mut Workspace, keys: &str) {
        for key in keys.chars() {
            let input = match key {
                '\x1b' => Input::Escape,
                key => Input::Char(key),
            };
            assert!(w.handle(input).is_none(), "unexpected effect from {key:?}");
        }
        assert!(w.nest.pending.is_none());
    }

    #[test]
    fn nest_submits_the_finished_open_lines_as_a_follow_up_or_steer() {
        for (key, mode) in [('y', PromptMode::FollowUp), ('g', PromptMode::Steer)] {
            let mut w = attached();
            w.handle(Input::Enter);
            assert_unsent_nest_keys(&mut w, "seed\x1b2oX");
            let Some(Effect::Nest(send)) = w.handle(Input::Control(key)) else {
                panic!("expected a Nest submission");
            };
            assert!(
                matches!(send.operation, Operation::Send { id: 7, text, mode: sent, .. }
                if text == "seed\nX\nX" && sent == mode)
            );
        }
    }

    #[test]
    fn nest_does_not_send_a_partial_open_line_expansion_on_overflow() {
        let mut w = attached();
        w.handle(Input::Enter);
        assert_unsent_nest_keys(&mut w, "seed\x1b3o");
        let body = "X".repeat(crate::workspace::nest::MAX_DRAFT_BYTES / 2);
        assert!(w.handle(Input::Paste(body.clone())).is_none());
        assert!(w.handle(Input::Control('y')).is_none());
        assert!(w.nest.pending.is_none());
        assert!(w.nest.sends.is_empty());
        assert!(w.message.contains("limit"), "{}", w.message);
        assert_eq!(w.document.snapshot().to_string(), format!("seed\n{body}\n"));
        assert_unsent_nest_keys(&mut w, "u");
        assert_eq!(w.document.snapshot().to_string(), "seed");
        assert_unsent_nest_keys(&mut w, "2oX");
        assert!(
            matches!(w.handle(Input::Control('y')), Some(Effect::Nest(send))
            if matches!(send.operation, Operation::Send { ref text, .. } if text == "seed\nX\nX"))
        );
    }

    #[test]
    fn opening_pi_keeps_nest_attached_and_its_draft_separate() {
        let mut w = attached();
        w.replace_nest_draft("Nest-only draft");
        let nest_draft = w.nest_draft_id().unwrap();
        w.pane_command(PaneCommand::NewTab(None));
        let Some(Effect::Pi(crate::workspace::PiRequest::Open { .. })) = w.execute(Command::Pane(
            PaneCommand::Pi(crate::editing::panes::PiCommand::Open(None)),
        )) else {
            panic!("expected a separate Pi session open")
        };
        assert_eq!(w.nest.attached, Some(7));
        assert_eq!(
            w.document_by_id(nest_draft).unwrap().snapshot().to_string(),
            "Nest-only draft"
        );
        assert!(w.document.is_pi_draft());
        w.handle(Input::Control('c'));
        assert!(w.document.is_pi());
    }

    #[test]
    fn canceled_attach_keeps_the_old_send_destination_and_draft() {
        let mut w = attached();
        w.handle(Input::Enter);
        w.handle(Input::Paste("branch seven draft".into()));
        w.handle(Input::Control('c'));
        let Some(Effect::Nest(attach)) = w.nest_command(NestCommand::Attach(9)) else {
            panic!("expected attach");
        };
        w.handle(Input::Escape);
        w.finish_nest(NestReply {
            serial: attach.serial,
            connection: None,
            result: Ok(Outcome::Transcript {
                id: 9,
                document: Box::new(render_nest(["# New branch"]).unwrap()),
                busy: false,
                prompts: Vec::new(),
                identity: "#9 Branch".into(),
            }),
        });
        assert_eq!(w.nest.attached, Some(7));
        w.handle(Input::Enter);
        let Some(Effect::Nest(send)) = w.handle(Input::Control('y')) else {
            panic!("expected send");
        };
        assert!(
            matches!(send.operation, Operation::Send { id: 7, text, .. } if text == "branch seven draft")
        );
    }

    #[test]
    fn a_fork_that_wins_the_cancel_race_keeps_its_quote_without_switching() {
        let mut w = attached();
        let Some(Effect::Nest(fork)) =
            w.begin_nest_fork(7, ForkPoint::Tip, Some("selected text".into()))
        else {
            panic!("expected a fork");
        };
        w.finish_nest(NestReply {
            serial: fork.serial,
            connection: None,
            result: Ok(Outcome::Fork(ForkReceipt::Queued, None)),
        });
        let cancel = w.nest_fork_request(ForkAction::Cancel).unwrap();
        let (
            Operation::Fork { request, .. },
            Operation::Fork {
                id: 7,
                request: canceled,
                ..
            },
        ) = (fork.operation, cancel.operation)
        else {
            panic!("expected fork and cancellation at source");
        };
        assert_eq!(request, canceled);
        w.finish_nest(NestReply {
            serial: cancel.serial,
            connection: None,
            result: Ok(Outcome::Fork(
                ForkReceipt::Forked { branch: 9, at: 1 },
                None,
            )),
        });
        assert_eq!(w.nest.attached, Some(7));
        assert_eq!(w.nest.drafts[&9], "selected text");
        assert!(w.nest.fork.is_none());
        assert!(w.nest.fork_annotation.is_none());
    }

    #[test]
    fn multiline_draft_uses_an_independent_window_and_sends_only_explicitly() {
        let mut w = attached();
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
        assert!(w.handle(Input::Control('s')).is_none());
        assert_eq!(w.nest.drafts[&7], "first\nsecond\nthird");
        assert_eq!(w.modal.mode(), Mode::Insert);
        let Some(Effect::Nest(request)) = w.handle(Input::Control('y')) else {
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

    #[test]
    fn nest_withdrawal_never_replaces_new_edits_or_recovers_a_placed_prompt() {
        let mut w = attached();
        w.handle(Input::Enter);
        w.handle(Input::Paste("Steer me\nnow".into()));
        let Some(Effect::Nest(send)) = w.handle(Input::Control('g')) else {
            panic!("expected a steer")
        };
        let Operation::Send {
            request,
            mode: PromptMode::Steer,
            ..
        } = send.operation
        else {
            panic!("wrong operation")
        };
        w.finish_nest(NestReply {
            serial: send.serial,
            connection: None,
            result: Ok(Outcome::Sent),
        });
        let number = w.nest.prompts[&7][0].number;
        let Some(Effect::Nest(withdraw)) = w.nest_command(NestCommand::Edit(number)) else {
            panic!("expected withdrawal")
        };
        assert!(
            matches!(withdraw.operation, Operation::Withdraw { id: 7, request: ref withdrawn } if *withdrawn == request)
        );
        w.handle(Input::Char('i'));
        w.handle(Input::Paste("New scratch draft".into()));
        w.finish_nest(NestReply {
            serial: withdraw.serial,
            connection: None,
            result: Ok(Outcome::Withdrawn(
                serde_json::from_str(r#"{"state":"stopped"}"#).unwrap(),
            )),
        });
        assert_eq!(w.document.snapshot().to_string(), "New scratch draft");
        assert!(w.nest.prompts[&7][0].state == PromptState::Recoverable);
        w.handle(Input::Escape);
        w.replace_nest_draft("");
        assert!(w.nest_command(NestCommand::Edit(number)).is_none());
        assert_eq!(w.document.snapshot().to_string(), "Steer me\nnow");

        let Some(Effect::Nest(send)) = w.handle(Input::Control('g')) else {
            panic!("expected a new steer")
        };
        assert!(
            matches!(send.operation, Operation::Send { request: ref fresh, .. } if *fresh != request)
        );
        w.finish_nest(NestReply {
            serial: send.serial,
            connection: None,
            result: Ok(Outcome::Sent),
        });
        let number = w.nest.prompts[&7][0].number;
        let Some(Effect::Nest(withdraw)) = w.nest_command(NestCommand::Edit(number)) else {
            panic!("expected withdrawal")
        };
        w.finish_nest(NestReply {
            serial: withdraw.serial,
            connection: None,
            result: Err("Nest returned HTTP 409".into()),
        });
        assert!(w.nest.prompts[&7][0].state == PromptState::Placed);
        assert_eq!(w.document.snapshot().to_string(), "");
        assert!(w.nest_command(NestCommand::Cancel(number)).is_none());
    }
}
