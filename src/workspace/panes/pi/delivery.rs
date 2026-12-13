//! Den owns follow-ups only until dispatch; Pi owns its independent wire queues.
use std::collections::VecDeque;

use crate::{
    document::{Document, RichPart},
    editing::registers::{RegisterKind, RegisterValue},
    workspace::pi::{
        PiDelivery, PiDeliveryKind, PiMessage, PiNoticeLevel, PiRequest, PiSessionStats,
    },
};

use super::{DocumentId, Effect, State, Workspace};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PiQueueKind {
    Steer,
    RemoteFollowUp,
    FollowUp,
    Recovery,
    UnsentDraft,
    Compact,
}

pub(crate) struct PiQueueRow {
    pub(crate) id: u64,
    pub(crate) kind: PiQueueKind,
    pub(crate) value: RegisterValue,
    pub(crate) origin: Option<String>,
}

impl PiQueueRow {
    pub(crate) fn label(&self) -> &'static str {
        match self.kind {
            PiQueueKind::Steer => "Steer · Pi",
            PiQueueKind::RemoteFollowUp => "Follow up · Pi",
            PiQueueKind::FollowUp => "Follow up",
            PiQueueKind::Recovery => "Recover · not queued",
            PiQueueKind::UnsentDraft => "Draft · not queued",
            PiQueueKind::Compact => "Compact when idle",
        }
    }

    pub(crate) fn retractable(&self) -> bool {
        matches!(
            self.kind,
            PiQueueKind::FollowUp
                | PiQueueKind::Recovery
                | PiQueueKind::UnsentDraft
                | PiQueueKind::Compact
        )
    }
}

const MAX_SNAPSHOTS: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DraftOrigin {
    Buffer(DocumentId, u64),
    Parked,
}

struct Submission {
    row: PiQueueRow,
    intent: Intent,
}

#[derive(Clone, Copy)]
enum Intent {
    Prompt(DraftOrigin),
    Steer(DraftOrigin),
    FollowUp,
}

impl Intent {
    fn kind(self) -> PiDeliveryKind {
        match self {
            Self::Prompt(_) => PiDeliveryKind::Prompt,
            Self::Steer(_) => PiDeliveryKind::Steer,
            Self::FollowUp => PiDeliveryKind::FollowUp,
        }
    }

    fn origin_mut(&mut self) -> Option<&mut DraftOrigin> {
        match self {
            Self::Prompt(origin) | Self::Steer(origin) => Some(origin),
            Self::FollowUp => None,
        }
    }

    fn origin(self) -> Option<DraftOrigin> {
        match self {
            Self::Prompt(origin) | Self::Steer(origin) => Some(origin),
            Self::FollowUp => None,
        }
    }
}

#[derive(Default)]
pub(super) struct Delivery {
    pub(super) follow_ups: VecDeque<PiQueueRow>,
    in_flight: Option<Submission>,
    pub(super) compact: Option<PiQueueRow>,
    pub(super) compact_probe: Option<u64>,
    pub(super) compact_active: Option<PiQueueRow>,
    pub(super) compact_since: u64,
    pub(super) automatic_compaction: u64,
    pub(super) recovery: Vec<PiQueueRow>,
    remote: Vec<PiQueueRow>,
    sequence: u64,
}

impl Delivery {
    pub(super) fn row(&mut self, kind: PiQueueKind, value: RegisterValue) -> PiQueueRow {
        self.sequence += 1;
        PiQueueRow {
            id: self.sequence,
            kind,
            value,
            origin: None,
        }
    }

    fn dispatch(&mut self, row: PiQueueRow, intent: Intent, message: PiMessage) -> PiRequest {
        debug_assert!(self.in_flight.is_none(), "Pi delivery is serial");
        let id = row.id;
        self.in_flight = Some(Submission { row, intent });
        PiRequest::Deliver(PiDelivery {
            id,
            kind: intent.kind(),
            message,
        })
    }

