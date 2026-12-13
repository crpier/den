//! A read-only view over delivery snapshots and retained drafts. The editable
//! draft is never the source or destination of a queue command.
use super::{PiQueueRow, Workspace, delivery::PiQueueKind};
use crate::{
    document::{Document, RichText},
    editing::{
        Command, Input, Operator, Target,
        panes::{Direction, PaneCommand, PiCommand},
        registers::{RegisterKind, RegisterName, RegisterValue},
    },
    workspace::{
        Effect, PaneArea, PaneId,
        keybindings::{Context, Scope},
        modal_target::{
            ClipboardEdit, EditSession, EditorState, ModalTarget, clamped_cursor,
            is_read_only_text_command,
        },
        viewport,
    },
};

#[derive(Default)]
pub(super) struct Queue {
    panel: Option<Box<PiQueuePanel>>,
    pane: Option<PaneId>,
    focused: bool,
}

pub(crate) struct PiQueuePanel {
    pub(crate) buffer: ModalTarget,
    rows: Vec<QueueItem>,
    // If delivery removed the selected ID, show its successor but do not
    // implicitly select it for deletion. A motion explicitly selects it.
    selection_lost: bool,
}

struct QueueItem {
    id: u64,
    kind: PiQueueKind,
    label: &'static str,
    start: usize,
    compact_text: Option<String>,
    origin: Option<String>,
}

pub(crate) struct PiQueueRowLabel {
    pub(crate) text: &'static str,
    pub(crate) compact: &'static str,
    pub(crate) short: &'static str,
    pub(crate) kind: PiQueueKind,
}

impl QueueItem {
    fn matches(&self, row: &PiQueueRow) -> bool {
        self.id == row.id
            && self.kind == row.kind
            && self
                .compact_text
                .as_deref()
                .is_none_or(|text| text == row.value.text())
    }
}

impl PiQueuePanel {
    fn new() -> Self {
        Self {
            buffer: ModalTarget::new("", None),
            rows: Vec::new(),
            selection_lost: false,
        }
    }

    fn item_index_at(&self, line: usize) -> Option<usize> {
        let byte = self.buffer.document.line_start(line);
        self.rows
            .partition_point(|item| item.start <= byte)
            .checked_sub(1)
    }

    fn item_at(&self, line: usize) -> Option<&QueueItem> {
        self.rows.get(self.item_index_at(line)?)
    }

    pub(crate) fn row_label(&self, line: usize) -> Option<PiQueueRowLabel> {
        let item = self.item_at(line)?;
        let first = self.buffer.document.line_of(item.start) == line;
        let (compact, short) = if first {
            match item.kind {
                PiQueueKind::Steer => ("Steer·Pi", "S"),
                PiQueueKind::RemoteFollowUp => ("Follow·Pi", "P"),
                PiQueueKind::FollowUp => ("Follow up", "F"),
                PiQueueKind::Recovery => ("Recover", "R"),
                PiQueueKind::UnsentDraft => ("Draft", "D"),
                PiQueueKind::Compact => ("Compact", "C"),
            }
        } else {
            ("│", "│")
        };
        Some(PiQueueRowLabel {
            text: if first { item.label } else { "│" },
            compact,
            short,
            kind: item.kind,
        })
    }

    pub(crate) fn selected_row(&self) -> Option<usize> {
        (!self.selection_lost && !self.rows.is_empty()).then(|| self.buffer.cursor_line())
    }

