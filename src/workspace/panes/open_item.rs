//! Derive an open item's document policy without consulting the focused window.
use super::{Document, DocumentId, Workspace};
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
    pub(in crate::workspace) fn open_item(&self, id: DocumentId) -> Option<OpenItem<'_>> {
        let document = self.document_by_id(id)?;
        let kind = if self.diff_placeholder(id) {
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
