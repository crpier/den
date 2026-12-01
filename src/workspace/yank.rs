//! A short, revision-local decoration for ordinary yanks.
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

pub(super) struct YankPulse {
    pane: PaneId,
    document: DocumentId,
    revision: u64,
    deadline: Instant,
    shape: YankShape,
}

impl Workspace {
    pub(super) fn mark_yank(&mut self, shape: YankShape) {
        if self.prompt_limit.is_none() && !self.replaying_macro() && !self.repeating {
            self.yank_pulse = Some(YankPulse {
                pane: self.active_pane(),
                document: self.active_document_id(),
                revision: self.document.revision(),
                deadline: Instant::now() + DURATION,
                shape,
            });
        }
    }

    pub fn yank_deadline(&self) -> Option<Instant> {
        self.yank_pulse.as_ref().map(|pulse| pulse.deadline)
    }

    pub fn expire_yank(&mut self, now: Instant) {
        if self.yank_deadline().is_some_and(|deadline| deadline <= now) {
            self.yank_pulse = None;
        }
    }

    pub(crate) fn yank_shape(&self, pane: PaneId) -> Option<&YankShape> {
        let pulse = self.yank_pulse.as_ref()?;
        (pulse.pane == pane
            && self.active_pane() == pane
            && self.active_document_id() == pulse.document
            && self.document.revision() == pulse.revision
            && Instant::now() < pulse.deadline)
            .then_some(&pulse.shape)
    }
}
