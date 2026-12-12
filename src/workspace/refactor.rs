//! Workspace-side confirmation and all-or-nothing buffer updates for Rust refactors.
//!
//! Mounted under `panes` so hidden-buffer mutation stays within pane internals.
use super::{
    Document, DocumentId, DocumentView, PaneId, ParkedDocument, Position, Workspace,
    buffers::Buffer, normal_offset, translate,
};
use crate::{
    document::Transaction,
    editing::{Input, Mode, motions::word_on_line},
    lsp::{
        RefactorBase, RefactorFile, RefactorKind, RefactorPlan, RefactorRequest, RefactorResponse,
        RefactorResult, RefactorSource, Source, read_refactor_disk,
    },
    workspace::{
        Effect, PromptView,
        modal_target::{EditSession, ModalTarget},
        prompt::PromptEditor,
    },
};
use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

#[path = "rename.rs"]
mod rename;
pub use rename::RenameSave;

const NAME_LIMIT: usize = 256;

#[derive(Default)]
pub(in crate::workspace) struct RefactorState {
    next: u64,
    phase: Option<Phase>,
    renamed: Vec<rename::Member>,
    saving: Vec<DocumentId>,
}

enum Phase {
    Naming {
        origin: Origin,
        prompt: Box<PromptEditor>,
    },
    Waiting {
        id: u64,
        origin: Origin,
    },
    Reviewing(Review),
    Checking {
        id: u64,
        origin: Origin,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Origin {
    pane: PaneId,
    id: DocumentId,
    revision: u64,
    cursor: usize,
}

struct Review {
    origin: Origin,
    choices: Choices,
    rows: Vec<RefactorRow>,
    selected: usize,
    first: usize,
}

enum Change {
    Apply(Transaction),
    UndoRename,
}

enum Choices {
    AppliedRename,
    Rename(RefactorPlan),
    QuickFixes(Vec<RefactorPlan>),
}

pub struct RefactorRow {
    pub label: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

pub struct RefactorReview<'a> {
    pub title: &'static str,
    pub footer: &'static str,
    pub rows: &'a [RefactorRow],
    pub selected: usize,
    pub first: usize,
    pub total: usize,
}

pub struct RefactorCheck {
    id: u64,
    plan: RefactorPlan,
}

pub struct CheckedRefactor {
    id: u64,
    root: PathBuf,
    result: Result<Vec<CheckedFile>, String>,
}

struct CheckedFile {
    path: PathBuf,
    transaction: Transaction,
    target: CheckedTarget,
}

enum CheckedTarget {
    Loaded {
        revision: u64,
        disk: Arc<Option<Vec<u8>>>,
    },
    Unopened(Box<Document>),
}

enum Destination {
    Loaded(DocumentId),
    Unopened(Box<Document>),
}

impl RefactorCheck {
    pub fn run(self, history_dir: Option<&Path>) -> CheckedRefactor {
        let root = self.plan.root;
        let result =
            Self::check(&root, self.plan.files, history_dir).map_err(|error| error.to_string());
        CheckedRefactor {
            id: self.id,
            root,
            result,
        }
    }

    fn check(
        root: &Path,
        files: Vec<RefactorFile>,
        history_dir: Option<&Path>,
    ) -> io::Result<Vec<CheckedFile>> {
        // No buffer changes occur during this phase. Recheck even dirty buffers'
        // saved baseline; their edit offsets still use their unsaved snapshot.
        files
            .into_iter()
            .map(|file| {
                let disk = read_refactor_disk(root, &file.path, None).map_err(|error| {
                    io::Error::other(format!("{}: {error}", file.path.display()))
                })?;
                let target = match (file.base, disk) {
                    (
                        RefactorBase::Loaded {
                            revision,
                            disk: expected,
                        },
                        disk,
                    ) if disk.as_deref().map(str::as_bytes) == expected.as_deref() => {
                        CheckedTarget::Loaded {
                            revision,
                            disk: expected,
                        }
                    }
                    (RefactorBase::Unopened, Some(disk))
                        if file.source.byte_slice(..) == disk.as_str() =>
                    {
                        CheckedTarget::Unopened(Box::new(Document::from_file_snapshot(
                            file.path.clone(),
                            disk,
                            history_dir,
                        )))
                    }
                    _ => {
                        return Err(io::Error::other(format!(
                            "{} changed on disk",
                            file.path.display()
                        )));
                    }
                };
                Ok(CheckedFile {
                    path: file.path,
                    transaction: file.transaction,
                    target,
                })
            })
            .collect()
    }
}

impl RefactorState {
    pub(in crate::workspace) fn rename_target_mut(&mut self) -> Option<&mut ModalTarget> {
        let Phase::Naming { prompt, .. } = self.phase.as_mut()? else {
            return None;
        };
        Some(&mut prompt.editor)
    }
}

impl Workspace {
    pub(in crate::workspace) fn start_rename(&mut self) -> Option<Effect> {
        if !self.refactor.saving.is_empty() {
            self.message = "Wait for Save rename to finish".into();
            return None;
        }
        if !self.can_start_refactor() {
            return None;
        }
        let name = word_on_line(&self.document, self.view.cursor)
            .filter(|(word, keyword)| {
                *keyword && word.contains(&self.view.cursor) && word.len() <= NAME_LIMIT
            })
            .map_or_else(String::new, |(word, _)| self.document.slice(word));
        let origin = self.refactor_origin();
        self.refactor.phase = Some(Phase::Naming {
            origin,
            prompt: Box::new(PromptEditor::new(&name, NAME_LIMIT)),
        });
        None
    }

    pub(in crate::workspace) fn start_quick_fixes(&mut self) -> Option<Effect> {
        if !self.can_start_refactor() {
            return None;
        }
        self.request_refactor(self.refactor_origin(), RefactorKind::QuickFix)
    }

    fn can_start_refactor(&mut self) -> bool {
        if self.modal.mode() != Mode::Normal || self.edit_state.repeating {
            return false;
        }
        if self
            .document
            .path()
            .and_then(crate::lsp::Language::for_path)
            != Some(crate::lsp::Language::Rust)
        {
            self.message = "Refactoring requires a named Rust buffer".into();
            return false;
        }
        self.cancel_open();
        self.cancel_clipboard_paste();
        self.cancel_search();
        self.preview = None;
        self.cancel_pending_refactor();
        true
    }

    fn refactor_origin(&self) -> Origin {
        Origin {
            pane: self.active_pane(),
            id: self.active_document_id(),
            revision: self.document.revision(),
            cursor: self.view.cursor,
        }
    }

    fn refactor_is_current(&self, origin: Origin) -> bool {
        self.refactor_origin() == origin && self.editor_navigation_focused()
    }

    fn request_refactor(&mut self, origin: Origin, kind: RefactorKind) -> Option<Effect> {
        if !self.refactor_is_current(origin) {
            self.message = "Refactor canceled (buffer changed)".into();
            return None;
        }
        let sources = std::iter::once(&self.document)
            .chain(self.panes.documents.values().map(|slot| &slot.document))
            .filter(|document| {
                document.path().and_then(crate::lsp::Language::for_path)
                    == Some(crate::lsp::Language::Rust)
            })
            .filter_map(|document| {
                Some(RefactorSource {
                    source: Source::from_document(document)?,
                    disk: document.saved_disk(),
                })
            })
            .collect();
        self.refactor.next += 1;
        let id = self.refactor.next;
        self.refactor.phase = Some(Phase::Waiting { id, origin });
        Some(Effect::Refactor(RefactorRequest {
            id,
            kind,
            sources,
            cursor: origin.cursor,
            started: SystemTime::now(),
        }))
    }

    pub(in crate::workspace) fn refactor_prompt(&self) -> Option<PromptView<'_>> {
        let Phase::Naming { prompt, .. } = self.refactor.phase.as_ref()? else {
            return None;
        };
        Some(prompt.view('R'))
    }

    pub(in crate::workspace) fn has_refactor_input(&self) -> bool {
        matches!(
            self.refactor.phase,
            Some(Phase::Naming { .. } | Phase::Reviewing(_))
        )
    }

    pub(in crate::workspace) fn cancel_pending_refactor(&mut self) {
        if matches!(
            self.refactor.phase,
            Some(Phase::Waiting { .. } | Phase::Checking { .. })
        ) {
            self.refactor.phase = None;
        }
    }

    pub(in crate::workspace) fn handle_refactor_input(&mut self, input: Input) -> Option<Effect> {
        match self
            .refactor
            .phase
            .take_if(|phase| matches!(phase, Phase::Naming { .. } | Phase::Reviewing(_)))?
        {
            Phase::Naming { origin, prompt } => self.handle_refactor_name(origin, prompt, input),
            Phase::Reviewing(review) => self.handle_refactor_review(review, input),
            _ => None,
        }
    }

    fn handle_refactor_name(
        &mut self,
        origin: Origin,
        mut prompt: Box<PromptEditor>,
        input: Input,
    ) -> Option<Effect> {
        if prompt.editor.discard_rejected_insert_input(&input) {
            self.message.clone_from(&prompt.editor.message);
            self.refactor.phase = Some(Phase::Naming { origin, prompt });
            return None;
        }
        if prompt.dismisses(&input) {
            return None;
        }
        if input == Input::Enter && prompt.editor.prompt.is_none() {
            let name = prompt.text();
            if !name.is_empty() && !name.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
                return self.request_refactor(origin, RefactorKind::Rename(name.into()));
            }
            self.message = "Enter a Rust symbol name".into();
            self.refactor.phase = Some(Phase::Naming { origin, prompt });
            return None;
        }
        let (effect, _) = prompt.handle(
            input,
            &mut EditSession::new(
                &mut self.registers,
                &mut self.macro_slots,
                &mut self.usage.delta,
            ),
        );
        self.message.clone_from(&prompt.editor.message);
        self.refactor.phase = Some(Phase::Naming { origin, prompt });
        effect
    }

