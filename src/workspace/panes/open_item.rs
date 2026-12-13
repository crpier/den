//! Derive an open item's document policy without consulting the focused window.
use super::{Document, DocumentId, OpenResult, PaneId, Workspace, pi::PiWindow, tabs::TabId};
use crate::workspace::terminals::TerminalProgram;
use std::path::Path;

pub(in crate::workspace) struct OpenItem<'a> {
    id: DocumentId,
    pub document: &'a Document,
    kind: Kind<'a>,
}

enum Kind<'a> {
    Document,
    Draft(&'static str),
    PiHistory { page: usize, total: usize },
    Explorer(&'a Path),
    Terminal(&'a TerminalProgram),
    // The viewer, not this placeholder, supplies the comparison text.
    ComparisonPlaceholder,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Placement {
    Reusable,
    ExistingWindowOnly,
    Pi(PiWindow),
}

impl Placement {
    pub(super) fn is_text_landing(self) -> bool {
        !matches!(self, Self::ExistingWindowOnly)
    }

    pub(super) fn missing_window(self) -> &'static str {
        match self {
            Self::Reusable => "Buffer has no window; Enter shows it here",
            Self::ExistingWindowOnly => "Git comparison has no window; reopen with :gitdiff",
            Self::Pi(_) => "Pi buffer has no window; Enter restores it in the Pi tab",
        }
    }

    pub(super) fn require_reusable(self) -> Result<(), &'static str> {
        match self {
            Self::Reusable => Ok(()),
            Self::ExistingWindowOnly => Err("Git comparison can only open in its own window"),
            Self::Pi(_) => Err("Pi transcript and draft each have one window in the Pi tab"),
        }
    }
}

pub(in crate::workspace) enum Editing {
    Ordinary,
    ReadOnly(&'static str),
    Terminal,
    Explorer,
}

pub(in crate::workspace) enum WriteDestination {
    BackingFile,
    Scratch,
}

impl OpenItem<'_> {
    pub(in crate::workspace) fn editing(&self) -> Editing {
        match self.kind {
            Kind::Explorer(_) => Editing::Explorer,
            Kind::Terminal(_) => Editing::Terminal,
            Kind::ComparisonPlaceholder => Editing::ReadOnly("Comparison is read-only"),
            _ => self
                .document
                .read_only_reason()
                .map_or(Editing::Ordinary, Editing::ReadOnly),
        }
    }

    fn is_ordinary_document(&self) -> bool {
        matches!(self.kind, Kind::Document) && matches!(self.editing(), Editing::Ordinary)
    }

    pub(in crate::workspace) fn allows_substitution(&self) -> bool {
        self.is_ordinary_document()
    }

    pub(in crate::workspace) fn write_destination(&self) -> Option<WriteDestination> {
        if !self.is_ordinary_document() {
            return None;
        }
        Some(if self.document.path().is_some() {
            WriteDestination::BackingFile
        } else {
            WriteDestination::Scratch
        })
    }

    pub(super) fn special_label(&self) -> Option<String> {
        match self.kind {
            Kind::Document => self.document.generated_label().map(str::to_owned),
            Kind::Draft(label) => Some(label.into()),
            Kind::PiHistory { page, total } => Some(format!("Pi history · {page}/{total}")),
            Kind::Explorer(root) => Some(format!(
                "Explorer: {}",
                root.file_name()
                    .unwrap_or(root.as_os_str())
                    .to_string_lossy()
            )),
            Kind::Terminal(program) => Some(program.buffer_label(self.id)),
            Kind::ComparisonPlaceholder => Some("Git diff".into()),
        }
    }

    pub(in crate::workspace) fn label(&self) -> String {
        self.special_label()
            .unwrap_or_else(|| self.document_label())
    }

    pub(in crate::workspace) fn document_label(&self) -> String {
        if let Kind::Draft(label) = self.kind {
            return label.into();
        }
        self.document
            .web_label()
            .map(str::to_owned)
            .or_else(|| self.document.rendered_label())
            .unwrap_or_else(|| {
                self.document.path().map_or_else(
                    || format!("[No Name {}]", self.id),
                    |path| path.display().to_string(),
                )
            })
    }
}

impl Workspace {
    // Placement is needed during cycling and open preflight, without resolving
    // labels, editing capabilities, or a destination window.
    fn resident_item_placement(&self, id: DocumentId) -> Placement {
        if self.panes.diffs.placeholders.contains(&id) {
            Placement::ExistingWindowOnly
        } else if let Some(window) = self.pi_window_for(id) {
            Placement::Pi(window)
        } else {
            Placement::Reusable
        }
    }

    pub(super) fn item_placement(&self, id: DocumentId) -> Option<Placement> {
        self.document_by_id(id)?;
        Some(self.resident_item_placement(id))
    }

    pub(super) fn window_shows_item(
        &self,
        tab: TabId,
        pane: PaneId,
        id: DocumentId,
        placement: Placement,
    ) -> bool {
        self.pane_document_id(pane) == Some(id)
            && match placement {
                Placement::Reusable => true,
                Placement::ExistingWindowOnly => self.diff_viewer(pane).is_some(),
                Placement::Pi(_) => self.owns_pi_tab(tab),
            }
    }

    pub(in crate::workspace) fn open_item_preview(
        &self,
        id: DocumentId,
    ) -> Result<(&Document, Option<usize>), &'static str> {
        let document = self
            .document_by_id(id)
            .ok_or("Buffer preview unavailable")?;
        let placement = self.resident_item_placement(id);
        match placement {
            Placement::Reusable | Placement::Pi(_) => Ok((document, self.picker_buffer_line(id))),
            Placement::ExistingWindowOnly => {
                let (_, pane) = self
                    .find_open_item_window(id, placement)
                    .ok_or_else(|| placement.missing_window())?;
                let text = self
                    .diff_viewer(pane)
                    .and_then(|viewer| viewer.text_target())
                    .ok_or("Window text unavailable")?;
                if text.document.is_empty() {
                    return Err("No text to preview");
                }
                Ok((&text.document, Some(text.cursor_line())))
            }
        }
    }

    pub(super) fn reusable_item(&self, id: DocumentId) -> Result<(), &'static str> {
        self.item_placement(id)
            .ok_or("This buffer is no longer open")?
            .require_reusable()
    }

    pub(super) fn check_open_landing(&self, target: &OpenResult) -> Result<(), &'static str> {
        match target {
            OpenResult::Existing(id) => self.reusable_item(*id),
            OpenResult::Loaded(_) => Ok(()),
        }
    }

    pub(super) fn window_alternate(
        &self,
        window: PaneId,
        recent: &[DocumentId],
        replaced: DocumentId,
    ) -> Option<DocumentId> {
        self.panes
            .tabs
            .window(window)?
            .memory
            .alternate
            .map(|alternate| alternate.document)
            .filter(|&id| {
                id != replaced
                    && recent.contains(&id)
                    && self
                        .item_placement(id)
                        .is_some_and(Placement::is_text_landing)
            })
    }

    pub(super) fn window_replacement(
        &self,
        window: PaneId,
        recent: &[DocumentId],
        replaced: DocumentId,
    ) -> Option<DocumentId> {
        self.window_alternate(window, recent, replaced)
            .filter(|&id| self.reusable_item(id).is_ok())
            .or_else(|| {
                recent
                    .iter()
                    .rev()
                    .copied()
                    .find(|&id| id != replaced && self.reusable_item(id).is_ok())
            })
    }

    /// Run after a window stops showing an item. A window-only item cannot
    /// acquire membership in another tab without a window there.
    pub(super) fn retire_unplaced_item(&mut self, id: DocumentId) {
        if self.resident_item_placement(id) == Placement::ExistingWindowOnly
            && id != self.active_document_id()
            && self.panes.tabs.parked_view_for(id).is_none()
        {
            self.panes.tabs.layout.recent.retain(|&other| other != id);
            self.drop_parked_buffer(id);
        }
    }

    pub(in crate::workspace) fn open_item(&self, id: DocumentId) -> Option<OpenItem<'_>> {
        let document = self.document_by_id(id)?;
        let kind = if self.resident_item_placement(id) == Placement::ExistingWindowOnly {
            Kind::ComparisonPlaceholder
        } else if let Some((page, total)) = self.pi_history_page(id) {
            Kind::PiHistory { page, total }
        } else if let Some(terminal) = self.terminals.buffers.get(&id) {
            Kind::Terminal(&terminal.program)
        } else if let Some(explorer) = self.panes.explorers.items.get(&id) {
            Kind::Explorer(&explorer.root)
        } else if document.is_nest_draft() {
            Kind::Draft("Nest prompt")
        } else if document.is_pi_draft() {
            Kind::Draft("Pi prompt")
        } else {
            Kind::Document
        };
        Some(OpenItem { id, document, kind })
    }

    pub(crate) fn item_label(&self, id: DocumentId) -> Option<String> {
        self.open_item(id)?.special_label()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        editing::{Command, Input},
        workspace::{
            jumps::Location,
            panes::{OpenIntent, OpenedDocument, ResolvedOpen},
        },
    };

    #[test]
    fn direct_and_late_opens_cannot_place_window_only_or_retired_items() {
        let mut w = Workspace::new(Document::from_text("source"));
        let source = w.active_document_id();
        let comparison = w.insert_scratch_buffer();
        w.panes.diffs.placeholders.insert(comparison);
        for retired in [false, true] {
            if retired {
                w.retire_unplaced_item(comparison);
            }
            let message = if retired {
                "This buffer is no longer open"
            } else {
                "Git comparison can only open in its own window"
            };
            w.land_document(OpenResult::Existing(comparison), None, OpenIntent::Existing);
            assert_eq!(w.message, message);
            assert_eq!(w.active_document_id(), source);

            w.execute(Command::PickDocuments);
            let id = w.begin_open(None, OpenIntent::Existing).unwrap();
            w.guard_picker_open();
            let resident = w.open_documents().count();
            w.finish_open(OpenedDocument {
                id,
                result: Ok(ResolvedOpen {
                    primary: OpenResult::Loaded(Box::new(Document::from_text("must not open"))),
                    others: vec![OpenResult::Existing(comparison)],
                }),
            });
            assert_eq!(w.message, message);
            assert_eq!(w.active_document_id(), source);
            assert_eq!(w.open_documents().count(), resident);
            assert!(w.picker().is_some());
            w.handle(Input::Control('c'));
        }
    }

    #[test]
    fn jumps_skip_retired_items_and_do_not_create_a_comparison_return_point() {
        let mut w = Workspace::new(Document::from_text("first"));
        let first = w.active_document_id();
        let second = w.insert_scratch_buffer();
        let comparison = w.insert_scratch_buffer();
        let pane = w.active_pane();
        for document in [first, usize::MAX, second] {
            w.panes.jumps.record(
                pane,
                Location::Loaded {
                    document,
                    offset: 0,
                },
            );
        }
        w.panes.diffs.placeholders.insert(comparison);
        w.show_document_for_diff(comparison);
        w.traverse_jumps(true, 1);
        assert_eq!(w.active_document_id(), second);
        assert!(w.open_item(comparison).is_none());
        w.traverse_jumps(true, 1);
        assert_eq!(w.active_document_id(), first);
        w.traverse_jumps(false, 1);
        assert_eq!(w.active_document_id(), second);
        w.traverse_jumps(false, 1);
        assert_eq!(w.message, "No newer jump");
    }

    #[test]
    fn detached_comparison_identity_does_not_inherit_scratch_capabilities() {
        let mut w = Workspace::new(Document::from_text(""));
        let id = w.active_document_id();
        // Model a resident placeholder without its viewer. No user command
        // should be able to land here, but the item must still fail closed.
        w.panes.diffs.placeholders.insert(id);
        let item = w.open_item(id).unwrap();
        assert_eq!(item.label(), "Git diff");
        assert!(matches!(item.editing(), Editing::ReadOnly(_)));
        assert!(!item.allows_substitution());
        assert!(item.write_destination().is_none());

        for key in "iunsafe".chars() {
            assert!(w.handle(Input::Char(key)).is_none());
        }
        w.handle(Input::Escape);
        for command in ["w", "wq"] {
            w.handle(Input::Char(':'));
            w.handle(Input::Paste(command.into()));
            assert!(w.handle(Input::Enter).is_none());
            assert_eq!(w.message, "Comparison is read-only");
            assert!(w.prompt().is_none() && !w.should_quit);
        }
        assert!(w.document.is_empty() && !w.document.is_dirty());
    }
}
