//! Access open document buffers without depending on which window has focus.
use super::{Document, DocumentId, ParkedDocument, Saved, Workspace};
use crate::document::SaveRequest;
use std::{io, path::PathBuf};

pub(in crate::workspace) struct Buffer<'a> {
    pub document: &'a Document,
    pub saving: bool,
    pub reloading: bool,
    cursor: usize,
}

impl Buffer<'_> {
    pub(in crate::workspace) fn is_busy(&self) -> bool {
        self.saving || self.reloading
    }
}

pub(in crate::workspace) enum SaveTarget {
    BackingFile,
    Create(PathBuf),
}

pub(in crate::workspace) struct PreparedSave {
    pub request: SaveRequest,
    pub revision: u64,
}

pub(in crate::workspace) struct SaveCompletion<'a> {
    pub document: &'a mut Document,
    pub exported_copy: bool,
}

impl<'a> SaveCompletion<'a> {
    fn apply(document: &'a mut Document, saved: Saved) -> Self {
        let exported_copy = document.path().is_some_and(|path| path != saved.path);
        document.finish_save(saved);
        Self {
            document,
            exported_copy,
        }
    }
}

impl Workspace {
    fn is_reloading(&self, id: DocumentId) -> bool {
        self.reloading.is_some_and(|(target, _)| target == id)
    }

    pub(in crate::workspace) fn active_buffer(&self) -> Buffer<'_> {
        Buffer {
            document: &self.document,
            saving: self.saving,
            reloading: self.is_reloading(self.active_document_id()),
            cursor: self.view.cursor,
        }
    }

    fn parked_buffer<'a>(&self, id: DocumentId, slot: &'a ParkedDocument) -> Buffer<'a> {
        Buffer {
            document: &slot.document,
            saving: slot.saving,
            reloading: self.is_reloading(id),
            cursor: slot.position.cursor,
        }
    }

    pub(in crate::workspace) fn buffer_by_id(&self, id: DocumentId) -> Option<Buffer<'_>> {
        if id == self.active_document_id() {
            Some(self.active_buffer())
        } else {
            Some(self.parked_buffer(id, self.panes.documents.get(&id)?))
        }
    }

    pub(crate) fn document_by_id(&self, id: DocumentId) -> Option<&Document> {
        Some(self.buffer_by_id(id)?.document)
    }

    pub(in crate::workspace) fn resident_buffers(
        &self,
    ) -> impl Iterator<Item = (DocumentId, Buffer<'_>)> {
        let active = self.active_document_id();
        let parked = &self.panes.documents;
        let entry = |(&id, slot)| (id, self.parked_buffer(id, slot));
        parked
            .range(..active)
            .map(entry)
            .chain(std::iter::once((active, self.active_buffer())))
            .chain(parked.range(active..).map(entry))
    }

    pub(in crate::workspace) fn open_documents(
        &self,
    ) -> impl Iterator<Item = (DocumentId, &Document)> {
        self.resident_buffers()
            .map(|(id, buffer)| (id, buffer.document))
    }

    fn save_parts_mut(&mut self, id: DocumentId) -> Option<(&mut Document, &mut bool)> {
        if id == self.active_document_id() {
            Some((&mut self.document, &mut self.saving))
        } else {
            let slot = self.panes.documents.get_mut(&id)?;
            Some((&mut slot.document, &mut slot.saving))
        }
    }

    pub(super) fn document_by_id_mut(&mut self, id: DocumentId) -> Option<&mut Document> {
        Some(self.save_parts_mut(id)?.0)
    }

    /// Capture the active window's caret or the last parked caret of this buffer.
    /// A group can prepare every request before reserving any of its buffers.
    pub(in crate::workspace) fn prepare_buffer_save(
        &mut self,
        id: DocumentId,
        target: SaveTarget,
    ) -> io::Result<PreparedSave> {
        let buffer = self
            .buffer_by_id(id)
            .ok_or_else(|| io::Error::other("Buffer no longer open"))?;
        if buffer.is_busy() {
            return Err(io::Error::other("A save or reload is already in progress"));
        }
        let cursor = buffer.cursor;
        let history = match &target {
            SaveTarget::BackingFile => None,
            SaveTarget::Create(_) => self.panes.writes.history_dir(),
        };
        let document = self.document_by_id_mut(id).expect("buffer was just found");
        let request = match target {
            SaveTarget::BackingFile => document.prepare_save(cursor)?,
            SaveTarget::Create(path) => document.prepare_create(cursor, path, history),
        };
        Ok(PreparedSave {
            request,
            revision: document.revision(),
        })
    }

    pub(in crate::workspace) fn start_buffer_save(
        &mut self,
        id: DocumentId,
        target: SaveTarget,
    ) -> io::Result<PreparedSave> {
        let prepared = self.prepare_buffer_save(id, target)?;
        self.reserve_buffer_save(id);
        Ok(prepared)
    }

    /// Reserve a successfully prepared buffer before yielding to the frontend.
    pub(in crate::workspace) fn reserve_buffer_save(&mut self, id: DocumentId) {
        debug_assert!(
            self.buffer_by_id(id)
                .is_some_and(|buffer| !buffer.is_busy())
        );
        *self
            .save_parts_mut(id)
            .expect("prepared buffer stays loaded")
            .1 = true;
    }

    pub(in crate::workspace) fn release_buffer_save(&mut self, id: DocumentId) {
        if let Some((_, saving)) = self.save_parts_mut(id) {
            *saving = false;
        }
    }

    pub(in crate::workspace) fn apply_buffer_save(
        &mut self,
        id: DocumentId,
        saved: Saved,
    ) -> Option<SaveCompletion<'_>> {
        Some(SaveCompletion::apply(self.document_by_id_mut(id)?, saved))
    }

    pub(in crate::workspace) fn complete_buffer_save(
        &mut self,
        id: DocumentId,
        result: io::Result<Saved>,
    ) -> Option<io::Result<SaveCompletion<'_>>> {
        let (document, saving) = self.save_parts_mut(id)?;
        *saving = false;
        Some(result.map(|saved| SaveCompletion::apply(document, saved)))
    }
}