    fn handle_refactor_review(&mut self, mut review: Review, input: Input) -> Option<Effect> {
        match input {
            Input::Escape | Input::Control('c') | Input::Char('q') => return None,
            Input::Char('j') | Input::Down => {
                review.selected = (review.selected + 1).min(review.rows.len() - 1)
            }
            Input::Char('k') | Input::Up => review.selected = review.selected.saturating_sub(1),
            Input::Home => review.selected = 0,
            Input::End => review.selected = review.rows.len() - 1,
            Input::Char('s' | 'u') if matches!(review.choices, Choices::AppliedRename) => {
                return self.act_on_rename(if input == Input::Char('s') {
                    rename::Action::Save
                } else {
                    rename::Action::Undo
                });
            }
            Input::Enter => {
                let plan = match review.choices {
                    Choices::AppliedRename => {
                        self.visit_rename_member(review.selected);
                        return None;
                    }
                    Choices::Rename(plan) => plan,
                    Choices::QuickFixes(mut plans) => plans.swap_remove(review.selected),
                };
                if !self.refactor_is_current(review.origin)
                    || !plan
                        .files
                        .iter()
                        .all(|file| self.refactor_target_is_current(file))
                {
                    self.message = "Refactor canceled (a buffer changed)".into();
                    return None;
                }
                self.refactor.next += 1;
                let id = self.refactor.next;
                self.refactor.phase = Some(Phase::Checking {
                    id,
                    origin: review.origin,
                });
                return Some(Effect::CheckRefactor(RefactorCheck { id, plan }));
            }
            _ => {}
        }
        self.refactor.phase = Some(Phase::Reviewing(review));
        None
    }

