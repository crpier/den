//! Unsent drafts have no delivery history. Only a verified native identity may
//! restore an inactive draft automatically; every inactive draft can also be
//! recovered explicitly, even if its native file has since disappeared.
use std::path::Path;

use crate::{editing::registers::RegisterValue, workspace::pi::PiSavedSession};

use super::{
    State, Workspace,
    delivery::{PiQueueKind, PiQueueRow, empty_draft},
};

const MAX_INACTIVE_DRAFTS: usize = 64;

#[derive(Default)]
enum Home {
    #[default]
    Unverified,
    Fresh,
    Saved(PiSavedSession),
}

#[derive(Default)]
pub(super) struct Drafts {
    home: Home,
    // A disconnected draft stays editable in its own buffer, including at the
    // inactive limit. Preserve its origin when the session info is cleared.
    disconnected_origin: Option<String>,
    inactive: Vec<RetainedDraft>,
}

pub(super) enum DraftAttachment {
    Resume,
    Fresh,
    ReopenUnsent,
}

struct RetainedDraft {
    session: Option<PiSavedSession>,
    row: PiQueueRow,
}

impl Drafts {
    pub(super) fn invalidate_fresh_return(&mut self) {
        if matches!(self.home, Home::Fresh) {
            self.home = Home::Unverified;
        }
    }

    pub(super) fn rows(&self) -> impl Iterator<Item = &PiQueueRow> {
        self.inactive.iter().map(|draft| &draft.row)
    }

    pub(super) fn recover(&mut self, id: u64) -> Option<RegisterValue> {
        let index = self.inactive.iter().position(|draft| draft.row.id == id)?;
        Some(self.inactive.remove(index).row.value)
    }

    fn take_for(&mut self, session: &PiSavedSession) -> Option<RegisterValue> {
        let mut matches = self
            .inactive
            .iter()
            .enumerate()
            .filter(|(_, draft)| draft.session.as_ref() == Some(session));
        let (index, _) = matches.next()?;
        if matches.next().is_some() {
            // Never guess among competing drafts for the same conversation.
            return None;
        }
        Some(self.inactive.remove(index).row.value)
    }
}

impl Workspace {
    pub(in crate::workspace::panes) fn has_unsent_pi_drafts(&self) -> bool {
        self.has_pi_draft()
            || !self.pi.drafts.inactive.is_empty()
            || !self.pi.delivery.recovery.is_empty()
    }

    pub(super) fn pi_draft_slot_available(&mut self) -> bool {
        if self.pi.drafts.inactive.len() < MAX_INACTIVE_DRAFTS {
            return true;
        }
        self.message = "Pi draft storage full; recover a draft via :piqueue".into();
        false
    }

    pub(super) fn returns_to_unsent_pi_draft(&self, directory: &Path) -> bool {
        self.pi.state == State::Disconnected
            && matches!(self.pi.drafts.home, Home::Fresh)
            && self.pi.directory.as_deref() == Some(directory)
    }

    pub(super) fn confirm_pi_draft_home(&mut self, session: PiSavedSession) {
        if matches!(&self.pi.drafts.home, Home::Saved(current) if current == &session) {
            return;
        }
        // A preflight can verify the file while leaving it. Record the
        // identity then, but don't replace the closing or switching draft.
        if !matches!(self.pi.state, State::Closing | State::Switching)
            && self
                .pi
                .drafts
                .inactive
                .iter()
                .any(|draft| draft.session.as_ref() == Some(&session))
        {
            if !self.has_pi_draft()
                && let Some(value) = self.pi.drafts.take_for(&session)
            {
                self.replace_pi_draft(value);
                self.message = "Restored Pi draft from memory".into();
            } else {
                self.message = "Pi draft not restored automatically; recover via :piqueue".into();
            }
        }
        self.pi.drafts.home = Home::Saved(session);
    }

    pub(super) fn remember_disconnected_pi_draft(&mut self) {
        if self.pi.delivery.draft_origin().is_some() {
            // Keep the editable draft, but don't automatically reload an
            // unacknowledged submission into another attachment.
            self.pi.drafts.home = Home::Unverified;
        } else if self.pi.state == State::Switching && self.pi.switch_draft.is_none() {
            // The new-session command may have reached Pi.
            self.pi.drafts.invalidate_fresh_return();
        }
        self.pi.drafts.disconnected_origin = Some(self.pi_draft_origin());
    }

    pub(super) fn rotate_pi_draft(&mut self, attachment: DraftAttachment) -> bool {
        if self.pi.draft == Some(self.active_document_id()) {
            self.leave_pi_view_editing();
        }
        let mut retained = false;
        let next = if matches!(attachment, DraftAttachment::ReopenUnsent) {
            self.pi_draft_value()
        } else {
            if self.has_pi_draft() {
                let mut row = self
                    .pi
                    .delivery
                    .row(PiQueueKind::UnsentDraft, self.pi_draft_value());
                row.origin = Some(self.pi_draft_origin());
                let session = match std::mem::take(&mut self.pi.drafts.home) {
                    Home::Saved(session) => Some(session),
                    _ => None,
                };
                // The caller checked the budget before requesting a handoff.
                debug_assert!(self.pi.drafts.inactive.len() < MAX_INACTIVE_DRAFTS);
                self.pi.drafts.inactive.push(RetainedDraft { session, row });
                retained = true;
            }
            empty_draft()
        };
        self.pi.drafts.home = match attachment {
            DraftAttachment::Resume => Home::Unverified,
            DraftAttachment::Fresh | DraftAttachment::ReopenUnsent => Home::Fresh,
        };
        self.pi.drafts.disconnected_origin = None;
        self.replace_pi_draft(next);
        retained
    }

    fn pi_draft_origin(&self) -> String {
        if let Some(origin) = &self.pi.drafts.disconnected_origin {
            return origin.clone();
        }
        let name = self
            .pi
            .session_name
            .as_deref()
            .filter(|name| !name.is_empty());
        let file = self.pi.session_file.as_deref().and_then(Path::file_name);
        let cwd = self.pi.directory.as_deref().map(|path| path.display());
        let source = name
            .map(str::to_owned)
            .or_else(|| file.map(|file| file.to_string_lossy().into_owned()))
            .or_else(|| self.pi.session_id.clone());
        match (source, cwd) {
            (Some(source), Some(cwd)) => format!("{source} · {cwd}"),
            (Some(source), None) => source,
            (None, Some(cwd)) => format!("Unfiled session · {cwd}"),
            (None, None) => "Unverified Pi session".to_owned(),
        }
    }
}
