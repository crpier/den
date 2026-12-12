//! A short, revision-local decoration for ordinary yanks and sent copies.
use super::{DocumentId, PaneId, Workspace, modal_target::ModalTarget};
use crate::editing::selection::Block;
use std::{
    ops::Range,
    sync::Arc,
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

impl PendingYank {
    pub(super) fn new(pane: PaneId, document: DocumentId, revision: u64, shape: YankShape) -> Self {
        Self {
            pane,
            document,
            revision,
            shape,
        }
    }

    fn is_current(&self, pane: PaneId, document: DocumentId, revision: u64) -> bool {
        self.pane == pane && self.document == document && self.revision == revision
    }
}

impl YankPulse {
    pub(super) fn new(source: PendingYank) -> Self {
        Self {
            source,
            deadline: Instant::now() + DURATION,
        }
    }

    fn shape_if_current(
        &self,
        pane: PaneId,
        document: DocumentId,
        revision: u64,
    ) -> Option<&YankShape> {
        (self.source.is_current(pane, document, revision) && Instant::now() < self.deadline)
            .then_some(&self.source.shape)
    }
}

impl ModalTarget {
    pub(crate) fn yank_shape(&self) -> Option<&YankShape> {
        self.state.yank_pulse.as_ref()?.shape_if_current(
            self.window.pane,
            self.window.document,
            self.document.revision(),
        )
    }
}

impl Workspace {
    pub(super) fn finish_sent_yank(&mut self, pending: PendingYank) {
        if pending.is_current(
            self.active_pane(),
            self.active_document_id(),
            self.document.revision(),
        ) && !self.replaying_macro()
            && !self.edit_state.repeating
        {
            self.edit_state.yank_pulse = Some(YankPulse::new(pending));
        }
    }

    pub(super) fn finish_generated_yank(&mut self, pending: PendingYank, origin: &Arc<()>) {
        if let Some(buffer) = self.detached_text_mut()
            && buffer
                .state
                .generated_text
                .as_ref()
                .is_some_and(|target| Arc::ptr_eq(target, origin))
            && pending.is_current(
                buffer.window.pane,
                buffer.window.document,
                buffer.document.revision(),
            )
        {
            buffer.state.yank_pulse = Some(YankPulse::new(pending));
        }
    }

    pub(crate) fn detached_text_mut(&mut self) -> Option<&mut ModalTarget> {
        if self.quickfix_focused() {
            self.quickfix_buffer_mut()
        } else if self.pi_queue_focused() {
            self.pi_queue_buffer_mut()
        } else {
            self.diff_text_mut()
        }
    }

    pub fn yank_deadline(&self) -> Option<Instant> {
        self.edit_state
            .yank_pulse
            .iter()
            .chain(
                self.detached_text()
                    .and_then(|buffer| buffer.state.yank_pulse.as_ref()),
            )
            .map(|pulse| pulse.deadline)
            .min()
    }

    pub fn expire_yank(&mut self, now: Instant) {
        self.edit_state
            .yank_pulse
            .take_if(|pulse| pulse.deadline <= now);
        if let Some(buffer) = self.detached_text_mut() {
            buffer
                .state
                .yank_pulse
                .take_if(|pulse| pulse.deadline <= now);
        }
    }

    pub(crate) fn yank_shape(&self, pane: PaneId) -> Option<&YankShape> {
        (self.active_pane() == pane).then_some(())?;
        self.edit_state.yank_pulse.as_ref()?.shape_if_current(
            pane,
            self.active_document_id(),
            self.document.revision(),
        )
    }
}
