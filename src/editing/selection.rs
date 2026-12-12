//! Frontend-independent inclusive visual selections and repeat dimensions.
use super::columns::{cell_width, display_width};
use crate::document::Document;
use std::ops::{Range, RangeInclusive};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionKind {
    Characterwise,
    Linewise,
    Blockwise,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub anchor: usize,
    pub kind: SelectionKind,
    pub to_eol: bool,
    pub(crate) block_anchor_column: Option<usize>,
}

/// Single-line characterwise extent is a grapheme count; for multiline shapes
/// the final column is a zero-based grapheme column on the last selected line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectionShape {
    pub kind: SelectionKind,
    pub lines: usize,
    pub end_column: usize,
    pub to_eol: bool,
}

#[derive(Clone, Debug)]
pub struct Block {
    pub lines: RangeInclusive<usize>,
    pub columns: Range<usize>,
    pub to_eol: bool,
}

impl Block {
    pub fn covers_columns(&self, column: usize, width: usize) -> bool {
        (self.to_eol || column < self.columns.end) && column + width > self.columns.start
    }

    /// Whole graphemes touched by the rectangle. Short lines yield empty ranges;
    /// the returned column is the actual display column at the start of the range.
    pub fn row(&self, document: &Document, line: usize) -> (Range<usize>, usize) {
        let base = document.line_start(line);
        if let Some(span) = document.annotation_on_line(line) {
            return if self.covers_columns(0, 1) {
                (span.range.clone(), 0)
            } else {
                let end = span.range.end;
                (end..end, 1)
            };
        }
        let text = document.line(line);
        let right = if self.to_eol {
            usize::MAX
        } else {
            self.columns.end
        };
        if super::columns::printable_ascii(text.as_bytes()) {
            let left = self.columns.start.min(text.len());
            return (base + left..base + right.min(text.len()), left);
        }
        let mut column = 0;
        let mut first = None;
        let mut end = base;
        for (offset, grapheme) in text.grapheme_indices(true) {
            let next = column + cell_width(grapheme, column);
            if column >= right {
                break;
            }
            if next > self.columns.start {
                first.get_or_insert((base + offset, column));
                end = base + offset + grapheme.len();
            }
            column = next;
        }
        if let Some((start, column)) = first {
            (start..end, column)
        } else {
            let end = base + text.len();
            (end..end, column)
        }
    }
}

pub fn offset_column(document: &Document, at: usize) -> usize {
    if let Some(span) = document.annotation_on_line(document.line_of(at)) {
        return usize::from(at >= span.range.end);
    }
    display_width(
        &document.slice(document.line_start(document.line_of(at))..at),
        0,
    )
}

fn glyph_width(document: &Document, at: usize, column: usize) -> usize {
    if document.annotation_at(at).is_some() || at >= document.line_end(document.line_of(at)) {
        1
    } else {
        cell_width(&document.slice(at..document.next_grapheme(at)), column)
    }
}

impl Selection {
    pub fn block(self, document: &Document, cursor: usize, desired: Option<usize>) -> Block {
        let first = document.line_of(self.anchor);
        let last = document.line_of(cursor);
        let anchor_actual = offset_column(document, self.anchor);
        let left = self.block_anchor_column.unwrap_or(anchor_actual);
        let lines = first.min(last)..=first.max(last);
        if self.to_eol {
            return Block {
                lines,
                columns: left..left.saturating_add(1),
                to_eol: true,
            };
        }
        let actual = offset_column(document, cursor);
        let right = desired.unwrap_or(actual).max(actual);
        let end = (left
            + if left == anchor_actual {
                glyph_width(document, self.anchor, left)
            } else {
                1
            })
        .max(
            right
                + if right == actual {
                    glyph_width(document, cursor, actual)
                } else {
                    1
                },
        );
        Block {
            lines,
            columns: left.min(right)..end,
            to_eol: false,
        }
    }

    /// Contiguous selection range (blockwise callers use `block` instead).
    pub fn range(self, document: &Document, cursor: usize) -> Range<usize> {
        let low = self.anchor.min(cursor);
        let high = self.anchor.max(cursor);
        if self.kind == SelectionKind::Linewise {
            document.line_start(document.line_of(low))
                ..document.line_start(document.line_of(high) + 1)
        } else {
            low..document.next_grapheme(high)
        }
    }
    pub fn shape(self, document: &Document, cursor: usize) -> SelectionShape {
        if self.kind == SelectionKind::Blockwise {
            let block = self.block(document, cursor, None);
            return SelectionShape {
                kind: self.kind,
                lines: block.lines.end() - block.lines.start() + 1,
                end_column: block.columns.len(),
                to_eol: block.to_eol,
            };
        }
        let low = self.anchor.min(cursor);
        let high = self.anchor.max(cursor);
        let first = document.line_of(low);
        let last = document.line_of(high);
        let end_column = if self.kind == SelectionKind::Linewise {
            0
        } else if first == last {
            let rope = document.snapshot();
            rope.byte_slice(low..document.next_grapheme(high))
                .graphemes()
                .count()
                .max(1)
        } else {
            document
                .snapshot()
                .byte_slice(document.line_start(last)..high)
                .graphemes()
                .count()
        };
        SelectionShape {
            kind: self.kind,
            lines: last - first + 1,
            end_column,
            to_eol: high == document.line_end(last),
        }
    }
}

impl SelectionShape {
    pub fn scaled(mut self, count: usize) -> Self {
        if self.kind != SelectionKind::Characterwise || self.lines > 1 {
            self.lines = self.lines.saturating_mul(count);
        } else {
            self.end_column = self.end_column.saturating_mul(count);
        }
        self
    }

    pub fn block(self, document: &Document, cursor: usize) -> Block {
        let line = document.line_of(cursor);
        let column = offset_column(document, cursor);
        Block {
            lines: line..=line
                .saturating_add(self.lines.saturating_sub(1))
                .min(document.line_count() - 1),
            columns: column..column.saturating_add(self.end_column.max(1)),
            to_eol: self.to_eol,
        }
    }

    pub fn selection(self, document: &Document, cursor: usize) -> (Selection, usize) {
        let first = document.line_of(cursor);
        let last = first
            .saturating_add(self.lines.saturating_sub(1))
            .min(document.line_count() - 1);
        let mut end = if self.lines <= 1 {
            cursor
        } else {
            document.line_start(last)
        };
        if self.kind == SelectionKind::Linewise {
            end = document.line_start(last);
        } else if self.to_eol || first.saturating_add(self.lines.saturating_sub(1)) > last {
            // A multiline replay running past EOF selects only the remaining
            // suffix; never wrap its final column back before the new cursor.
            end = document.line_end(last);
        } else {
            let steps = if self.lines <= 1 {
                self.end_column.saturating_sub(1)
            } else {
                self.end_column
            };
            for _ in 0..steps {
                let next = document.next_grapheme(end);
                if next >= document.line_end(last) {
                    break;
                }
                end = next;
            }
        }
        (
            Selection {
                anchor: cursor,
                kind: self.kind,
                to_eol: self.to_eol,
                block_anchor_column: None,
            },
            end,
        )
    }
}
