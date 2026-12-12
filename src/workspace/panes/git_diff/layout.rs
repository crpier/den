//! Patch row identity and the bounded projection of an editable comparison.
//!
//! The editor supplies its ordinary viewport (including wrap boundaries). Git
//! inserts virtual rows around those segments and aligns index lines to them.
//! Virtual rows never become positions in the working document.
use std::{collections::VecDeque, ops::Range, sync::Arc};

use crate::{
    document::Document,
    editing::{ScrollPosition, motions::first_nonblank},
    workspace::{DiffHunk, DocumentView, Viewport, scroll::cursor_context},
};

#[derive(Default)]
pub(super) struct ChangeIndex {
    // Includes an end sentinel so ordinal lookup never has to count rows.
    starts: Vec<usize>,
    pub(super) has_replacements: bool,
}

impl ChangeIndex {
    pub(super) fn new(hunks: &[Arc<DiffHunk>]) -> Self {
        let mut next = 0;
        let mut starts = Vec::with_capacity(hunks.len() + 1);
        let mut has_replacements = false;
        for hunk in hunks {
            starts.push(next);
            next += hunk.old.len() + hunk.new.len();
            has_replacements |= !hunk.old.is_empty() && !hunk.new.is_empty();
        }
        starts.push(next);
        Self {
            starts,
            has_replacements,
        }
    }

