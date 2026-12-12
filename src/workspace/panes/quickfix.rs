//! Quickfix owns a tab-local list; this window exposes its rows as read-only
//! text. Ordinary text commands run on that document, never on the editor
//! window that will receive a visit.
use super::{Document, Effect, MAX_PANES, PaneArea, PaneId, Panes, Tree, Workspace};
use crate::editing::{
    Command, Input, Operator, Target,
    panes::{Direction, PaneCommand},
};
use crate::syntax::{Role, Span};
use std::{fmt::Write, mem};

const MAX_HEIGHT: u16 = 10;

#[derive(Default)]
pub(super) struct QuickfixView {
    window: Option<PaneId>,
    last_editor: Option<PaneId>,
    focused: bool,
    resume_terminal: bool,
    buffer: Option<Box<Workspace>>,
    highlights: Vec<Span>,
}

impl Panes {
    pub(super) fn focused_quickfix_window(&self) -> Option<PaneId> {
        self.quickfix_view
            .window
            .filter(|_| self.quickfix_view.focused)
    }

    pub(super) fn quickfix_layout(&self, editors: &Tree) -> Option<Tree> {
        self.quickfix_layout_in(editors, self.bounds)
    }

    pub(super) fn quickfix_layout_in(&self, editors: &Tree, bounds: PaneArea) -> Option<Tree> {
        editors.append_bottom(bounds, self.quickfix_view.window?, MAX_HEIGHT)
    }
}

impl Workspace {
    pub(crate) fn quickfix_focused(&self) -> bool {
        self.panes.quickfix_view.focused
    }

    pub fn quickfix_cancel_needs_fence(&self) -> bool {
        self.picker.is_none()
            && self.quickfix_buffer().is_some_and(|buffer| {
                buffer.modal.is_idle_normal()
                    || buffer.prompt.is_some()
                    || buffer.direct_search_feedback().is_some()
            })
    }

    pub(crate) fn is_quickfix_window(&self, id: PaneId) -> bool {
        self.panes.quickfix_view.window == Some(id)
    }

    pub(crate) fn quickfix_highlighted_row(&self) -> Option<usize> {
        self.panes.quickfix.highlighted_row()
    }

    pub(crate) fn quickfix_buffer(&self) -> Option<&Workspace> {
        self.quickfix_focused().then_some(())?;
        self.panes.quickfix_view.buffer.as_deref()
    }

    pub(crate) fn quickfix_buffer_mut(&mut self) -> Option<&mut Workspace> {
        self.panes.quickfix_view.buffer.as_deref_mut()
    }

    pub(crate) fn prepare_quickfix_buffer(
        &mut self,
        width: u16,
        height: u16,
    ) -> Option<(&Workspace, &[Span])> {
        let view = &mut self.panes.quickfix_view;
        let buffer = view.buffer.as_deref_mut()?;
        if let Some(hit) = buffer.view.search_preview_hit(buffer.document.revision())
            && buffer.document.line_of(hit.start) == buffer.document.line_of(hit.end)
        {
            let document = &buffer.document;
            let width = super::super::viewport::text_width(document, width);
            let row = document.line_of(hit.start);
            let start = document.line_start(row);
            let left = crate::editing::columns::display_width(&document.slice(start..hit.start), 0);
            let right = crate::editing::columns::display_width(&document.slice(start..hit.end), 0);
            buffer.view.left_column = buffer
                .view
                .left_column
                .max(right.saturating_sub(width))
                .min(left);
        }
        buffer.layout_panes(width, height);
        Some((buffer, &view.highlights))
    }

    pub(in crate::workspace) fn toggle_quickfix_window(&mut self) {
        self.modal.cancel_pending();
        if self.panes.quickfix_view.window.is_some() {
            self.close_quickfix_window();
        } else {
            self.show_quickfix_window();
        }
    }

    pub(in crate::workspace) fn show_quickfix_window(&mut self) {
        if let Some(id) = self.panes.quickfix_view.window {
            if self.panes.quickfix_layout(&self.panes.tree).is_some() {
                if !self.quickfix_focused() {
                    self.focus_quickfix_window(id);
                }
            } else {
                self.message = "Not enough room for quickfix".into();
            }
            return;
        }
        if self.panes.quickfix.len() == 0 {
            self.message = super::super::picker::QUICKFIX_EMPTY.into();
            return;
        }
        let id = self.panes.next_pane;
        if self.pane_count() >= MAX_PANES
            || self
                .panes
                .tree
                .append_bottom(self.panes.bounds, id, MAX_HEIGHT)
                .is_none()
        {
            self.message = "Not enough room for quickfix".into();
            return;
        }
        self.panes.next_pane += 1;
        self.panes.quickfix_view.window = Some(id);
        self.reset_quickfix_selection();
        self.focus_quickfix_window(id);
        self.prepare_active_viewport();
    }

