//! Rectangular edits use bottom-up transactions, so all row ranges remain valid.
use super::{Block, Effect, Selection, SelectionShape, Workspace};
use crate::{
    document::{Edit, Transaction},
    editing::{
        Operator,
        columns::cell_width,
        motions::word_backward,
        registers::{RegisterKind, RegisterName, RegisterValue},
        selection::offset_column,
    },
};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone)]
struct InsertRow {
    line: usize,
    start: usize,
    cursor: usize,
    padding: usize,
}
pub(super) struct BlockInsert {
    rows: Vec<InsertRow>,
    changing: bool,
    joined_grapheme: bool,
}

pub(super) enum BlockInput<'a> {
    Insert(&'a str),
    Backspace,
    DeleteWordBackward,
    DeleteToStart,
    Delete,
}

impl Workspace {
    pub fn visual_block(&self) -> Option<Block> {
        self.view.visual_block(&self.document)
    }

    pub(super) fn selection_shape(&self, selection: Selection) -> SelectionShape {
        if let Some(block) = self.visual_block() {
            SelectionShape {
                kind: selection.kind,
                lines: block.lines.end() - block.lines.start() + 1,
                end_column: block.columns.len(),
                to_eol: block.to_eol,
            }
        } else {
            selection.shape(&self.document, self.view.cursor)
        }
    }

    pub(super) fn move_block_horizontal(&mut self, right: bool, mut count: usize) {
        let line = self.cursor_line();
        let base = self.document.line_start(line);
        let text = self.document.line(line);
        let mut offset = self.view.cursor - base;
        let ascii = crate::editing::columns::printable_ascii(text.as_bytes());
        let mut actual = if ascii {
            offset
        } else {
            super::display_width(&text[..offset], 0)
        };
        let goal = self.view.desired_column.unwrap_or(actual).max(actual);
        let next = if ascii {
            if right {
                goal.saturating_add(count)
            } else {
                goal.saturating_sub(count)
            }
        } else if right {
            let mut next = goal;
            for grapheme in text[offset..].graphemes(true) {
                let end = actual + cell_width(grapheme, actual);
                let steps = if next == actual { 1 } else { end - next };
                if count < steps {
                    next += count;
                    count = 0;
                    break;
                }
                count -= steps;
                actual = end;
                next = end;
                if count == 0 {
                    break;
                }
            }
            next.saturating_add(count)
        } else if count <= goal - actual {
            goal - count
        } else {
            count -= goal - actual;
            let mut starts = std::collections::VecDeque::with_capacity(count);
            let mut column = 0;
            // Tabs need the column at their start. Scan the prefix once rather
            // than recomputing that width after every grapheme step.
            for grapheme in text[..offset].graphemes(true) {
                if starts.len() == count {
                    starts.pop_front();
                }
                starts.push_back(column);
                column += cell_width(grapheme, column);
            }
            starts.front().copied().unwrap_or(0)
        };
        if let Some(selection) = &mut self.view.selection {
            selection.to_eol = false;
        }
        if ascii {
            offset = next.min(text.len());
        } else {
            let block = Block {
                lines: line..=line,
                columns: next..next.saturating_add(1),
                to_eol: false,
            };
            offset = block.row(&self.document, line).0.start - base;
        }
        self.view.cursor = base + offset;
        self.view.desired_column = Some(next);
    }

    fn block_value(&self, block: &Block) -> RegisterValue {
        let mut text = String::new();
        for line in block.lines.clone() {
            if line != *block.lines.start() {
                text.push('\n');
            }
            let (range, mut column) = block.row(&self.document, line);
            for grapheme in self.document.slice(range).graphemes(true) {
                let cells = cell_width(grapheme, column);
                if grapheme == "\t" {
                    text.extend(std::iter::repeat_n(' ', cells));
                } else {
                    text.push_str(grapheme);
                }
                column += cells;
            }
        }
        RegisterValue::new(&text, RegisterKind::Blockwise)
    }

    pub(super) fn operate_block(
        &mut self,
        operator: Operator,
        block: Block,
        register: Option<RegisterName>,
    ) -> Option<Effect> {
        if let Operator::Surround(delimiter) = operator {
            let ranges = block
                .lines
                .clone()
                .map(|line| block.row(&self.document, line).0)
                .filter(|range| !range.is_empty())
                .collect();
            self.surround_ranges(ranges, false, Some(delimiter));
            return None;
        }
        let changing = operator == Operator::Change;
        let value = self.block_value(&block);
        if !operator.is_yank() && !self.clipboard_cut_ready(operator, register, &value) {
            return None;
        }
        let first_line = *block.lines.start();
        let start = block.row(&self.document, first_line).0.start;
        if operator.is_yank() {
            self.take_selection();
            self.view.cursor = start;
            self.clamp_cursor();
            if Self::yank_feedback(operator, register) {
                self.mark_yank(super::YankShape::Block(block));
            }
            return self.finish_yank(operator, register, value);
        }
        let mut edits = Vec::new();
        let mut rows = Vec::new();
        let mut padding = 0usize;
        for line in block.lines.clone() {
            let (range, column) = block.row(&self.document, line);
            let pad = if changing {
                block.columns.start.saturating_sub(column) * usize::from(range.is_empty())
            } else {
                0
            };
            padding = padding.saturating_add(pad);
            if !self.check_put_size(padding, 1, 0) {
                return None;
            }
            let local = range.start - self.document.line_start(line);
            if changing {
                rows.push(InsertRow {
                    line,
                    start: local,
                    cursor: local,
                    padding: pad,
                });
            }
            edits.push(Edit {
                range,
                text: String::new(),
            });
        }
        let changed = if changing {
            self.start_block_session(edits, rows, true)
        } else {
            self.take_selection();
            edits.reverse();
            self.apply_edits(Transaction { edits }, start)
        };
        if changed && !value.text().is_empty() {
            return self.store_operator_value(register, value, false);
        }
        None
    }