    fn take_submission(&mut self, id: u64) -> Option<Submission> {
        if self.in_flight.as_ref()?.row.id != id {
            return None;
        }
        self.in_flight.take()
    }

    pub(super) fn has_in_flight(&self) -> bool {
        self.in_flight.is_some()
    }

    pub(super) fn draft_origin(&self) -> Option<DraftOrigin> {
        self.in_flight.as_ref()?.intent.origin()
    }

    pub(super) fn move_draft_origin(&mut self, from: DraftOrigin, to: DraftOrigin) {
        if let Some(origin) = self
            .in_flight
            .as_mut()
            .and_then(|item| item.intent.origin_mut())
            && *origin == from
        {
            *origin = to;
        }
    }

    pub(super) fn pending(&self) -> bool {
        self.has_in_flight()
            || self.compact.is_some()
            || self.compact_probe.is_some()
            || self.compact_active.is_some()
            || !self.follow_ups.is_empty()
            || !self.remote.is_empty()
    }

    pub(super) fn len(&self) -> usize {
        self.follow_ups.len() + self.recovery.len() + usize::from(self.has_in_flight())
    }

    pub(super) fn rows(&self) -> impl Iterator<Item = &PiQueueRow> {
        self.remote
            .iter()
            .chain(&self.follow_ups)
            .chain(&self.recovery)
            .chain(&self.compact)
    }

    pub(super) fn retract(&mut self, id: u64) -> Result<RegisterValue, &'static str> {
        if self.compact.as_ref().is_some_and(|row| row.id == id) {
            return self
                .compact
                .take()
                .map(|row| row.value)
                .ok_or("Compaction already started");
        }
        if let Some(position) = self.follow_ups.iter().position(|row| row.id == id) {
            return self
                .follow_ups
                .remove(position)
                .map(|row| row.value)
                .ok_or("Pi delivery already started");
        }
        if let Some(position) = self.recovery.iter().position(|row| row.id == id) {
            return Ok(self.recovery.remove(position).value);
        }
        Err("Pi delivery already started or is owned by Pi")
    }

    pub(super) fn recover(&mut self, mut row: PiQueueRow) {
        row.kind = PiQueueKind::Recovery;
        self.recovery.push(row);
    }

    pub(super) fn disconnected(&mut self) {
        self.remote.clear();
        self.compact = None;
        self.compact_probe = None;
        self.compact_active = None;
        self.compact_since = 0;
        self.automatic_compaction = 0;
        while let Some(row) = self.follow_ups.pop_front() {
            self.recover(row);
        }
    }

    pub(super) fn remote(&mut self, steering: Vec<String>, follow_up: Vec<String>) {
        let mut previous = std::mem::take(&mut self.remote);
        for (kind, texts) in [
            (PiQueueKind::Steer, steering),
            (PiQueueKind::RemoteFollowUp, follow_up),
        ] {
            // Pi gives text, not IDs. Prefer the surviving suffix when identical
            // FIFO items have been consumed. Never use these IDs for withdrawal.
            let mut rows = Vec::with_capacity(texts.len());
            for text in texts.into_iter().rev() {
                let row = if let Some(index) = previous
                    .iter()
                    .rposition(|row| row.kind == kind && row.value.text() == text)
                {
                    previous.remove(index)
                } else {
                    self.row(kind, RegisterValue::new(&text, RegisterKind::Characterwise))
                };
                rows.push(row);
            }
            self.remote.extend(rows.into_iter().rev());
        }
    }
}

pub(super) fn draft_snapshot(document: &Document) -> RegisterValue {
    RegisterValue::from_content(document.rich_content(), RegisterKind::Characterwise)
}

pub(super) fn empty_draft() -> RegisterValue {
    RegisterValue::new("", RegisterKind::Characterwise)
}

pub(super) fn draft_document(value: &RegisterValue) -> Document {
    Document::from_pi_draft_snapshot(value.content())
}