    pub(super) fn focus_quickfix_window(&mut self, id: PaneId) -> bool {
        if !self.is_quickfix_window(id) {
            return false;
        }
        self.invalidate_macro_recording();
        self.remember_quickfix_editor();
        self.panes.quickfix_view.resume_terminal = self.terminal_input_mode();
        self.leave_terminal_input();
        self.cancel_open();
        self.cancel_search();
        self.cancel_clipboard_paste();
        self.cancel_git_read();
        self.modal.cancel_pending();
        self.preview = None;
        self.panes.quickfix_view.focused = true;
        true
    }

    pub(super) fn leave_quickfix_window(&mut self) {
        self.panes.quickfix_view.focused = false;
        self.panes.quickfix_view.resume_terminal = false;
        if let Some(buffer) = self.quickfix_buffer_mut() {
            buffer.dismiss_search_preview();
            buffer.cancel_search();
            buffer.prompt = None;
            buffer.search_drafts = None;
            buffer.modal.leave_insert();
            buffer.view.selection = None;
        }
    }

    fn return_from_quickfix_window(&mut self) {
        let resume = self.panes.quickfix_view.resume_terminal;
        self.leave_quickfix_window();
        if resume && self.is_terminal_buffer(self.active_document_id()) {
            self.enter_terminal_input();
        }
    }

    pub(super) fn close_quickfix_window(&mut self) {
        if self.panes.quickfix_view.window.take().is_some() {
            if self.quickfix_focused() {
                self.cancel_open();
            }
            self.return_from_quickfix_window();
            self.panes.quickfix_view.buffer = None;
            self.prepare_active_viewport();
        }
    }

    pub(super) fn is_quickfix_editor(&self, id: PaneId) -> bool {
        self.panes.ids().contains(&id)
            && self.pane_document_id(id).is_some_and(|doc| {
                !self.is_explorer(doc)
                    && !self.is_terminal_buffer(doc)
                    && self.diff_viewer(id).is_none_or(|viewer| viewer.editable)
            })
    }

    pub(super) fn remember_quickfix_editor(&mut self) {
        let active = self.active_pane();
        if self.is_quickfix_editor(active) {
            self.panes.quickfix_view.last_editor = Some(active);
        }
    }

    pub(in crate::workspace) fn reset_quickfix_selection(&mut self) {
        self.rebuild_quickfix_buffer(self.panes.quickfix.selection(), false);
    }

    fn rebuild_quickfix_buffer(&mut self, row: usize, keep_search: bool) {
        if self.panes.quickfix_view.window.is_none() {
            return;
        }
        let mut text = String::new();
        let view = &mut self.panes.quickfix_view;
        view.highlights.clear();
        for (index, (path, (line, column), source)) in self.panes.quickfix.rows().enumerate() {
            if index != 0 {
                text.push('\n');
            }
            let start = text.len();
            text.extend(path.chars().map(safe_character));
            view.highlights.push(Span {
                start,
                end: text.len(),
                role: Role::QuickfixPath,
            });
            text.push('|');
            let start = text.len();
            let _ = write!(text, "{} col {}", line + 1, column + 1);
            view.highlights.push(Span {
                start,
                end: text.len(),
                role: Role::QuickfixLocation,
            });
            text.push('|');
            let trimmed = source.trim_start();
            if !trimmed.is_empty() {
                text.push(' ');
                let mut start = column
                    .saturating_sub(source.len() - trimmed.len() + 80)
                    .min(trimmed.len());
                while !trimmed.is_char_boundary(start) {
                    start -= 1;
                }
                if start > 0 {
                    text.push('…');
                }
                text.extend(trimmed[start..].chars().take(512).map(safe_character));
            }
        }
        let slot = &mut view.buffer;
        let buffer = slot.get_or_insert_with(|| Box::new(Workspace::new(Document::from_text(""))));
        buffer.cancel_search();
        buffer.document = Document::from_text(&text);
        let mut old_view = mem::take(&mut buffer.view);
        if keep_search {
            buffer.view.keep_search_query_from(&mut old_view);
        } else {
            buffer.accepted_search = Default::default();
        }
        buffer.view.cursor = buffer
            .document
            .line_start(row.min(buffer.document.line_count() - 1));
        buffer.modal = Default::default();
        buffer.prompt = None;
        buffer.search_drafts = None;
    }

