//! A session-local group of exact undo heads. No unrelated buffer participates.
use super::{Change, Choices, Document, DocumentId, Effect, Phase, RefactorRow, Review, Workspace};
use crate::document::{SaveRequest, Saved};
use std::{
    io,
    path::{Path, PathBuf},
};

#[derive(PartialEq, Eq)]
pub(super) enum Action {
    Save,
    Undo,
}

pub(super) struct Member {
    id: DocumentId,
    path: PathBuf,
    review_path: PathBuf,
    revision: u64,
    undo_head: usize,
    prior_dirty: bool,
}

impl Member {
    pub(super) fn new(
        id: DocumentId,
        path: PathBuf,
        root: &Path,
        document: &Document,
        prior_dirty: bool,
    ) -> Self {
        let review_path = path.strip_prefix(root).unwrap_or(&path).to_owned();
        Self {
            id,
            path,
            review_path,
            revision: document.revision(),
            undo_head: document.current_history_id(),
            prior_dirty,
        }
    }

    fn status(&self, workspace: &Workspace) -> Result<&'static str, &'static str> {
        let (document, saving) = if self.id == workspace.active_document_id() {
            (&workspace.document, workspace.saving)
        } else if let Some(slot) = workspace.panes.documents.get(&self.id) {
            (&slot.document, slot.saving)
        } else {
            return Err("Closed or reopened");
        };
        if document.path() != Some(&self.path) {
            return Err("Moved");
        }
        if saving || workspace.is_reloading(self.id) {
            return Err("Save/reload pending");
        }
        if document.revision() != self.revision || document.current_history_id() != self.undo_head {
            return Err("Changed since rename");
        }
        Ok(if !document.is_dirty() {
            "Saved"
        } else if self.prior_dirty {
            "Earlier unsaved edits"
        } else {
            "Unsaved rename"
        })
    }
}

pub struct RenameSave {
    requests: Vec<(DocumentId, SaveRequest, bool)>,
}

pub struct RenameWritten {
    written: Vec<(DocumentId, Saved)>,
    failed: Option<String>,
}

impl RenameSave {
    pub fn write(self) -> io::Result<RenameWritten> {
        // Preflight even individually saved members before replacing the first file.
        for (_, request, _) in &self.requests {
            request.check_disk().map_err(|error| {
                io::Error::other(format!("{}: {error}", request.path.display()))
            })?;
        }
        let mut written = Vec::new();
        for (id, request, dirty) in self.requests {
            if !dirty {
                continue;
            }
            let path = request.path.clone();
            match request.write() {
                Ok(saved) => written.push((id, saved)),
                Err(error) => {
                    return Ok(RenameWritten {
                        written,
                        failed: Some(format!("{}: {error}", path.display())),
                    });
                }
            }
        }
        Ok(RenameWritten {
            written,
            failed: None,
        })
    }
}

impl Workspace {
    pub fn reviewing_rename_files(&self) -> bool {
        matches!(
            self.refactor.phase,
            Some(Phase::Reviewing(Review {
                choices: Choices::AppliedRename,
                ..
            }))
        )
    }

    pub(in crate::workspace) fn show_rename_review(&mut self) {
        if self.refactor.renamed.is_empty() {
            self.message = "No multi-file rename to review".into();
            return;
        }
        self.show_rename_review_at(0);
    }

    fn show_rename_review_at(&mut self, selected: usize) {
        self.refactor.phase = Some(Phase::Reviewing(Review {
            origin: self.refactor_origin(),
            choices: Choices::AppliedRename,
            rows: self.rename_member_rows(),
            selected,
            first: 0,
        }));
    }

    pub(super) fn rename_member_rows(&self) -> Vec<RefactorRow> {
        self.refactor
            .renamed
            .iter()
            .map(|member| {
                let status = member.status(self).unwrap_or_else(|reason| reason);
                RefactorRow {
                    label: format!("{status} · {}", member.review_path.display()),
                    before: None,
                    after: None,
                }
            })
            .collect()
    }

    pub(super) fn visit_rename_member(&mut self, selected: usize) {
        let member = &self.refactor.renamed[selected];
        if self.document_by_id(member.id).and_then(Document::path) == Some(&member.path) {
            self.switch_window_buffer(member.id);
            self.message = ":renamereview to return".into();
        } else {
            self.message = "Rename target closed or moved".into();
        }
    }

    pub(super) fn act_on_rename(&mut self, action: Action) -> Option<Effect> {
        for (index, member) in self.refactor.renamed.iter().enumerate() {
            let reason = match member.status(self) {
                Err(reason) => reason,
                Ok(_)
                    if action == Action::Save
                        && member.prior_dirty
                        && self.document_by_id(member.id)?.is_dirty() =>
                {
                    "Earlier edits; review and :w separately"
                }
                Ok(_) => continue,
            };
            self.message = format!("{reason}: {}", member.review_path.display());
            self.show_rename_review_at(index);
            return None;
        }
        if action == Action::Undo {
            for member in std::mem::take(&mut self.refactor.renamed) {
                self.change_refactor_file(member.id, Change::UndoRename);
            }
            self.message = "Undid rename in buffers; disk unchanged".into();
            return None;
        }
        let mut requests = Vec::new();
        for member in &self.refactor.renamed {
            let (document, cursor) = if member.id == self.active_document_id() {
                (&mut self.document, self.view.cursor)
            } else {
                let slot = self.panes.documents.get_mut(&member.id)?;
                (&mut slot.document, slot.position.cursor)
            };
            match document.prepare_save(cursor) {
                Ok(request) => requests.push((member.id, request, document.is_dirty())),
                Err(error) => {
                    self.message = format!("Cannot save rename: {error}");
                    return None;
                }
            }
        }
        for &(id, _, _) in &requests {
            self.set_rename_saving(id, true);
            self.refactor.saving.push(id);
        }
        Some(Effect::SaveRename(RenameSave { requests }))
    }

    fn set_rename_saving(&mut self, id: DocumentId, saving: bool) {
        if id == self.active_document_id() {
            self.saving = saving;
        } else if let Some(slot) = self.panes.documents.get_mut(&id) {
            slot.saving = saving;
        }
    }

    pub fn finish_rename_save(&mut self, result: io::Result<RenameWritten>) {
        for id in std::mem::take(&mut self.refactor.saving) {
            self.set_rename_saving(id, false);
        }
        let result = match result {
            Ok(result) => result,
            Err(error) => {
                self.message = format!("Save rename failed: {error} · :renamereview");
                return;
            }
        };
        let count = result.written.len();
        let mut warning = None;
        for (id, saved) in result.written {
            let document = if id == self.active_document_id() {
                &mut self.document
            } else {
                &mut self
                    .panes
                    .documents
                    .get_mut(&id)
                    .expect("saving buffer stays loaded")
                    .document
            };
            document.finish_save(saved);
            warning = document.take_history_warning().or(warning);
        }
        self.message = if let Some(error) = result.failed {
            format!("Rename stopped after {count} writes · :renamereview · {error}")
        } else if self
            .refactor
            .renamed
            .iter()
            .any(|member| member.status(self).is_err())
        {
            "Saved rename snapshots; newer edits preserved · :renamereview".into()
        } else {
            format!("Saved rename ({count} written) · :renamereview")
        };
        if let Some(warning) = warning {
            self.message.push_str(&format!("; {warning}"));
        }
    }
}