    pub fn refactor_review(&mut self, visible: usize) -> Option<RefactorReview<'_>> {
        if self.reviewing_rename_files() {
            let rows = self.rename_member_rows();
            if let Some(Phase::Reviewing(review)) = &mut self.refactor.phase {
                review.rows = rows;
            }
        }
        let Phase::Reviewing(review) = self.refactor.phase.as_mut()? else {
            return None;
        };
        let visible = visible.max(1);
        review.first = review
            .first
            .min(review.selected)
            .max((review.selected + 1).saturating_sub(visible));
        let (title, footer) = match review.choices {
            Choices::AppliedRename => (
                "Rename review · :renamereview",
                "s Save rename · u Undo rename · Enter Visit · Esc Hide",
            ),
            Choices::Rename(_) => ("Rename preview", "↑↓ Review · Enter Apply all · Esc Cancel"),
            Choices::QuickFixes(_) => ("Quick fixes", "↑↓ Select · Enter Apply · Esc Cancel"),
        };
        let end = (review.first + visible).min(review.rows.len());
        Some(RefactorReview {
            title,
            footer,
            rows: &review.rows[review.first..end],
            selected: review.selected - review.first,
            first: review.first,
            total: review.rows.len(),
        })
    }

    pub(crate) fn choosing_quick_fix(&self) -> bool {
        matches!(
            self.refactor.phase,
            Some(Phase::Reviewing(Review {
                choices: Choices::QuickFixes(_),
                ..
            }))
        )
    }

    pub fn reviewing_refactor(&self) -> bool {
        matches!(self.refactor.phase, Some(Phase::Reviewing(_)))
    }

    pub fn refactor_pending(&self, id: u64) -> bool {
        matches!(self.refactor.phase, Some(Phase::Waiting { id: pending, .. }) if id == pending)
    }

    pub fn finish_refactor(&mut self, response: RefactorResponse) {
        let Some(Phase::Waiting { origin, .. }) = self
            .refactor
            .phase
            .take_if(|phase| matches!(phase, Phase::Waiting { id, .. } if *id == response.id))
        else {
            return;
        };
        if !self.refactor_is_current(origin) {
            self.message = "Refactor canceled (buffer changed)".into();
            return;
        }
        let (choices, rows) = match response.result {
            Ok(RefactorResult::Rename(plan)) => {
                if !plan
                    .files
                    .iter()
                    .all(|file| self.refactor_target_is_current(file))
                {
                    self.message = "Rename canceled (a buffer changed)".into();
                    return;
                }
                let rows = rename_rows(&plan);
                (Choices::Rename(plan), rows)
            }
            Ok(RefactorResult::QuickFixes(actions)) if !actions.is_empty() => {
                let (rows, plans) = actions
                    .into_iter()
                    .map(|(title, plan)| {
                        (
                            RefactorRow {
                                label: title,
                                before: None,
                                after: None,
                            },
                            plan,
                        )
                    })
                    .unzip();
                (Choices::QuickFixes(plans), rows)
            }
            Ok(RefactorResult::QuickFixes(_)) => {
                self.message = "No supported same-buffer quick fixes".into();
                return;
            }
            Err(error) => {
                self.message = format!("Refactor failed: {error}");
                return;
            }
        };
        self.refactor.phase = Some(Phase::Reviewing(Review {
            origin,
            choices,
            rows,
            selected: 0,
            first: 0,
        }));
    }

    fn refactor_target(&self, path: &Path) -> Option<(DocumentId, Buffer<'_>)> {
        let active = self.active_buffer();
        if active.document.path() == Some(path) {
            return Some((self.active_document_id(), active));
        }
        self.resident_buffers()
            .find(|(_, buffer)| buffer.document.path() == Some(path))
    }

    fn refactor_target_is_current(&self, file: &RefactorFile) -> bool {
        match &file.base {
            RefactorBase::Loaded { revision, disk } => self
                .checked_refactor_buffer(&file.path, *revision, disk)
                .is_some(),
            RefactorBase::Unopened => self.refactor_target(&file.path).is_none(),
        }
    }

    fn checked_refactor_buffer(
        &self,
        path: &Path,
        revision: u64,
        disk: &Arc<Option<Vec<u8>>>,
    ) -> Option<DocumentId> {
        let (id, buffer) = self.refactor_target(path)?;
        (!buffer.is_busy()
            && buffer.document.revision() == revision
            && Arc::ptr_eq(disk, &buffer.document.saved_disk()))
        .then_some(id)
    }

    fn refactor_destination(
        &self,
        file: CheckedFile,
    ) -> Option<(PathBuf, Transaction, Destination)> {
        let destination = match file.target {
            CheckedTarget::Loaded { revision, disk } => {
                Destination::Loaded(self.checked_refactor_buffer(&file.path, revision, &disk)?)
            }
            CheckedTarget::Unopened(document) if self.refactor_target(&file.path).is_none() => {
                Destination::Unopened(document)
            }
            CheckedTarget::Unopened(_) => return None,
        };
        Some((file.path, file.transaction, destination))
    }

    pub fn finish_refactor_check(&mut self, checked: CheckedRefactor) {
        let Some(Phase::Checking { origin, .. }) = self
            .refactor
            .phase
            .take_if(|phase| matches!(phase, Phase::Checking { id, .. } if *id == checked.id))
        else {
            return;
        };
        let files = match checked.result {
            Ok(files) => files,
            Err(error) => {
                self.message = format!("Refactor canceled: {error}");
                return;
            }
        };
        let destinations = self
            .refactor_is_current(origin)
            .then(|| {
                files
                    .into_iter()
                    .map(|file| self.refactor_destination(file))
                    .collect::<Option<Vec<_>>>()
            })
            .flatten();
        let Some(destinations) = destinations else {
            self.message = "Refactor canceled (a buffer changed)".into();
            return;
        };
        // Resolve every destination before mutating any buffer. Decoded ranges
        // are disjoint and exact; IDs cannot change during this synchronous commit.
        let count = destinations.len();
        let mut renamed = Vec::new();
        for (path, transaction, destination) in destinations {
            let id = match destination {
                Destination::Loaded(id) => id,
                Destination::Unopened(mut document) => {
                    if let Some(prior) = self.panes.closed_revisions.remove(&path) {
                        document.resume_after_revision(prior);
                    }
                    let id = self.panes.next_document;
                    self.panes.next_document += 1;
                    // The buffer is open but has not been visited in a window.
                    self.panes.recent.insert(0, id);
                    let cursor = self.file_positions.cursor_for(&document);
                    self.panes.documents.insert(
                        id,
                        ParkedDocument {
                            document: *document,
                            saving: false,
                            position: Position {
                                cursor,
                                ..Position::default()
                            },
                        },
                    );
                    id
                }
            };
            let document = self.document_by_id(id).expect("resolved refactor target");
            let prior_dirty = document.is_dirty();
            let revision = document.revision();
            self.change_refactor_file(id, Change::Apply(transaction));
            let document = self.document_by_id(id).expect("applied refactor target");
            // Ignore no-op edits: their undo head belongs to unrelated work.
            if count > 1 && document.revision() != revision {
                renamed.push(rename::Member::new(
                    id,
                    path,
                    &checked.root,
                    document,
                    prior_dirty,
                ));
            }
        }
        if !renamed.is_empty() {
            self.refactor.renamed = renamed;
            self.show_rename_review();
            return;
        }
        self.message = format!(
            "Applied edits to {count} buffer{} (not saved)",
            if count == 1 { "" } else { "s" }
        );
    }

    fn change_refactor_file(&mut self, id: DocumentId, change: Change) {
        let current = id == self.active_document_id();
        let (document, parked_position) = if current {
            (&mut self.document, None)
        } else {
            let slot = self.panes.documents.get_mut(&id).unwrap();
            (&mut slot.document, Some(&mut slot.position))
        };
        let mut parked_view = parked_position
            .as_ref()
            .map(|position| DocumentView::from(**position));
        let view = parked_view.as_mut().unwrap_or(&mut self.view);
        let jumps = &mut self.panes.jumps;
        let views = &mut self.panes.views;
        let before = normal_offset(document, view.cursor);
        document.end_group(before);
        let mut map = |start, removed, inserted, following| {
            view.map_positions(start, removed, inserted, following);
            jumps.translate(id, |at| translate(at, start, removed, inserted));
            for pane in views.values_mut().filter(|pane| pane.document == id) {
                pane.view.map_positions(start, removed, inserted, following);
            }
        };
        match change {
            Change::Apply(transaction) => {
                let after = transaction.edits.iter().fold(before, |at, edit| {
                    translate(at, edit.range.start, edit.range.len(), edit.text.len())
                });
                document
                    .apply_observing(transaction, before, after, map)
                    .expect("checked refactor transaction and mapped cursor");
            }
            Change::UndoRename => {
                document
                    .undo_observing(|start, removed, inserted| map(start, removed, inserted, None))
                    .expect("verified rename undo head");
            }
        }
        view.normalize_positions(document, false);
        for pane in views.values_mut().filter(|pane| pane.document == id) {
            pane.view.normalize_positions(document, false);
        }
        if let (Some(position), Some(view)) = (parked_position, parked_view) {
            *position = Position::from(&view);
        } else {
            self.edit_state.call = None;
            self.completion = None;
        }
    }
}

