//! Quickfix owns a tab-local list; this window exposes its rows as read-only
//! text. Ordinary text commands run on that document, never on the editor
//! window that will receive a visit.
use super::{Document, Effect, MAX_PANES, PaneArea, PaneId, Panes, Tree, Workspace};
use crate::editing::{
    Command, Input, Operator, Target,
    panes::{Direction, PaneCommand},
};
use crate::syntax::{Role, Span};
use crate::workspace::modal_target::{
    ClipboardEdit, EditSession, EditorState, ModalTarget, is_read_only_text_command,
};
use std::{fmt::Write, mem};

const MAX_HEIGHT: u16 = 10;

#[derive(Default)]
pub(super) struct QuickfixView {
    window: Option<PaneId>,
    last_editor: Option<PaneId>,
    focused: bool,
    resume_terminal: bool,
    buffer: Option<Box<ModalTarget>>,
    highlights: Vec<Span>,
}

impl QuickfixView {
    pub(super) fn forget_editor(&mut self, pane: PaneId) {
        if self.last_editor == Some(pane) {
            self.last_editor = None;
        }
    }
}

impl Panes {
    pub(in crate::workspace) fn quickfix_target_mut(&mut self) -> Option<&mut ModalTarget> {
        self.tabs.layout.quickfix_view.buffer.as_deref_mut()
    }

    pub(super) fn focused_quickfix_window(&self) -> Option<PaneId> {
        let view = &self.tabs.layout.quickfix_view;
        view.window.filter(|_| view.focused)
    }

    pub(super) fn quickfix_layout(&self, editors: &Tree) -> Option<Tree> {
        self.quickfix_layout_in(editors, self.bounds)
    }

    pub(super) fn quickfix_layout_in(&self, editors: &Tree, bounds: PaneArea) -> Option<Tree> {
        editors.append_bottom(bounds, self.tabs.layout.quickfix_view.window?, MAX_HEIGHT)
    }
}

impl Workspace {
    pub(crate) fn quickfix_focused(&self) -> bool {
        self.panes.tabs.layout.quickfix_view.focused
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
        self.panes.tabs.layout.quickfix_view.window == Some(id)
    }

    pub(crate) fn quickfix_highlighted_row(&self) -> Option<usize> {
        self.panes.tabs.layout.quickfix.highlighted_row()
    }

    pub(crate) fn quickfix_buffer(&self) -> Option<&ModalTarget> {
        self.quickfix_focused().then_some(())?;
        self.panes.tabs.layout.quickfix_view.buffer.as_deref()
    }

    pub(crate) fn quickfix_buffer_mut(&mut self) -> Option<&mut ModalTarget> {
        self.panes.tabs.layout.quickfix_view.buffer.as_deref_mut()
    }

    pub(crate) fn prepare_quickfix_buffer(
        &mut self,
        width: u16,
        height: u16,
    ) -> Option<(&ModalTarget, &[Span])> {
        let view = &mut self.panes.tabs.layout.quickfix_view;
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
        let area = PaneArea {
            x: 0,
            y: 0,
            width,
            height,
        };
        buffer.resize(area);
        Some((buffer, &view.highlights))
    }

    pub(in crate::workspace) fn toggle_quickfix_window(&mut self) {
        self.modal.cancel_pending();
        if self.panes.tabs.layout.quickfix_view.window.is_some() {
            self.close_quickfix_window();
        } else {
            self.show_quickfix_window();
        }
    }

    pub(in crate::workspace) fn show_quickfix_window(&mut self) {
        if let Some(id) = self.panes.tabs.layout.quickfix_view.window {
            if self
                .panes
                .quickfix_layout(&self.panes.tabs.layout.tree)
                .is_some()
            {
                if !self.quickfix_focused() {
                    self.focus_quickfix_window(id);
                }
            } else {
                self.message = "Not enough room for quickfix".into();
            }
            return;
        }
        if self.panes.tabs.layout.quickfix.len() == 0 {
            self.message = super::super::picker::QUICKFIX_EMPTY.into();
            return;
        }
        let id = self.panes.next_pane;
        if self.pane_count() >= MAX_PANES
            || self
                .panes
                .tabs
                .layout
                .tree
                .append_bottom(self.panes.bounds, id, MAX_HEIGHT)
                .is_none()
        {
            self.message = "Not enough room for quickfix".into();
            return;
        }
        self.panes.next_pane += 1;
        self.panes.tabs.layout.quickfix_view.window = Some(id);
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
        self.panes.tabs.layout.quickfix_view.resume_terminal = self.terminal_input_mode();
        self.leave_terminal_input();
        self.cancel_open();
        self.cancel_search();
        self.cancel_clipboard_paste();
        self.cancel_git_read();
        self.modal.cancel_pending();
        self.preview = None;
        self.panes.tabs.layout.quickfix_view.focused = true;
        true
    }

    pub(super) fn leave_quickfix_window(&mut self) {
        self.panes.tabs.layout.quickfix_view.focused = false;
        self.panes.tabs.layout.quickfix_view.resume_terminal = false;
        if let Some(buffer) = self.quickfix_buffer_mut() {
            buffer.dismiss_local_search();
            buffer.modal.leave_insert();
            buffer.view.selection = None;
        }
    }

    fn return_from_quickfix_window(&mut self) {
        let resume = self.panes.tabs.layout.quickfix_view.resume_terminal;
        self.leave_quickfix_window();
        if resume && self.is_terminal_buffer(self.active_document_id()) {
            self.enter_terminal_input();
        }
    }

