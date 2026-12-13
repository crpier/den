//! The modal text editor borrows a document and its view, and only the
//! session resources needed to edit them. A text field/list owns its local
//! state; it has no layout tree, tools, or workspace commands of its own.
mod commands;
mod operations;

use super::{
    CLIPBOARD_COPY_LIMIT, CLIPBOARD_COPY_TOO_LARGE, ClipboardRequest, Document, DocumentId,
    DocumentView, Effect, PaneArea, PaneId, SurroundPreview, Workspace, YankShape,
    block::BlockInsert,
    call::CallSession,
    git::GitState,
    macros::{MacroSlots, Macros},
    nest,
    panes::{self, Panes},
    pi, viewport,
    yank::{PendingYank, YankPulse},
};
use crate::{
    document::{Edit, PLAIN_DESTINATION, RichSpan, RichText, Transaction},
    editing::{
        CallTemplate, Command, Modal, Mode, Motion, Operator, Placement, Target,
        motions::first_nonblank,
        registers::{RegisterName, RegisterValue, Registers},
        selection::{Selection, SelectionKind},
    },
};
use std::{ops::Range, sync::Arc};

#[derive(Default)]
pub(super) struct EditorState {
    pub(super) surround_preview: Option<SurroundPreview>,
    pub(super) insert_origin: usize,
    pub(super) pending_recipe: Option<(u64, Vec<Command>)>,
    pub(super) last_recipe: Vec<Command>,
    pub(super) repeating: bool,
    pub(super) macros: Macros,
    pub(super) block_insert: Option<BlockInsert>,
    pub(super) visual_change: Option<(SelectionKind, Range<usize>)>,
    pub(super) call: Option<CallSession>,
    pub(super) yank_pulse: Option<YankPulse>,
    // Generated snapshots can share a pane, document ID, and revision.
    pub(super) generated_text: Option<Arc<()>>,
    half_page: Option<(usize, usize)>,
}

impl EditorState {
    pub(super) fn for_generated_text() -> Self {
        Self {
            generated_text: Some(Arc::new(())),
            ..Self::default()
        }
    }
}

/// Geometry for the local window, independent of how it was laid out.
#[derive(Clone, Copy)]
pub(super) struct EditWindow {
    pub(super) pane: PaneId,
    pub(super) document: DocumentId,
    pub(super) area: PaneArea,
    pub(super) edit_area: PaneArea,
    pub(super) prepared: bool,
    wraps: bool,
    terminal: bool,
    explorer: bool,
    pub(super) picture_graphics: bool,
}

impl EditWindow {
    pub(super) fn detached(pane: PaneId, area: PaneArea, prepared: bool) -> Self {
        Self {
            pane,
            document: 0,
            area,
            edit_area: area,
            prepared,
            wraps: false,
            terminal: false,
            explorer: false,
            picture_graphics: false,
        }
    }

    pub(super) fn prepare(
        self,
        document: &Document,
        view: &mut DocumentView,
        keep_top: bool,
    ) -> bool {
        if !self.prepared || self.terminal {
            return false;
        }
        let target = if keep_top {
            viewport::ViewportTarget::VisibleSearchHit
        } else {
            viewport::ViewportTarget::Follow(None)
        };
        let picture_rows = viewport::picture_rows(document, self.edit_area, self.picture_graphics);
        view.prepare_viewport_at(
            document,
            self.document,
            self.edit_area,
            self.wraps,
            target,
            picture_rows,
        )
    }
}

pub(super) struct ClipboardEdit<'a> {
    pub(super) request: &'a mut Option<ClipboardRequest>,
    pub(super) oversized: &'a mut Option<Arc<str>>,
    pub(super) last_cut: &'a mut Option<RegisterValue>,
}

/// The editor has already supplied feedback for the refused operation.
#[derive(Debug)]
pub(super) struct EditRefused;

pub(super) struct Editor<'a> {
    pub(super) document: &'a mut Document,
    pub(super) view: &'a mut DocumentView,
    pub(super) modal: &'a mut Modal,
    pub(super) state: &'a mut EditorState,
    pub(super) message: &'a mut String,
    pub(super) registers: &'a mut Registers,
    pub(super) macro_slots: &'a mut MacroSlots,
    pub(super) window: EditWindow,
    pub(super) clipboard: Option<ClipboardEdit<'a>>,
    // Only the active document has sibling views to translate or an Explorer
    // listing which controls the editable portion of its text.
    pub(super) panes: Option<&'a mut Panes>,
    git: Option<&'a GitState>,
    byte_limit: Option<usize>,
    pub(super) accepted_search: Option<&'a mut super::search::AcceptedSearch>,
    pub(super) search_jump: Option<usize>,
    pub(super) history_open: bool,
}