    pub(super) fn enter_block_insert(&mut self, block: Block, append: bool) {
        let mut rows = Vec::new();
        let mut padding = 0usize;
        for line in block.lines.clone() {
            let (range, column) = block.row(&self.document, line);
            let at = if append { range.end } else { range.start };
            let pad = if append && block.to_eol {
                0
            } else if append {
                block
                    .columns
                    .end
                    .saturating_sub(offset_column(&self.document, at))
            } else if range.is_empty() {
                block.columns.start.saturating_sub(column)
            } else {
                0
            };
            padding = padding.saturating_add(pad);
            if !self.check_put_size(padding, 1, 0) {
                return;
            }
            let local = at - self.document.line_start(line);
            rows.push(InsertRow {
                line,
                start: local,
                cursor: local,
                padding: pad,
            });
        }
        self.start_block_session(Vec::new(), rows, false);
    }

    fn start_block_session(
        &mut self,
        mut edits: Vec<Edit>,
        rows: Vec<InsertRow>,
        changing: bool,
    ) -> bool {
        self.take_selection();
        if changing {
            self.view.previous_selection = None;
        }
        self.modal.enter_insert();
        self.insert_origin = self.view.cursor;
        self.document.begin_group();
        let first = &rows[0];
        let after = self.document.line_start(first.line) + first.cursor;
        edits.reverse();
        let changed = self.apply_edits(Transaction { edits }, after);
        self.block_insert = Some(BlockInsert {
            rows,
            changing,
            joined_grapheme: false,
        });
        self.align_block_cursors();
        changed
    }

    pub(super) fn edit_block_insert(&mut self, input: BlockInput<'_>) {
        let text = match input {
            BlockInput::Insert(text) => text,
            _ => "",
        };
        if text.contains(['\r', '\n']) {
            self.message = "Block insert accepts only single-line input".into();
            return;
        }
        if matches!(input, BlockInput::Insert("")) {
            return;
        }
        let mut rows = self.block_insert.take().unwrap();
        let padding = if text.is_empty() {
            0
        } else {
            rows.rows.iter().map(|row| row.padding).sum()
        };
        if !self.check_put_size(text.len(), rows.rows.len(), padding) {
            self.block_insert = Some(rows);
            return;
        }
        let mut edits = Vec::new();
        let mut updated = rows.rows.clone();
        for row in updated.iter_mut().rev() {
            let base = self.document.line_start(row.line);
            let at = base + row.cursor;
            let range = match input {
                BlockInput::Insert(_) => at..at,
                BlockInput::Backspace => {
                    let prev = self.document.previous_grapheme(at);
                    if prev < base + row.start {
                        continue;
                    }
                    prev..at
                }
                BlockInput::DeleteWordBackward => {
                    let prev = word_backward(&self.document, at, base + row.start, false);
                    if prev == at {
                        continue;
                    }
                    prev..at
                }
                BlockInput::DeleteToStart => {
                    let mut floor = (base + row.start).min(at);
                    let rope = self.document.snapshot();
                    while floor < at && !rope.is_grapheme_boundary(floor) {
                        floor += 1;
                    }
                    floor..at
                }
                BlockInput::Delete => {
                    at..self
                        .document
                        .next_grapheme(at)
                        .min(self.document.line_end(row.line))
                }
            };
            let mut replacement = String::new();
            if !text.is_empty() && row.padding != 0 {
                let pad = std::mem::take(&mut row.padding);
                row.start += pad;
                replacement.extend(std::iter::repeat_n(' ', pad));
            }
            replacement.push_str(text);
            row.cursor = range.start - base + replacement.len();
            edits.push(Edit {
                range,
                text: replacement,
            });
        }
        let first = &updated[0];
        if self.apply_edits(
            Transaction { edits },
            self.document.line_start(first.line) + first.cursor,
        ) {
            rows.rows = updated;
        }
        self.block_insert = Some(rows);
        self.align_block_cursors();
    }

    fn align_block_cursors(&mut self) {
        let rope = self.document.snapshot();
        if let Some(rows) = &mut self.block_insert {
            for row in &mut rows.rows {
                let base = self.document.line_start(row.line);
                let end = self.document.line_end(row.line) - base;
                row.cursor = row.cursor.min(end);
                while !rope.is_grapheme_boundary(base + row.cursor) {
                    rows.joined_grapheme = true;
                    row.cursor += 1;
                }
            }
            let first = &rows.rows[0];
            self.view.cursor = self.document.line_start(first.line) + first.cursor;
            self.insert_origin = self.view.cursor;
        }
    }