    pub(super) fn close_quickfix_window(&mut self) {
        if self.panes.tabs.layout.quickfix_view.window.take().is_some() {
            if self.quickfix_focused() {
                self.cancel_open();
            }
            self.return_from_quickfix_window();
            self.panes.tabs.layout.quickfix_view.buffer = None;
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
            self.panes.tabs.layout.quickfix_view.last_editor = Some(active);
        }
    }

    pub(in crate::workspace) fn reset_quickfix_selection(&mut self) {
        self.rebuild_quickfix_buffer(self.panes.tabs.layout.quickfix.selection(), false);
    }

    fn rebuild_quickfix_buffer(&mut self, row: usize, keep_search: bool) {
        let Some(window) = self.panes.tabs.layout.quickfix_view.window else {
            return;
        };
        let mut text = String::new();
        let view = &mut self.panes.tabs.layout.quickfix_view;
        view.highlights.clear();
        for (index, (path, (line, column), source)) in
            self.panes.tabs.layout.quickfix.rows().enumerate()
        {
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
        let buffer = view
            .buffer
            .get_or_insert_with(|| Box::new(ModalTarget::new("", None)));
        buffer.cancel_search();
        buffer.document = Document::from_text(&text);
        let mut old_view = mem::take(&mut buffer.view);
        if keep_search {
            buffer.view.keep_search_query_from(&mut old_view);
        }
        buffer.view.cursor = buffer
            .document
            .line_start(row.min(buffer.document.line_count() - 1));
        buffer.modal = Default::default();
        buffer.state = EditorState::for_generated_text();
        buffer.prompt = None;
        buffer.window.pane = window;
        buffer.window.document = buffer.window.document.wrapping_add(1);
    }

    pub(in crate::workspace) fn quickfix_entry_removed(&mut self, index: usize) {
        if self.panes.tabs.layout.quickfix.len() == 0 {
            self.close_quickfix_window();
            return;
        }
        if let Some(buffer) = self.panes.tabs.layout.quickfix_view.buffer.as_deref() {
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
                    prompt.input.editor.prompt.is_none()
                        && prompt.input.editor.modal.take_keymap_request(&input)
                })
        }) {
            use crate::workspace::keybindings::{Context, Scope};
            self.start_keymaps(Scope::new(Context::Search));
            return None;
        }
        let buffer = self.panes.quickfix_target_mut()?;
        buffer.message.clear();
        let mut session = EditSession::new(
            &mut self.registers,
            &mut self.macro_slots,
            &mut self.usage.delta,
        );
        if buffer.discard_rejected_insert_input(&input)
            || buffer.handle_pending_search(&input, &mut session)
        {
            return None;
        }
        if buffer.prompt.is_some() {
            let effect = buffer.handle_search_prompt(input, &mut session);
            self.message.clone_from(&buffer.message);
            return effect;
        }
        if !matches!(input, Input::Char('n' | 'N' | '0'..='9')) {
            buffer.cancel_search();
        }
        let command = buffer.editing_command(input, &mut session)?;
        self.quickfix_buffer_command(command)
    }

    fn visit_quickfix_buffer_row(&mut self) -> Option<Effect> {
        let view = &self.panes.tabs.layout.quickfix_view;
        let buffer = view.buffer.as_deref()?;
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

    fn quickfix_rows_visible(&self, buffer: &ModalTarget) -> bool {
        let Some(window) = self.panes.tabs.layout.quickfix_view.window else {
            return false;
        };
        self.panes.areas().into_iter().any(|(id, area)| {
            id == window
                && area.height > 1
                && super::super::viewport::text_width(&buffer.document, area.width) > 0
        })
    }

    fn quickfix_buffer_command(&mut self, command: Command) -> Option<Effect> {
        use Command::*;
        match command {
            Pane(PaneCommand::SwitchTab { backward, count }) => self.switch_tab(backward, count),
            RepeatEx => return self.execute(RepeatEx),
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
                let buffer = self.quickfix_buffer()?;
                if !self.quickfix_rows_visible(buffer) {
                    self.message = "Resize to see Quickfix rows".into();
                    return None;
                }
                let row = buffer.cursor_line();
                self.remove_quickfix_entry(row);
            }
            Counted { command, .. }
                if !matches!(
                    *command,
                    Move(_)
                        | ScrollPage { .. }
                        | ScrollTo { .. }
                        | ToggleVisual(_)
                        | SelectObject { .. }
                ) =>
            {
                self.message = "Quickfix text is read-only".into();
            }
            command if is_read_only_text_command(&command) => {
                return self.execute_quickfix_text(command);
            }
            PickQuickfix | QuickfixJump { .. } | QuickfixEdge { .. } => {}
            command if command.enters_insert() => {
                self.panes.quickfix_target_mut()?.modal.reject_insert_body();
                self.message = "Quickfix text is read-only (Esc to return)".into();
            }
            _ => self.message = "Quickfix text is read-only".into(),
        }
        None
    }
    fn execute_quickfix_text(&mut self, command: Command) -> Option<Effect> {
        let buffer = self.panes.quickfix_target_mut()?;
        let mut session = EditSession {
            registers: &mut self.registers,
            macros: &mut self.macro_slots,
            usage: &mut self.usage.delta,
            clipboard: Some(ClipboardEdit {
                request: &mut self.clipboard_request,
                oversized: &mut self.oversized_copy,
                last_cut: &mut self.last_cut,
            }),
        };
        let effect = buffer.execute(command, &mut session);
        self.message.clone_from(&buffer.message);
        effect
    }
}

fn safe_character(c: char) -> char {
    if c.is_control() { '�' } else { c }
}
