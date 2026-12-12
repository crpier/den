use std::path::PathBuf;

use crate::{
    editing::{Command, Mode},
    workspace::pi::{self, PiControl, PiModel, PiRequest, PiThinkingLevels},
};

use super::{
    DraftKey, Effect, MAX_HELD_DRAFTS, State, Workspace,
    delivery::{PiQueueKind, empty_draft},
    questions,
};

impl Workspace {
    pub(super) fn pi_can_change_settings(&self) -> bool {
        self.pi_can_close() && !self.pi.models_pending && !self.pi.thinking_pending
    }

    pub(super) fn pi_control(&mut self, control: PiControl) -> Option<Effect> {
        if !self.pi_can_change_settings() {
            self.message = "Attach an idle Pi session to use this action".into();
            return None;
        }
        match control {
            PiControl::ListThinking => {
                self.start_pi_thinking_picker();
                self.pi.thinking_pending = true;
            }
            PiControl::New => {
                if self.pi.held.len() + self.pi.delivery.recovery.len() >= MAX_HELD_DRAFTS {
                    self.message = "Pi draft storage full; clear or stash a draft first".into();
                    return None;
                }
                // Block submission or a second switch until Pi acknowledges this one.
                self.pi.state = State::Switching;
                self.message = "Starting a fresh Pi session…".into();
            }
            _ => {}
        }
        Some(Effect::Pi(PiRequest::Control(control)))
    }

    pub(super) fn finish_pi_thinking(&mut self, result: Result<PiThinkingLevels, String>) {
        if std::mem::take(&mut self.pi.thinking_pending) {
            self.finish_pi_thinking_picker(self.pi.selection_epoch, self.pi.model.clone(), result);
        }
    }

    pub(in crate::workspace::panes) fn select_pi_thinking(
        &mut self,
        epoch: u64,
        model: &Option<PiModel>,
        level: &str,
    ) -> Option<Effect> {
        if self.pi.selection_epoch != epoch
            || &self.pi.model != model
            || !self.pi_can_change_settings()
        {
            self.message =
                "Pi session or model changed, or is working; thinking level unchanged".into();
            return None;
        }
        self.pi_control(PiControl::SetThinking {
            level: level.to_owned(),
            model: model.clone(),
        })
    }

    pub(super) fn pi_control_dispatch_failed(&mut self, control: PiControl) {
        match control {
            PiControl::ListThinking => {
                self.finish_pi_thinking(Err("Could not request the Pi thinking levels".into()))
            }
            PiControl::New => {
                self.pi.state = State::Idle;
                self.message = "Pi did not receive the new-session request; draft kept".into();
            }
            _ => self.message = "Pi could not receive the settings request; draft kept".into(),
        }
    }

    pub(super) fn finish_pi_fresh_session(&mut self, previous_file: Option<PathBuf>) {
        if self.pi.state != State::Switching || self.pi.switch_draft.is_some() {
            return;
        }
        if Some(self.active_document_id()) == self.pi.draft {
            self.modal.cancel_pending();
            if matches!(self.modal.mode(), Mode::Insert | Mode::Visual(_)) {
                self.execute(Command::LeaveInsert);
            }
        }
        self.retire_pi_history();
        self.clear_pi_question();
        self.pi.interaction = questions::Interaction::default();
        self.disconnect_pi_delivery();
        let mut notice = "Fresh Pi session; nothing sent";
        if self.has_pi_draft() {
            let draft = self.pi_draft_value();
            // Pi may report a prospective path before creating a session file.
            // Don't make those drafts unreachable or seed the new conversation with them.
            if let Some(path) = previous_file
                && !self.pi.held.contains_key(&DraftKey::File(path.clone()))
            {
                self.pi.held.insert(DraftKey::File(path), draft);
                notice = "Fresh Pi session; old draft kept for resume";
            } else {
                let row = self.pi.delivery.row(PiQueueKind::Recovery, draft);
                self.pi.delivery.recover(row);
                notice = "Fresh Pi session; recover the old draft via :piqueue";
            }
        }
        self.pi.draft_key = None;
        self.pi.session_file = None;
        self.pi.session_id = None;
        self.pi.session_name = None;
        self.pi.thinking = None;
        self.pi.model = None;
        self.pi.stats = None;
        self.pi.selection_epoch = self.pi.selection_epoch.wrapping_add(1);
        self.pi.submitted = false;
        self.pi.state = State::Starting;
        self.pi.cached = pi::starting().ok().map(Box::new);
        self.pi.reset_transcript = true;
        self.replace_pi_draft(empty_draft());
        self.flush_pi_view();
        self.message = notice.into();
    }
}
