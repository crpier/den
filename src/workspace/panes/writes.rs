//! First writes and explicit reconciliation with a newer disk snapshot.
use super::{Document, DocumentId, Effect, FileObservation, Mode, Workspace, tabs::CloseTab};
use crate::{
    document::{DiskChange, Edit, Transaction},
    editing::{Command, Input},
    workspace::prompt::{MAX_COMMAND_BYTES, PromptEditor},
};
use std::{io, path::PathBuf};

pub(in crate::workspace) enum SaveIntent {
    Save,
    Quit,
    Unload,
    Close(CloseTab),
    Recreate,
}

#[derive(Default)]
pub(super) struct Writes {
    history: Option<PathBuf>,
    pending: bool,
    canceled: bool,
    review: Option<Review>,
}

struct Review {
    id: DocumentId,
    disk: FileObservation,
    changes: Vec<DiskChange>,
    decisions: Vec<Option<bool>>,
    selected: usize,
    scroll: usize,
    column: usize,
}

pub(crate) struct Comparison<'a> {
    pub change: &'a DiskChange,
    pub selected: usize,
    pub total: usize,
    pub scroll: usize,
    pub column: usize,
    pub decision: &'static str,
}

impl Workspace {
    pub(super) fn is_writable_document(&self, id: DocumentId) -> bool {
        !self.is_terminal_buffer(id)
            && !self.is_explorer(id)
            && !self.diff_placeholder(id)
            && self.document_by_id(id).is_some_and(|doc| {
                doc.read_only_reason().is_none() && !doc.is_pi_draft() && !doc.is_nest_draft()
            })
    }

    pub(super) fn review_unsupported_close_save(&mut self, id: DocumentId, retry: &str) {
        self.visit_close_target(id);
        if self.is_explorer(id) && self.active_document_id() == id {
            self.execute(Command::Save);
            if self.explorer_review().is_some() {
                self.message = format!("Review Explorer, then retry {retry}");
            } else {
                self.message.push_str(&format!(" · then retry {retry}"));
            }
        } else {
            self.message = "Not a writable document; close canceled".into();
        }
    }

    pub fn set_scratch_history_dir(&mut self, directory: Option<PathBuf>) {
        self.panes.writes.history = directory;
    }

    pub(in crate::workspace) fn ask_destination(&mut self, intent: SaveIntent) {
        if self.modal.mode() == Mode::Insert {
            self.execute(Command::LeaveInsert);
        }
        self.open_prompt(':', 1);
        let id = self.active_document_id();
        let Some(prompt) = &mut self.prompt else {
            return;
        };
        let mut editor = PromptEditor::new("w ", MAX_COMMAND_BYTES);
        editor.editor.prompt_depth = self.prompt_depth + 1;
        editor.destination = Some((id, intent));
        *prompt = editor;
    }

    pub(in crate::workspace) fn write_destination(
        &mut self,
        path: PathBuf,
        intent: SaveIntent,
    ) -> Option<Effect> {
        let id = self.active_document_id();
        if self.saving || self.is_reloading(id) {
            self.message = "A save or reload is already in progress".into();
            return None;
        }
        if !self.is_writable_document(id) || self.prompt_limit.is_some() || self.quickfix_focused()
        {
            self.message = "Focus a writable document to save".into();
            return None;
        }
        let path = match Document::resolve_path(&path) {
            Ok(path) => path,
            Err(error) => {
                self.message = format!("Cannot save: {error}");
                return None;
            }
        };
        if self.document.path() == Some(&path) && !matches!(intent, SaveIntent::Recreate) {
            return self.execute(Command::Save);
        }
        if self
            .open_documents()
            .any(|(other, doc)| other != id && doc.path() == Some(&path))
        {
            self.message = "Destination is already open; switch buffers to edit it".into();
            return None;
        }
        let request =
            self.document
                .prepare_create(self.view.cursor, path, self.panes.writes.history.clone());
        self.saving = true;
        let quit_after = matches!(intent, SaveIntent::Quit);
        match intent {
            SaveIntent::Unload => {
                self.panes
                    .close_after_save
                    .insert(id, (self.active_pane(), self.document.revision()));
            }
            SaveIntent::Close(mut close) => {
                close.saving_revision = Some(self.document.revision());
                self.panes.tabs.closing = Some(close);
                return Some(Effect::SaveTabBuffer {
                    document: id,
                    request,
                });
            }
            _ => {}
        }
        Some(Effect::Save {
            request,
            quit_after,
        })
    }

    pub(super) fn start_disk_comparison(&mut self) -> Option<Effect> {
        if self.saving || self.reloading.is_some() {
            self.message = "A save or reload is already in progress".into();
            return None;
        }
        let Some(check) = self.document.prepare_file_check() else {
            self.message = "No backing file to compare".into();
            return None;
        };
        self.panes.writes.pending = true;
        self.panes.writes.canceled = false;
        self.reloading = Some((self.active_document_id(), false));
        self.message.clear();
        Some(Effect::Reload(check.comparing(self.document.snapshot())))
    }