impl Workspace {
    pub(super) fn finish_agent_draft_edit(&mut self) -> Result<(), EditRefused> {
        if self.modal.mode() == Mode::Normal {
            return self.editor().finish_submission_edit();
        }
        self.prepare_active_viewport();
        self.completion = None;
        self.preview = None;
        self.forget_coaching_motion();
        self.end_nearby_run();
        let result = self.editor().finish_submission_edit();
        self.prepare_active_viewport();
        if result.is_err() {
            self.message.push_str("; draft kept");
        }
        result
    }

    pub(super) fn edit_window(&self) -> EditWindow {
        EditWindow {
            pane: self.active_pane(),
            document: self.active_document_id(),
            area: self.active_pane_area(),
            edit_area: self.active_edit_area(),
            prepared: self.panes.layout_known,
            wraps: self.pane_wraps(self.active_pane()) && self.history_selection.is_none(),
            terminal: self.is_terminal_buffer(self.active_document_id()),
            explorer: self.is_explorer(self.active_document_id()),
            picture_graphics: self.panes.picture_graphics,
        }
    }

    pub(super) fn editor(&mut self) -> Editor<'_> {
        let window = self.edit_window();
        let shares_search = self.shares_document_search();
        Editor {
            document: &mut self.document,
            view: &mut self.view,
            modal: &mut self.modal,
            state: &mut self.edit_state,
            message: &mut self.message,
            registers: &mut self.registers,
            macro_slots: &mut self.macro_slots,
            window,
            clipboard: Some(ClipboardEdit {
                request: &mut self.clipboard_request,
                oversized: &mut self.oversized_copy,
                last_cut: &mut self.last_cut,
            }),
            panes: Some(&mut self.panes),
            git: Some(&self.git),
            byte_limit: None,
            accepted_search: shares_search.then_some(&mut self.accepted_search),
            search_jump: None,
            history_open: self.history_selection.is_some(),
        }
    }
}

pub(super) fn clamped_cursor(
    document: &Document,
    cursor: usize,
    mode: Mode,
    visual_eol: bool,
    minimum: Option<usize>,
) -> usize {
    let line = document.line_of(cursor);
    if let Some(span) = document.annotation_on_line(line) {
        return span.range.start;
    }
    let end = document.line_end(line);
    let mut cursor = cursor.min(end);
    if !matches!(mode, Mode::Insert | Mode::Visual(SelectionKind::Blockwise))
        && !visual_eol
        && cursor == end
        && end > document.line_start(line)
    {
        cursor = document.previous_grapheme(end);
    }
    if !matches!(mode, Mode::Visual(SelectionKind::Blockwise))
        && let Some(start) = minimum
    {
        cursor = cursor.max(start);
    }
    let rope = document.snapshot();
    while !rope.is_grapheme_boundary(cursor) {
        cursor -= 1;
    }
    cursor
}

pub(super) fn take_selection(view: &mut DocumentView, modal: &mut Modal) -> Option<Selection> {
    let selection = view.selection.take()?;
    view.previous_selection = Some((selection, view.cursor, view.desired_column));
    view.desired_column = None;
    modal.leave_insert();
    Some(selection)
}

impl SurroundPreview {
    fn is_current(
        &self,
        document: &Document,
        view: &DocumentView,
        target: (Target, usize),
        pane: PaneId,
        id: DocumentId,
    ) -> bool {
        self.target == target
            && self.pane == pane
            && self.document == id
            && self.revision == document.revision()
            && self.cursor == view.cursor
    }
}

pub(super) fn surround_preview(
    document: &Document,
    view: &DocumentView,
    modal: &Modal,
    state: &EditorState,
    pane: PaneId,
    id: DocumentId,
) -> Option<Range<usize>> {
    let preview = state.surround_preview.as_ref()?;
    if !preview.is_current(document, view, modal.pending_surround()?, pane, id) {
        return None;
    }
    let range = preview.range.as_ref().ok()?.as_ref()?;
    Some(surround_text_range(
        document,
        range.bytes.clone(),
        range.linewise,
    ))
}

