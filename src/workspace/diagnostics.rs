use super::{PreviewContent, Workspace, panes::normal_offset};
use crate::{
    document::{Diagnostic, Document},
    editing::Mode,
    lsp::Diagnostics,
};

impl Workspace {
    pub fn update_diagnostics(&mut self, diagnostics: &Diagnostics) {
        fn update(document: &mut Document, diagnostics: &Diagnostics, defer: bool) {
            let batch = document
                .path()
                .and_then(|path| diagnostics.latest(path))
                .cloned();
            document.publish_lsp_diagnostics(batch, defer);
        }
        update(
            &mut self.document,
            diagnostics,
            self.modal.mode() == Mode::Insert,
        );
        for document in self.parked_documents_mut() {
            update(document, diagnostics, false);
        }
    }

    pub fn resume_diagnostic_display(&mut self) {
        if self.modal.mode() != Mode::Insert {
            self.document.resume_diagnostic_display();
        }
    }

    pub fn diagnostics_on_cursor_line(&self) -> impl Iterator<Item = &Diagnostic> {
        let line = self.cursor_line();
        let start = self.document.line_start(line);
        self.document
            .diagnostics()
            .iter()
            .take_while(move |issue| issue.line <= line)
            .filter(move |issue| issue.line == line || issue.range.end > start)
    }

    pub(super) fn open_diagnostic_details(&mut self) {
        if self.diagnostics_on_cursor_line().next().is_some() {
            self.show_preview(PreviewContent::Diagnostics);
        } else {
            self.message = "No diagnostics on this line".into();
        }
    }

    pub(super) fn jump_to_diagnostic(&mut self, backward: bool, count: usize) {
        let mut positions: Vec<_> = self
            .document
            .diagnostics()
            .iter()
            .map(|issue| normal_offset(&self.document, issue.range.start))
            .collect();
        positions.dedup();
        let len = positions.len();
        if len == 0 {
            self.message = "No diagnostics in this document".into();
            return;
        }
        let origin = self.view.cursor;
        let count = count.max(1);
        let target = if backward {
            let preceding = positions.partition_point(|&position| position < origin);
            (preceding + len - count % len) % len
        } else {
            let following = positions.partition_point(|&position| position <= origin);
            (following + (count - 1) % len) % len
        };
        self.view.cursor = positions[target];
        self.view.desired_column = None;
        self.open_diagnostic_details();
    }
}