    pub(super) fn with<'a>(&'a self, hunks: &'a [Arc<DiffHunk>]) -> Changes<'a> {
        Changes {
            hunks,
            starts: &self.starts,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Changes<'a> {
    hunks: &'a [Arc<DiffHunk>],
    starts: &'a [usize],
}

#[derive(Clone, Copy)]
pub(super) enum ChangedSide {
    Removed,
    Added,
}

pub(super) struct PatchLocation {
    pub(super) hunk: usize,
    pub(super) side: ChangedSide,
    pub(super) offset: usize,
}

impl PatchLocation {
    pub(super) fn patch_row(&self, hunk: &DiffHunk) -> usize {
        let removed = match self.side {
            ChangedSide::Removed => 0,
            ChangedSide::Added => hunk.old.len(),
        };
        hunk.before.len() + 1 + removed + self.offset
    }
}

impl<'a> Changes<'a> {
    pub(super) const EMPTY: Self = Self {
        hunks: &[],
        starts: &[],
    };

    pub(super) fn first(self, hunk: usize) -> usize {
        self.starts[hunk]
    }

    pub(super) fn locate(self, ordinal: usize) -> Option<PatchLocation> {
        let at = self.starts.partition_point(|&start| start <= ordinal);
        let hunk = at.checked_sub(1)?;
        let old = self.hunks.get(hunk)?.old.len();
        let offset = ordinal - self.first(hunk);
        let (side, offset) = if offset < old {
            (ChangedSide::Removed, offset)
        } else {
            (ChangedSide::Added, offset - old)
        };
        Some(PatchLocation { hunk, side, offset })
    }

    fn finished(self, line: usize) -> usize {
        self.hunks
            .partition_point(|h| h.new_start + h.new.len() <= line)
    }

    fn working_hunk(self, at: usize, line: usize) -> Option<&'a DiffHunk> {
        self.hunks
            .get(at)
            .map(Arc::as_ref)
            .filter(|h| h.new_start <= line)
    }

    pub(crate) fn at_working_line(self, line: usize) -> Option<(usize, Range<usize>)> {
        let at = self.finished(line);
        let hunk = self.working_hunk(at, line)?;
        let first = self.first(at);
        let added = first + hunk.old.len();
        Some((added + line - hunk.new_start, first..added))
    }

    pub(crate) fn working_position(self, line: usize) -> Option<usize> {
        if let Some((ordinal, _)) = self.at_working_line(line) {
            return Some(ordinal);
        }
        // A deletion anchored on this line has not been passed yet.
        let at = self.hunks.partition_point(|h| h.new_start < line);
        self.starts.get(at)?.checked_sub(1)
    }

    pub(crate) fn working_selection(self, lines: Range<usize>) -> Option<Range<usize>> {
        let range = |at: usize, h: &DiffHunk| {
            let start = lines.start.max(h.new_start);
            let end = lines.end.min(h.new_start + h.new.len());
            (start < end).then(|| {
                let first = self.first(at) + h.old.len();
                first + start - h.new_start..first + end - h.new_start
            })
        };
        let start = self.finished(lines.start);
        let end = self.hunks.partition_point(|h| h.new_start < lines.end);
        let mut ranges = self
            .hunks
            .get(start..end)?
            .iter()
            .enumerate()
            .filter_map(|(i, h)| range(start + i, h));
        let first = ranges.next()?;
        Some(first.start..ranges.next_back().map_or(first.end, |r| r.end))
    }

    pub(super) fn working_layout(
        self,
        document: &Document,
        view: &DocumentView,
        viewport: &Viewport,
        split: bool,
    ) -> WorkingLayout {
        let height = viewport.height();
        let caret = viewport.caret.map_or(0, |(_, y)| usize::from(y));
        let wrapped = viewport.wrapped.as_ref();
        let base_rows = wrapped.map_or_else(
            || height.min(document.line_count().saturating_sub(view.top_line)),
            |layout| layout.rows.len(),
        );
        let mut window = WorkingWindow::new(height, caret);
        for base in 0..=base_rows {
            if window.full() {
                break;
            }
            let (line, leading) = if base == base_rows {
                // A deletion after the final working line has no editable row.
                let following = wrapped
                    .and_then(|layout| layout.rows.last())
                    .map_or(view.top_line + base, |segment| {
                        segment.start.line + usize::from(segment.last)
                    });
                if following != document.line_count() {
                    break;
                }
                (following, true)
            } else {
                wrapped.map_or((view.top_line + base, true), |layout| {
                    let start = layout.rows[base].start;
                    (start.line, start.byte == 0)
                })
            };
            let finished = self.finished(line);
            let prior = finished.checked_sub(1).and_then(|i| self.hunks.get(i));
            let current = self.working_hunk(finished, line);
            if leading {
                if let Some(h) = prior.filter(|h| h.new_start + h.new.len() == line) {
                    let paired = if split {
                        h.new.len()
                    } else if h.new.is_empty() {
                        0
                    } else {
                        h.old.len()
                    };
                    window.removed(h, self.first(finished - 1), paired);
                }
                if !split && let Some(h) = current.filter(|h| h.new_start == line) {
                    window.removed(h, self.first(finished), 0);
                }
            }
            if base == base_rows {
                break;
            }
            let index = if !split || !leading {
                None
            } else if let Some(h) = current {
                let offset = line - h.new_start;
                if offset < h.old.len() {
                    Some(IndexRow {
                        line: h.old_start + offset,
                        removed: Some(self.first(finished) + offset),
                    })
                } else {
                    None
                }
            } else {
                let line = prior.map_or(line, |h| {
                    h.old_start + h.old.len() + line - (h.new_start + h.new.len())
                });
                Some(IndexRow {
                    line,
                    removed: None,
                })
            };
            window.push(WorkingRow {
                index,
                working: Some(WorkingSegment {
                    viewport_row: base,
                    line,
                    added: current.map(|h| self.first(finished) + h.old.len() + line - h.new_start),
                }),
            });
        }
        let caret = viewport.caret.and_then(|(column, base)| {
            let row = window.rows.iter().position(|row| {
                row.working
                    .is_some_and(|part| part.viewport_row == usize::from(base))
            })?;
            Some((column, row as u16))
        });
        WorkingLayout {
            rows: window.rows.into(),
            caret,
        }
    }
}

pub(crate) struct WorkingRow {
    pub(crate) working: Option<WorkingSegment>,
    /// Absent for alignment gaps and unified working rows.
    pub(crate) index: Option<IndexRow>,
}

#[derive(Clone, Copy)]
pub(crate) struct WorkingSegment {
    /// Row in the ordinary editor viewport, before inserting virtual rows.
    pub(crate) viewport_row: usize,
    pub(crate) line: usize,
    pub(crate) added: Option<usize>,
}

#[derive(Clone, Copy)]
pub(crate) struct IndexRow {
    pub(crate) line: usize,
    pub(crate) removed: Option<usize>,
}

pub(crate) struct WorkingLayout {
    pub(crate) rows: Vec<WorkingRow>,
    pub(crate) caret: Option<(u16, u16)>,
}

impl WorkingLayout {
    pub(in crate::workspace) fn screen_target(
        &self,
        document: &Document,
        viewport: &Viewport,
        position: ScrollPosition,
        count: usize,
        context: bool,
    ) -> Option<usize> {
        let bottom = self.rows.len().checked_sub(1)?;
        let delta = count.saturating_sub(1);
        let mut target = match position {
            ScrollPosition::Top => delta.min(bottom),
            ScrollPosition::Center => bottom / 2,
            ScrollPosition::Bottom => bottom.saturating_sub(delta),
        };
        if context {
            let (above, below) = cursor_context(viewport.height());
            let at_start = self.rows[0].working.is_some_and(|row| {
                row.line == 0
                    && viewport
                        .wrapped
                        .as_ref()
                        .is_none_or(|wrap| wrap.rows[row.viewport_row].start.byte == 0)
            });
            let at_end = self.rows[bottom].working.is_some_and(|row| {
                row.line == document.line_count() - 1
                    && viewport
                        .wrapped
                        .as_ref()
                        .is_none_or(|wrap| wrap.rows[row.viewport_row].last)
            });
            let max = if at_end {
                bottom
            } else {
                bottom.saturating_sub(below)
            };
            target = target.clamp(if at_start { 0 } else { above.min(max) }, max);
        }
        // A screen position may be an index-only row. Land on the nearest
        // editable row, preferring the inside of the viewport when tied.
        let (_, row) = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, row)| row.working.map(|part| (i, part)))
            .min_by_key(|(i, _)| {
                (
                    i.abs_diff(target),
                    match position {
                        ScrollPosition::Bottom => *i,
                        _ => bottom - *i,
                    },
                )
            })?;
        let nonblank = first_nonblank(document, row.line);
        if let Some(wrapped) = &viewport.wrapped {
            let segment = wrapped.rows[row.viewport_row];
            let start = document.line_start(row.line);
            if segment.start.byte != 0 || (!segment.last && nonblank >= start + segment.end) {
                return Some(start + segment.start.byte);
            }
        }
        Some(nonblank)
    }
}

