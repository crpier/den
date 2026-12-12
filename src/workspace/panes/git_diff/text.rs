//! Text projections of Git hunks. Lines contain only review text; the numbers,
//! signs, coverage identities and side labels are presentation metadata.
use super::{DocumentId, PaneArea, PaneId};
use crate::workspace::{DiffHunk, modal_target::ModalTarget, viewport::gutter};
use std::{ops::Range, sync::Arc};

pub(crate) struct PatchText {
    pub(crate) buffer: ModalTarget,
    pub(crate) rows: Vec<PatchRow>,
    hunks: Vec<usize>,
}

#[derive(Clone, Copy)]
pub(crate) struct PatchRow {
    pub(crate) hunk: usize,
    pub(crate) kind: PatchKind,
    pub(crate) ordinal: Option<usize>,
}

#[derive(Clone, Copy)]
pub(crate) enum PatchKind {
    Header,
    Before(usize),
    Removed(usize),
    Added(usize),
    After(usize),
}

impl PatchText {
    pub(super) fn new<'a>(
        hunks: impl IntoIterator<Item = &'a Arc<DiffHunk>>,
        headers: bool,
        pane: PaneId,
        id: DocumentId,
    ) -> Self {
        let mut text = String::new();
        let mut rows = Vec::new();
        let mut starts = Vec::new();
        let mut changes = 0;
        for (hunk, patch) in hunks.into_iter().enumerate() {
            starts.push(rows.len());
            let mut append = |line: &str, kind, changed: bool| {
                if !rows.is_empty() {
                    text.push('\n');
                }
                text.push_str(line);
                let ordinal = changed.then_some(changes);
                changes += usize::from(changed);
                rows.push(PatchRow {
                    hunk,
                    kind,
                    ordinal,
                });
            };
            if headers {
                append(&patch.header, PatchKind::Header, false);
            }
            for (i, row) in patch.before.iter().enumerate() {
                append(&row.text, PatchKind::Before(i), false);
            }
            for (i, row) in patch.old.iter().enumerate() {
                append(&row.text, PatchKind::Removed(i), true);
            }
            for (i, row) in patch.new.iter().enumerate() {
                append(&row.text, PatchKind::Added(i), true);
            }
            for (i, row) in patch.after.iter().enumerate() {
                append(&row.text, PatchKind::After(i), false);
            }
        }
        Self {
            buffer: generated(&text, pane, id),
            rows,
            hunks: starts,
        }
    }

    pub(super) fn line_for_hunk(&self, hunk: usize) -> usize {
        self.hunks.get(hunk).copied().unwrap_or(0)
    }

    pub(crate) fn position(&self) -> (usize, usize) {
        let row = self.buffer.cursor_line();
        self.rows.get(row).map_or((0, 0), |entry| {
            (entry.hunk, row - self.line_for_hunk(entry.hunk))
        })
    }

    pub(crate) fn visible_rows(&self) -> Range<usize> {
        let top = self.buffer.view.top_line.min(self.rows.len());
        let height = self
            .buffer
            .view
            .viewport()
            .map_or(0, |viewport| viewport.height());
        top..(top + height).min(self.rows.len())
    }

    pub(crate) fn ordinal_at_or_before_cursor(&self) -> Option<usize> {
        let at = self
            .buffer
            .cursor_line()
            .saturating_add(1)
            .min(self.rows.len());
        self.rows[..at].iter().rev().find_map(|row| row.ordinal)
    }

    pub(super) fn land_at(&mut self, hunk: usize, offset: usize) {
        let start = self.line_for_hunk(hunk);
        let end = self.hunks.get(hunk + 1).copied().unwrap_or(self.rows.len());
        land(
            &mut self.buffer,
            (start + offset).min(end.saturating_sub(1)),
            0,
        );
    }
}

pub(super) fn generated(text: &str, pane: PaneId, id: DocumentId) -> ModalTarget {
    let mut buffer = ModalTarget::new(text, None);
    buffer.window.pane = pane;
    buffer.window.document = id;
    buffer
}

pub(super) fn land(buffer: &mut ModalTarget, row: usize, byte_column: usize) {
    let start = buffer.document.line_start(row);
    buffer.view.cursor = crate::workspace::modal_target::clamped_cursor(
        &buffer.document,
        start
            .saturating_add(byte_column)
            .min(buffer.document.line_end(row)),
        crate::editing::Mode::Normal,
        false,
        None,
    );
    buffer.view.desired_column = None;
    buffer.view.forget_search_hit();
    buffer.prepare_viewport();
}

pub(super) fn resize(buffer: &mut ModalTarget, text_width: u16, height: u16) {
    // Expose the width left after presentation chrome to ordinary page/motion
    // and horizontal viewport code. Its line-number gutter is not painted.
    buffer.resize(PaneArea {
        x: 0,
        y: 0,
        width: text_width + gutter(&buffer.document),
        height,
    });
}

pub(crate) fn review_gutter(width: u16) -> u16 {
    if width >= 10 { 7 } else { 0 }
}
