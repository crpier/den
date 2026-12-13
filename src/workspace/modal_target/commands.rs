//! Shared text-command execution and caret-relative change recipes.
use super::{EditRefused, Editor, append_feedback, begin_insert, clear_wrap_goal};
use crate::{
    editing::{
        Command, MAX_COUNT, Mode, Motion, Operator, Placement, Target,
        motions::{first_nonblank, word_backward},
        registers::RegisterName,
        selection::{Selection, SelectionKind, SelectionShape},
    },
    workspace::{Effect, auto_indent, block::BlockInput},
};

struct InsertTail<'a> {
    repeats: usize,
    open: bool,
    body: &'a [Command],
}

impl<'a> InsertTail<'a> {
    fn from_recipe(recipe: &'a [Command]) -> Option<Self> {
        let (count, open) = match recipe.first()? {
            Command::CountedInsert { placement, count } => (
                *count,
                matches!(placement, Placement::Above | Placement::Below),
            ),
            Command::OpenComment { count, .. } => (*count, true),
            _ => return None,
        };
        let repeats = count.clamp(1, MAX_COUNT) - 1;
        let body = &recipe[1..];
        let body = body.strip_suffix(&[Command::LeaveInsert]).unwrap_or(body);
        (repeats > 0 && (open || !body.is_empty())).then_some(Self {
            repeats,
            open,
            body,
        })
    }
}