fn draft_message(value: &RegisterValue) -> Result<PiMessage, &'static str> {
    let mut text = String::new();
    let mut from = 0;
    let mut images = Vec::new();
    for span in value.content().spans() {
        if let RichPart::Image(image) = &span.part {
            text.push_str(&value.text()[from..span.range.start]);
            images.push(image);
            from = span.range.end;
        }
    }
    text.push_str(&value.text()[from..]);
    PiMessage::new(text, &images)
}

fn compact_instructions(text: &str) -> Option<&str> {
    let instructions = text.strip_prefix("/compact")?;
    (instructions.is_empty() || instructions.starts_with(char::is_whitespace))
        .then(|| instructions.trim())
}

impl Workspace {
    pub(crate) fn pi_context_estimated(&self) -> bool {
        self.pi
            .stats
            .as_ref()
            .is_some_and(|stats| stats.context_estimated)
    }

    pub(super) fn pi_can_close(&self) -> bool {
        self.pi.state == State::Idle && !self.pi_busy_delivery()
    }

    pub(super) fn pi_busy_delivery(&self) -> bool {
        self.pi.interaction.waiting() || self.pi.delivery.pending()
    }

    pub(super) fn send_pi_prompt(&mut self, steer: bool) -> Option<Effect> {
        if !matches!(self.pi.state, State::Idle | State::Running) {
            self.message = if self.pi.state == State::Disconnected {
                "Pi is disconnected; the draft was kept"
            } else {
                "Pi is not accepting drafts yet; the draft was kept"
            }
            .into();
            return None;
        }
        // Counted Insert can still change the text on exit. Finish it before
        // routing commands or validating a snapshot; ordinary refusals should
        // leave Insert active so the user can keep typing.
        if self.editor().insert_will_expand() {
            self.finish_agent_draft_edit().ok()?;
        }
        match self.route_pi_draft_command(steer) {
            super::Routing::PassThrough => {}
            super::Routing::Handled => return None,
            super::Routing::Effect(effect) => return Some(effect),
        }
        if steer
            && (self.pi.state != State::Running
                || self.pi.delivery.has_in_flight()
                || self.pi.delivery.compact_active.is_some())
        {
            self.message = "No active Pi turn can accept this steer; draft kept".into();
            return None;
        }
        if self.pi_delivering_current_draft() {
            self.message = "Waiting for Pi to acknowledge this draft; nothing was resent".into();
            return None;
        }
        let origin = self.active_pi_draft_origin();
        let value = draft_snapshot(&self.document);
        let message = match draft_message(&value) {
            Ok(message) => message,
            Err(error) => {
                self.message = format!("{error}; draft kept");
                return None;
            }
        };
        if let Some(instructions) = compact_instructions(value.text()) {
            if steer || message.has_images() {
                self.message = "Submit /compact with Ctrl-y and without images; draft kept".into();
                return None;
            }
            self.finish_agent_draft_edit().ok()?;
            self.replace_pi_draft(empty_draft());
            return self
                .schedule_pi_compaction(instructions.to_owned())
                .map(Effect::Pi);
        }
        if value.text().trim().is_empty() && !message.has_images() {
            return None;
        }
        if let Err(error) = message.validate_model(self.pi.model.as_ref()) {
            self.message = format!("{error}; draft kept");
            return None;
        }
        if self.pi.delivery.len() >= MAX_SNAPSHOTS {
            self.message = "Pi delivery storage is full; draft kept".into();
            return None;
        }
        self.finish_agent_draft_edit().ok()?;
        if !steer && (self.pi.state == State::Running || self.pi_busy_delivery()) {
            let row = self.pi.delivery.row(PiQueueKind::FollowUp, value);
            self.pi.delivery.follow_ups.push_back(row);
            self.replace_pi_draft(empty_draft());
            self.message = "Pi follow-up queued in Den".into();
            return self.next_pi_delivery().map(Effect::Pi);
        }
        let intent = if steer {
            Intent::Steer(origin)
        } else {
            Intent::Prompt(origin)
        };
        let row = self.pi.delivery.row(PiQueueKind::Recovery, value);
        let request = self.pi.delivery.dispatch(row, intent, message);
        self.pi.state = State::Running;
        if let Some(id) = self.pi.transcript {
            self.focus_pi_window(id);
        }
        Some(Effect::Pi(request))
    }