struct WorkingWindow {
    rows: VecDeque<WorkingRow>,
    height: usize,
    caret: usize,
    showed_caret: bool,
}

impl WorkingWindow {
    fn new(height: usize, caret: usize) -> Self {
        Self {
            rows: VecDeque::with_capacity(height),
            height,
            caret,
            showed_caret: false,
        }
    }

    fn full(&self) -> bool {
        self.height == 0 || (self.showed_caret && self.rows.len() == self.height)
    }

    fn push(&mut self, row: WorkingRow) {
        if self.full() {
            return;
        }
        if self.rows.len() == self.height {
            self.rows.pop_front();
        }
        self.showed_caret |= row
            .working
            .is_some_and(|part| part.viewport_row == self.caret);
        self.rows.push_back(row);
    }

    fn removed(&mut self, hunk: &DiffHunk, first: usize, paired: usize) {
        // Only a viewport-sized tail can survive before the working caret.
        // Keep the existing inline window on long removals; the hunk reader
        // is the navigable view of the complete removed text.
        let from = paired.max(hunk.old.len().saturating_sub(self.height));
        for offset in from..hunk.old.len() {
            if self.full() {
                break;
            }
            self.push(WorkingRow {
                working: None,
                index: Some(IndexRow {
                    line: hunk.old_start + offset,
                    removed: Some(first + offset),
                }),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::{DiffContextLine, DiffLine, PatchText};

    fn hunk(at: usize, removed: usize, added: usize) -> Arc<DiffHunk> {
        let lines = |len| {
            (0..len)
                .map(|i| DiffLine {
                    number: at + i + 1,
                    text: "changed".into(),
                    no_newline: false,
                })
                .collect()
        };
        Arc::new(DiffHunk {
            header: "@@".into(),
            old_start: at,
            new_start: at,
            before: vec![DiffContextLine {
                old_number: at,
                new_number: at,
                text: "context".into(),
            }],
            old: lines(removed),
            new: lines(added),
            after: Vec::new(),
        })
    }

    #[test]
    fn patch_locations_agree_with_the_generated_buffer() {
        let hunks = [hunk(2, 2, 1), hunk(9, 0, 2)];
        let index = ChangeIndex::new(&hunks);
        let changes = index.with(&hunks);
        let mut patch = PatchText::new(&hunks, true, 0, 0);
        for ordinal in 0..5 {
            let location = changes.locate(ordinal).unwrap();
            patch.land_at(location.hunk, location.patch_row(&hunks[location.hunk]));
            let entry = &patch.rows[patch.buffer.cursor_line()];
            assert_eq!(entry.hunk, location.hunk);
            assert_eq!(entry.ordinal, Some(ordinal));
        }
        assert_eq!(
            patch
                .rows
                .iter()
                .filter(|row| row.ordinal.is_none())
                .count(),
            4
        );
        assert!(changes.locate(5).is_none());
    }

    #[test]
    fn working_selection_requires_changed_working_lines_and_keeps_patch_order() {
        let hunks = [hunk(2, 1, 2), hunk(5, 1, 0), hunk(9, 1, 1)];
        let index = ChangeIndex::new(&hunks);
        let changes = index.with(&hunks);
        assert_eq!(changes.working_selection(3..4), Some(2..3));
        assert_eq!(changes.working_selection(3..10), Some(2..6));
        assert_eq!(changes.working_selection(4..9), None);
        assert_eq!(changes.working_position(0), None);
        assert_eq!(changes.working_position(3), Some(2));
        assert_eq!(changes.working_position(5), Some(2));
        assert_eq!(changes.working_position(7), Some(3));
        assert_eq!(changes.at_working_line(9), Some((5, 4..5)));
    }
}