    pub(crate) fn comparison_pending(&self) -> bool {
        self.panes.writes.pending
    }

    pub(super) fn finish_disk_comparison(
        &mut self,
        id: DocumentId,
        result: io::Result<FileObservation>,
    ) {
        self.panes.writes.pending = false;
        if self.panes.writes.canceled {
            return;
        }
        let mut disk = match result {
            Ok(disk) => disk,
            Err(error) => {
                self.message = format!("Cannot compare: {error}");
                return;
            }
        };
        if id != self.active_document_id() || !self.document.comparison_is_current(&disk) {
            self.message = "Comparison canceled: document changed".into();
            return;
        }
        let Some(changes) = disk.comparison.take() else {
            return;
        };
        self.message.clear();
        if changes.is_empty() {
            self.document.accept_comparison(disk, true);
            self.message = "Already identical to disk".into();
            return;
        }
        self.panes.writes.review = Some(Review {
            id,
            disk,
            decisions: vec![None; changes.len()],
            changes,
            selected: 0,
            scroll: 0,
            column: 0,
        });
    }

    pub(crate) fn disk_comparison(&self) -> Option<Comparison<'_>> {
        let review = self.panes.writes.review.as_ref()?;
        Some(Comparison {
            change: &review.changes[review.selected],
            selected: review.selected,
            total: review.changes.len(),
            scroll: review.scroll,
            column: review.column,
            decision: match review.decisions[review.selected] {
                None => "Choose",
                Some(true) => "Take disk",
                Some(false) => "Keep mine",
            },
        })
    }

    pub(in crate::workspace) fn disk_comparison_input(&mut self, input: Input) {
        if matches!(
            input,
            Input::Escape | Input::Control('c') | Input::Char('q')
        ) {
            self.panes.writes.canceled = true;
            self.panes.writes.review = None;
            self.message = "Comparison canceled".into();
            return;
        }
        // Each side uses half the available width. Leave room for its border,
        // a clipping mark, and up to two cells per grapheme when stepping.
        let cells = usize::from(self.editing_area().width / 2).saturating_sub(3);
        let horizontal_step = (cells / 2).clamp(1, 10);
        let Some(review) = self.panes.writes.review.as_mut() else {
            return;
        };
        let last = review.changes.len() - 1;
        match input {
            Input::Char('m' | 't') => {
                review.decisions[review.selected] = Some(input == Input::Char('t'));
                review.selected = (review.selected + 1).min(last);
            }
            Input::Char(']') => review.selected = (review.selected + 1).min(last),
            Input::Char('[') => review.selected = review.selected.saturating_sub(1),
            Input::Down | Input::Char('j') => {
                review.scroll =
                    (review.scroll + 1).min(review.changes[review.selected].rows.saturating_sub(1));
                return;
            }
            Input::Up | Input::Char('k') => {
                review.scroll = review.scroll.saturating_sub(1);
                return;
            }
            Input::Right | Input::Char('l') => {
                let last = review.changes[review.selected]
                    .columns
                    .saturating_sub(horizontal_step);
                review.column = review.column.saturating_add(horizontal_step).min(last);
                return;
            }
            Input::Left | Input::Char('h') => {
                review.column = review.column.saturating_sub(horizontal_step);
                return;
            }
            Input::Enter => {
                if let Some(first) = review.decisions.iter().position(Option::is_none) {
                    review.selected = first;
                    self.message = "Choose mine or disk for every change first".into();
                } else {
                    self.apply_disk_choices();
                    return;
                }
            }
            _ => return,
        }
        review.scroll = 0;
        review.column = 0;
    }

    fn apply_disk_choices(&mut self) {
        let Some(review) = self.panes.writes.review.take() else {
            return;
        };
        if review.id != self.active_document_id()
            || !self.document.comparison_is_current(&review.disk)
        {
            self.message = "Comparison expired; use :compare again".into();
            return;
        }
        let matches_disk = review.decisions.iter().all(|d| *d == Some(true));
        let edits: Vec<_> = review
            .changes
            .into_iter()
            .zip(review.decisions)
            .rev()
            .filter(|(_, disk)| *disk == Some(true))
            .map(|(change, _)| Edit {
                range: change.range,
                text: change.theirs,
            })
            .collect();
        if let Some(first) = edits.last() {
            let cursor = first.range.start;
            if !self.apply_edits(Transaction { edits }, cursor) {
                return;
            }
        }
        self.document.accept_comparison(review.disk, matches_disk);
        self.message = if matches_disk {
            "Matches disk"
        } else {
            "Reconciled in memory · :w to save"
        }
        .into();
    }
}