    pub(super) fn schedule_pi_compaction(&mut self, instructions: String) -> Option<PiRequest> {
        if !matches!(self.pi.state, State::Idle | State::Running) {
            self.message = "Attach a Pi session before requesting compaction".into();
            return None;
        }
        if instructions.len() > crate::workspace::pi::MAX_DRAFT_BYTES {
            self.message = "Pi compaction instructions exceed the draft limit".into();
            return None;
        }
        let value = RegisterValue::new(&instructions, RegisterKind::Characterwise);
        let delivery = &mut self.pi.delivery;
        if let Some(row) = &mut delivery.compact {
            row.value = value;
        } else {
            delivery.compact_since = delivery.automatic_compaction;
            delivery.compact = Some(delivery.row(PiQueueKind::Compact, value));
        }
        self.next_pi_delivery()
    }

    pub(super) fn next_pi_delivery(&mut self) -> Option<PiRequest> {
        let delivery = &self.pi.delivery;
        if self.pi.state != State::Idle
            || self.pi.interaction.waiting()
            || self.pi.models_pending
            || delivery.has_in_flight()
            || delivery.compact_active.is_some()
            || delivery.compact_probe.is_some()
        {
            return None;
        }
        while let Some(row) = self.pi.delivery.follow_ups.pop_front() {
            match draft_message(&row.value).and_then(|message| {
                message.validate_model(self.pi.model.as_ref())?;
                Ok(message)
            }) {
                Ok(message) => {
                    self.pi.state = State::Running;
                    return Some(self.pi.delivery.dispatch(row, Intent::FollowUp, message));
                }
                Err(error) => {
                    self.pi.delivery.recover(row);
                    self.pi_delivery_feedback(
                        PiNoticeLevel::Error,
                        format!("Pi follow-up was not sent: {error}. Kept for recovery."),
                    );
                }
            }
        }
        let delivery = &mut self.pi.delivery;
        let id = delivery.compact.as_ref()?.id;
        delivery.compact_probe = Some(id);
        Some(PiRequest::CompactCheck {
            id,
            since: delivery.compact_since,
        })
    }

    pub(super) fn pi_ready(&mut self) {
        if matches!(
            self.pi.state,
            State::Starting | State::Idle | State::Running
        ) && !self.pi.delivery.has_in_flight()
            && self.pi.delivery.compact_active.is_none()
        {
            self.pi.state = State::Idle;
            self.pi.quit = None;
        }
    }

    pub(super) fn pi_follow_up_deferred(&mut self, id: u64) {
        let delivery = &mut self.pi.delivery;
        if delivery
            .in_flight
            .as_ref()
            .is_some_and(|item| matches!(item.intent, Intent::FollowUp))
            && let Some(item) = delivery.take_submission(id)
        {
            delivery.follow_ups.push_front(item.row);
        }
    }

    pub(super) fn pi_compact_checked(
        &mut self,
        id: u64,
        result: Result<bool, String>,
    ) -> Option<PiRequest> {
        let delivery = &mut self.pi.delivery;
        if delivery.compact_probe != Some(id) {
            return None;
        }
        delivery.compact_probe = None;
        if delivery.compact.as_ref().is_none_or(|row| row.id != id) {
            return None;
        }
        match result {
            Err(error) => {
                delivery.compact = None;
                self.pi_compaction_feedback(
                    PiNoticeLevel::Error,
                    format!("Compaction not started: {error}"),
                );
            }
            Ok(_) if self.pi.state != State::Idle || !delivery.follow_ups.is_empty() => {}
            Ok(true) => {
                delivery.compact = None;
                self.pi_compaction_feedback(
                    PiNoticeLevel::Info,
                    "Pi already compacted after the last work".into(),
                );
            }
            Ok(false) => {
                let row = delivery.compact.take()?;
                let instructions = row.value.text().to_owned();
                delivery.compact_active = Some(row);
                self.pi.state = State::Running;
                return Some(PiRequest::Compact {
                    id,
                    instructions,
                    since: delivery.compact_since,
                });
            }
        }
        None
    }