fn rename_rows(plan: &RefactorPlan) -> Vec<RefactorRow> {
    plan.files
        .iter()
        .flat_map(|file| {
            let path = file
                .path
                .strip_prefix(&plan.root)
                .unwrap_or(&file.path)
                .display()
                .to_string();
            file.transaction.edits.iter().rev().map(move |edit| {
                let line = file.source.line_of_byte(edit.range.start);
                RefactorRow {
                    label: format!("{}:{}", path, line + 1),
                    before: Some(preview_text(
                        file.source
                            .byte_slice(edit.range.clone())
                            .chunks()
                            .flat_map(str::chars),
                    )),
                    after: Some(preview_text(edit.text.chars())),
                }
            })
        })
        .collect()
}

fn preview_text(chars: impl Iterator<Item = char>) -> String {
    let mut out = String::new();
    for (i, ch) in chars.take(161).enumerate() {
        if i == 160 {
            out.push('…');
        } else {
            match ch {
                '\r' => out.push_str("\\r"),
                '\n' => out.push_str("\\n"),
                '\t' => out.push_str("\\t"),
                _ if ch.is_control() => out.push('�'),
                _ => out.push(ch),
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editing::Command;
    use std::fs;

    fn plan(workspace: &mut Workspace, path: &Path) -> RefactorResponse {
        let origin = workspace.refactor_origin();
        let Some(Effect::Refactor(request)) =
            workspace.request_refactor(origin, RefactorKind::Rename("new".into()))
        else {
            panic!("request")
        };
        let file = RefactorFile {
            path: workspace.document.path().unwrap().to_owned(),
            source: workspace.document.snapshot(),
            base: RefactorBase::Loaded {
                revision: workspace.document.revision(),
                disk: workspace.document.saved_disk(),
            },
            transaction: Transaction::replace(0..3, "new"),
        };
        let other = RefactorFile {
            path: path.to_owned(),
            source: crop::Rope::from("old\n"),
            base: RefactorBase::Unopened,
            transaction: Transaction::replace(0..3, "new"),
        };
        RefactorResponse {
            id: request.id(),
            result: Ok(RefactorResult::Rename(RefactorPlan {
                root: path.parent().unwrap().to_owned(),
                files: vec![file, other],
            })),
        }
    }

    #[test]
    fn bindings_request_only_on_explicit_submission() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("main.rs");
        fs::write(&path, "old\n").unwrap();
        let mut workspace = Workspace::open(&path).unwrap();
        for key in "grn".chars() {
            assert!(workspace.handle(Input::Char(key)).is_none());
        }
        assert_eq!(workspace.prompt().unwrap().text, "old");
        let input = workspace.focused_input();
        assert_eq!((input.prompt_prefix, input.mode), (Some('R'), Mode::Insert));
        workspace.handle(Input::Control('u'));
        workspace.handle(Input::Paste("new".into()));
        let Some(Effect::Refactor(request)) = workspace.handle(Input::Enter) else {
            panic!("rename request")
        };
        assert!(matches!(request.kind, RefactorKind::Rename(name) if name == "new"));
        assert_eq!(workspace.document.line(0), "old");
        assert!(workspace.handle(Input::Char('g')).is_none());
        assert!(workspace.handle(Input::Char('r')).is_none());
        let Some(Effect::Refactor(request)) = workspace.handle(Input::Char('a')) else {
            panic!("quick fix request")
        };
        assert!(matches!(request.kind, RefactorKind::QuickFix));
        assert_eq!(workspace.document.line(0), "old");
    }

    #[test]
    fn rename_name_search_resumes_editing_without_touching_source() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("main.rs");
        fs::write(&path, "old\n").unwrap();
        let mut workspace = Workspace::open(&path).unwrap();
        for input in "grn".chars().map(Input::Char).chain([
            Input::Escape,
            Input::Char('0'),
            Input::Char('/'),
            Input::Char('l'),
        ]) {
            assert!(workspace.handle(input).is_none());
        }
        let Some(Effect::Search(search)) = workspace.handle(Input::Enter) else {
            panic!("expected a search of the name draft");
        };
        assert!(workspace.handle(Input::Char('x')).is_none());
        assert_eq!(workspace.prompt().unwrap().text, "old");
        let response = crate::workspace::SearchWorker::default().run(search);
        assert!(workspace.finish_search(response).is_none());
        assert_eq!(workspace.prompt().unwrap().cursor, 1);
        assert!(workspace.handle(Input::Char('x')).is_none());
        assert_eq!(workspace.prompt().unwrap().text, "od");
        assert_eq!(workspace.document.line(0), "old");
        let Some(Effect::Refactor(request)) = workspace.handle(Input::Enter) else {
            panic!("expected rename request after editing the matched name");
        };
        assert!(matches!(request.kind, RefactorKind::Rename(name) if name == "od"));
    }

    #[test]
    fn rename_review_protects_prior_dirty_text_and_undo_restores_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let active = root.join("main.rs");
        let other = root.join("other.rs");
        fs::write(&active, "old\n").unwrap();
        fs::write(&other, "old\n").unwrap();
        let mut workspace = Workspace::open(&active).unwrap();
        workspace
            .document
            .apply(Transaction::replace(3..3, " // unsaved"), 0, 0)
            .unwrap();
        let response = plan(&mut workspace, &other);
        workspace.finish_refactor(response);
        let review = workspace.refactor_review(10).unwrap();
        assert_eq!(review.rows.len(), 2);
        assert_eq!(review.rows[0].before.as_deref(), Some("old"));
        assert_eq!(workspace.document.line(0), "old // unsaved");
        assert_eq!(workspace.panes.documents.len(), 0);
        let Some(Effect::CheckRefactor(check)) = workspace.handle_refactor_input(Input::Enter)
        else {
            panic!("confirmation")
        };
        workspace.finish_refactor_check(check.run(None));
        assert_eq!(workspace.document.line(0), "new // unsaved");
        assert_eq!(workspace.pane_count(), 1);
        let parked = &mut workspace
            .panes
            .documents
            .values_mut()
            .next()
            .unwrap()
            .document;
        assert_eq!(parked.line(0), "new");
        assert!(parked.is_dirty());
        assert!(workspace.document.is_dirty());
        assert_eq!(fs::read_to_string(&active).unwrap(), "old\n");
        assert_eq!(fs::read_to_string(&other).unwrap(), "old\n");
        let review = workspace.refactor_review(10).unwrap();
        assert_eq!(review.rows[0].label, "Earlier unsaved edits · main.rs");
        assert_eq!(review.rows[1].label, "Unsaved rename · other.rs");
        assert!(workspace.handle(Input::Char('s')).is_none());
        assert!(workspace.message.contains("Earlier edits"));
        assert!(workspace.reviewing_rename_files());
        assert!(workspace.handle(Input::Char('u')).is_none());
        assert_eq!(workspace.document.line(0), "old // unsaved");
        assert!(workspace.document.is_dirty());
        let parked = &workspace.panes.documents.values().next().unwrap().document;
        assert_eq!(parked.line(0), "old");
        assert!(!parked.is_dirty());
    }

    fn applied_rename() -> (tempfile::TempDir, Workspace, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let active = root.join("main.rs");
        let other = root.join("other.rs");
        fs::write(&active, "old\n").unwrap();
        fs::write(&other, "old\n").unwrap();
        let mut workspace = Workspace::open(&active).unwrap();
        let response = plan(&mut workspace, &other);
        workspace.finish_refactor(response);
        let Some(Effect::CheckRefactor(check)) = workspace.handle(Input::Enter) else {
            panic!("expected confirmation");
        };
        workspace.finish_refactor_check(check.run(None));
        (dir, workspace, active, other)
    }

    fn reopen(workspace: &mut Workspace) {
        for key in ":renamereview".chars() {
            workspace.handle(Input::Char(key));
        }
        workspace.handle(Input::Enter);
        assert!(workspace.reviewing_rename_files());
    }

    #[test]
    fn a_blocked_group_action_selects_the_member_requiring_review() {
        let (_dir, mut workspace, _, other) = applied_rename();
        workspace.handle(Input::Char('j'));
        workspace.handle(Input::Enter);
        assert_eq!(workspace.document.path(), Some(other.as_path()));
        workspace.handle(Input::Char('x'));
        reopen(&mut workspace);
        for action in ['s', 'u'] {
            assert!(workspace.handle(Input::Char(action)).is_none());
            assert_eq!(workspace.message, "Changed since rename: other.rs");
            let review = workspace.refactor_review(1).unwrap();
            assert_eq!(review.first, 1);
            assert_eq!(
                review.rows[review.selected].label,
                "Changed since rename · other.rs"
            );
        }
        assert_eq!(workspace.document.line(0), "ew");
    }

    #[test]
    fn rename_preflight_rejects_a_parked_member_with_pending_io() {
        for command in [
            Command::Save,
            Command::Reload {
                discard_edits: true,
            },
        ] {
            let (_dir, mut workspace, _, other) = applied_rename();
            let first = workspace.active_document_id();
            workspace.handle(Input::Down);
            workspace.handle(Input::Enter);
            let second = workspace.active_document_id();
            assert_eq!(workspace.document.path(), Some(other.as_path()));
            let pending = workspace
                .execute(command)
                .expect("start I/O on the second member");
            workspace.switch_window_buffer(first);

            reopen(&mut workspace);
            for action in ['s', 'u'] {
                assert!(workspace.handle(Input::Char(action)).is_none());
                assert_eq!(workspace.message, "Save/reload pending: other.rs");
                assert!(!workspace.buffer_by_id(first).unwrap().is_busy());
                assert!(workspace.buffer_by_id(second).unwrap().is_busy());
                assert!(workspace.refactor.saving.is_empty());
            }
            workspace.handle(Input::Escape);
            match pending {
                Effect::Save { request, .. } => workspace.finish_pane_save(
                    second,
                    workspace.active_pane(),
                    request.write(),
                    false,
                ),
                Effect::Reload(check) => workspace.finish_reload(check.read()),
                _ => panic!("expected a save or reload"),
            }
            assert!(!workspace.buffer_by_id(second).unwrap().is_busy());
        }
    }

    #[test]
    fn rename_save_releases_buffers_after_focus_changes_and_preserves_newer_edits() {
        let (_dir, mut workspace, active, other) = applied_rename();
        let first = workspace.active_document_id();
        let second = workspace.refactor_target(&other).unwrap().0;
        let Some(Effect::SaveRename(save)) = workspace.handle(Input::Char('s')) else {
            panic!("expected group save");
        };
        workspace.open_tab_for(second);
        assert_eq!(workspace.active_document_id(), second);
        for id in [first, second] {
            assert!(workspace.buffer_by_id(id).unwrap().saving);
        }
        assert!(workspace.execute(Command::Save).is_none());
        assert_eq!(workspace.message, "A save is already in progress");

        fs::write(&other, "outside\n").unwrap();
        workspace.finish_rename_save(save.write());
        assert!(workspace.message.contains("Disk changed; save refused"));
        assert!(workspace.message.contains("other.rs"));
        assert_eq!(fs::read_to_string(&active).unwrap(), "old\n");
        assert_eq!(fs::read_to_string(&other).unwrap(), "outside\n");
        assert!(!workspace.any_saving_buffers());

        fs::write(&other, "old\n").unwrap();
        reopen(&mut workspace);
        let Some(Effect::SaveRename(save)) = workspace.handle(Input::Char('s')) else {
            panic!("expected group save");
        };
        workspace.handle(Input::Char('x'));
        workspace.switch_tab(true, None);
        assert_eq!(workspace.active_document_id(), first);
        workspace.finish_rename_save(save.write());
        assert_eq!(fs::read_to_string(&active).unwrap(), "new\n");
        assert_eq!(fs::read_to_string(&other).unwrap(), "new\n");
        assert_eq!(workspace.document.line(0), "new");
        assert!(!workspace.document.is_dirty());
        let parked = workspace.document_by_id(second).unwrap();
        assert_eq!(parked.line(0), "ew");
        assert!(parked.is_dirty());
        assert!(!workspace.any_saving_buffers());
        assert!(workspace.message.contains("newer edits"));
    }

    #[test]
    fn undo_after_group_save_is_only_an_in_memory_reversal() {
        let (_dir, mut workspace, active, other) = applied_rename();
        let Some(Effect::SaveRename(save)) = workspace.handle(Input::Char('s')) else {
            panic!("expected group save");
        };
        workspace.finish_rename_save(save.write());
        reopen(&mut workspace);
        assert!(
            workspace
                .refactor_review(10)
                .unwrap()
                .rows
                .iter()
                .all(|row| row.label.starts_with("Saved"))
        );
        workspace.handle(Input::Char('u'));
        for path in [active, other] {
            let (_, buffer) = workspace.refactor_target(&path).unwrap();
            let document = buffer.document;
            assert!(document.is_dirty());
            assert_eq!(document.line(0), "old");
            assert_eq!(fs::read_to_string(path).unwrap(), "new\n");
        }
    }

    #[test]
    fn visiting_and_editing_a_member_blocks_both_group_actions() {
        let (_dir, mut workspace, active, other) = applied_rename();
        workspace.handle(Input::Down);
        workspace.handle(Input::Enter);
        assert_eq!(workspace.document.path(), Some(other.as_path()));
        workspace.handle(Input::Char('x'));
        reopen(&mut workspace);
        assert!(
            workspace.refactor_review(10).unwrap().rows[1]
                .label
                .contains("Changed since")
        );
        for key in ['s', 'u'] {
            assert!(workspace.handle(Input::Char(key)).is_none());
            assert!(workspace.message.contains("Changed since"));
            assert_eq!(workspace.document.line(0), "ew");
            assert_eq!(
                workspace
                    .refactor_target(&active)
                    .unwrap()
                    .1
                    .document
                    .line(0),
                "new"
            );
        }
        assert_eq!(fs::read_to_string(active).unwrap(), "old\n");
        assert_eq!(fs::read_to_string(other).unwrap(), "old\n");
    }

    #[test]
    fn a_target_opened_during_disk_checks_rejects_the_entire_rename() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let active = root.join("main.rs");
        let other = root.join("other.rs");
        fs::write(&active, "old\n").unwrap();
        fs::write(&other, "old\n").unwrap();
        let mut workspace = Workspace::open(&active).unwrap();
        let response = plan(&mut workspace, &other);
        workspace.finish_refactor(response);
        let Some(Effect::CheckRefactor(check)) = workspace.handle_refactor_input(Input::Enter)
        else {
            panic!("confirmation");
        };
        let checked = check.run(None);
        // Model a target becoming resident after the worker checked the disk.
        let id = workspace.panes.next_document;
        workspace.panes.next_document += 1;
        workspace.panes.documents.insert(
            id,
            ParkedDocument {
                document: Document::open(&other).unwrap(),
                saving: false,
                position: Position::default(),
            },
        );
        workspace.finish_refactor_check(checked);
        assert_eq!(workspace.document.line(0), "old");
        assert!(!workspace.document.is_dirty());
        assert_eq!(workspace.panes.documents[&id].document.line(0), "old");
        assert_eq!(workspace.message, "Refactor canceled (a buffer changed)");
    }

    #[test]
    fn one_stale_disk_target_rejects_the_entire_rename() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let active = root.join("main.rs");
        let other = root.join("other.rs");
        fs::write(&active, "old\n").unwrap();
        fs::write(&other, "old\n").unwrap();
        let mut workspace = Workspace::open(&active).unwrap();
        let response = plan(&mut workspace, &other);
        workspace.finish_refactor(response);
        fs::write(&other, "changed\n").unwrap();
        let Some(Effect::CheckRefactor(check)) = workspace.handle_refactor_input(Input::Enter)
        else {
            panic!("confirmation")
        };
        workspace.finish_refactor_check(check.run(None));
        assert_eq!(workspace.document.line(0), "old");
        assert!(!workspace.document.is_dirty());
        assert_eq!(workspace.panes.documents.len(), 0);
        assert!(workspace.message.contains("changed on disk"));
    }
}
