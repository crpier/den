//! Normal and Visual number adjustment.
use super::{Mode, modal_target::Editor};
use crate::{
    document::{Edit, Transaction},
    editing::selection::{SelectionKind, SelectionShape},
};
use std::ops::Range;

impl Editor<'_> {
    pub(super) fn adjust_number(
        &mut self,
        subtract: bool,
        progressive: bool,
        count: usize,
        shape: Option<SelectionShape>,
    ) {
        let selection = self.view.selection;
        let visual = matches!(self.modal.mode(), Mode::Visual(_));
        let cursor = self.view.cursor;
        let mut edits = Vec::new();
        if let Some(shape) = shape {
            let block = (shape.kind == SelectionKind::Blockwise).then(|| {
                self.visual_block()
                    .unwrap_or_else(|| shape.block(self.document, cursor))
            });
            let range = if block.is_some() {
                0..0
            } else if let Some(selection) = selection {
                selection.range(self.document, cursor)
            } else {
                let (selection, head) = shape.selection(self.document, cursor);
                selection.range(self.document, head)
            };
            let lines = block.as_ref().map_or_else(
                || {
                    self.document.line_of(range.start)
                        ..=self
                            .document
                            .line_of(range.end.saturating_sub(1).max(range.start))
                },
                |block| block.lines.clone(),
            );
            for line in lines {
                let row = block.as_ref().map_or_else(
                    || {
                        range.start.max(self.document.line_start(line))
                            ..range.end.min(self.document.line_end(line))
                    },
                    |block| block.row(self.document, line).0,
                );
                if row.is_empty() {
                    continue;
                }
                let delta = count.saturating_mul(if progressive { edits.len() + 1 } else { 1 });
                match self.number_edit(row, None, delta, subtract) {
                    Ok(Some(edit)) => edits.push(edit),
                    Ok(None) => {}
                    Err(error) => {
                        *self.message = error.into();
                        return;
                    }
                }
            }
        } else {
            let line = self.cursor_line();
            let row = self.document.line_start(line)..self.document.line_end(line);
            match self.number_edit(row, Some(cursor), count, subtract) {
                Ok(Some(edit)) => edits.push(edit),
                Ok(None) => {}
                Err(error) => {
                    *self.message = error.into();
                    return;
                }
            }
        }
        if visual {
            self.take_selection();
            self.clamp_cursor();
        }
        let Some(first) = edits.first() else {
            *self.message = "No number to change".into();
            return;
        };
        let after = if shape.is_some() {
            first.range.start
        } else {
            first.range.start + first.text.len() - 1
        };
        // Transaction offsets are relative to their pre-edit rows.
        edits.reverse();
        self.apply_edits(Transaction { edits }, after);
    }

    fn number_edit(
        &self,
        row: Range<usize>,
        cursor: Option<usize>,
        count: usize,
        subtract: bool,
    ) -> Result<Option<Edit>, &'static str> {
        const OVERFLOW: &str = "Number out of range";
        let text = self.document.slice(row.clone());
        let bytes = text.as_bytes();
        let snapshot = self.document.snapshot();
        let mut at = 0;
        while at < bytes.len() {
            let start = at;
            let has_minus = bytes[at] == b'-' && bytes.get(at + 1).is_some_and(u8::is_ascii_digit);
            if has_minus {
                at += 1;
            }
            if !bytes[at].is_ascii_digit() {
                at += 1;
                continue;
            }
            let (radix, prefix) = if bytes[at] == b'0' {
                match bytes.get(at + 1..at + 3) {
                    Some([b'x' | b'X', digit]) if digit.is_ascii_hexdigit() => (16, 2),
                    Some([b'b' | b'B', b'0' | b'1']) => (2, 2),
                    _ => (10, 0),
                }
            } else {
                (10, 0)
            };
            let negative = has_minus && radix == 10;
            let start = if negative { start } else { at };
            at += prefix;
            let digits = at;
            while bytes
                .get(at)
                .is_some_and(|&b| char::from(b).is_digit(radix))
            {
                at += 1;
            }
            let range = row.start + start..row.start + at;
            if cursor.is_some_and(|cursor| cursor >= range.end)
                || !snapshot.is_grapheme_boundary(range.start)
                || !snapshot.is_grapheme_boundary(range.end)
            {
                continue;
            }
            let raw = &text[digits..at];
            let value = if radix == 10 {
                let value = text[start..at].parse::<i128>().map_err(|_| OVERFLOW)?;
                let count = count as i128;
                value
                    .checked_add(if subtract { -count } else { count })
                    .ok_or(OVERFLOW)?
            } else {
                let value = u64::from_str_radix(raw, radix).map_err(|_| OVERFLOW)?;
                let count = count as u64;
                i128::from(
                    if subtract {
                        value.checked_sub(count)
                    } else {
                        value.checked_add(count)
                    }
                    .ok_or(OVERFLOW)?,
                )
            };
            let width = if radix != 10 || raw.starts_with('0') {
                raw.len()
            } else {
                1
            };
            let magnitude = value.unsigned_abs();
            let digits_text = match radix {
                16 if raw.bytes().any(|b| matches!(b, b'A'..=b'F'))
                    || bytes.get(start + 1) == Some(&b'X') =>
                {
                    format!("{magnitude:0width$X}")
                }
                16 => format!("{magnitude:0width$x}"),
                2 => format!("{magnitude:0width$b}"),
                _ => format!("{magnitude:0width$}"),
            };
            let sign = if value < 0 { "-" } else { "" };
            let prefix = &text[digits - prefix..digits];
            return Ok(Some(Edit {
                range,
                text: format!("{sign}{prefix}{digits_text}"),
            }));
        }
        Ok(None)
    }
}
