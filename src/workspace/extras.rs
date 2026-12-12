//! Editing niceties built on the same transaction and repeat paths as operators.
use super::{SelectionKind, SelectionShape, modal_target::Editor};
use crate::{
    document::{Edit, Transaction},
    editing::{
        MAX_REPLACEMENT_BYTES, REPLACEMENT_PASTE_HINT,
        extras::{comment_prefix, pair},
        objects::TextObject,
    },
};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

impl Editor<'_> {
    pub(super) fn surround(
        &mut self,
        old: Option<char>,
        new: Option<char>,
        shape: Option<SelectionShape>,
    ) {
        let ranges: Vec<Range<usize>> = if let Some(old) = old {
            let Some((range, _)) = TextObject::parse(old, true)
                .and_then(|object| object.range_local(self.document, self.view.cursor))
            else {
                *self.message = "No matching surround".into();
                return;
            };
            vec![range]
        } else if let Some(shape) = shape {
            if shape.kind == SelectionKind::Blockwise {
                let block = self
                    .visual_block()
                    .unwrap_or_else(|| shape.block(self.document, self.view.cursor));
                block
                    .lines
                    .clone()
                    .map(|line| block.row(self.document, line).0)
                    .filter(|range| !range.is_empty())
                    .collect()
            } else {
                let (selection, endpoint) = self.view.selection.map_or_else(
                    || shape.selection(self.document, self.view.cursor),
                    |selection| (selection, self.view.cursor),
                );
                let mut range = selection.range(self.document, endpoint);
                if selection.kind == SelectionKind::Linewise && !range.is_empty() {
                    range.end = self.document.line_end(
                        self.document
                            .line_of(self.document.previous_grapheme(range.end)),
                    );
                }
                vec![range]
            }
        } else {
            let Some((range, _)) = TextObject::parse('w', false)
                .unwrap()
                .range_local(self.document, self.view.cursor)
            else {
                *self.message = "No word to surround".into();
                return;
            };
            if self.document.slice(range.clone()).trim().is_empty() {
                *self.message = "No word to surround".into();
                return;
            }
            vec![range]
        };
        self.surround_ranges(ranges, old.is_some(), new);
    }

    pub(super) fn surround_ranges(
        &mut self,
        ranges: Vec<Range<usize>>,
        replace: bool,
        new: Option<char>,
    ) {
        let (left, right) = if let Some(c) = new {
            let Some((left, right)) = pair(c) else {
                *self.message = "Unsupported surround delimiter".into();
                return;
            };
            (left.to_string(), right.to_string())
        } else {
            (String::new(), String::new())
        };
        let Some(first) = ranges.first() else {
            *self.message = "No text to surround".into();
            return;
        };
        let after = first.start;
        let mut edits = Vec::new();
        for range in ranges.into_iter().rev() {
            if range.is_empty() {
                edits.push(Edit {
                    range,
                    text: format!("{left}{right}"),
                });
                continue;
            }
            let left_end = if replace {
                self.document.next_grapheme(range.start)
            } else {
                range.start
            };
            let right_start = if replace {
                self.document.previous_grapheme(range.end)
            } else {
                range.end
            };
            edits.push(Edit {
                range: right_start..range.end,
                text: right.clone(),
            });
            edits.push(Edit {
                range: range.start..left_end,
                text: left.clone(),
            });
        }
        self.take_selection();
        self.apply_edits(Transaction { edits }, after);
    }

    pub(super) fn selected_line_count(&self) -> Option<usize> {
        self.view.selection.map(|selection| {
            self.document
                .line_of(selection.anchor)
                .abs_diff(self.cursor_line())
                + 1
        })
    }

    fn line_span(&self, count: usize) -> std::ops::RangeInclusive<usize> {
        let cursor_line = self.cursor_line();
        let first = self.view.selection.map_or(cursor_line, |selection| {
            self.document.line_of(selection.anchor).min(cursor_line)
        });
        let last = first
            .saturating_add(count.saturating_sub(1))
            .min(self.document.line_count() - 1);
        first..=last
    }

    pub(super) fn shift_indent(&mut self, right: bool, count: usize) {
        self.shift_lines(right, self.line_span(count));
    }

    pub(super) fn shift_last_change(&mut self, right: bool) {
        if let Some(lines) = self.document.last_changed_lines() {
            self.shift_lines(right, lines);
        } else {
            *self.message = "No changed lines in this buffer".into();
        }
    }

    pub(super) fn swap_structure(&mut self, function: bool, backward: bool) {
        let at = self.view.cursor;
        let Some((current, peer)) =
            crate::editing::objects::rust::swap_ranges(self.document, at, function, backward)
        else {
            *self.message = "No adjacent Rust item to swap".into();
            return;
        };
        let current_text = self.document.slice(current.clone());
        let peer_text = self.document.slice(peer.clone());
        let after = if backward {
            peer.start
        } else {
            peer.start - current.len() + peer.len()
        } + (at - current.start);
        let mut edits = vec![
            Edit {
                range: current,
                text: peer_text,
            },
            Edit {
                range: peer,
                text: current_text,
            },
        ];
        edits.sort_unstable_by_key(|edit| std::cmp::Reverse(edit.range.start));
        self.apply_edits(Transaction { edits }, after);
        self.clamp_cursor();
    }

    fn shift_lines(&mut self, right: bool, span: std::ops::RangeInclusive<usize>) {
        let unit = self.document.indent_unit();
        let first = self.document.line_start(*span.start());
        let mut edits = Vec::new();
        for line in span.rev() {
            let text = self.document.line(line);
            let at = self.document.line_start(line);
            if right && !text.trim().is_empty() {
                edits.push(Edit {
                    range: at..at,
                    text: unit.into(),
                });
            } else if !right {
                let remove = if text.starts_with('\t') {
                    1
                } else {
                    text.bytes()
                        .take_while(|&byte| byte == b' ')
                        .take(if unit == "\t" {
                            super::TAB_WIDTH
                        } else {
                            unit.len()
                        })
                        .count()
                };
                if remove != 0 {
                    edits.push(Edit {
                        range: at..at + remove,
                        text: String::new(),
                    });
                }
            }
        }
        self.take_selection();
        self.apply_edits(Transaction { edits }, first);
    }

    pub(super) fn toggle_comment(&mut self, count: usize) {
        let Some(prefix) = comment_prefix(self.document.path()) else {
            *self.message = "No comment marker".into();
            return;
        };
        let span = self.line_span(count);
        let first = *span.start();
        let rust = self
            .document
            .path()
            .and_then(std::path::Path::extension)
            .is_some_and(|ext| ext == "rs");
        let mut rows = Vec::new();
        for line in span {
            let text = self.document.line(line);
            let body = text.trim_start_matches([' ', '\t']);
            if body.is_empty() {
                continue;
            }
            // These prefixes carry language or interpreter meaning; removing
            // one slash or hash would turn the line into invalid code.
            let doc_comment = rust
                && (body.starts_with("//!")
                    || (body.starts_with("///") && !body.starts_with("////")));
            let shebang = line == 0
                && text
                    .strip_prefix("#!")
                    .is_some_and(|tail| !rust || !tail.trim_start().starts_with('['));
            if doc_comment || shebang {
                continue;
            }
            let start = self.document.line_start(line) + text.len() - body.len();
            let len = body
                .strip_prefix(prefix)
                .map(|tail| prefix.len() + usize::from(tail.starts_with(' ')));
            rows.push((start, len));
        }
        let all = rows.iter().all(|(_, len)| len.is_some());
        let after = rows
            .first()
            .map_or(self.document.line_start(first), |(start, _)| *start);
        let edits = rows
            .into_iter()
            .rev()
            .filter_map(|(at, len)| {
                if all {
                    Some(Edit {
                        range: at..at + len.unwrap(),
                        text: String::new(),
                    })
                } else if len.is_none() {
                    Some(Edit {
                        range: at..at,
                        text: format!("{prefix} "),
                    })
                } else {
                    None
                }
            })
            .collect();
        self.take_selection();
        self.apply_edits(Transaction { edits }, after);
    }

    pub(super) fn replace_grapheme(&mut self, replacement: &str, count: usize) {
        let newline = matches!(replacement, "\r" | "\n" | "\r\n");
        if replacement.len() > MAX_REPLACEMENT_BYTES
            || !(newline
                || replacement == "\t"
                || (!replacement.chars().any(char::is_control)
                    && replacement.graphemes(true).count() == 1))
        {
            *self.message = REPLACEMENT_PASTE_HINT.into();
            return;
        }
        let start = self.view.cursor;
        let line_end = self.document.line_end(self.cursor_line());
        let mut end = start;
        for _ in 0..count {
            if end >= line_end {
                *self.message = "Not enough graphemes on this line".into();
                return;
            }
            end = self.document.next_grapheme(end);
        }
        let (text, after) = if newline {
            (
                self.document.newline().into(),
                start + self.document.newline().len(),
            )
        } else {
            (
                replacement.repeat(count),
                start + replacement.len() * (count - 1),
            )
        };
        self.edit(start..end, text, after);
    }

    pub(super) fn join_lines(&mut self, count: usize, literal: bool) {
        let first = self.cursor_line();
        let mut last_line = self.document.line_count() - 1;
        if last_line > 0 && self.document.line_start(last_line) == self.document.len() {
            // The editable EOF row isn't another line to concatenate.
            last_line -= 1;
        }
        let last = first.saturating_add(count - 1).min(last_line);
        if first >= last {
            *self.message = "No following line to join".into();
            return;
        }
        if (first..=last).any(|line| self.document.annotation_on_line(line).is_some()) {
            *self.message = "A folded quote must stay on its own row".into();
            return;
        }
        let start = self.document.line_end(first);
        let mut needs_space = self
            .document
            .line(first)
            .chars()
            .next_back()
            .is_some_and(|c| !c.is_whitespace());
        let mut joined = String::new();
        for line in first + 1..=last {
            let next = self.document.line(line);
            if literal {
                joined.push_str(&next);
                continue;
            }
            let body = next.trim_start_matches([' ', '\t']);
            if !body.is_empty() {
                if needs_space {
                    joined.push(' ');
                }
                joined.push_str(body);
                needs_space = !body.ends_with(char::is_whitespace);
            }
        }
        self.edit(start..self.document.line_end(last), joined, start);
    }
}