    pub(in crate::workspace) fn quickfix_entry_removed(&mut self, index: usize) {
        if self.panes.quickfix.len() == 0 {
            self.close_quickfix_window();
            return;
        }
        if let Some(buffer) = self.panes.quickfix_view.buffer.as_ref() {
            let row = buffer.cursor_line();
            self.rebuild_quickfix_buffer(row - usize::from(row > index), true);
        }
    }

    pub(in crate::workspace) fn reveal_quickfix_entry(&mut self, row: usize) {
        if let Some(buffer) = self.quickfix_buffer_mut()
            && buffer.cursor_line() != row
        {
            buffer.view.cursor = buffer.document.line_start(row);
        }
    }

    pub(in crate::workspace) fn quickfix_window_input(&mut self, input: Input) -> Option<Effect> {
        self.record_usage_key("Quickfix", &input);
        if input != Input::Enter {
            self.cancel_open();
        }
        let buffer = self.quickfix_buffer()?;
        let idle = buffer.modal.is_idle_normal();
        let rejecting_insert = buffer.modal.rejecting_insert();
        let pending_search =
            buffer.direct_search_feedback().is_some() || buffer.search_submission_pending();
        if !pending_search
            && !rejecting_insert
            && buffer.prompt.is_none()
            && (input == Input::Control('q') || idle && input == Input::Char('q'))
        {
            self.close_quickfix_window();
            return None;
        }
        if !pending_search && idle && input == Input::Enter {
            return self.visit_quickfix_buffer_row();
        }
        if !pending_search
            && buffer.prompt.is_none()
            && idle
            && matches!(input, Input::Control('k' | 'c') | Input::Escape)
        {
            self.return_from_quickfix_window();
            return None;
        }
        if self.quickfix_buffer_mut().is_some_and(|buffer| {
            !pending_search
                && buffer.prompt.as_mut().is_some_and(|prompt| {
                    prompt.editor.prompt.is_none()
                        && prompt.editor.modal.take_keymap_request(&input)
                })
        }) {
            use crate::workspace::keybindings::{Context, Scope};
            self.start_keymaps(Scope::new(Context::Search));
            return None;
        }
        // Move the registers rather than copying text. Never let arbitrary
        // workspace commands run in the generated buffer's editing context.
        let mut buffer = self.panes.quickfix_view.buffer.take()?;
        mem::swap(&mut buffer.registers, &mut self.registers);
        buffer.message.clear();
        let effect = if buffer.discard_rejected_insert_input(&input) {
            None
        } else if buffer.prompt.is_some() || pending_search {
            buffer.handle(input)
        } else {
            if !matches!(input, Input::Char('n' | 'N' | '0'..='9')) {
                buffer.cancel_search();
            }
            match buffer.editing_command(input) {
                Some(Command::Pane(PaneCommand::SwitchTab { backward, count })) => {
                    mem::swap(&mut buffer.registers, &mut self.registers);
                    self.panes.quickfix_view.buffer = Some(buffer);
                    self.switch_tab(backward, count);
                    return None;
                }
                Some(Command::RepeatEx) => {
                    mem::swap(&mut buffer.registers, &mut self.registers);
                    self.panes.quickfix_view.buffer = Some(buffer);
                    return self.execute(Command::RepeatEx);
                }
                Some(command) => self.quickfix_buffer_command(&mut buffer, command),
                None => None,
            }
        };
        mem::swap(&mut buffer.registers, &mut self.registers);
        if let Some(text) = buffer.oversized_copy.take() {
            self.oversized_copy = Some(text);
        }
        let effect = match effect {
            Some(Effect::Clipboard { copy: Some(text) }) => {
                use crate::workspace::ClipboardRequest;
                let pending = buffer.clipboard_request.take();
                let effect = self.copy_to_clipboard(text);
                if effect.is_some()
                    && let Some(ClipboardRequest::Yank(yank)) = pending
                {
                    self.clipboard_request = Some(ClipboardRequest::QuickfixYank(yank));
                }
                effect
            }
            Some(effect @ Effect::Search(_)) => Some(effect),
            _ => None,
        };
        if let Some(new) = self.panes.quickfix_view.buffer.as_mut() {
            // dd rebuilt the text from the authoritative list while the old
            // editing context was temporarily borrowed out.
            mem::swap(&mut new.prompt_histories, &mut buffer.prompt_histories);
            mem::swap(&mut new.accepted_search, &mut buffer.accepted_search);
            new.view.keep_search_query_from(&mut buffer.view);
        } else if self.panes.quickfix_view.window.is_some() {
            if !self.quickfix_focused() {
                buffer.modal.leave_insert();
                buffer.view.selection = None;
            }
            self.panes.quickfix_view.buffer = Some(buffer);
        }
        if let Some(buffer) = self.quickfix_buffer()
            && !buffer.message.is_empty()
        {
            self.message = buffer.message.clone();
        }
        effect
    }

