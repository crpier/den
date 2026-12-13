//! The two live Pi buffers have one window each, in the Pi tab. Snapshots
//! can use the reading window, but can also be opened as ordinary buffers.
use super::{DocumentId, PaneId, TabId, Workspace};
use crate::{
    editing::panes::Axis,
    workspace::panes::{OpenResult, SplitSide},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::workspace::panes) enum PiWindow {
    Transcript,
    Draft,
}

impl Workspace {
    pub(in crate::workspace::panes) fn pi_window_for(&self, id: DocumentId) -> Option<PiWindow> {
        if self.pi.transcript == Some(id) {
            Some(PiWindow::Transcript)
        } else if self.pi.draft == Some(id) {
            Some(PiWindow::Draft)
        } else {
            None
        }
    }

    pub(crate) fn is_pi_tab(&self) -> bool {
        self.owns_pi_tab(self.active_tab_id())
    }

    pub(in crate::workspace::panes) fn owns_pi_tab(&self, tab: TabId) -> bool {
        self.pi.tab == Some(tab)
    }

    pub(in crate::workspace::panes) fn close_pi_tab_view(&mut self) {
        self.pi.tab = None;
        self.pi.reading_pane = None;
        self.pi.draft_pane = None;
        self.pi.queue = Default::default();
    }

    pub(super) fn focus_pi_window(&mut self, document: DocumentId) -> bool {
        if !self.is_pi_tab() {
            return false;
        }
        let Some(pane) = self.visible_pi_document(document) else {
            return false;
        };
        self.focus_pane(pane);
        true
    }

    fn visible_pi_document(&self, document: DocumentId) -> Option<PaneId> {
        self.panes
            .ids()
            .into_iter()
            .find(|&pane| self.pane_document_id(pane) == Some(document))
    }

    pub(super) fn pi_reader_pane(&self) -> Option<PaneId> {
        if !self.is_pi_tab() {
            return None;
        }
        let pane = self.pi.reading_pane?;
        let document = self.pane_document_id(pane)?;
        (self.pi.transcript == Some(document)
            || self.pi.session_info == Some(document)
            || self.pi.result == Some(document)
            || self.pi_history_page(document).is_some())
        .then_some(pane)
    }

    fn focus_or_open_pi_tab(&mut self) -> bool {
        if self.pi.tab.is_some_and(|tab| self.focus_tab(tab)) {
            self.leave_quickfix_window();
            return true;
        }
        let Some(id) = self.pi.transcript else {
            self.message = "No Pi transcript available; open :pi".into();
            return false;
        };
        // The initial empty workspace can become the Pi tab. Do not take over a
        // user's existing tab, including a scratch tab left after closing Pi.
        if self.panes.startup_scratch == Some(self.active_document_id())
            && self.pane_count() == 1
            && !self.quickfix_focused()
            && self.document.read_only_reason().is_none()
            && self.can_retire_startup_scratch(self.active_document_id())
        {
            self.show_document(id, None);
        } else if self.can_add_tab() {
            self.open_tab_for(id);
        } else {
            return false;
        }
        self.pi.tab = Some(self.active_tab_id());
        self.pi.reading_pane = Some(self.active_pane());
        true
    }

    pub(in crate::workspace::panes) fn open_pi_window(&mut self, window: PiWindow) -> bool {
        if window == PiWindow::Transcript || self.pi.transcript.is_none() {
            self.flush_pi_view();
        }
        if !self.focus_or_open_pi_tab() {
            return false;
        }
        match window {
            PiWindow::Transcript => self.restore_pi_reader(),
            PiWindow::Draft => self.restore_pi_draft(),
        }
    }

    pub(super) fn show_pi_transcript(&mut self) -> bool {
        let origin = self.current_location();
        let pane = self.active_pane();
        if !self.open_pi_window(PiWindow::Transcript) {
            return false;
        }
        if pane == self.active_pane() {
            self.record_jump(origin);
        }
        true
    }

    pub(super) fn focus_pi_draft(&mut self) -> bool {
        self.open_pi_window(PiWindow::Draft)
    }

    fn restore_pi_reader(&mut self) -> bool {
        let Some(id) = self.pi.transcript else {
            self.message = "No Pi transcript available; open :pi".into();
            return false;
        };
        if !self.focus_pi_window(id) {
            let draft = self.pi.draft.and_then(|id| self.visible_pi_document(id));
            if let Some(pane) = self.reading_window() {
                self.focus_pane(pane);
                self.show_document(id, None);
            } else if let Some(pane) = draft
                .or(self.pi.draft_pane)
                .filter(|pane| self.panes.tabs.layout.windows.contains_key(pane))
            {
                // The reader was closed; put it back above the draft without
                // replacing the draft or another window.
                self.focus_pane(pane);
                let Some(tree) = self.split_for_document_ordered(
                    Axis::Rows,
                    SplitSide::Before,
                    &OpenResult::Existing(id),
                ) else {
                    self.message =
                        "Resize the Pi window to show the transcript above the draft".into();
                    return false;
                };
                self.show_document(id, Some(tree));
            } else {
                self.show_document(id, None);
            }
        }
        self.pi.reading_pane = Some(self.active_pane());
        self.prepare_active_viewport();
        true
    }

    fn reading_window(&self) -> Option<PaneId> {
        self.pi.reading_pane.filter(|&pane| {
            self.panes.tabs.layout.windows.contains_key(&pane) && Some(pane) != self.pi.draft_pane
        })
    }

    fn restore_pi_draft(&mut self) -> bool {
        if !self.pi.draft.is_some_and(|id| self.focus_pi_window(id)) {
            let slot = self.pi.draft_pane.filter(|&pane| {
                self.panes.tabs.layout.windows.contains_key(&pane)
                    && Some(pane) != self.pi.reading_pane
            });
            if let Some(pane) = slot {
                self.focus_pane(pane);
                let id = self.pi_draft_buffer();
                self.show_document(id, None);
            } else {
                if let Some(pane) = self.pi_reader_pane() {
                    self.focus_pane(pane);
                }
                let id = self.pi_draft_buffer();
                let Some(tree) = self.split_for_document(Axis::Rows, &OpenResult::Existing(id))
                else {
                    self.message = "Resize the Pi window, then use :piprompt".into();
                    return false;
                };
                self.show_document(id, Some(tree));
                self.resize_pane(Axis::Rows, |height| height.min(6));
            }
        }
        self.pi.draft_pane = Some(self.active_pane());
        self.prepare_active_viewport();
        true
    }
}