fn surround_text_range(document: &Document, range: Range<usize>, linewise: bool) -> Range<usize> {
    if !linewise {
        return range;
    }
    let lines = document.lines_touched(range);
    first_nonblank(document, *lines.start())..document.line_end(*lines.end())
}

impl Editor<'_> {
    pub(super) fn cursor_line(&self) -> usize {
        self.document.line_of(self.view.cursor)
    }

    fn cursor_column(&self) -> usize {
        self.view.cursor_column(self.document)
    }

    pub(super) fn active_document_id(&self) -> DocumentId {
        self.window.document
    }

    pub(super) fn active_pane(&self) -> PaneId {
        self.window.pane
    }

    fn active_pane_area(&self) -> PaneArea {
        self.window.area
    }

    pub(super) fn active_edit_area(&self) -> PaneArea {
        self.window.edit_area
    }

    pub(super) fn active_wrap_width(&self, area: PaneArea) -> Option<usize> {
        let width = viewport::text_width(self.document, area.width);
        (self.window.wraps && width > 0 && area.height > 0).then_some(width)
    }

    pub(super) fn prepare_active_viewport(&mut self) {
        self.window.prepare(self.document, self.view, false);
    }

    pub(super) fn half_page_distance(&mut self, height: usize, count: Option<usize>) -> usize {
        if let Some(panes) = self.panes.as_deref_mut() {
            return panes.half_page_distance(height, count);
        }
        if let Some(count) = count {
            self.state.half_page = Some((height, count.clamp(1, height)));
        }
        self.state
            .half_page
            .filter(|(old_height, _)| *old_height == height)
            .map_or((height / 2).max(1), |(_, distance)| distance)
    }

    fn explorer_name_start(&self, line: usize) -> Option<usize> {
        self.panes
            .as_deref()?
            .explorer_name_start(self.document, line)
    }

    fn pending_yank(&self, shape: YankShape) -> PendingYank {
        PendingYank::new(
            self.window.pane,
            self.window.document,
            self.document.revision(),
            shape,
        )
    }

    fn mark_yank(&mut self, shape: YankShape) {
        if self.clipboard.is_some() && !self.replaying_macro() && !self.state.repeating {
            self.state.yank_pulse = Some(YankPulse::new(self.pending_yank(shape)));
        }
    }

    pub(super) fn clamp_cursor(&mut self) {
        let visual_eol = self
            .view
            .selection
            .is_some_and(|selection| selection.to_eol);
        self.view.cursor = self.clamped_cursor(self.view.cursor, self.modal.mode(), visual_eol);
    }

    fn clamped_cursor(&self, cursor: usize, mode: Mode, visual_eol: bool) -> usize {
        clamped_cursor(
            self.document,
            cursor,
            mode,
            visual_eol,
            self.explorer_name_start(self.document.line_of(cursor)),
        )
    }
    pub(super) fn edit(&mut self, range: Range<usize>, text: String, after: usize) {
        let _ = self.try_edit(range, text, after);
    }

    fn try_edit(
        &mut self,
        range: Range<usize>,
        text: String,
        after: usize,
    ) -> Result<(), EditRefused> {
        self.try_apply_edits(Transaction::replace(range, text), after)
            .map(|_| ())
    }

    pub(super) fn apply_edits(&mut self, transaction: Transaction, after: usize) -> bool {
        self.try_apply_edits(transaction, after).unwrap_or(false)
    }

    pub(super) fn try_apply_edits(
        &mut self,
        transaction: Transaction,
        after: usize,
    ) -> Result<bool, EditRefused> {
        self.apply_edits_with_spans(transaction, &[], after)
    }

    pub(super) fn apply_rich_edits(
        &mut self,
        edits: Vec<(Range<usize>, RichText)>,
        after: usize,
    ) -> bool {
        let (edits, spans): (Vec<_>, Vec<_>) = edits
            .into_iter()
            .map(|(range, content)| {
                let (text, spans) = content.into_parts();
                (Edit { range, text }, spans)
            })
            .unzip();
        self.apply_edits_with_spans(Transaction { edits }, &spans, after)
            .unwrap_or(false)
    }

    fn apply_edits_with_spans(
        &mut self,
        transaction: Transaction,
        spans: &[Arc<[RichSpan]>],
        after: usize,
    ) -> Result<bool, EditRefused> {
        if self
            .panes
            .as_deref()
            .is_some_and(|panes| !panes.explorer_accepts_edits(self.document, &transaction))
        {
            *self.message = "Edit names only (max 255 bytes); dd queues a file for Trash".into();
            return Err(EditRefused);
        }
        if let Some(limit) = self
            .byte_limit
            .or_else(|| self.document.is_pi_draft().then_some(pi::MAX_DRAFT_BYTES))
            .or_else(|| {
                self.document
                    .is_nest_draft()
                    .then_some(nest::MAX_DRAFT_BYTES)
            })
        {
            let mut bytes = self.document.len() as i128;
            for edit in &transaction.edits {
                if self.byte_limit.is_some() && edit.text.contains(['\r', '\n']) {
                    *self.message = "This prompt accepts a single line".into();
                    return Err(EditRefused);
                }
                bytes += edit.text.len() as i128 - edit.range.len() as i128;
            }
            if bytes > limit as i128 {
                *self.message = format!("Prompt is limited to {limit} bytes");
                return Err(EditRefused);
            }
        }
        if !self.state.macros.charge_edits(&transaction, self.message) {
            return Err(EditRefused);
        }
        let before = if self.modal.mode() == Mode::Insert {
            self.state.insert_origin
        } else {
            self.view.cursor
        };
        let revision = self.document.revision();
        match self.document.apply_with_rich_spans(
            transaction,
            spans,
            before,
            after,
            |start, removed, inserted, following| {
                self.view
                    .map_previous_selection(start, removed, inserted, following);
                if let Some((_, range)) = &mut self.state.visual_change {
                    use panes::translate;
                    // Keep the start anchored before insertion at that boundary.
                    if range.start > start {
                        range.start = translate(range.start, start, removed, inserted);
                    }
                    if range.end >= start {
                        range.end = translate(range.end, start, removed, inserted);
                    }
                }
                if let Some(panes) = self.panes.as_deref_mut() {
                    panes.map_views(start, removed, inserted, following);
                }
            },
        ) {
            Ok(()) => {
                if revision != self.document.revision() {
                    self.view.normalize_previous_selection(self.document);
                    if let Some(panes) = self.panes.as_deref_mut() {
                        panes.normalize_views(self.document, false);
                    }
                }
                self.view.cursor = after;
                if self.modal.mode() == Mode::Insert {
                    // Inserting a joiner can merge clusters across the caret.
                    // Keep subsequent insertions after the newly merged cluster.
                    let rope = self.document.snapshot();
                    while self.view.cursor < self.document.len()
                        && !rope.is_grapheme_boundary(self.view.cursor)
                    {
                        self.view.cursor += 1;
                    }
                }
                self.clamp_cursor();
                if self.modal.mode() == Mode::Insert {
                    // The history node retains its original cursor; subsequent edits
                    // need a cursor valid in the current document.
                    self.state.insert_origin = self.view.cursor;
                }
            }
            Err(error) => {
                *self.message = error.into();
                return Err(EditRefused);
            }
        }
        self.view.desired_column = None;
        let changed = revision != self.document.revision();
        if changed && self.state.call.is_some() {
            self.update_call_after_edit(revision);
        }
        Ok(changed)
    }
    pub(super) fn register_destination_accepts(&mut self, value: &RegisterValue) -> bool {
        if value.content().is_rich() && !self.document.accepts_rich_text() {
            *self.message = PLAIN_DESTINATION.into();
            return false;
        }
        true
    }

    pub(super) fn clipboard_cut_ready(
        &mut self,
        operator: Operator,
        register: Option<RegisterName>,
        value: &RegisterValue,
    ) -> bool {
        let ready = if register != Some(RegisterName::CLIPBOARD) || self.state.repeating {
            true
        } else if value.content().is_rich() {
            *self.message = "Rich selections require a Den register".into();
            false
        } else {
            self.clipboard_copy_ready(value.text())
        };
        if !ready && operator == Operator::Change && !self.replaying_macro() {
            self.modal.reject_insert_body();
        }
        ready
    }

    pub(super) fn send_last_cut(&mut self) -> Option<Effect> {
        let Some(value) = self.clipboard.as_ref()?.last_cut.as_ref() else {
            *self.message = "No clipboard cut to retry".into();
            return None;
        };
        let effect = self.copy_to_clipboard(value.text().to_owned())?;
        *self.clipboard.as_mut()?.request = Some(ClipboardRequest::Cut);
        Some(effect)
    }

    fn clipboard_copy_ready(&mut self, text: &str) -> bool {
        let Some(clipboard) = &mut self.clipboard else {
            return false;
        };
        if clipboard.request.is_some() {
            *self.message = "Clipboard request already in progress".into();
            return false;
        }
        *clipboard.oversized = None;
        if text.len() > CLIPBOARD_COPY_LIMIT {
            *self.message = CLIPBOARD_COPY_TOO_LARGE.into();
            if text.len() <= 16 * 1024 * 1024 {
                *clipboard.oversized = Some(text.into());
                self.message.push_str("; export with :copyfile PATH");
            } else {
                self.message.push_str("; file export limited to 16 MiB");
            }
            return false;
        }
        true
    }

    pub(super) fn copy_to_clipboard(&mut self, text: String) -> Option<Effect> {
        if !self.clipboard_copy_ready(&text) {
            return None;
        }
        *self.clipboard.as_mut()?.request = Some(ClipboardRequest::Copy);
        Some(Effect::Clipboard { copy: Some(text) })
    }

    pub(super) fn accept_completion(
        &mut self,
        prefix: &str,
        replacement: String,
        call: Option<CallTemplate>,
        mut import: Vec<Edit>,
    ) -> Result<(), EditRefused> {
        let cursor = self.view.cursor;
        let rope = self.document.snapshot();
        if self.modal.mode() != Mode::Insert
            || self.state.block_insert.is_some()
            || self.byte_limit.is_some() && !import.is_empty()
        {
            return Ok(());
        }
        let Some(start) = cursor.checked_sub(prefix.len()) else {
            return Ok(());
        };
        if !rope.byte_slice(..).is_grapheme_boundary(start)
            || self.document.slice(start..cursor) != prefix
        {
            return Ok(());
        }
        let revision = self.document.revision();
        let mut relocated = start;
        let inserted = replacement.len();
        if import.is_empty() {
            self.try_edit(start..cursor, replacement, start + inserted)?;
        } else {
            // All ranges refer to the checked snapshot. Apply them back to front
            // in one transaction; only earlier edits shift the final caret.
            for edit in &mut import {
                edit.text = edit
                    .text
                    .replace("\r\n", "\n")
                    .replace('\r', "\n")
                    .replace('\n', self.document.newline());
                if edit.range.end < start {
                    relocated = relocated - edit.range.len() + edit.text.len();
                }
            }
            import.push(Edit {
                range: start..cursor,
                text: replacement,
            });
            import.sort_unstable_by_key(|edit| std::cmp::Reverse(edit.range.start));
            self.try_apply_edits(Transaction { edits: import }, relocated + inserted)?;
        }
        if revision != self.document.revision()
            && let Some(call) = call
        {
            self.accept_call(relocated, call);
        }
        Ok(())
    }
}
/// Borrowed once for an input event; each recursive prompt uses these same
/// registers, completed macro slots and session usage counters.
pub(super) struct EditSession<'a> {
    pub(super) registers: &'a mut Registers,
    pub(super) macros: &'a mut MacroSlots,
    pub(super) usage: &'a mut super::UsageCounts,
    pub(super) clipboard: Option<ClipboardEdit<'a>>,
}