    fn visit_quickfix_buffer_row(&mut self) -> Option<Effect> {
        let view = &self.panes.quickfix_view;
        let buffer = view.buffer.as_ref()?;
        if !self.quickfix_rows_visible(buffer) {
            self.message = "Resize to see Quickfix rows".into();
            return None;
        }
        let row = buffer.cursor_line();
        let destination = view
            .last_editor
            .filter(|&id| self.is_quickfix_editor(id))
            .or_else(|| {
                self.panes
                    .ids()
                    .into_iter()
                    .find(|&id| self.is_quickfix_editor(id))
            });
        if let Some(pane) = destination {
            return self.request_quickfix_open(row, None, Some(pane));
        }
        self.message = "No editor window for quickfix".into();
        None
    }

    fn quickfix_rows_visible(&self, buffer: &Workspace) -> bool {
        let Some(window) = self.panes.quickfix_view.window else {
            return false;
        };
        self.panes.areas().into_iter().any(|(id, area)| {
            id == window
                && area.height > 1
                && super::super::viewport::text_width(&buffer.document, area.width) > 0
        })
    }

    fn quickfix_buffer_command(
        &mut self,
        buffer: &mut Workspace,
        command: Command,
    ) -> Option<Effect> {
        use Command::*;
        match command {
            Quit { .. } | Pane(PaneCommand::Close) => self.close_quickfix_window(),
            Pane(
                PaneCommand::Focus(Direction::Up, _)
                | PaneCommand::Previous
                | PaneCommand::Cycle { .. },
            ) => self.return_from_quickfix_window(),
            OpenPrompt { prefix: ':', .. } => self.open_prompt(':', 1),
            PickKeybindings => {
                use crate::workspace::keybindings::{Context, Scope};
                self.start_keymaps(Scope::new(Context::QuickfixWindow));
            }
            Operate {
                operator: Operator::Delete,
                target: Target::Lines,
                count: 1,
                register: None,
            } => {
                if !self.quickfix_rows_visible(buffer) {
                    self.message = "Resize to see Quickfix rows".into();
                    return None;
                }
                let row = buffer.cursor_line();
                self.remove_quickfix_entry(row);
                self.rebuild_quickfix_buffer(row, true);
            }
            Move(_)
            | ScrollPage { .. }
            | ScrollTo { .. }
            | ToggleVisual(_)
            | CancelSelection
            | SwapSelectionEnds
            | Reselect
            | SelectObject { .. }
            | OpenPrompt {
                prefix: '/' | '?', ..
            }
            | Search { .. }
            | SearchWord { .. }
            | SearchSelection
            | RepeatSearch { .. }
            | ClearSearchHighlight
            | Message(_)
            | CopyClipboard
            | Operate {
                operator: Operator::Yank | Operator::ClipboardYank,
                ..
            }
            | ApplySelection {
                operator: Operator::Yank | Operator::ClipboardYank,
                ..
            } => {
                return buffer.execute(command);
            }
            Counted { count, command }
                if matches!(
                    &*command,
                    Move(_)
                        | ScrollPage { .. }
                        | ScrollTo { .. }
                        | ToggleVisual(_)
                        | SelectObject { .. }
                ) =>
            {
                return buffer.execute(Counted { count, command });
            }
            PickQuickfix | QuickfixJump { .. } | QuickfixEdge { .. } => {}
            command if command.enters_insert() => {
                buffer.modal.reject_insert_body();
                self.message = "Quickfix text is read-only (Esc to return)".into();
            }
            _ => self.message = "Quickfix text is read-only".into(),
        }
        None
    }
}

fn safe_character(c: char) -> char {
    if c.is_control() { '�' } else { c }
}