    pub(crate) fn action_hint(&self) -> &'static str {
        if self.selection_lost && !self.rows.is_empty() {
            return "Move to select";
        }
        match self
            .item_at(self.buffer.cursor_line())
            .map(|item| item.kind)
        {
            Some(PiQueueKind::Steer | PiQueueKind::RemoteFollowUp) => "Pi-owned",
            Some(PiQueueKind::FollowUp) => "dd retract",
            Some(PiQueueKind::Recovery | PiQueueKind::UnsentDraft) => "dd recover",
            Some(PiQueueKind::Compact) => "dd cancel",
            None => "No pending work",
        }
    }

    pub(crate) fn selected_origin(&self) -> Option<&str> {
        self.item_at(self.selected_row()?)?.origin.as_deref()
    }

    fn sync<'a, I: Iterator<Item = &'a PiQueueRow>>(
        &mut self,
        live: impl Fn() -> I,
        asynchronous: bool,
    ) {
        let mut current = live();
        if self
            .rows
            .iter()
            .all(|item| current.next().is_some_and(|row| item.matches(row)))
            && current.next().is_none()
        {
            return;
        }
        // Refresh from a single snapshot, never by applying live row indices to
        // an old document. Preserve a surviving item and its relative caret.
        self.rebuild(live(), asynchronous);
    }

    fn rebuild<'a>(&mut self, live: impl Iterator<Item = &'a PiQueueRow>, asynchronous: bool) {
        let line = self.buffer.cursor_line();
        let (old_id, old_index, within, byte_column) =
            self.item_index_at(line).map_or((None, 0, 0, 0), |index| {
                let item = &self.rows[index];
                let document = &self.buffer.document;
                (
                    Some(item.id),
                    index,
                    line - document.line_of(item.start),
                    self.buffer.view.cursor - document.line_start(line),
                )
            });
        let caret_row = line.saturating_sub(self.buffer.view.top_line);
        let left_column = self.buffer.view.left_column;

        let mut text = String::new();
        let mut spans = Vec::new();
        let old_rows = std::mem::take(&mut self.rows);
        for row in live {
            if !self.rows.is_empty() {
                text.push('\n');
            }
            self.rows.push(QueueItem {
                id: row.id,
                kind: row.kind,
                label: row.label(),
                start: text.len(),
                compact_text: (row.kind == PiQueueKind::Compact)
                    .then(|| row.value.text().to_owned()),
                origin: row.origin.clone(),
            });
            row.value.content().append_to(&mut text, &mut spans);
        }
        self.buffer.cancel_search();
        let content = RichText::new(text, spans).expect("queue projection joins valid snapshots");
        self.buffer.document = Document::from_rich_snapshot(&content);
        let mut old_view = std::mem::take(&mut self.buffer.view);
        self.buffer.view.keep_search_query_from(&mut old_view);
        self.buffer.window.document = self.buffer.window.document.wrapping_add(1);
        self.buffer.state = EditorState::for_generated_text();
        let surviving = old_id.and_then(|id| self.rows.iter().position(|row| row.id == id));
        self.selection_lost |= asynchronous
            && old_id.is_some()
            && !surviving.is_some_and(|index| {
                let old = &old_rows[old_index];
                let current = &self.rows[index];
                old.kind == current.kind && old.compact_text == current.compact_text
            });
        let index = surviving.unwrap_or_else(|| old_index.min(self.rows.len().saturating_sub(1)));
        if let Some(item) = self.rows.get(index) {
            let (within, byte_column, left_column) = if surviving.is_some() {
                (within, byte_column, left_column)
            } else {
                (0, 0, 0)
            };
            let document = &self.buffer.document;
            let start = document.line_of(item.start);
            let end = self
                .rows
                .get(index + 1)
                .map_or(document.line_count(), |next| document.line_of(next.start));
            let line = (start + within).min(end.saturating_sub(1).max(start));
            let at = document.line_start(line)
                + byte_column.min(document.line_end(line) - document.line_start(line));
            self.buffer.view.cursor =
                clamped_cursor(document, at, self.buffer.modal.mode(), false, None);
            self.buffer.view.top_line = line.saturating_sub(caret_row);
            self.buffer.view.left_column = left_column;
        }
    }

    fn can_refresh(&self) -> bool {
        self.buffer.modal.is_idle_normal()
            && self.buffer.prompt.is_none()
            && self.buffer.direct_search_feedback().is_none()
    }

    fn text_visible(&self) -> bool {
        self.buffer.window.area.height > 0
            && viewport::text_width(&self.buffer.document, self.buffer.window.area.width) > 0
    }
}