impl<'a> EditSession<'a> {
    pub(super) fn new(
        registers: &'a mut Registers,
        macros: &'a mut MacroSlots,
        usage: &'a mut super::UsageCounts,
    ) -> Self {
        Self {
            registers,
            macros,
            usage,
            clipboard: None,
        }
    }

    pub(super) fn record_key(&mut self, context: &str, input: &crate::editing::Input) {
        if let Some(key) = crate::editing::usage::key_name(input) {
            super::usage::record(self.usage, format!("{context} {key}"));
        }
    }
}

/// Commands that may operate on generated read-only text. Surface-specific
/// actions such as removing a Quickfix entry are handled by the caller.
pub(super) fn is_read_only_text_command(command: &Command) -> bool {
    use Command::*;
    match command {
        Counted { command, .. } => is_read_only_text_command(command),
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
        | CopyClipboard
        | Message(_)
        | Operate {
            operator: Operator::Yank | Operator::ClipboardYank,
            ..
        }
        | ApplySelection {
            operator: Operator::Yank | Operator::ClipboardYank,
            ..
        } => true,
        _ => false,
    }
}

/// Ephemeral text and view. A single-line target owns no clipboard access;
/// generated text may borrow it while the outer dispatcher allows only reads.
pub(crate) struct ModalTarget {
    pub(crate) document: Document,
    pub(crate) view: DocumentView,
    pub(crate) modal: Modal,
    pub(super) state: EditorState,
    pub(super) message: String,
    pub(super) window: EditWindow,
    pub(super) prompt: Option<Box<super::prompt::LocalSearch>>,
    pub(super) prompt_depth: u8,
    byte_limit: Option<usize>,
    pub(super) search_history: Option<Box<super::prompt::LocalSearchHistory>>,
}

