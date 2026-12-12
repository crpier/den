//! Coalesce source edits and project a cheap snapshot off the input thread.
use std::{
    io,
    path::PathBuf,
    time::{Duration, Instant},
};

use crate::document::rendered_markdown::{Source, render_local};

use super::{Document, DocumentId, MarkdownPosition, Position, Workspace, position_after_render};

const SETTLE: Duration = Duration::from_millis(120);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Version {
    reader: DocumentId,
    reader_revision: u64,
    source: DocumentId,
    source_revision: u64,
}

pub(super) struct UpdateState {
    version: Version,
    due: Option<Instant>,
    stale: bool,
}

pub struct MarkdownUpdate {
    version: Version,
    path: PathBuf,
    text: crop::Rope,
}

pub struct MarkdownUpdateResult(Version, io::Result<Document>);

impl MarkdownUpdate {
    pub fn run(self) -> MarkdownUpdateResult {
        MarkdownUpdateResult(self.version, render_local(self.text, self.path))
    }
}

impl Workspace {
    fn reader_version(&self, reader: DocumentId) -> Option<Version> {
        let document = self.document_by_id(reader)?;
        let rendered = document.rendered_markdown()?;
        let Source::Local(_) = &rendered.source else {
            return None;
        };
        let (source, original) = self
            .open_documents()
            .find(|(_, doc)| rendered.source.matches(doc))?;
        Some(Version {
            reader,
            reader_revision: document.revision(),
            source,
            source_revision: original.revision(),
        })
    }

    fn can_refresh_reader(&self, id: DocumentId) -> bool {
        id != self.active_document_id()
            || (self.modal.is_idle_normal() && self.editor_navigation_focused())
    }

    pub fn next_markdown_update(
        &mut self,
        now: Instant,
    ) -> (Option<MarkdownUpdate>, Option<Instant>) {
        let mut deadline = None;
        for pane in self.panes.ids() {
            let Some(id) = self.pane_document_id(pane) else {
                continue;
            };
            let Some(version) = self.reader_version(id) else {
                continue;
            };
            if self
                .panes
                .markdown_updates
                .get(&id)
                .is_none_or(|state| state.version != version)
            {
                // Compare bytes once per revision, not once per frame. A reopened
                // source can have a different identity even at revision zero.
                let source = self.document_by_id(version.source).expect("paired source");
                let stale = self
                    .document_by_id(id)
                    .and_then(Document::rendered_markdown)
                    .and_then(|reader| reader.snapshot.as_ref())
                    .is_some_and(|snapshot| snapshot.text != source.snapshot());
                self.panes.markdown_updates.insert(
                    id,
                    UpdateState {
                        version,
                        due: stale.then_some(now + SETTLE),
                        stale,
                    },
                );
            }
            let Some(due) = self.panes.markdown_updates[&id].due else {
                continue;
            };
            if !self.can_refresh_reader(id) {
                continue;
            }
            if due > now {
                deadline = Some(deadline.map_or(due, |other: Instant| other.min(due)));
                continue;
            }
            let source = self.document_by_id(version.source).expect("paired source");
            let request = MarkdownUpdate {
                version,
                path: source.path().expect("local Markdown source").to_owned(),
                text: source.snapshot(),
            };
            return (Some(request), None);
        }
        (None, deadline)
    }

    pub fn finish_markdown_update(&mut self, result: MarkdownUpdateResult) {
        let MarkdownUpdateResult(version, result) = result;
        let id = version.reader;
        if self.reader_version(id) != Some(version) || !self.can_refresh_reader(id) {
            return;
        }
        match result {
            Ok(document) => {
                self.replace_reader(id, document);
                self.panes.markdown_updates.remove(&id);
            }
            Err(error) => {
                // Keep the last good projection, without retrying every frame.
                if let Some(state) = self.panes.markdown_updates.get_mut(&id) {
                    state.due = None;
                }
                self.message = format!("Markdown preview out of date: {error}");
            }
        }
    }

    pub(crate) fn reader_label(&self) -> &'static str {
        let id = self.active_document_id();
        if let Some(version) = self.reader_version(id) {
            if self
                .panes
                .markdown_updates
                .get(&id)
                .is_some_and(|state| state.version == version && state.stale)
            {
                " [Rendered] [out of date]"
            } else {
                " [Rendered]"
            }
        } else {
            " [Rendered] [snapshot]"
        }
    }

    pub(super) fn replace_reader(&mut self, id: DocumentId, mut document: Document) {
        let (old, position) = if id == self.active_document_id() {
            (&mut self.document, None)
        } else {
            let Some(slot) = self.panes.documents.get_mut(&id) else {
                return;
            };
            (&mut slot.document, Some(&mut slot.position))
        };
        if old.snapshot() != document.snapshot() {
            let map = |position| position_after_render(position, old, &document);
            if let Some(position) = position {
                *position = map(*position);
            } else {
                self.view = map(Position::from(&self.view)).into();
            }
            for (&(_, buffer), position) in &mut self.panes.markdown_positions {
                if buffer == id {
                    *position = MarkdownPosition::remember(map(position.restore(old)), &document);
                }
            }
            for pane in self
                .panes
                .views
                .values_mut()
                .filter(|pane| pane.document == id)
            {
                pane.view = map(Position::from(&pane.view)).into();
            }
        } else if old.rendered_markdown() == document.rendered_markdown()
            && old.web_fetched_at() == document.web_fetched_at()
            && old.same_generated_style(&document)
        {
            return;
        }
        document.resume_after_revision(old.revision());
        *old = document;
    }
}
