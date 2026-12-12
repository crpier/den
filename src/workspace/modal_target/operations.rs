//! Motions, selections, and operators on the borrowed text target.
use super::{Editor, surround_text_range, take_selection};
use crate::{
    editing::{
        Command, LineStep, Mode, Motion, Operator, ScrollPosition, Target,
        columns::display_width,
        motions::{
            find_target, first_nonblank, last_nonblank, matching_bracket, paragraph_target,
            previous_word_end, word_target,
        },
        registers::{RegisterKind, RegisterName, RegisterValue},
        selection::{Selection, SelectionKind},
    },
    workspace::{
        ClipboardRequest, Effect, OperatorRange, SurroundPreview, YankShape, percent_line, scroll,
        wrap,
    },
};
use std::{ops::Range, sync::Arc};
use unicode_segmentation::UnicodeSegmentation;

#[cfg(test)]
#[path = "rich_registers_tests.rs"]
mod rich_registers_tests;

impl Editor<'_> {
    pub(super) fn move_find(&mut self, motion: Motion, count: usize) {
        if let Some(at) = find_target(self.document, self.view.cursor, motion, count) {
            self.view.cursor = at;
            self.view.desired_column = None;
            if let Some(selection) = &mut self.view.selection {
                selection.to_eol = false;
            }
            self.clamp_cursor();
        } else {
            *self.message = "Character not found on this line".into();
        }
    }

    pub(super) fn move_cursor(&mut self, motion: Motion) {
        self.move_cursor_counted(motion, 1);
    }

    pub(super) fn move_cursor_counted(&mut self, motion: Motion, count: usize) {
        if matches!(motion, Motion::ScreenUp | Motion::ScreenDown) {
            self.move_screen_rows(count, motion == Motion::ScreenDown);
            return;
        }
        if self.modal.mode() == Mode::Visual(SelectionKind::Blockwise)
            && matches!(motion, Motion::Left | Motion::Right)
        {
            if self
                .document
                .annotation_on_line(self.cursor_line())
                .is_none()
            {
                self.move_block_horizontal(motion == Motion::Right, count);
            }
            return;
        }
        if matches!(motion, Motion::Find { .. }) {
            self.move_find(motion, 1);
            return;
        }
        if let Motion::Paragraph { backward } = motion {
            self.move_paragraph(backward, 1);
            return;
        }
        let line = self.cursor_line();
        let start = self.document.line_start(line);
        let end = self.document.line_end(line);
        let vertical = matches!(motion, Motion::Up | Motion::Down);
        match motion {
            Motion::Left | Motion::Right => {
                if self.document.annotation_on_line(line).is_some() {
                    return;
                }
                let right = motion == Motion::Right;
                if let Some(target) = self
                    .document
                    .rendered_markdown()
                    .and_then(|_| self.active_wrap_width(self.active_edit_area()))
                    .and_then(|width| {
                        wrap::table::horizontal_target(
                            self.document,
                            self.view.cursor,
                            width,
                            right,
                        )
                    })
                {
                    self.view.cursor = target;
                } else if right && self.view.cursor < end {
                    self.view.cursor = self.document.next_grapheme(self.view.cursor);
                } else if !right && self.view.cursor > start {
                    self.view.cursor = self.document.previous_grapheme(self.view.cursor);
                }
            }
            Motion::LineStart => self.view.cursor = start,
            Motion::FirstNonBlank => self.view.cursor = first_nonblank(self.document, line),
            Motion::ScreenLine(position) => {
                self.view.cursor = self.screen_target(position, count, true);
            }
            Motion::PercentLine(percent) => {
                self.view.cursor = first_nonblank(
                    self.document,
                    percent_line(self.document.line_count(), percent),
                );
            }
            Motion::FirstNonBlankLine(step) => {
                let target = step.target(line, count, self.document.line_count() - 1);
                self.view.cursor = first_nonblank(self.document, target);
            }
            Motion::LastNonBlank => {
                let target = line
                    .saturating_add(count - 1)
                    .min(self.document.line_count() - 1);
                self.view.cursor = last_nonblank(self.document, target);
            }
            Motion::PreviousWordEnd { big } => {
                self.view.cursor = previous_word_end(self.document, self.view.cursor, count, big);
            }
            Motion::Find { .. }
            | Motion::Paragraph { .. }
            | Motion::ScreenUp
            | Motion::ScreenDown => unreachable!(),
            Motion::FunctionBoundary { backward, end } => {
                match crate::editing::objects::rust::function_boundary(
                    self.document,
                    self.view.cursor,
                    backward,
                    end,
                    count,
                ) {
                    Ok(at) => self.view.cursor = at,
                    Err(message) => {
                        *self.message = message.into();
                        return;
                    }
                }
            }
            Motion::LineEnd => {
                self.view.cursor = self
                    .document
                    .annotation_on_line(line)
                    .map_or(end, |span| span.range.start);
            }
            Motion::MatchBracket => {
                // Visual `$` keeps an endpoint at the line break for selection
                // semantics, but `%` starts on the line's last actual grapheme.
                let cursor = if self.view.cursor == end
                    && start < end
                    && self
                        .view
                        .selection
                        .is_some_and(|selection| selection.to_eol)
                {
                    self.document.previous_grapheme(end)
                } else {
                    self.view.cursor
                };
                let Some(at) = matching_bracket(self.document, cursor) else {
                    *self.message = "No matching bracket".into();
                    return;
                };
                self.view.cursor = at;
            }
            Motion::FirstLine => self.view.cursor = 0,
            Motion::LastLine => {
                self.view.cursor = self.document.line_start(self.document.line_count() - 1)
            }
            Motion::Line(line) => {
                self.view.cursor = self
                    .document
                    .line_start(line.min(self.document.line_count() - 1));
            }
            Motion::WordForward
            | Motion::WordBackward
            | Motion::WordEnd
            | Motion::BigWordForward
            | Motion::BigWordBackward
            | Motion::BigWordEnd => {
                self.view.cursor = word_target(self.document, self.view.cursor, motion, 1);
            }
            Motion::Up | Motion::Down => {
                let target = if motion == Motion::Up {
                    line.saturating_sub(count)
                } else {
                    line.saturating_add(count)
                        .min(self.document.line_count() - 1)
                };
                self.move_to_line_column(target);
            }
        }
        if let Some(selection) = &mut self.view.selection
            && !(vertical && selection.kind == SelectionKind::Blockwise)
        {
            selection.to_eol = motion == Motion::LineEnd;
        }
        if !vertical {
            self.view.desired_column = None;
        }
        self.clamp_cursor();
    }
    fn move_screen_rows(&mut self, count: usize, down: bool) {
        if !self.window.wraps || self.window.explorer {
            self.view.wrap_goal = None;
            self.move_cursor_counted(if down { Motion::Down } else { Motion::Up }, count);
            return;
        }
        let area = self.active_edit_area();
        let Some(width) = self.active_wrap_width(area) else {
            self.view.wrap_goal = None;
            return;
        };
        let document = &*self.document;
        let cursor = self.view.cursor;
        let revision = document.revision();
        let prepared = self
            .view
            .prepared_wrap(document, self.active_document_id(), area);
        let (cell, target) = if let Some(pair) = prepared.and_then(|layout| {
            layout
                .step(count, down)
                .map(|row| (layout.caret_column, row))
        }) {
            pair
        } else {
            let Some((from, target)) = wrap::step(document, cursor, width, count, down) else {
                return;
            };
            (wrap::caret_cell(document, self.view, from), target)
        };
        let cell = self
            .view
            .wrap_goal
            .filter(|goal| {
                goal.width == width
                    && goal.cursor == cursor
                    && goal.landed_cell == cell
                    && goal.revision == revision
            })
            .map_or(cell, |goal| goal.preferred_cell);
        let destination = wrap::at_cell(document, target, cell);
        self.view.cursor = destination.text;
        self.view.desired_column = None;
        if let Some(selection) = &mut self.view.selection {
            selection.to_eol = false;
            if selection.kind == SelectionKind::Blockwise
                && let Some(endpoint) = destination.block
            {
                self.view.cursor = endpoint.byte;
                self.view.desired_column = Some(endpoint.column);
            }
        }
        self.clamp_cursor();
        self.view.wrap_goal = Some(wrap::Goal {
            width,
            preferred_cell: cell,
            cursor: self.view.cursor,
            landed_cell: wrap::caret_cell(self.document, self.view, target),
            revision,
        });
    }

    pub(super) fn move_paragraph(&mut self, backward: bool, count: usize) {
        let Some((at, _)) = paragraph_target(self.document, self.view.cursor, backward, count)
        else {
            return;
        };
        self.view.cursor = at;
        self.view.desired_column = None;
        if let Some(selection) = &mut self.view.selection {
            selection.to_eol = false;
        }
        self.clamp_cursor();
    }

    pub(in crate::workspace) fn move_to_line_column(&mut self, line: usize) {
        if self
            .view
            .selection
            .is_some_and(|selection| selection.kind == SelectionKind::Blockwise && selection.to_eol)
        {
            self.view.cursor = self.document.line_end(line);
            return;
        }
        let goal = self
            .view
            .desired_column
            .unwrap_or_else(|| self.cursor_column());
        self.view.desired_column = Some(goal);
        if let Some(span) = self.document.annotation_on_line(line) {
            self.view.cursor = span.range.start;
            return;
        }
        let text = self.document.line(line);
        let mut column = 0;
        let offset = text
            .grapheme_indices(true)
            .find_map(|(at, grapheme)| {
                column += display_width(grapheme, column);
                (column > goal).then_some(at)
            })
            .unwrap_or(text.len());
        self.view.cursor = self.document.line_start(line) + offset;
    }

    pub(super) fn scroll_to(
        &mut self,
        position: ScrollPosition,
        line: Option<usize>,
        to_first_nonblank: bool,
    ) {
        if !matches!(self.modal.mode(), Mode::Normal | Mode::Visual(_)) {
            return;
        }
        let current = self.cursor_line();
        let target = line.unwrap_or(current).min(self.document.line_count() - 1);
        if to_first_nonblank || target != current {
            if to_first_nonblank {
                self.view.cursor = first_nonblank(self.document, target);
                self.view.desired_column = None;
            } else {
                self.move_to_line_column(target);
            }
            if let Some(selection) = &mut self.view.selection {
                selection.to_eol = false;
            }
            self.clamp_cursor();
        }
        let area = self.active_pane_area();
        let height = usize::from(area.height).max(1);
        let (above, below) = scroll::cursor_context(height);
        let last_row = height - 1;
        let row = match position {
            ScrollPosition::Top => above,
            ScrollPosition::Center => last_row / 2,
            ScrollPosition::Bottom => last_row - below,
        };
        if let Some(width) = self.active_wrap_width(area) {
            let top = wrap::top_for(self.document, self.view.cursor, width, row);
            self.view.top_line = top.line;
            self.view.wrap_top = Some(top);
        } else {
            self.view.top_line = target.saturating_sub(row);
        }
    }

    pub(super) fn operate(
        &mut self,
        operator: Operator,
        target: Target,
        count: usize,
        register: Option<RegisterName>,
    ) -> Option<Effect> {
        if let Target::Selection(shape) = target {
            let shape = shape.scaled(count);
            if shape.kind == SelectionKind::Blockwise {
                let block = self
                    .visual_block()
                    .unwrap_or_else(|| shape.block(self.document, self.view.cursor));
                return self.operate_block(operator, block, register);
            }
            let active_selection = self.view.selection.is_some();
            let (selection, endpoint) = if let Some(selection) = self.view.selection {
                (selection, self.view.cursor)
            } else {
                shape.selection(self.document, self.view.cursor)
            };
            let range = self
                .document
                .include_rich_atoms(selection.range(self.document, endpoint));
            let linewise = selection.kind == SelectionKind::Linewise;
            let start = range.start;
            let effect = self.apply_range(operator, range, linewise, register, active_selection);
            if active_selection && operator == Operator::Change && self.modal.mode() == Mode::Insert
            {
                self.view.previous_selection = None;
                self.state.visual_change = Some((selection.kind, start..start));
            }
            if operator.is_yank() {
                self.view.cursor = start;
                self.clamp_cursor();
            }
            return effect;
        }
        let resolved = if matches!(operator, Operator::Surround(_)) {
            self.current_surround_preview((target, count))
                .map(|preview| preview.range.clone())
        } else {
            None
        }
        .unwrap_or_else(|| self.operator_range(operator, target, count));
        if matches!(operator, Operator::Surround(_)) {
            self.state.surround_preview = None;
        }
        match resolved {
            Ok(Some(range)) => {
                self.apply_range(operator, range.bytes, range.linewise, register, false)
            }
            Ok(None) => None,
            Err(message) => {
                *self.message = message.into();
                None
            }
        }
    }

    pub(super) fn text_object_range(
        &self,
        object: crate::editing::objects::TextObject,
        count: usize,
    ) -> Result<(Range<usize>, bool), &'static str> {
        if object.kind == crate::editing::objects::ObjectKind::GitHunk {
            let changes = self.document.path().and_then(|_| {
                self.git?
                    .cached_changes(self.window.document, self.document)
                    .map(Arc::as_ref)
            });
            return crate::workspace::git::git_hunk_object(
                changes,
                self.document,
                self.cursor_line(),
                count,
            )
            .map(|range| (range, true));
        }
        object
            .range(self.document, self.view.cursor, count)
            .map(|(range, linewise)| (self.document.include_rich_atoms(range), linewise))
            .ok_or("No matching text object")
    }

    fn operator_range(
        &self,
        operator: Operator,
        target: Target,
        count: usize,
    ) -> Result<Option<OperatorRange>, &'static str> {
        fn resolved(
            bytes: Range<usize>,
            linewise: bool,
        ) -> Result<Option<OperatorRange>, &'static str> {
            Ok(Some(OperatorRange { bytes, linewise }))
        }
        let cursor = self.view.cursor;
        if let Target::Object(object) = target {
            let (bytes, linewise) = self.text_object_range(object, count)?;
            return resolved(bytes, linewise);
        }
        if let Target::Motion(Motion::FunctionBoundary { backward, end }) = target {
            let at = crate::editing::objects::rust::function_boundary(
                self.document,
                cursor,
                backward,
                end,
                count,
            )?;
            let right = cursor.max(at);
            let right = if end {
                self.document.next_grapheme(right)
            } else {
                right
            };
            return resolved(cursor.min(at)..right, false);
        }
        if let Target::Motion(Motion::Paragraph { backward }) = target {
            let Some((at, inclusive)) = paragraph_target(self.document, cursor, backward, count)
            else {
                return Ok(None);
            };
            let mut start = cursor.min(at);
            let mut end = cursor.max(at);
            let mut linewise = false;
            let start_line = self.document.line_of(start);
            let end_line = self.document.line_of(end);
            if inclusive {
                end = self.document.next_grapheme(end);
            } else if start_line < end_line && end == self.document.line_start(end_line) {
                // Neovim excludes the line break at a column-zero endpoint
                // unless the operator starts at or before the first nonblank.
                linewise = start <= first_nonblank(self.document, start_line);
                if linewise {
                    start = self.document.line_start(start_line);
                } else {
                    end = self.document.line_end(end_line - 1);
                }
            }
            return resolved(start..end, linewise);
        }
        let line = self.cursor_line();
        let last = self.document.line_count() - 1;
        if let Target::Motion(
            motion @ (Motion::LastNonBlank | Motion::MatchBracket | Motion::PreviousWordEnd { .. }),
        ) = target
        {
            let at = match motion {
                Motion::LastNonBlank => {
                    last_nonblank(self.document, line.saturating_add(count - 1).min(last))
                }
                Motion::MatchBracket => {
                    let Some(at) = matching_bracket(self.document, cursor) else {
                        return Err("No matching bracket");
                    };
                    at
                }
                Motion::PreviousWordEnd { big } => {
                    let at = previous_word_end(self.document, cursor, count, big);
                    if at == cursor {
                        return Ok(None);
                    }
                    at
                }
                _ => unreachable!(),
            };
            let end = cursor.max(at);
            let end = if end < self.document.line_end(self.document.line_of(end)) {
                self.document.next_grapheme(end)
            } else {
                end
            };
            return resolved(cursor.min(at)..end, false);
        }
        let line_target = match target {
            Target::Lines => Some(line.saturating_add(count - 1).min(last)),
            Target::Motion(Motion::Up) if line == 0 => return Ok(None),
            Target::Motion(Motion::Up) => Some(line.saturating_sub(count)),
            Target::Motion(Motion::ScreenLine(position)) => Some(
                self.document
                    .line_of(self.screen_target(position, count, false)),
            ),
            Target::Motion(Motion::PercentLine(percent)) => Some(percent_line(last + 1, percent)),
            Target::Motion(Motion::Down) if line == last => return Ok(None),
            Target::Motion(Motion::Down) => Some(line.saturating_add(count).min(last)),
            Target::Motion(Motion::FirstNonBlankLine(step)) => {
                let target = step.target(line, count, last);
                if line == target && step != LineStep::Current {
                    return Ok(None);
                }
                Some(target)
            }
            Target::Motion(Motion::FirstLine) => Some(0),
            Target::Motion(Motion::LastLine) => Some(last),
            Target::Motion(Motion::Line(target)) => Some(target.min(last)),
            _ => None,
        };
        let (start, end) = if let Some(target) = line_target {
            let first = line.min(target);
            let last = line.max(target);
            (
                self.document.line_start(first),
                self.document.line_start(last + 1),
            )
        } else {
            let Target::Motion(motion) = target else {
                unreachable!()
            };
            let mut end = cursor;
            match motion {
                Motion::Left | Motion::Right => {
                    for _ in 0..count {
                        let next = if motion == Motion::Left {
                            self.document
                                .previous_grapheme(end)
                                .max(self.document.line_start(line))
                        } else {
                            self.document
                                .next_grapheme(end)
                                .min(self.document.line_end(line))
                        };
                        if next == end {
                            break;
                        }
                        end = next;
                    }
                }
                Motion::LineStart => end = self.document.line_start(line),
                Motion::FirstNonBlank => end = first_nonblank(self.document, line),
                Motion::Find { backward, .. } => {
                    let Some(at) = find_target(self.document, cursor, motion, count) else {
                        return Err("Character not found on this line");
                    };
                    end = if backward {
                        at
                    } else {
                        self.document.next_grapheme(at)
                    };
                }
                Motion::LineEnd => {
                    end = self
                        .document
                        .line_end(line.saturating_add(count - 1).min(last))
                }
                Motion::WordForward | Motion::BigWordForward if operator == Operator::Change => {
                    end = crate::editing::motions::change_word_end(
                        self.document,
                        cursor,
                        count,
                        motion == Motion::BigWordForward,
                    );
                }
                Motion::WordForward | Motion::BigWordForward => {
                    end = crate::editing::motions::forward_words(
                        self.document,
                        cursor,
                        count,
                        motion == Motion::BigWordForward,
                        true,
                    );
                }
                Motion::WordBackward
                | Motion::WordEnd
                | Motion::BigWordBackward
                | Motion::BigWordEnd => {
                    end = word_target(self.document, cursor, motion, count);
                    if matches!(motion, Motion::WordEnd | Motion::BigWordEnd) {
                        end = self.document.next_grapheme(end);
                    }
                }
                _ => unreachable!("linewise motion handled above"),
            }
            (cursor.min(end), cursor.max(end))
        };
        resolved(start..end, line_target.is_some())
    }

    fn current_surround_preview(&self, target: (Target, usize)) -> Option<&SurroundPreview> {
        self.state.surround_preview.as_ref().filter(|preview| {
            preview.is_current(
                self.document,
                self.view,
                target,
                self.window.pane,
                self.window.document,
            )
        })
    }

    fn surround_text_range(&self, range: Range<usize>, linewise: bool) -> Range<usize> {
        surround_text_range(self.document, range, linewise)
    }

    pub(in crate::workspace) fn preview_command(
        &mut self,
        command: Option<Command>,
    ) -> Option<Command> {
        if let Some(Command::Operate {
            operator: Operator::Surround(_),
            target,
            count,
            ..
        }) = command
        {
            // A delimiter applies the range shown, never a different range after an edit or focus change.
            if self.state.surround_preview.is_some()
                && self.current_surround_preview((target, count)).is_none()
            {
                self.state.surround_preview = None;
                return None;
            }
            return command;
        }
        self.state.surround_preview = self.modal.pending_surround().and_then(|target| {
            (!self.window.terminal).then(|| SurroundPreview {
                pane: self.active_pane(),
                document: self.active_document_id(),
                revision: self.document.revision(),
                cursor: self.view.cursor,
                target,
                range: self.operator_range(Operator::Yank, target.0, target.1),
            })
        });
        if let Some(preview) = &self.state.surround_preview {
            let failure = match &preview.range {
                Err(message) => Some(*message),
                Ok(Some(range)) if range.linewise || !range.bytes.is_empty() => None,
                _ => Some("No text to surround"),
            };
            if let Some(message) = failure {
                self.modal.cancel_pending();
                self.state.surround_preview = None;
                return Some(Command::Message(message.into()));
            }
        }
        command
    }

    fn apply_range(
        &mut self,
        operator: Operator,
        range: std::ops::Range<usize>,
        linewise: bool,
        register: Option<RegisterName>,
        from_selection: bool,
    ) -> Option<Effect> {
        if let Operator::Surround(delimiter) = operator {
            if from_selection {
                self.take_selection();
            }
            if range.is_empty() && !linewise {
                return None;
            }
            let range = self.surround_text_range(range, linewise);
            self.surround_ranges(vec![range], false, Some(delimiter));
            return None;
        }
        let cursor = self.view.cursor;
        let mut range = self.document.include_rich_atoms(range);
        if operator == Operator::Change && linewise && !range.is_empty() {
            let last = self
                .document
                .line_of(self.document.previous_grapheme(range.end));
            range.end = self.document.line_end(last);
        }
        let (mut start, end) = (range.start, range.end);
        let value = self.capture_register(range, linewise)?;
        if operator.is_yank() {
            if from_selection {
                self.take_selection();
            }
            if start == end && !linewise {
                return None;
            }
            let shape = if linewise {
                let last = if start == end {
                    end
                } else {
                    self.document.previous_grapheme(end)
                };
                YankShape::Lines(self.document.line_of(start)..=self.document.line_of(last))
            } else {
                YankShape::Bytes(start..end)
            };
            return self.finish_yank(operator, register, value, shape);
        }
        if !self.clipboard_cut_ready(operator, register, &value) {
            return None;
        }
        if operator != Operator::Change
            && linewise
            && start == end
            && self.document.line_of(start) > 0
        {
            // The prototype represents EOF after a newline as an editable line.
            start = self.document.line_end(self.document.line_of(start) - 1);
        }
        if !self.check_rich_splice(&(start..end), false) {
            if operator == Operator::Change && !self.replaying_macro() {
                self.modal.reject_insert_body();
            }
            return None;
        }
        if from_selection {
            self.take_selection();
        }
        if operator == Operator::Change {
            self.modal.enter_insert();
            self.state.insert_origin = cursor;
            self.document.begin_group();
        }
        let revision = self.document.revision();
        self.edit(start..end, String::new(), start);
        if self.document.revision() != revision {
            return self.store_cut(register, value);
        }
        None
    }

    pub(in crate::workspace) fn check_rich_splice(
        &mut self,
        range: &Range<usize>,
        inserting_rich: bool,
    ) -> bool {
        if let Err(error) = self.document.check_rich_splice(range, inserting_rich) {
            *self.message = error.into();
            return false;
        }
        true
    }

    pub(super) fn capture_register(
        &mut self,
        range: Range<usize>,
        linewise: bool,
    ) -> Option<RegisterValue> {
        match self.document.rich_slice(range) {
            Ok(content) => Some(RegisterValue::from_content(
                content,
                if linewise {
                    RegisterKind::Linewise
                } else {
                    RegisterKind::Characterwise
                },
            )),
            Err(error) => {
                *self.message = error.into();
                None
            }
        }
    }

    pub(in crate::workspace) fn finish_yank(
        &mut self,
        operator: Operator,
        register: Option<RegisterName>,
        value: RegisterValue,
        shape: YankShape,
    ) -> Option<Effect> {
        if operator == Operator::ClipboardYank || register == Some(RegisterName::CLIPBOARD) {
            if value.content().is_rich() {
                *self.message = "Rich selections require a Den register".into();
                return None;
            }
            let effect = self.copy_to_clipboard(value.text().to_owned())?;
            let pending = self.pending_yank(shape);
            if let Some(clipboard) = &mut self.clipboard {
                *clipboard.request = Some(match &self.state.generated_text {
                    Some(origin) => ClipboardRequest::GeneratedYank {
                        pending,
                        origin: origin.clone(),
                    },
                    None => ClipboardRequest::Yank(pending),
                });
            }
            return Some(effect);
        }
        if register != RegisterName::parse('_') {
            self.mark_yank(shape);
        }
        self.registers.write(register, value, true);
        None
    }

    pub(in crate::workspace) fn store_cut(
        &mut self,
        register: Option<RegisterName>,
        value: RegisterValue,
    ) -> Option<Effect> {
        if register == Some(RegisterName::CLIPBOARD) {
            // Repeat the edit, not the explicit external clipboard write.
            if !self.state.repeating {
                if let Some(clipboard) = &mut self.clipboard {
                    *clipboard.last_cut = Some(value);
                }
                return self.send_last_cut();
            }
        } else {
            self.registers.write(register, value, false);
        }
        None
    }

    pub(in crate::workspace) fn finish_visual_change(&mut self) {
        self.finish_block_insert();
        let Some((kind, range)) = self.state.visual_change.take() else {
            return;
        };
        let rope = self.document.snapshot();
        if range.is_empty()
            || range.end > self.document.len()
            || !rope.is_grapheme_boundary(range.start)
            || !rope.is_grapheme_boundary(range.end)
        {
            return;
        }
        let endpoint = self.document.previous_grapheme(range.end);
        let mut selection = Selection {
            anchor: range.start,
            kind,
            to_eol: endpoint == self.document.line_end(self.document.line_of(endpoint)),
            block_anchor_column: None,
        };
        let cursor = self.clamped_cursor(endpoint, Mode::Visual(kind), selection.to_eol);
        if selection.range(self.document, cursor) != range {
            // A linewise change can leave original text on the same row as
            // the replacement. Prefer exact bytes over the old mode.
            selection.kind = SelectionKind::Characterwise;
        }
        if selection.range(self.document, cursor) == range {
            self.view.previous_selection = Some((selection, cursor, None));
        }
    }

    pub(in crate::workspace) fn take_selection(&mut self) -> Option<Selection> {
        take_selection(self.view, self.modal)
    }

    pub(super) fn replace_selection(
        &mut self,
        shape: crate::editing::selection::SelectionShape,
        preserve: bool,
        count: usize,
        register: Option<RegisterName>,
    ) {
        let Some(value) = self
            .registers
            .get(register)
            .filter(|value| !value.text().is_empty())
            .cloned()
        else {
            *self.message = "Register is empty".into();
            return;
        };
        if !self.register_destination_accepts(&value) {
            return;
        }
        if shape.kind == SelectionKind::Blockwise {
            let block = self
                .visual_block()
                .unwrap_or_else(|| shape.block(self.document, self.view.cursor));
            self.replace_block(block, &value, preserve, count);
            return;
        }
        let (selection, endpoint) = self.view.selection.map_or_else(
            || shape.selection(self.document, self.view.cursor),
            |selection| (selection, self.view.cursor),
        );
        let range = self
            .document
            .include_rich_atoms(selection.range(self.document, endpoint));
        if !self.check_rich_splice(&range, value.content().is_rich()) {
            return;
        }
        let linewise = selection.kind == SelectionKind::Linewise;
        let body = value.content().with_newline("\n", self.document.newline());
        let suffix = if linewise && !body.text().ends_with(self.document.newline()) {
            self.document.newline()
        } else {
            ""
        };
        if !self.check_put_size(body.text().len() + suffix.len(), count, 0) {
            return;
        }
        let Some(removed) = self.capture_register(range.clone(), linewise) else {
            return;
        };
        let inserted = body.repeated_with("", suffix, count);
        let (inserted, first_quote) = self.on_annotation_rows(&range, inserted);
        let start = range.start;
        let end = start + inserted.text().len();
        let after = start + first_quote.unwrap_or(0);
        self.take_selection();
        if self.apply_rich_edits(vec![(range, inserted)], after) {
            if !preserve && !removed.text().is_empty() {
                self.registers.write(None, removed, false);
            }
            let last = self.document.previous_grapheme(end);
            let last = if linewise || last >= start {
                last.max(self.view.cursor)
            } else {
                self.view.cursor
            };
            self.view.previous_selection = Some((
                Selection {
                    anchor: self.view.cursor,
                    kind: selection.kind,
                    to_eol: last == self.document.line_end(self.document.line_of(last)),
                    block_anchor_column: None,
                },
                last,
                None,
            ));
        }
    }

    pub(in crate::workspace) fn check_put_size(
        &mut self,
        body: usize,
        count: usize,
        prefix: usize,
    ) -> bool {
        const MAX_PUT_BYTES: usize = 64 * 1024 * 1024;
        let Some(bytes) = body
            .checked_mul(count)
            .and_then(|len| len.checked_add(prefix))
            .filter(|&bytes| bytes <= MAX_PUT_BYTES)
        else {
            *self.message = "Put exceeds the 64 MiB per-command limit".into();
            return false;
        };
        if self.document.is_pi_draft() && bytes > crate::workspace::pi::MAX_DRAFT_BYTES {
            *self.message = format!(
                "Prompt is limited to {} bytes",
                crate::workspace::pi::MAX_DRAFT_BYTES
            );
            return false;
        }
        true
    }

    pub(super) fn put(
        &mut self,
        before: bool,
        leave_after: bool,
        count: usize,
        register: Option<RegisterName>,
    ) {
        let Some(value) = self.registers.get(register).cloned() else {
            *self.message = "Register is empty".into();
            return;
        };
        self.put_value(&value, before, leave_after, count);
    }

    pub(in crate::workspace) fn put_value(
        &mut self,
        value: &RegisterValue,
        before: bool,
        leave_after: bool,
        count: usize,
    ) {
        if !self.register_destination_accepts(value) {
            return;
        }
        if value.kind() == RegisterKind::Blockwise {
            self.put_block(value, before, leave_after, count);
            return;
        }
        if value.text().is_empty() {
            *self.message = "Register is empty".into();
            return;
        }
        let line = self.cursor_line();
        let linewise = value.kind() == RegisterKind::Linewise;
        let at = if linewise {
            self.document
                .line_start(if before { line } else { line + 1 })
        } else if !before && self.view.cursor < self.document.line_end(line) {
            self.document.next_grapheme(self.view.cursor)
        } else {
            self.view.cursor
        };
        let at = self.document.image_edge(at, before);
        // A final unterminated line (including the prototype's editable EOF
        // line) needs a separator before putting whole lines below it.
        let prefix = if linewise
            && !before
            && !self.document.is_empty()
            && self.document.line_end(line) == self.document.len()
        {
            self.document.newline()
        } else {
            ""
        };
        let body = value.content().with_newline("\n", self.document.newline());
        if !self.check_put_size(body.text().len(), count, prefix.len()) {
            return;
        }
        let annotate = self.document.annotation_on_line(line).is_some();
        let (prefix, suffix) = if annotate && !linewise {
            if before {
                ("", self.document.newline())
            } else {
                (self.document.newline(), "")
            }
        } else {
            (prefix, "")
        };
        let inserted = body.repeated_with(prefix, suffix, count);
        let (inserted, first_quote) = self.on_annotation_rows(&(at..at), inserted);
        let after = if leave_after {
            let end = at + inserted.text().len();
            if linewise && at < self.document.len() {
                let next = self.document.line(self.document.line_of(at));
                end + next.len() - next.trim_start_matches([' ', '\t']).len()
            } else {
                end
            }
        } else if let Some(first) = first_quote {
            at + first
        } else if linewise {
            let first = value.text().split('\n').next().unwrap_or("");
            at + prefix.len() + first.len() - first.trim_start_matches([' ', '\t']).len()
        } else if body.text().contains('\n') {
            at + prefix.len()
        } else {
            at + inserted.text()[..inserted.text().len() - suffix.len()]
                .grapheme_indices(true)
                .next_back()
                .map_or(0, |(offset, _)| offset)
        };
        self.apply_rich_edits(vec![(at..at, inserted)], after);
    }

    // Return the first quote's relocated start when it leads the insertion.
    fn on_annotation_rows(
        &self,
        range: &Range<usize>,
        text: crate::document::RichText,
    ) -> (crate::document::RichText, Option<usize>) {
        use crate::document::RichPart;
        let is_annotation =
            |span: &crate::document::RichSpan| matches!(span.part, RichPart::Annotation { .. });
        if !text.spans().iter().any(is_annotation) {
            return (text, None);
        }
        let leading_annotation = text
            .spans()
            .first()
            .is_some_and(|span| span.range.start == 0 && is_annotation(span));
        let document = self.document.snapshot();
        let before = range.start > 0 && document.byte(range.start - 1) != b'\n';
        let after = range.end < self.document.len()
            && document.byte(range.end) != b'\n'
            && !(range.end + 1 < self.document.len()
                && document.byte(range.end) == b'\r'
                && document.byte(range.end + 1) == b'\n');
        let text = text.separate_annotations(self.document.newline(), before, after);
        let first = leading_annotation.then(|| text.spans()[0].range.start);
        (text, first)
    }
}