    pub(super) fn finish_block_insert(&mut self) {
        let Some(session) = self.block_insert.take() else {
            return;
        };
        if !session.changing || session.joined_grapheme {
            return;
        }
        let first = &session.rows[0];
        let last = session.rows.last().unwrap();
        let start = self.document.line_start(first.line) + first.start;
        let end = self.document.line_start(first.line) + first.cursor;
        if start >= end {
            return;
        }
        let left = offset_column(&self.document, start);
        let right = offset_column(&self.document, end);
        if left >= right {
            return;
        }
        let block = Block {
            lines: first.line..=last.line,
            columns: left..right,
            to_eol: false,
        };
        // Restore only when a single rectangle matches the inserted bytes on
        // every row. In particular, a partial tab or merged glyph must not
        // select neighboring original text on the next gv.
        let rope = self.document.snapshot();
        for row in &session.rows {
            let base = self.document.line_start(row.line);
            if row.start >= row.cursor
                || !rope.is_grapheme_boundary(base + row.start)
                || block.row(&self.document, row.line).0 != (base + row.start..base + row.cursor)
            {
                return;
            }
        }
        self.view.previous_selection = Some((
            Selection {
                anchor: start,
                kind: crate::editing::selection::SelectionKind::Blockwise,
                to_eol: false,
                block_anchor_column: Some(left),
            },
            self.document
                .previous_grapheme(self.document.line_start(last.line) + last.cursor),
            Some(right - 1),
        ));
    }

    pub(super) fn replace_block(
        &mut self,
        block: Block,
        value: &RegisterValue,
        preserve: bool,
        count: usize,
    ) {
        let source = if value.kind() == RegisterKind::Linewise {
            value.text().strip_suffix('\n').unwrap_or(value.text())
        } else {
            value.text()
        };
        let source: Vec<_> = source.split('\n').collect();
        let mut edits = Vec::new();
        let mut total = 0usize;
        for (index, line) in block.lines.clone().enumerate() {
            let (range, column) = block.row(&self.document, line);
            let part = source[index % source.len()];
            let pad = if !part.is_empty() && range.is_empty() {
                block.columns.start.saturating_sub(column)
            } else {
                0
            };
            total = total
                .saturating_add(part.len().saturating_mul(count))
                .saturating_add(pad);
            if !self.check_put_size(total, 1, 0) {
                return;
            }
            edits.push(Edit {
                range,
                text: format!("{}{}", " ".repeat(pad), part.repeat(count)),
            });
        }
        let start = edits[0].range.start;
        let removed = (!preserve).then(|| self.block_value(&block));
        self.take_selection();
        edits.reverse();
        if self.apply_edits(Transaction { edits }, start)
            && let Some(removed) = removed.filter(|value| !value.text().is_empty())
        {
            self.registers.write(None, removed, false);
        }
    }

    pub(super) fn put_block(
        &mut self,
        value: &RegisterValue,
        before: bool,
        leave_after: bool,
        count: usize,
    ) {
        if value.text().is_empty() {
            self.message = "Register is empty".into();
            return;
        }
        let first = self.cursor_line();
        let offset = if !before && self.view.cursor < self.document.line_end(first) {
            self.document.next_grapheme(self.view.cursor)
        } else {
            self.view.cursor
        };
        let column = offset_column(&self.document, offset);
        let block = Block {
            lines: first..=first,
            columns: column..column + 1,
            to_eol: false,
        };
        let mut edits = Vec::new();
        let mut extra = String::new();
        let mut total = 0usize;
        for (index, part) in value.text().split('\n').enumerate() {
            let line = first + index;
            let (at, padding, newline) = if line < self.document.line_count() {
                let (row, actual) = block.row(&self.document, line);
                let padding = if row.is_empty() {
                    column.saturating_sub(actual)
                } else {
                    0
                };
                (row.start, padding, "")
            } else {
                (self.document.len(), column, self.document.newline())
            };
            let pad = if part.is_empty() { 0 } else { padding };
            total = total
                .saturating_add(part.len().saturating_mul(count))
                .saturating_add(pad + newline.len());
            if !self.check_put_size(total, 1, 0) {
                return;
            }
            let text = format!("{newline}{}{}", " ".repeat(pad), part.repeat(count));
            if line < self.document.line_count() {
                edits.push(Edit {
                    range: at..at,
                    text,
                });
            } else {
                extra.push_str(&text);
            }
        }
        let after = if leave_after {
            let last_at = if extra.is_empty() {
                edits.last().unwrap().range.start
            } else {
                self.document.len()
            };
            last_at + total
        } else {
            edits[0].range.start
        };
        if !extra.is_empty() {
            edits.push(Edit {
                range: self.document.len()..self.document.len(),
                text: extra,
            });
        }
        edits.reverse();
        self.apply_edits(Transaction { edits }, after);
    }
}
