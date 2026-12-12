//! A short, revision-local decoration for ordinary yanks and sent copies.
use super::{DocumentId, PaneId, Workspace};
use crate::editing::selection::Block;
use std::{
    ops::Range,
    time::{Duration, Instant},
};

const DURATION: Duration = Duration::from_millis(150);

#[derive(Clone)]
pub(crate) enum YankShape {
    Bytes(Range<usize>),
    Lines(std::ops::RangeInclusive<usize>),
    Block(Block),
}

impl YankShape {
    pub(crate) fn covers(&self, line: usize, byte: usize, column: usize, width: usize) -> bool {
        match self {
            Self::Bytes(range) => range.contains(&byte),
            Self::Lines(lines) => lines.contains(&line),
            Self::Block(block) => {
                block.lines.contains(&line) && block.covers_columns(column, width)
            }
        }
    }

    pub(crate) fn covers_empty_line(&self, line: usize, byte: usize) -> bool {
        match self {
            Self::Bytes(range) => range.contains(&byte),
            Self::Lines(lines) => lines.contains(&line),
            Self::Block(_) => false,
        }
    }
}

pub(super) struct PendingYank {
    pane: PaneId,
    document: DocumentId,
    revision: u64,
    shape: YankShape,
}

pub(super) struct YankPulse {
    source: PendingYank,
    deadline: Instant,
}

impl Workspace {
    pub(super) fn pending_yank(&self, shape: YankShape) -> PendingYank {
        PendingYank {
            pane: self.active_pane(),
            document: self.active_document_id(),
            revision: self.document.revision(),
            shape,
        }
    }

    pub(super) fn finish_sent_yank(&mut self, pending: PendingYank) {
        if self.active_pane() == pending.pane
            && self.active_document_id() == pending.document
            && self.document.revision() == pending.revision
        {
            self.mark_yank(pending.shape);
        }
    }

    pub(super) fn mark_yank(&mut self, shape: YankShape) {
        if self.prompt_limit.is_none() && !self.replaying_macro() && !self.repeating {
            self.yank_pulse = Some(YankPulse {
                source: self.pending_yank(shape),
                deadline: Instant::now() + DURATION,
            });
        }
    }

    pub fn yank_deadline(&self) -> Option<Instant> {
        self.yank_pulse
            .iter()
            .chain(
                self.quickfix_buffer()
                    .and_then(|buffer| buffer.yank_pulse.as_ref()),
            )
            .map(|pulse| pulse.deadline)
            .min()
    }

    pub fn expire_yank(&mut self, now: Instant) {
        self.yank_pulse.take_if(|pulse| pulse.deadline <= now);
        if let Some(buffer) = self.quickfix_buffer_mut() {
            buffer.yank_pulse.take_if(|pulse| pulse.deadline <= now);
        }
    }

    pub(crate) fn yank_shape(&self, pane: PaneId) -> Option<&YankShape> {
        let pulse = self.yank_pulse.as_ref()?;
        (pulse.source.pane == pane
            && self.active_pane() == pane
            && self.active_document_id() == pulse.source.document
            && self.document.revision() == pulse.source.revision
            && Instant::now() < pulse.deadline)
            .then_some(&pulse.source.shape)
    }
}