impl Workspace {
    pub(crate) fn pi_queue_focused(&self) -> bool {
        self.pi.queue.focused
            && self.is_pi_tab()
            && self.pi.draft == Some(self.active_document_id())
    }

    pub(crate) fn pi_queue_buffer(&self) -> Option<&ModalTarget> {
        self.pi_queue_focused().then_some(())?;
        Some(&self.pi.queue.panel.as_deref()?.buffer)
    }

    pub(crate) fn pi_queue_buffer_mut(&mut self) -> Option<&mut ModalTarget> {
        self.pi_queue_focused().then_some(())?;
        Some(&mut self.pi.queue.panel.as_deref_mut()?.buffer)
    }

    pub(crate) fn pi_queue_panel(&self) -> Option<&PiQueuePanel> {
        self.pi.queue.panel.as_deref()
    }

    pub(crate) fn pi_queue_rows(&self) -> impl Iterator<Item = &PiQueueRow> {
        self.pi.delivery.rows().chain(self.pi.drafts.rows())
    }

    pub(crate) fn retract_pi_queue_row(&mut self, id: u64) -> Result<RegisterValue, &'static str> {
        self.pi
            .drafts
            .recover(id)
            .map_or_else(|| self.pi.delivery.retract(id), Ok)
    }

    pub(crate) fn pi_queue_count(&self) -> usize {
        self.pi_queue_rows().count()
    }

    pub(crate) fn pi_queue_in_status(&self) -> bool {
        self.is_pi_tab() && self.pi_queue_count() > 0 && self.pi.queue.pane.is_none()
    }

    pub(crate) fn pi_queue_badge_width(width: u16) -> u16 {
        match width {
            52.. => 22,
            24.. => 10,
            5.. => 2,
            _ => 1,
        }
    }

    pub(crate) fn pi_queue_panel_height(&self, pane: PaneId, height: u16) -> u16 {
        if self.pi.queue.pane != Some(pane) || !self.is_pi_tab() {
            return 0;
        }
        self.pi.queue.panel.as_deref().map_or(0, |panel| {
            let budget = (height / 3).clamp(2, 5).min(height.saturating_sub(1));
            let rows = panel.buffer.document.line_count().min(4) as u16;
            (rows + 1).min(budget)
        })
    }

    pub(in crate::workspace) fn sync_pi_queue_layout(&mut self, areas: &[(PaneId, PaneArea)]) {
        if !self.is_pi_tab() {
            self.pi.queue.pane = None;
            return;
        }
        let focused = self.pi_queue_focused();
        if !focused && self.pi_queue_rows().next().is_none() {
            self.pi.queue.panel = None;
            self.pi.queue.pane = None;
            return;
        }
        let reader = self.pi_reader_pane();
        let host = areas
            .iter()
            .copied()
            .find(|&(id, area)| reader == Some(id) && area.height >= 2 && area.width >= 4);
        self.pi.queue.pane = host.map(|(id, _)| id);
        self.refresh_pi_queue(focused);
        let mut text = PaneArea {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        };
        if let Some((id, area)) = host {
            let height = self.pi_queue_panel_height(id, area.height);
            let badge = Self::pi_queue_badge_width(area.width);
            text = PaneArea {
                x: area.x + badge,
                y: area.y + area.height - height + 1,
                width: area.width - badge,
                height: height.saturating_sub(1),
            };
        }
        if let Some(panel) = self.pi.queue.panel.as_deref_mut() {
            panel.buffer.resize(text);
        }
    }

    fn refresh_pi_queue(&mut self, asynchronous: bool) {
        let panel = self
            .pi
            .queue
            .panel
            .get_or_insert_with(|| Box::new(PiQueuePanel::new()));
        // A pending operator, Visual selection, or search owns the byte
        // offsets it started with. Delivery continues, but the view waits.
        if panel.can_refresh() {
            panel.sync(
                || self.pi.delivery.rows().chain(self.pi.drafts.rows()),
                asynchronous,
            );
        }
    }

    pub(super) fn toggle_pi_queue(&mut self) {
        if self.pi_queue_focused() {
            self.leave_pi_queue();
            return;
        }
        if self.pi_queue_count() == 0 {
            self.message = "No pending Pi work".into();
            return;
        }
        if !self.focus_pi_draft() {
            return;
        }
        self.sync_pi_queue_layout(&self.panes.areas());
        let has_reader = self.pi_reader_pane().is_some();
        let Some(panel) = self
            .pi
            .queue
            .panel
            .as_deref_mut()
            .filter(|panel| panel.text_visible())
        else {
            self.message = if has_reader {
                "Make room above the Pi draft to focus the queue"
            } else {
                "Open a Pi reading pane with :pihistory live to focus the queue"
            }
            .into();
            return;
        };
        panel.selection_lost = false;
        self.invalidate_macro_recording();
        self.cancel_search();
        self.cancel_open();
        self.cancel_clipboard_paste();
        self.modal.cancel_pending();
        self.preview = None;
        self.pi.queue.focused = true;
    }

    fn leave_pi_queue(&mut self) {
        self.pi.queue.focused = false;
        if let Some(panel) = self.pi.queue.panel.as_deref_mut() {
            let buffer = &mut panel.buffer;
            buffer.dismiss_local_search();
            buffer.modal = Default::default();
            buffer.view.selection = None;
            panel.selection_lost = false;
        }
    }

    pub fn pi_queue_cancel_needs_fence(&self) -> bool {
        self.picker.is_none() && self.prompt.is_none() && self.pi_queue_focused()
    }

    pub(in crate::workspace) fn pi_queue_input(&mut self, input: Input) -> Option<Effect> {
        self.record_usage_key("Pi queue", &input);
        let panel = self.pi.queue.panel.as_deref_mut()?;
        let buffer = &mut panel.buffer;
        let pending_search =
            buffer.direct_search_feedback().is_some() || buffer.search_submission_pending();
        if input == Input::Control('c')
            || !pending_search
                && buffer.prompt.is_none()
                && buffer.modal.is_idle_normal()
                && matches!(input, Input::Escape | Input::Char('q'))
        {
            self.leave_pi_queue();
            return None;
        }
        let mut session = EditSession::new(
            &mut self.registers,
            &mut self.macro_slots,
            &mut self.usage.delta,
        );
        buffer.message.clear();
        if buffer.discard_rejected_insert_input(&input)
            || buffer.handle_pending_search(&input, &mut session)
        {
            return None;
        }
        if buffer.prompt.is_some() {
            let submitting = input == Input::Enter;
            let cursor = buffer.view.cursor;
            let effect = buffer.handle_search_prompt(input, &mut session);
            if submitting && buffer.prompt.is_none() && buffer.view.cursor != cursor {
                panel.selection_lost = false;
            }
            self.message.clone_from(&buffer.message);
            return effect;
        }
        if !matches!(input, Input::Char('n' | 'N' | '0'..='9')) {
            buffer.cancel_search();
        }
        let command = buffer.editing_command(input, &mut session)?;
        self.pi_queue_command(command)
    }

    pub(in crate::workspace) fn pi_queue_ex_command(command: &Command) -> bool {
        matches!(
            command,
            Command::Quit { .. }
                | Command::ClearSearchHighlight
                | Command::Pane(PaneCommand::Close | PaneCommand::Pi(PiCommand::Queue))
        )
    }

    pub(in crate::workspace) fn pi_queue_command(&mut self, command: Command) -> Option<Effect> {
        use Command::*;
        match command {
            Quit { .. }
            | Pane(
                PaneCommand::Close
                | PaneCommand::Pi(PiCommand::Queue)
                | PaneCommand::Focus(Direction::Down, _),
            ) => self.leave_pi_queue(),
            Pane(
                pane @ (PaneCommand::Focus(_, _)
                | PaneCommand::Cycle { .. }
                | PaneCommand::Previous
                | PaneCommand::Edge { .. }
                | PaneCommand::SwitchTab { .. }),
            ) => {
                self.leave_pi_queue();
                return self.pane_command(pane);
            }
            OpenPrompt { prefix: ':', .. } => self.open_prompt(':', 1),
            RepeatEx => return self.execute(RepeatEx),
            PickKeybindings => self.start_keymaps(Scope::new(Context::PiQueue)),
            Operate {
                operator: Operator::Delete,
                target: Target::Lines,
                count: 1,
                register,
            } => {
                self.retract_selected_pi_queue_row(register);
            }
            command if is_read_only_text_command(&command) => {
                return self.execute_pi_queue_text(command);
            }
            command if command.enters_insert() => {
                self.pi_queue_buffer_mut()?.modal.reject_insert_body();
                self.message = "Pi queue is read-only (Esc to return)".into();
            }
            Undo | Redo => {
                self.message =
                    "Retraction cannot be undone. Put from a register and submit explicitly".into()
            }
            _ => self.message = "Pi queue is read-only".into(),
        }
        None
    }

    fn execute_pi_queue_text(&mut self, command: Command) -> Option<Effect> {
        let panel = self.pi.queue.panel.as_deref_mut()?;
        let buffer = &mut panel.buffer;
        let cursor = buffer.view.cursor;
        let reselect = movement(&command);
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
        if reselect || buffer.view.cursor != cursor {
            panel.selection_lost = false;
        }
        self.message.clone_from(&buffer.message);
        effect
    }

    pub(in crate::workspace) fn finish_pi_queue_search(
        &mut self,
        response: crate::workspace::SearchResponse,
    ) -> bool {
        let Some(panel) = self.pi.queue.panel.as_deref_mut() else {
            return false;
        };
        let buffer = &mut panel.buffer;
        let cursor = buffer.view.cursor;
        let mut session = EditSession::new(
            &mut self.registers,
            &mut self.macro_slots,
            &mut self.usage.delta,
        );
        let matched = buffer.finish_local_search(response, &mut session);
        if matched {
            if buffer.prompt.is_none() && buffer.view.cursor != cursor {
                panel.selection_lost = false;
            }
            self.message.clone_from(&buffer.message);
        }
        matched
    }

    fn retract_selected_pi_queue_row(&mut self, register: Option<RegisterName>) {
        let Some(panel) = self.pi.queue.panel.as_deref() else {
            return;
        };
        if !panel.text_visible() {
            self.message = "Resize to see Pi queue rows".into();
            return;
        }
        let Some(item) = panel.item_at(panel.buffer.cursor_line()) else {
            self.message = "No pending Pi work".into();
            return;
        };
        if panel.selection_lost {
            self.message = "The selected Pi item changed; move to select again".into();
            return;
        }
        let Some(row) = self.pi_queue_rows().find(|row| item.matches(row)) else {
            self.message = "The selected Pi item is no longer pending or has changed".into();
            return;
        };
        if !row.retractable() {
            self.message = "Pi owns this pending message; Den cannot retract it".into();
            return;
        }
        if register == Some(RegisterName::CLIPBOARD) {
            self.message = "Retract into an editor register (or yank to copy)".into();
            return;
        }
        let (id, kind) = (row.id, row.kind);
        match self.retract_pi_queue_row(id) {
            Ok(value) => {
                if kind != PiQueueKind::Compact || !value.text().is_empty() {
                    let value = RegisterValue::from_content(
                        value.content().clone(),
                        RegisterKind::Linewise,
                    );
                    self.registers.write(register, value, false);
                }
                self.refresh_pi_queue(false);
                self.message = if kind == PiQueueKind::Compact {
                    "Pending Pi compaction canceled"
                } else if kind == PiQueueKind::Recovery {
                    "Pi message recovered into delete register"
                } else if kind == PiQueueKind::UnsentDraft {
                    "Unsent Pi draft recovered into delete register"
                } else {
                    "Pi follow-up retracted into delete register"
                }
                .into();
            }
            Err(error) => self.message = error.into(),
        }
    }
}

fn movement(command: &Command) -> bool {
    match command {
        Command::Counted { command, .. } => movement(command),
        Command::Move(_) | Command::ScrollPage { .. } | Command::ScrollTo { .. } => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests;
