//! Vertical cursor context and page navigation.
use super::{modal_target::Editor, viewport};
use crate::editing::{MAX_COUNT, Mode, PageSize, ScrollPosition, motions::first_nonblank};

// The reference Neovim configuration sets `scrolloff=4`.
const SCROLLOFF: usize = 4;

pub(super) fn cursor_context(height: usize) -> (usize, usize) {
    (
        SCROLLOFF.min(height.saturating_sub(1) / 2),
        SCROLLOFF.min(height / 2),
    )
}

pub(super) fn follow_cursor(top: usize, line: usize, height: usize, last: usize) -> usize {
    let (above, below) = cursor_context(height);
    // At EOF, don't scroll further down just to create context out of filler.
    let earliest = line
        .saturating_sub(height - 1 - below)
        .min(last.saturating_sub(height - 1));
    let latest = if line == last {
        // A full page forward can deliberately leave only EOF visible.
        line.saturating_sub(above).max(top.min(last))
    } else {
        line.saturating_sub(above)
    };
    top.clamp(earliest, latest)
}

/// Neovim's unwrapped search placement: keep nearby hits in context, but
/// center large jumps. The thresholds are asymmetric in `update_topline`:
/// a jump above the view centers sooner than a jump below it.
pub(super) fn follow_search(top: usize, line: usize, height: usize, last: usize) -> usize {
    let height = height.max(1);
    let (above, below) = cursor_context(height);
    let centered = (height - 1) / 2;
    let bottom = top.saturating_add(height - 1);
    let center_offset = if top > 0
        && line < top.saturating_add(above)
        && top.saturating_add(SCROLLOFF).saturating_sub(line)
            >= (height / 2).saturating_sub(1).max(2)
    {
        Some(centered)
    } else if bottom < last && line > bottom.saturating_sub(below) {
        if line.saturating_add(SCROLLOFF) > top.saturating_add(height * 2) {
            Some(centered)
        } else if line >= bottom.saturating_add(1 + height / 2) {
            // scroll_cursor_bot falls back to centering, preferring one extra
            // row above the caret when the pane height is even.
            Some(height / 2)
        } else {
            None
        }
    } else {
        None
    };
    center_offset.map_or_else(
        || follow_cursor(top, line, height, last),
        |offset| {
            line.saturating_sub(offset)
                .min(last.saturating_sub(height - 1))
        },
    )
}

