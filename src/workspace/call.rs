//! Insert-mode navigation for an accepted callable completion.
use super::{DocumentId, PaneId, Workspace, modal_target::Editor};
use crate::editing::{CallTemplate, Mode};
use std::ops::Range;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum CallTab {
    Next,
    Exit,
}

impl CallTab {
    pub(crate) fn hint(self) -> &'static str {
        match self {
            Self::Next => "Tab: next arg",
            Self::Exit => "Tab: exit call",
        }
    }
}

pub(super) struct CallSession {
    pane: PaneId,
    document: DocumentId,
    revision: u64,
    arguments: Vec<Range<usize>>,
    active: usize,
    pub(super) selected: bool,
    exit: usize,
    signature: Option<String>,
}

impl Workspace {
    fn current_call(&self) -> Option<&CallSession> {
        self.edit_state.call.as_ref().filter(|call| {
            self.modal.mode() == Mode::Insert
                && call.pane == self.active_pane()
                && call.document == self.active_document_id()
                && call.revision == self.document.revision()
        })
    }

    pub(crate) fn call_signature(&self) -> Option<&str> {
        self.current_call()?.signature.as_deref()
    }

    pub(crate) fn selected_argument(&self) -> Option<Range<usize>> {
        let call = self.current_call()?;
        call.selected.then(|| call.arguments[call.active].clone())
    }

    pub(crate) fn call_tab_action(&self) -> Option<CallTab> {
        let call = self.current_call()?;
        Some(if call.active + 1 < call.arguments.len() {
            CallTab::Next
        } else {
            CallTab::Exit
        })
    }
}

impl Editor<'_> {
    fn current_call(&self) -> Option<&CallSession> {
        self.state.call.as_ref().filter(|call| {
            self.modal.mode() == Mode::Insert
                && call.pane == self.active_pane()
                && call.document == self.active_document_id()
                && call.revision == self.document.revision()
        })
    }
    pub(super) fn selected_argument(&self) -> Option<Range<usize>> {
        let call = self.current_call()?;
        call.selected.then(|| call.arguments[call.active].clone())
    }
    pub(super) fn accept_call(&mut self, start: usize, call: CallTemplate) {
        let arguments: Vec<_> = call
            .arguments
            .into_iter()
            .map(|range| start + range.start..start + range.end)
            .collect();
        let exit = start + call.exit;
        let text = self.document.snapshot();
        if !(text.byte_slice(..).is_grapheme_boundary(exit)
            && arguments.iter().all(|range| {
                text.byte_slice(..).is_grapheme_boundary(range.start)
                    && text.byte_slice(..).is_grapheme_boundary(range.end)
            }))
        {
            return;
        }
        self.view.cursor = arguments.first().map_or(exit, |range| range.end);
        if !arguments.is_empty() {
            self.state.call = Some(CallSession {
                pane: self.active_pane(),
                document: self.active_document_id(),
                revision: self.document.revision(),
                arguments,
                active: 0,
                selected: true,
                exit,
                signature: call.signature,
            });
        }
    }
    pub(super) fn step_call(&mut self) {
        if self.modal.mode() != Mode::Insert || self.state.block_insert.is_some() {
            return;
        }
        if self.current_call().is_some() {
            let mut call = self.state.call.take().unwrap();
            call.active += 1;
            self.view.cursor = if let Some(argument) = call.arguments.get(call.active) {
                let cursor = argument.end;
                call.selected = true;
                self.state.call = Some(call);
                cursor
            } else {
                call.exit
            };
        }
        self.view.desired_column = None;
    }
    pub(super) fn remove_selected_argument(&mut self) -> bool {
        if let Some(range) = self.selected_argument() {
            let start = range.start;
            self.state.call.as_mut().unwrap().selected = false;
            self.edit(range, String::new(), start);
            true
        } else {
            false
        }
    }
    pub(super) fn update_call_after_edit(&mut self, revision: u64) {
        let Some(mut call) = self
            .state
            .call
            .take()
            .filter(|call| call.revision == revision)
        else {
            return;
        };
        let Some(edits) = self.document.edits_since(revision) else {
            return;
        };
        for edit in edits {
            let active = &mut call.arguments[call.active];
            if edit.start < active.start || edit.start + edit.removed > active.end {
                return;
            }
            let shift = |offset: usize| offset - edit.removed + edit.inserted;
            active.end = shift(active.end);
            for argument in &mut call.arguments[call.active + 1..] {
                argument.start = shift(argument.start);
                argument.end = shift(argument.end);
            }
            call.exit = shift(call.exit);
            call.selected = false;
        }
        let active = &call.arguments[call.active];
        if self.document.line_of(active.start) != self.document.line_of(active.end) {
            return;
        }
        let text = self.document.snapshot();
        if !text.byte_slice(..).is_grapheme_boundary(active.start)
            || !text.byte_slice(..).is_grapheme_boundary(active.end)
        {
            return;
        }
        call.revision = self.document.revision();
        self.state.call = Some(call);
    }
}