    pub(super) fn pi_compact_deferred(&mut self, id: u64) {
        let delivery = &mut self.pi.delivery;
        if delivery.compact_probe == Some(id) {
            delivery.compact_probe = None;
        }
        if delivery
            .compact_active
            .as_ref()
            .is_some_and(|row| row.id == id)
        {
            let row = delivery.compact_active.take();
            if delivery.compact.is_none() {
                delivery.compact = row;
            }
        }
    }

    pub(super) fn pi_compact_finished(&mut self, id: u64, result: Result<(), String>) {
        if self
            .pi
            .delivery
            .compact_active
            .as_ref()
            .is_some_and(|row| row.id == id)
        {
            self.pi.delivery.compact_active = None;
            match result {
                Ok(()) => self.pi_compaction_feedback(
                    PiNoticeLevel::Info,
                    "Pi compacted the conversation".into(),
                ),
                Err(error) => self
                    .pi_compaction_feedback(PiNoticeLevel::Warning, format!("Compaction: {error}")),
            }
        }
    }

    pub(super) fn pi_context_compacted(
        &mut self,
        estimated: Option<u64>,
        window: Option<u64>,
        automatic: u64,
    ) {
        self.pi.delivery.automatic_compaction = automatic;
        self.pi
            .stats
            .get_or_insert_with(PiSessionStats::default)
            .set_compaction_context(estimated, window);
    }

    fn active_pi_draft_origin(&self) -> DraftOrigin {
        DraftOrigin::Buffer(self.active_document_id(), self.document.revision())
    }

    pub(super) fn pi_delivering_current_draft(&self) -> bool {
        self.pi.delivery.draft_origin() == Some(self.active_pi_draft_origin())
    }

    fn submission_still_in_draft(&self, item: &Submission) -> bool {
        match item.intent.origin() {
            Some(DraftOrigin::Parked) => self.pi.draft.is_none(),
            Some(DraftOrigin::Buffer(id, revision)) => {
                self.pi.draft == Some(id)
                    && self
                        .document_by_id(id)
                        .is_some_and(|doc| doc.revision() == revision)
            }
            None => false,
        }
    }

    pub(super) fn complete_pi_submission(
        &mut self,
        id: u64,
        result: Result<(), String>,
    ) -> Option<PiDeliveryKind> {
        let item = self.pi.delivery.take_submission(id)?;
        let kind = item.intent.kind();
        let still_in_draft = self.submission_still_in_draft(&item);
        match result {
            Ok(()) => {
                if still_in_draft {
                    self.replace_pi_draft(empty_draft());
                }
                self.pi.drafts.invalidate_fresh_return();
            }
            Err(error) => {
                if !still_in_draft {
                    self.pi.delivery.recover(item.row);
                }
                let message = if kind == PiDeliveryKind::FollowUp {
                    format!("Pi rejected the follow-up: {error}. Kept for recovery.")
                } else {
                    format!("Pi submission not confirmed: {error}. Draft kept.")
                };
                self.pi_delivery_feedback(PiNoticeLevel::Error, message);
            }
        }
        Some(kind)
    }

    fn pi_delivery_feedback(&mut self, level: PiNoticeLevel, message: String) {
        if self.is_pi_tab() {
            self.message.clone_from(&message);
        }
        self.pi_feedback(level, message);
    }

    pub(super) fn disconnect_pi_delivery(&mut self) {
        if let Some(item) = self.pi.delivery.in_flight.take()
            && !self.submission_still_in_draft(&item)
        {
            self.pi.delivery.recover(item.row);
        }
        self.pi.delivery.disconnected();
    }
}