impl Editor<'_> {
    pub(in crate::workspace) fn insert_will_expand(&self) -> bool {
        self.modal.mode() == Mode::Insert
            && self
                .state
                .pending_recipe
                .as_ref()
                .is_some_and(|(_, recipe)| InsertTail::from_recipe(recipe).is_some())
    }

    pub(in crate::workspace) fn finish_submission_edit(&mut self) -> Result<(), EditRefused> {
        self.view.search.cancel();
        self.modal.cancel_pending();
        let command = match self.modal.mode() {
            Mode::Insert => Command::LeaveInsert,
            Mode::Visual(_) => Command::CancelSelection,
            _ => return Ok(()),
        };
        self.message.clear();
        clear_wrap_goal(self.view, &command);
        if !self.state.macros.route(&command, self.message) {
            return Err(EditRefused);
        }
        let recording = self.state.macros.recording_slot().is_some();
        self.capture_macro_command(&command);
        let notice = (recording && self.state.macros.recording_slot().is_none())
            .then(|| std::mem::take(self.message));
        let cursor = self.view.cursor;
        let result = if command == Command::LeaveInsert {
            self.finish_insert()
        } else {
            self.execute_inner(command);
            Ok(())
        };
        if cursor != self.view.cursor {
            self.view.forget_search_hit();
        }
        append_feedback(self.message, notice);
        result
    }

    pub(in crate::workspace) fn execute_recorded(
        &mut self,
        command: Command,
        import: Vec<crate::document::Edit>,
    ) -> Option<Effect> {
        let command = match command {
            Command::Surround {
                old: None,
                new: Some(delimiter),
            } if self.view.selection.is_some() => Command::SurroundSelection {
                shape: self.selection_shape(self.view.selection.unwrap()),
                delimiter,
                count: 1,
            },
            Command::AdjustNumber {
                subtract,
                progressive,
                count,
                shape: None,
            } if self.view.selection.is_some() => Command::AdjustNumber {
                subtract,
                progressive,
                count,
                shape: self
                    .view
                    .selection
                    .map(|selection| self.selection_shape(selection)),
            },
            Command::JoinLines { literal, .. } if self.view.selection.is_some() => {
                let count = self.selected_line_count().expect("active selection");
                if count < 2 {
                    *self.message = "Select two or more lines".into();
                    return None;
                }
                if count > MAX_COUNT {
                    *self.message = format!("Join limit: {MAX_COUNT} rows");
                    return None;
                }
                Command::JoinLines { count, literal }
            }
            Command::ToggleComment(count) => Command::ToggleComment(
                self.selected_line_count()
                    .unwrap_or(count.clamp(1, MAX_COUNT)),
            ),
            Command::ShiftIndent { right, count } => Command::ShiftIndent {
                right,
                count: self
                    .selected_line_count()
                    .unwrap_or(count.clamp(1, MAX_COUNT)),
            },
            Command::Indent => Command::Insert(self.document.indent_unit().into()),
            Command::EnterBlockInsert {
                append,
                shape: None,
                count,
            } => {
                let Some(selection) = self
                    .view
                    .selection
                    .filter(|s| s.kind == SelectionKind::Blockwise)
                else {
                    *self.message = "No block selection".into();
                    return None;
                };
                Command::EnterBlockInsert {
                    append,
                    shape: Some(self.selection_shape(selection)),
                    count,
                }
            }
            Command::VisualPut {
                preserve,
                count,
                register,
            } => {
                let Some(selection) = self.view.selection else {
                    *self.message = "No visual selection".into();
                    return None;
                };
                Command::ReplaceSelection {
                    shape: self.selection_shape(selection),
                    preserve,
                    count,
                    register,
                }
            }
            Command::ApplySelection { operator, register } => {
                let Some(selection) = self.view.selection else {
                    *self.message = "No visual selection".into();
                    return None;
                };
                Command::Operate {
                    operator,
                    target: Target::Selection(self.selection_shape(selection)),
                    count: 1,
                    register,
                }
            }
            // Record normalized insertion text. Joining raw input events could
            // accidentally turn a trailing CR plus a later LF into one newline.
            Command::Insert(text) => Command::Insert(
                text.replace("\r\n", "\n")
                    .replace('\r', "\n")
                    .replace('\n', self.document.newline()),
            ),
            Command::DeleteLine => Command::Operate {
                operator: Operator::Delete,
                target: Target::Lines,
                count: 1,
                register: None,
            },
            Command::Counted { count, command }
                if matches!(*command, Command::Delete | Command::DeleteLine) =>
            {
                Command::Operate {
                    operator: Operator::Delete,
                    target: if *command == Command::Delete {
                        Target::Motion(Motion::Right)
                    } else {
                        Target::Lines
                    },
                    count: count.clamp(1, MAX_COUNT),
                    register: None,
                }
            }
            other => other,
        };
        if let Command::Repeat(count) = command {
            self.repeat(count);
            return None;
        }
        if self.state.repeating {
            return self.execute_inner(command);
        }
        if command == Command::LeaveInsert {
            let _ = self.finish_insert();
            return None;
        }
        let starts_insert = command.enters_insert();
        let mirroring = self.state.block_insert.is_some();
        let cursor_before = self.view.cursor;
        let mut split_insert = false;
        let revision = self.document.revision();
        if starts_insert {
            self.state.pending_recipe = Some((revision, vec![command.clone()]));
        } else if !mirroring
            && let Some((_, recipe)) = &mut self.state.pending_recipe
            && matches!(
                command,
                Command::Insert(_)
                    | Command::AcceptCompletion { .. }
                    | Command::NextCallArgument
                    | Command::Newline
                    | Command::Backspace
                    | Command::DeleteWordBackward
                    | Command::DeleteToLineStart
                    | Command::Delete
            )
        {
            // Coalesce adjacent typing events without interpreting literal paste as keys.
            if let (Command::Insert(previous), Command::Insert(text)) =
                (recipe.last_mut().unwrap(), &command)
            {
                previous.push_str(text);
            } else {
                recipe.push(command.clone());
            }
        }
        let result = if !import.is_empty()
            && let Command::AcceptCompletion {
                prefix,
                replacement,
                call,
            } = &command
        {
            let _ = self.accept_completion(prefix, replacement.clone(), call.clone(), import);
            None
        } else {
            self.execute_inner(command.clone())
        };
        if mirroring
            && self.document.revision() != revision
            && let Some((_, recipe)) = &mut self.state.pending_recipe
            && matches!(
                command,
                Command::Insert(_)
                    | Command::Backspace
                    | Command::DeleteWordBackward
                    | Command::DeleteToLineStart
                    | Command::Delete
            )
        {
            // Mirrored input may be rejected or may join graphemes and advance
            // past existing text. Replay each accepted edit at its own boundary.
            recipe.push(command.clone());
        }
        if starts_insert && self.modal.mode() != Mode::Insert {
            self.state.pending_recipe = None;
        }
        if matches!(command, Command::Move(_))
            && self.state.pending_recipe.is_some()
            && self.view.cursor != cursor_before
        {
            self.finish_interrupted_insert_recipe();
            split_insert = true;
        }
        if split_insert && self.modal.mode() == Mode::Insert {
            self.state.pending_recipe = Some((
                self.document.revision(),
                vec![Command::EnterInsert(Placement::Here)],
            ));
        } else if self.state.pending_recipe.is_none()
            && self.document.revision() != revision
            && matches!(
                command,
                Command::Delete
                    | Command::Put { .. }
                    | Command::ReplaceSelection { .. }
                    | Command::Surround { .. }
                    | Command::SurroundSelection { .. }
                    | Command::ToggleComment(_)
                    | Command::ShiftIndent { .. }
                    | Command::ShiftLastChange(_)
                    | Command::SwapStructure { .. }
                    | Command::ReplaceGrapheme { .. }
                    | Command::JoinLines { .. }
                    | Command::AdjustNumber { .. }
                    | Command::Operate {
                        operator: Operator::Delete | Operator::Surround(_),
                        ..
                    }
            )
        {
            self.state.last_recipe = vec![command];
        }
        result
    }

    pub(in crate::workspace) fn abort_macro_edit(&mut self) {
        self.modal.cancel_pending();
        match self.modal.mode() {
            Mode::Insert => {
                // Close the group without executing a counted Insert tail.
                self.state.pending_recipe = None;
                self.execute_inner(Command::LeaveInsert);
            }
            Mode::Visual(_) => {
                self.execute_inner(Command::CancelSelection);
            }
            _ => {}
        }
    }

    pub(in crate::workspace) fn finish_interrupted_insert_recipe(&mut self) {
        if let Some((_, recipe)) = &mut self.state.pending_recipe {
            match &mut recipe[0] {
                Command::CountedInsert { placement, .. } => {
                    recipe[0] = Command::EnterInsert(*placement)
                }
                Command::OpenComment { count, .. } => *count = 1,
                _ => {}
            }
        }
        self.finish_recipe();
    }

    fn insert_newline(
        &mut self,
        offset: usize,
        line: usize,
        budget: &mut auto_indent::SyntaxBudget,
        leader: &str,
    ) -> Result<(), EditRefused> {
        let mut text = self.document.newline().to_owned();
        text.push_str(&auto_indent::after_break(
            self.document,
            line,
            offset,
            budget,
        ));
        text.push_str(leader);
        let after = offset + text.len();
        self.try_edit(offset..offset, text, after)
    }

    pub(in crate::workspace) fn begin_insert(&mut self) {
        begin_insert(self.document, self.modal, self.state, self.view.cursor);
    }

    fn open_insert_line(&mut self, above: bool, leader: &str) {
        let line = self.cursor_line();
        let end = self.document.line_end(line);
        if above {
            let offset = self.document.line_start(line);
            let mut text = auto_indent::indentation(self.document, line, end);
            text.push_str(leader);
            let after = offset + text.len();
            text.push_str(self.document.newline());
            self.edit(offset..offset, text, after);
        } else {
            let _ = self.insert_newline(end, line, &mut auto_indent::SyntaxBudget::new(), leader);
        }
    }

    fn comment_leader(&self) -> Option<String> {
        let prefix = crate::editing::extras::comment_prefix(self.document.path())?;
        Some(format!("{prefix} "))
    }

    fn finish_insert(&mut self) -> Result<(), EditRefused> {
        let result = self.state.pending_recipe.take().map_or(Ok(()), |pending| {
            let result = self.extend_insert(&pending.1);
            self.state.pending_recipe = Some(pending);
            result
        });
        self.execute_inner(Command::LeaveInsert);
        self.finish_recipe();
        result
    }

    fn extend_insert(&mut self, recipe: &[Command]) -> Result<(), EditRefused> {
        let Some(InsertTail {
            repeats,
            open,
            body,
        }) = InsertTail::from_recipe(recipe)
        else {
            return Ok(());
        };
        let leader = if matches!(recipe.first(), Some(Command::OpenComment { .. })) {
            let Some(leader) = self.comment_leader() else {
                return Ok(());
            };
            leader
        } else {
            String::new()
        };
        let steps = (body.len() + usize::from(open)).saturating_mul(repeats);
        let newline_bytes = self.document.newline().len() + auto_indent::MAX_AUTO_INDENT;
        let bytes = body.iter().fold(
            usize::from(open) * (newline_bytes + leader.len()),
            |sum, command| {
                sum.saturating_add(match command {
                    Command::Insert(text) => text.len(),
                    Command::AcceptCompletion { replacement, .. } => replacement.len(),
                    Command::Newline => newline_bytes,
                    _ => 0,
                })
            },
        );
        if steps > MAX_COUNT || !self.check_put_size(bytes, repeats, 0) {
            *self.message = "Counted insert expansion exceeds the per-command limit".into();
            return Err(EditRefused);
        }
        let mut budget = auto_indent::SyntaxBudget::new();
        for _ in 0..repeats {
            for (command, leader) in open
                .then_some((&Command::Newline, leader.as_str()))
                .into_iter()
                .chain(body.iter().map(|command| (command, "")))
            {
                if !self.state.macros.route(command, self.message) {
                    return Err(EditRefused);
                }
                if *command == Command::Newline && self.state.block_insert.is_none() {
                    self.insert_newline(self.view.cursor, self.cursor_line(), &mut budget, leader)?;
                } else {
                    self.execute_insert_action(command.clone())?;
                }
            }
        }
        Ok(())
    }

    fn finish_recipe(&mut self) {
        if let Some((revision, mut recipe)) = self.state.pending_recipe.take()
            && revision != self.document.revision()
        {
            recipe.push(Command::LeaveInsert);
            self.state.last_recipe = recipe;
        }
    }

    fn repeat(&mut self, count: Option<usize>) {
        if self.state.last_recipe.is_empty() {
            *self.message = "No change to repeat".into();
            return;
        }
        let mut recipe = self.state.last_recipe.clone();
        if let Some(count) = count {
            let count = count.clamp(1, MAX_COUNT);
            match &mut recipe[0] {
                Command::Operate {
                    count: previous,
                    target,
                    ..
                } => {
                    *previous = count;
                    if matches!(
                        target,
                        Target::Motion(Motion::FirstLine | Motion::LastLine | Motion::Line(_))
                    ) {
                        *target = Target::Motion(Motion::Line(count - 1));
                    } else if matches!(
                        target,
                        Target::Motion(Motion::PercentLine(_) | Motion::MatchBracket)
                    ) {
                        if count > 100 {
                            *self.message = "Percentage must be between 1 and 100".into();
                            return;
                        }
                        *target = Target::Motion(Motion::PercentLine(count));
                    }
                }
                Command::Delete => {
                    recipe[0] = Command::Operate {
                        operator: Operator::Delete,
                        target: Target::Motion(Motion::Right),
                        count,
                        register: None,
                    }
                }
                Command::Put {
                    count: previous, ..
                }
                | Command::ReplaceSelection {
                    count: previous, ..
                } => *previous = count,
                Command::EnterInsert(placement) => {
                    recipe[0] = Command::CountedInsert {
                        placement: *placement,
                        count,
                    }
                }
                Command::CountedInsert {
                    count: previous, ..
                }
                | Command::OpenComment {
                    count: previous, ..
                }
                | Command::AdjustNumber {
                    count: previous, ..
                }
                | Command::ToggleComment(previous)
                | Command::ShiftIndent {
                    count: previous, ..
                }
                | Command::ReplaceGrapheme {
                    count: previous, ..
                }
                | Command::EnterBlockInsert {
                    count: previous, ..
                } => *previous = count,
                Command::JoinLines {
                    count: previous, ..
                } => *previous = count.max(2),
                Command::BlankLine {
                    count: previous, ..
                } => *previous = count,
                Command::SurroundSelection {
                    count: previous, ..
                } => *previous = count,
                Command::Surround { .. } => {
                    *self.message = "A count does not apply to this surround command".into();
                    return;
                }
                _ => {
                    *self.message = "A count does not apply to this change".into();
                    return;
                }
            }
        }
        let revision = self.document.revision();
        self.state.repeating = true;
        for (index, command) in recipe.iter().enumerate() {
            if *command == Command::LeaveInsert
                && self.extend_insert(&recipe).is_err()
                && self.replaying_macro()
            {
                break;
            }
            // Recipes contain editing commands only; no asynchronous effects.
            if self.state.macros.route(command, self.message) {
                let before = self.view.cursor;
                clear_wrap_goal(self.view, command);
                self.execute_recorded(command.clone(), Vec::new());
                if self.view.cursor != before {
                    self.view.forget_search_hit();
                }
            }
            if self.replaying_macro() && !self.message.is_empty() {
                break;
            }
            if index == 0 && recipe.len() > 1 && self.modal.mode() != Mode::Insert {
                break;
            }
        }
        self.state.repeating = false;
        if self.document.revision() != revision {
            self.state.last_recipe = recipe;
        }
    }

    fn execute_insert_action(&mut self, command: Command) -> Result<(), EditRefused> {
        use Command::*;
        match command {
            Insert(text) => {
                if self
                    .document
                    .annotation_on_line(self.cursor_line())
                    .is_some()
                {
                    *self.message = "A folded quote must stay on its own row".into();
                    return Err(EditRefused);
                }
                // Bracketed paste is literal text, not replayed commands; normalize only new input.
                let text = text
                    .replace("\r\n", "\n")
                    .replace('\r', "\n")
                    .replace('\n', self.document.newline());
                if self.state.block_insert.is_some() {
                    return self.edit_block_insert(BlockInput::Insert(&text));
                }
                let at = self.view.cursor;
                let range = self.selected_argument().unwrap_or(at..at);
                if let Some(call) = &mut self.state.call {
                    call.selected = false;
                }
                let after = range.start + text.len();
                self.try_edit(range, text, after)
            }
            AcceptCompletion {
                prefix,
                replacement,
                call,
            } => {
                if call.is_some() {
                    self.state.call = None;
                }
                self.accept_completion(&prefix, replacement, call, Vec::new())
            }
            NextCallArgument => {
                self.step_call();
                Ok(())
            }
            Newline => {
                if self.state.block_insert.is_some() {
                    return self.edit_block_insert(BlockInput::Insert("\n"));
                }
                self.insert_newline(
                    self.view.cursor,
                    self.cursor_line(),
                    &mut auto_indent::SyntaxBudget::new(),
                    "",
                )
            }
            Backspace | DeleteWordBackward | DeleteToLineStart | Delete => {
                if self.state.block_insert.is_some() {
                    return self.edit_block_insert(match command {
                        Backspace => BlockInput::Backspace,
                        DeleteWordBackward => BlockInput::DeleteWordBackward,
                        DeleteToLineStart => BlockInput::DeleteToStart,
                        _ => BlockInput::Delete,
                    });
                }
                if let Some(range) = self.selected_argument() {
                    let start = range.start;
                    self.state.call.as_mut().unwrap().selected = false;
                    return self.try_edit(range, String::new(), start);
                }
                let at = self.view.cursor;
                let line_start = self.document.line_start(self.cursor_line());
                let range = match command {
                    Backspace => self.document.previous_grapheme(at)..at,
                    DeleteWordBackward if at == line_start => {
                        self.document.previous_grapheme(at)..at
                    }
                    DeleteWordBackward => word_backward(self.document, at, line_start, false)..at,
                    DeleteToLineStart => line_start..at,
                    _ => {
                        let end = if self.modal.mode() == Mode::Insert {
                            self.document.len()
                        } else {
                            self.document.line_end(self.cursor_line())
                        };
                        if at >= end {
                            return Ok(());
                        }
                        at..self.document.next_grapheme(at)
                    }
                };
                if range.is_empty() && command != Backspace {
                    return Ok(());
                }
                let range = self.document.include_rich_atoms(range);
                let start = range.start;
                let value = if command == Delete {
                    Some(
                        self.capture_register(range.clone(), false)
                            .ok_or(EditRefused)?,
                    )
                } else {
                    None
                };
                let changed = self.try_apply_edits(
                    crate::document::Transaction::replace(range, String::new()),
                    start,
                )?;
                if self.modal.mode() != Mode::Insert
                    && changed
                    && let Some(value) = value
                {
                    self.registers.write(None, value, false);
                }
                Ok(())
            }
            _ => unreachable!("only insert body commands can be replayed"),
        }
    }

    fn execute_inner(&mut self, command: Command) -> Option<Effect> {
        use Command::*;
        if self.byte_limit.is_some()
            && (command.uses_clipboard_register()
                || matches!(
                    command,
                    Operate {
                        operator: Operator::ClipboardYank,
                        ..
                    } | ApplySelection {
                        operator: Operator::ClipboardYank,
                        ..
                    }
                ))
        {
            self.reject_workspace_command(&command);
            return None;
        }
        if !matches!(
            command,
            Insert(_)
                | Backspace
                | Delete
                | DeleteWordBackward
                | DeleteToLineStart
                | AcceptCompletion { call: None, .. }
                | NextCallArgument
        ) {
            self.state.call = None;
        }
        if self.byte_limit.is_some()
            && matches!(
                command,
                EnterInsert(Placement::Above | Placement::Below)
                    | CountedInsert {
                        placement: Placement::Above | Placement::Below,
                        ..
                    }
                    | OpenComment { .. }
                    | BlankLine { .. }
            )
        {
            *self.message = "This prompt accepts a single line".into();
            return None;
        }
        match command {
            Put {
                register: Some(RegisterName::CLIPBOARD),
                ..
            }
            | ReplaceSelection {
                register: Some(RegisterName::CLIPBOARD),
                ..
            } => {
                *self.message =
                    "Terminal clipboard reads are unavailable; use your terminal's paste shortcut"
                        .into();
            }
            ReplaceSelection {
                shape,
                preserve,
                count,
                register,
            } => self.replace_selection(shape, preserve, count.clamp(1, MAX_COUNT), register),
            Surround { old, new } => self.surround(old, new, None),
            SurroundSelection {
                shape,
                delimiter,
                count,
            } => self.surround(
                None,
                Some(delimiter),
                Some(shape.scaled(count.clamp(1, MAX_COUNT))),
            ),
            ToggleComment(count) => self.toggle_comment(count.max(1)),
            ShiftIndent { right, count } => self.shift_indent(right, count.max(1)),
            ShiftLastChange(right) => self.shift_last_change(right),
            SwapStructure { function, backward } => self.swap_structure(function, backward),
            ReplaceGrapheme { text, count } => {
                self.replace_grapheme(&text, count.clamp(1, MAX_COUNT))
            }
            JoinLines { count, literal } => {
                if let Some(selection) = self.take_selection() {
                    let line = self
                        .document
                        .line_of(selection.anchor.min(self.view.cursor));
                    self.view.cursor = self.document.line_start(line);
                }
                self.join_lines(count.clamp(2, MAX_COUNT), literal);
            }
            AdjustNumber {
                subtract,
                progressive,
                count,
                shape,
            } => {
                self.adjust_number(subtract, progressive, count.clamp(1, MAX_COUNT), shape);
            }
            ClearSearchHighlight => self.view.search.clear_highlight(),
            SelectObject { object, count } => {
                let target = self.text_object_range(object, count.clamp(1, MAX_COUNT));
                if let Ok((ref range, linewise)) = target
                    && (!range.is_empty() || linewise)
                {
                    let kind = if linewise {
                        SelectionKind::Linewise
                    } else {
                        SelectionKind::Characterwise
                    };
                    self.view.cursor = if range.is_empty() {
                        range.start
                    } else {
                        self.document.previous_grapheme(range.end)
                    };
                    self.view.selection = Some(Selection {
                        anchor: range.start,
                        kind,
                        to_eol: self.view.cursor == self.document.line_end(self.cursor_line()),
                        block_anchor_column: None,
                    });
                    self.view.desired_column = None;
                    self.modal.enter_visual(kind);
                } else {
                    *self.message = target.err().unwrap_or("No nonempty text object").into();
                }
            }
            Reselect => {
                if let Some((selection, endpoint, desired)) = self.view.previous_selection.take() {
                    self.take_selection();
                    self.view.selection = Some(selection);
                    self.view.cursor = endpoint;
                    self.view.desired_column = desired;
                    self.modal.enter_visual(selection.kind);
                    self.clamp_cursor();
                } else {
                    *self.message = "No previous visual selection".into();
                }
            }
            ToggleVisual(kind) => {
                if self
                    .view
                    .selection
                    .is_some_and(|selection| selection.kind == kind)
                {
                    self.take_selection();
                    self.clamp_cursor();
                } else {
                    let previous = self.view.selection;
                    self.view.selection = Some(Selection {
                        anchor: previous.map_or(self.view.cursor, |selection| selection.anchor),
                        kind,
                        to_eol: false,
                        block_anchor_column: previous
                            .and_then(|selection| selection.block_anchor_column),
                    });
                    if previous.is_none() {
                        self.view.desired_column = None;
                    }
                    self.modal.enter_visual(kind);
                }
            }
            CancelSelection => {
                self.take_selection();
                self.clamp_cursor();
            }
            SwapSelectionEnds => {
                let open_block_column = self
                    .visual_block()
                    .filter(|block| block.to_eol)
                    .map(|block| block.columns.start);
                if let Some(selection) = &mut self.view.selection {
                    if selection.kind == SelectionKind::Blockwise {
                        std::mem::swap(
                            &mut selection.block_anchor_column,
                            &mut self.view.desired_column,
                        );
                    } else {
                        self.view.desired_column = None;
                    }
                    std::mem::swap(&mut selection.anchor, &mut self.view.cursor);
                    if selection.kind == SelectionKind::Blockwise {
                        if let Some(column) = open_block_column {
                            selection.block_anchor_column = Some(column);
                        }
                    } else {
                        selection.to_eol = self.view.cursor
                            == self
                                .document
                                .line_end(self.document.line_of(self.view.cursor));
                    }
                }
            }
            Counted { count, command } => {
                if let ToggleVisual(kind) = *command {
                    let count = count.clamp(1, MAX_COUNT);
                    let shape = SelectionShape {
                        kind,
                        lines: if kind == SelectionKind::Linewise {
                            count
                        } else {
                            1
                        },
                        end_column: count,
                        to_eol: false,
                    };
                    let (selection, mut endpoint) =
                        shape.selection(self.document, self.view.cursor);
                    self.view.desired_column = None;
                    if kind == SelectionKind::Blockwise {
                        let mut block = shape.block(self.document, self.view.cursor);
                        let last = block.columns.end - 1;
                        block.columns.start = last;
                        endpoint = block.row(self.document, self.cursor_line()).0.start;
                        self.view.desired_column = Some(last);
                    }
                    self.view.selection = Some(selection);
                    self.view.cursor = endpoint;
                    self.modal.enter_visual(kind);
                    self.clamp_cursor();
                    return None;
                }
                if let Move(motion @ (Motion::Left | Motion::Right)) = *command
                    && self.modal.mode() == Mode::Visual(SelectionKind::Blockwise)
                {
                    self.move_cursor_counted(motion, count.clamp(1, MAX_COUNT));
                    return None;
                }
                if let Move(motion @ Motion::Find { .. }) = *command {
                    self.move_find(motion, count.clamp(1, MAX_COUNT));
                    return None;
                }
                if let Move(
                    motion @ (Motion::FirstNonBlankLine(_)
                    | Motion::ScreenLine(_)
                    | Motion::LastNonBlank
                    | Motion::FunctionBoundary { .. }
                    | Motion::PreviousWordEnd { .. }),
                ) = *command
                {
                    self.move_cursor_counted(motion, count.clamp(1, MAX_COUNT));
                    return None;
                }
                if let Move(Motion::Paragraph { backward }) = *command {
                    self.move_paragraph(backward, count.clamp(1, MAX_COUNT));
                    return None;
                }
                if let Move(motion @ (Motion::ScreenUp | Motion::ScreenDown)) = *command {
                    self.move_cursor_counted(motion, count.clamp(1, MAX_COUNT));
                    return None;
                }
                if *command == Move(Motion::LineEnd) {
                    let line = self
                        .cursor_line()
                        .saturating_add(count.clamp(1, MAX_COUNT) - 1);
                    let line = line.min(self.document.line_count() - 1);
                    self.view.cursor = self
                        .document
                        .annotation_on_line(line)
                        .map_or_else(|| self.document.line_end(line), |span| span.range.start);
                    if let Some(selection) = &mut self.view.selection {
                        selection.to_eol = true;
                    }
                    self.view.desired_column = None;
                    self.clamp_cursor();
                    return None;
                }
                for _ in 0..count.clamp(1, MAX_COUNT) {
                    if let Some(effect) = self.execute_inner(*command.clone()) {
                        return Some(effect);
                    }
                    if self.replaying_macro() && !self.message.is_empty() {
                        break;
                    }
                }
            }
            Operate {
                operator: Operator::Delete,
                target: Target::Lines,
                count,
                ..
            } if self.window.explorer => self.mark_explorer_rows(self.cursor_line(), count),
            Operate {
                operator,
                target,
                count,
                register,
            } => return self.operate(operator, target, count.clamp(1, MAX_COUNT), register),
            Put {
                before,
                leave_after,
                count,
                register,
            } => self.put(before, leave_after, count.clamp(1, MAX_COUNT), register),
            ScrollPage { down, size, count } => self.scroll_page(down, size, count),
            ScrollTo {
                position,
                line,
                first_nonblank,
            } => self.scroll_to(position, line, first_nonblank),
            Move(motion) => {
                let before = self.view.cursor;
                self.move_cursor(motion);
                if self.view.cursor != before {
                    self.finish_visual_change();
                    if self.modal.mode() == Mode::Insert {
                        self.document.end_group(before);
                        self.state.insert_origin = self.view.cursor;
                        self.document.begin_group();
                    }
                }
            }
            EnterBlockInsert {
                append,
                shape,
                count,
            } => {
                let block = self.visual_block().or_else(|| {
                    shape.map(|shape| {
                        shape
                            .scaled(count.clamp(1, MAX_COUNT))
                            .block(self.document, self.view.cursor)
                    })
                });
                if let Some(block) = block {
                    self.enter_block_insert(block, append);
                }
            }
            OpenComment { above, .. } => {
                let Some(leader) = self.comment_leader() else {
                    *self.message = if self.state.repeating || self.replaying_macro() {
                        "No comment marker"
                    } else {
                        "No comment; Esc"
                    }
                    .into();
                    return None;
                };
                self.begin_insert();
                self.open_insert_line(above, &leader);
            }
            EnterInsert(placement) | CountedInsert { placement, .. } => {
                if self.window.explorer && matches!(placement, Placement::Above | Placement::Below)
                {
                    self.new_explorer_entry(placement == Placement::Above);
                    return None;
                }
                let line = self.cursor_line();
                if self.document.annotation_on_line(line).is_some()
                    && !matches!(placement, Placement::Above | Placement::Below)
                {
                    *self.message = "Use K to inspect the quote, or o/O to write beside it".into();
                    return None;
                }
                self.begin_insert();
                match placement {
                    Placement::Here => {}
                    Placement::After => {
                        self.view.cursor = self
                            .document
                            .next_grapheme(self.view.cursor)
                            .min(self.document.line_end(line))
                    }
                    Placement::LineStart => {
                        self.view.cursor = self
                            .explorer_name_start(line)
                            .unwrap_or_else(|| first_nonblank(self.document, line))
                    }
                    Placement::LineEnd => self.view.cursor = self.document.line_end(line),
                    Placement::Above | Placement::Below => {
                        self.open_insert_line(placement == Placement::Above, "");
                    }
                }
            }
            LeaveInsert => {
                self.finish_visual_change();
                self.modal.leave_insert();
                let start = self.document.line_start(self.cursor_line());
                if self.view.cursor > start {
                    self.view.cursor = self.document.previous_grapheme(self.view.cursor);
                }
                self.clamp_cursor();
                self.document.end_group(self.view.cursor);
            }
            Insert(_)
            | AcceptCompletion { .. }
            | NextCallArgument
            | Newline
            | Backspace
            | DeleteWordBackward
            | DeleteToLineStart
            | Delete => {
                let _ = self.execute_insert_action(command);
            }
            DeleteLine => {
                return self.execute_inner(Operate {
                    operator: Operator::Delete,
                    target: Target::Lines,
                    count: 1,
                    register: None,
                });
            }
            Undo => {
                if let Some(cursor) = self.document.undo_observing(|s, r, i| {
                    if let Some(panes) = self.panes.as_deref_mut() {
                        panes.map_views(s, r, i, None);
                    }
                }) {
                    if let Some(panes) = self.panes.as_deref_mut() {
                        panes.sync_explorer_history(self.document);
                        panes.normalize_views(self.document, true);
                    }
                    self.take_selection();
                    self.view.previous_selection = None;
                    self.view.cursor = cursor;
                    self.clamp_cursor();
                } else {
                    *self.message = "Already at oldest change".into();
                }
                self.view.desired_column = None;
            }
            Redo => {
                if let Some(cursor) = self.document.redo_observing(|s, r, i| {
                    if let Some(panes) = self.panes.as_deref_mut() {
                        panes.map_views(s, r, i, None);
                    }
                }) {
                    if let Some(panes) = self.panes.as_deref_mut() {
                        panes.sync_explorer_history(self.document);
                        panes.normalize_views(self.document, true);
                    }
                    self.take_selection();
                    self.view.previous_selection = None;
                    self.view.cursor = cursor;
                    self.clamp_cursor();
                } else {
                    *self.message = "Already at newest change".into();
                }
                self.view.desired_column = None;
            }
            BlankLine { above, count } => {
                let line = self.cursor_line();
                let at = if above {
                    self.document.line_start(line)
                } else {
                    self.document.line_end(line)
                };
                let newline = self.document.newline();
                let count = count.clamp(1, MAX_COUNT);
                let cursor = if above { at } else { at + newline.len() };
                let revision = self.document.revision();
                self.edit(at..at, newline.repeat(count), cursor);
                if self.document.revision() != revision && !self.state.repeating {
                    self.state.last_recipe = vec![BlankLine { above, count }];
                }
            }
            CopyClipboard if self.clipboard.is_some() => {
                if self
                    .clipboard
                    .as_ref()
                    .is_some_and(|clipboard| clipboard.request.is_some())
                {
                    *self.message = "Clipboard request already in progress".into();
                    return None;
                }
                let Some(value) = self.registers.get(None) else {
                    *self.message = "Unnamed register is empty".into();
                    return None;
                };
                return self.copy_to_clipboard(value.text().into());
            }
            Message(text) => *self.message = text,
            other => self.reject_workspace_command(&other),
        }
        None
    }

    fn reject_workspace_command(&mut self, command: &Command) {
        if command.enters_insert() && !self.replaying_macro() {
            self.modal.reject_insert_body();
        }
        *self.message = "Workspace commands are not available inside a prompt".into();
    }
}