impl Editor<'_> {
    pub(super) fn screen_target(
        &self,
        position: ScrollPosition,
        count: usize,
        context: bool,
    ) -> usize {
        let area = self.active_edit_area();
        let height = usize::from(area.height).max(1);
        let last = self.document.line_count() - 1;
        let wraps = self.active_wrap_width(area).is_some();
        let picture_rows =
            viewport::picture_rows(self.document, area, self.window.picture_graphics);
        let width = viewport::text_width(self.document, area.width);
        if let Some(viewer) = self
            .panes
            .as_deref()
            .and_then(|panes| panes.comparison(self.active_pane(), self.active_document_id()))
            .filter(|viewer| viewer.editable)
            && let Some(viewport) = self.view.prepared_viewport(
                self.document,
                self.active_document_id(),
                area,
                wraps,
                picture_rows,
            )
            && let Some(target) = viewer
                .working_layout(self.document, self.view, viewport, self.window.area.width)
                .screen_target(self.document, viewport, position, count, context)
        {
            return target;
        }
        if width > 0 && (wraps || picture_rows > 0) {
            let fallback;
            let layout = if let Some(layout) = self.view.prepared_rows(
                self.document,
                self.active_document_id(),
                area,
                wraps,
                picture_rows,
            ) {
                layout
            } else {
                fallback =
                    self.view
                        .wrapped_rows(self.document, width, height, picture_rows, wraps);
                &fallback
            };
            let bottom = layout.rows.len() - 1;
            let delta = count.clamp(1, MAX_COUNT) - 1;
            let mut target = match position {
                ScrollPosition::Top => delta.min(bottom),
                ScrollPosition::Center => bottom / 2,
                ScrollPosition::Bottom => bottom.saturating_sub(delta),
            };
            if context {
                let (above, below) = cursor_context(height);
                let first = layout.rows[0].start;
                let minimum = if first.line == 0 && first.byte == 0 {
                    0
                } else {
                    above
                };
                let end = layout.rows[bottom];
                let maximum = if end.start.line == last && end.last {
                    bottom
                } else {
                    bottom.saturating_sub(below)
                };
                target = target.clamp(minimum.min(maximum), maximum);
            }
            let row = layout.rows[target];
            let start = self.document.line_start(row.start.line);
            if row.start.byte == 0 {
                let nonblank = first_nonblank(self.document, row.start.line);
                if row.last || nonblank < start + row.end {
                    return nonblank;
                }
            }
            return start + row.start.byte;
        }
        let top = self.view.top_line.min(last);
        let bottom = (top + height - 1).min(last);
        let delta = count.clamp(1, MAX_COUNT) - 1;
        let target = match position {
            ScrollPosition::Top => (top + delta).min(bottom),
            ScrollPosition::Center => top + (bottom - top) / 2,
            ScrollPosition::Bottom => bottom.saturating_sub(delta).max(top),
        };
        first_nonblank(
            self.document,
            if context {
                fit_context(target, top, height, last)
            } else {
                target
            },
        )
    }

    pub(super) fn scroll_page(&mut self, down: bool, size: PageSize, count: Option<usize>) {
        if !matches!(self.modal.mode(), Mode::Normal | Mode::Visual(_)) {
            return;
        }
        self.prepare_active_viewport();
        let area = self.active_edit_area();
        let height = usize::from(area.height).max(1);
        let wraps = self.active_wrap_width(area).is_some();
        let picture_rows =
            viewport::picture_rows(self.document, area, self.window.picture_graphics);
        let width = viewport::text_width(self.document, area.width);
        if width > 0 && (wraps || picture_rows > 0) {
            let distance = match size {
                PageSize::Half => self.half_page_distance(height, count),
                PageSize::Full => (if height >= 5 {
                    height - 2
                } else if height == 4 {
                    3
                } else {
                    height
                })
                .saturating_mul(count.unwrap_or(1).clamp(1, MAX_COUNT))
                .min(MAX_COUNT),
            };
            self.view.cursor = super::wrap::page_target(
                self.document,
                self.view.cursor,
                width,
                distance,
                down,
                picture_rows,
                wraps,
            );
            self.view.desired_column = None;
            if let Some(selection) = &mut self.view.selection {
                selection.to_eol = false;
            }
            self.clamp_cursor();
            return;
        }
        let lines = self.document.line_count();
        let last = lines - 1;
        let line = self.cursor_line();
        let top = self
            .view
            .top_line
            .clamp(line.saturating_sub(height - 1), line);
        let (top, target) = match size {
            PageSize::Half => {
                let distance = self.half_page_distance(height, count);
                if down {
                    // Move the cursor the full amount even if the viewport
                    // stops early to avoid exposing more filler below EOF.
                    let new_top = (top + distance).min(top.max(lines.saturating_sub(height)));
                    (new_top, (line + distance).min(last))
                } else {
                    (top.saturating_sub(distance), line.saturating_sub(distance))
                }
            }
            PageSize::Full => {
                let distance = page_stride(top, height, lines, down)
                    .saturating_mul(count.unwrap_or(1).clamp(1, MAX_COUNT));
                let new_top = if down {
                    (top + distance).min(last)
                } else {
                    top.saturating_sub(distance)
                };
                if new_top == top {
                    return;
                }
                let target = if down {
                    new_top
                } else {
                    (new_top + height - 1).min(last)
                };
                (new_top, target)
            }
        };
        let target = fit_context(target, top, height, last);
        self.view.top_line = top;
        if target != line {
            self.move_to_line_column(target);
            if let Some(selection) = &mut self.view.selection {
                selection.to_eol = false;
            }
            self.clamp_cursor();
        }
    }
}

/// Neovim's get_scroll_overlap reduced to one screen row per document line.
pub(super) fn page_stride(top: usize, height: usize, lines: usize, down: bool) -> usize {
    let available = if down {
        if top + height >= lines { 0 } else { height + 1 }
    } else if top == 0 {
        0
    } else {
        lines - top + 1 // Starts with the line immediately above the viewport.
    };
    let overlap = if height >= 5 && available >= 4 {
        2
    } else if height >= 4 && available >= 3 {
        1
    } else {
        0
    };
    height - overlap
}

fn fit_context(line: usize, top: usize, height: usize, last: usize) -> usize {
    let bottom = (top + height - 1).min(last);
    let (above, below) = cursor_context(height);
    let above = if top == 0 { 0 } else { above.min(bottom - top) };
    let below = if bottom == last { 0 } else { below };
    line.clamp(top + above, bottom - below)
}