impl ModalTarget {
    pub(super) fn new(text: &str, byte_limit: Option<usize>) -> Self {
        Self {
            document: Document::from_text(text),
            view: DocumentView::default(),
            modal: Modal::default(),
            state: if byte_limit.is_none() {
                EditorState::for_generated_text()
            } else {
                EditorState::default()
            },
            message: String::new(),
            window: EditWindow::detached(
                0,
                PaneArea {
                    x: 0,
                    y: 0,
                    width: 80,
                    height: 22,
                },
                false,
            ),
            prompt: None,
            prompt_depth: 0,
            byte_limit,
            search_history: byte_limit.is_none().then(Box::default),
        }
    }

    pub(super) fn editor<'a>(&'a mut self, session: &'a mut EditSession<'_>) -> Editor<'a> {
        Editor {
            document: &mut self.document,
            view: &mut self.view,
            modal: &mut self.modal,
            state: &mut self.state,
            message: &mut self.message,
            registers: session.registers,
            macro_slots: session.macros,
            window: self.window,
            clipboard: session
                .clipboard
                .as_mut()
                .filter(|_| self.byte_limit.is_none())
                .map(|clipboard| ClipboardEdit {
                    request: clipboard.request,
                    oversized: clipboard.oversized,
                    last_cut: clipboard.last_cut,
                }),
            panes: None,
            git: None,
            byte_limit: self.byte_limit,
            accepted_search: None,
            search_jump: None,
            history_open: false,
        }
    }

    pub(super) fn cancel_search(&mut self) {
        self.view.search.cancel();
    }

    pub(super) fn discard_rejected_insert_input(&mut self, input: &crate::editing::Input) -> bool {
        if !self.modal.discard_rejected_insert_input(input) {
            return false;
        }
        if !self.modal.rejecting_insert() {
            self.message.clear();
        }
        true
    }

    pub(super) fn wrap_prose(&mut self) {
        self.window.wraps = true;
    }

    pub(super) fn resize(&mut self, area: PaneArea) {
        if self.window.area.height != area.height {
            self.state.half_page = None;
        }
        self.window.area = area;
        self.window.edit_area = area;
        self.window.prepared = true;
        self.prepare_viewport();
    }

    pub(super) fn prepare_viewport(&mut self) {
        self.window.prepare(&self.document, &mut self.view, false);
    }

    pub(crate) fn cursor_line(&self) -> usize {
        self.document.line_of(self.view.cursor)
    }

    pub(crate) fn cursor_column(&self) -> usize {
        self.view.cursor_column(&self.document)
    }

    pub(super) fn surround_preview(&self) -> Option<Range<usize>> {
        surround_preview(
            &self.document,
            &self.view,
            &self.modal,
            &self.state,
            self.window.pane,
            self.window.document,
        )
    }

    pub(super) fn recording_macro(&self) -> Option<char> {
        self.state.macros.recording_slot()
    }

    pub(super) fn start_insert(&mut self) {
        begin_insert(
            &mut self.document,
            &mut self.modal,
            &mut self.state,
            self.view.cursor,
        );
        self.state.pending_recipe = Some((
            self.document.revision(),
            vec![Command::EnterInsert(Placement::Here)],
        ));
    }

    pub(super) fn recall(&mut self, text: String, session: &mut EditSession<'_>) -> bool {
        let after = text.len();
        self.document.end_group(self.view.cursor);
        self.state.insert_origin = self.view.cursor;
        let edit = Transaction::replace(0..self.document.len(), text);
        let changed = self.editor(session).apply_edits(edit, after);
        self.document.begin_group();
        self.state.insert_origin = self.view.cursor;
        changed
    }

    pub(super) fn editing_command(
        &mut self,
        input: crate::editing::Input,
        session: &mut EditSession<'_>,
    ) -> Option<Command> {
        let (command, binding) = self.modal.handle_audited(input);
        if let Some(id) = binding {
            super::usage::record(session.usage, id);
        }
        self.editor(session).preview_command(command)
    }

    pub(super) fn handle_field(
        &mut self,
        input: crate::editing::Input,
        session: &mut EditSession<'_>,
    ) -> Option<Effect> {
        use crate::editing::Input;
        if self.discard_rejected_insert_input(&input) {
            return None;
        }
        self.message.clear();
        if self.handle_pending_search(&input, session) {
            return None;
        }
        if self.prompt.is_some() {
            return self.handle_search_prompt(input, session);
        }
        if !matches!(input, Input::Char('n' | 'N' | '0'..='9')) {
            self.cancel_search();
        }
        let command = self.editing_command(input, session)?;
        let enters_insert = command.enters_insert();
        let comment = matches!(command, Command::OpenComment { .. });
        let effect = self.execute(command, session);
        if enters_insert && self.modal.mode() != Mode::Insert && !self.message.is_empty() {
            self.modal.reject_insert_body();
            if comment {
                self.modal.insert_rejection = Some(crate::editing::InsertRejection::Comment);
            }
            if !self.message.ends_with("; Esc") {
                self.message.insert_str(0, "Esc: ");
            }
        }
        effect
    }

    pub(super) fn execute(
        &mut self,
        command: Command,
        session: &mut EditSession<'_>,
    ) -> Option<Effect> {
        let cursor = self.view.cursor;
        let prepare = !self.state.macros.is_playing() && !self.state.repeating;
        if prepare {
            self.prepare_viewport();
        }
        clear_wrap_goal(&mut self.view, &command);
        if !self.state.macros.route(&command, &mut self.message) {
            return None;
        }
        if is_search_command(&command) {
            self.editor(session).invalidate_macro_recording();
            return self.editor(session).execute_search(command);
        }
        self.cancel_search();
        let recording = self.recording_macro().is_some();
        self.editor(session).capture_macro_command(&command);
        let rejection = (recording && self.recording_macro().is_none())
            .then(|| std::mem::take(&mut self.message));
        let effect = match command {
            Command::OpenPrompt {
                prefix: prefix @ ('/' | '?'),
                count,
            } => {
                self.open_search_prompt(prefix, count, session);
                None
            }
            Command::OpenPrompt { .. } => {
                self.message = "Finish editing the prompt before running another command".into();
                None
            }
            Command::RecordMacro(name) => {
                self.editor(session).record_macro(name);
                None
            }
            Command::PlayMacro { name, count } => {
                self.play_macro(session, name, count);
                None
            }
            command => self.editor(session).execute_recorded(command, Vec::new()),
        };
        if cursor != self.view.cursor {
            self.view.forget_search_hit();
        }
        append_feedback(&mut self.message, rejection);
        if prepare {
            self.prepare_viewport();
        }
        effect
    }
}

pub(super) fn begin_insert(
    document: &mut Document,
    modal: &mut Modal,
    state: &mut EditorState,
    cursor: usize,
) {
    modal.enter_insert();
    state.insert_origin = cursor;
    document.begin_group();
}

pub(super) fn clear_wrap_goal(view: &mut DocumentView, command: &Command) {
    // A counted Visual command sets a new endpoint even if its byte offset
    // doesn't move; an ordinary mode toggle need not reset its wrap goal.
    let keep = match command {
        Command::Counted { command, .. } => matches!(
            command.as_ref(),
            Command::Move(Motion::ScreenUp | Motion::ScreenDown)
        ),
        Command::Move(Motion::ScreenUp | Motion::ScreenDown)
        | Command::ToggleVisual(_)
        | Command::CancelSelection => true,
        _ => false,
    };
    if !keep {
        view.wrap_goal = None;
    }
}

pub(super) fn append_feedback(message: &mut String, previous: Option<String>) {
    if let Some(mut notice) = previous {
        if !message.is_empty() {
            notice.push_str("; ");
            notice.push_str(message);
        }
        *message = notice;
    }
}

pub(super) fn is_search_command(command: &Command) -> bool {
    matches!(
        command,
        Command::Search { .. }
            | Command::RepeatSearch { .. }
            | Command::SearchSelection
            | Command::SearchWord { .. }
    )
}
