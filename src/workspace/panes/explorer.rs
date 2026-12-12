//! The editable projection and the confirmed filesystem plan are separate:
//! text edits can never change the original identity or parent of an entry.
use super::{Document, DocumentId, DocumentView, Effect, OpenIntent, PaneId, Workspace};
use crate::{
    document::{Edit, Transaction},
    editing::{Command, Input, Operator, Target},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::Metadata,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

mod draft;
mod files;
mod follow;
mod git;
pub(crate) use git::GitMark;

const MAX_ROWS: usize = 8_192;
const MAX_DEPTH: usize = 32;
const MAX_CHANGES: usize = 128;
const FILE: char = '·';
const TRASHED: char = '×';

#[derive(Clone, PartialEq, Eq)]
struct Identity {
    dev: u64,
    ino: u64,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl From<&Metadata> for Identity {
    fn from(meta: &Metadata) -> Self {
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.len(),
            modified: (meta.mtime(), meta.mtime_nsec()),
            changed: (meta.ctime(), meta.ctime_nsec()),
        }
    }
}

#[derive(Clone)]
struct Entry {
    path: PathBuf,
    name: String,
    depth: usize,
    kind: Kind,
}

#[derive(Clone)]
enum Kind {
    Directory { expanded: bool },
    File(Identity),
    // Draft rows carry their parent path, never a path inferred from editable text.
    New(Creation),
}

#[derive(Clone, Copy)]
enum Creation {
    File,
    Directory,
}

impl Entry {
    fn marker(&self) -> char {
        match self.kind {
            Kind::Directory { expanded: true } => '▾',
            Kind::Directory { expanded: false } => '▸',
            Kind::File(_) => FILE,
            Kind::New(Creation::File) => '+',
            Kind::New(Creation::Directory) => '⊞',
        }
    }

    fn prefix(&self) -> String {
        format!("{}{} ", "  ".repeat(self.depth), self.marker())
    }

    fn prefix_len(&self) -> usize {
        self.depth * 2 + self.marker().len_utf8() + 1
    }
}

pub(super) struct Explorer {
    root: PathBuf,
    expanded: BTreeSet<PathBuf>,
    rows: Vec<Entry>,
    git: git::GitSnapshot,
    followed: Option<follow::Followed>,
}

impl Explorer {
    fn text(&self) -> String {
        self.rows
            .iter()
            .map(|row| row.prefix() + &row.name)
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[derive(Default)]
pub(super) struct Explorers {
    pub(super) items: BTreeMap<DocumentId, Explorer>,
    scan: Option<ScanOrigin>,
    following: Option<follow::Pending>,
    review: Option<Review>,
    applying: Option<Applying>,
    marking: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Origin {
    pane: PaneId,
    document: DocumentId,
    revision: u64,
}

struct ScanOrigin {
    origin: Origin,
    placement: Placement,
    row: usize,
    canceled: bool,
}

#[derive(Clone, Copy)]
enum Placement {
    Window,
    Left,
    Refresh,
    Browse,
}

#[derive(Clone)]
struct Change {
    row: usize,
    source: PathBuf,
    action: Action,
}

#[derive(Clone)]
enum Action {
    Rename(PathBuf, Identity),
    Trash(Identity),
    Create(Creation),
}

struct Applying {
    document: DocumentId,
    labels: Vec<String>,
}

struct Review {
    origin: Origin,
    changes: Vec<Change>,
    labels: Vec<String>,
    offset: usize,
}

pub struct ExplorerRequest(Job);
pub struct ExplorerReply(ResultKind);

enum Job {
    Scan {
        start: PathBuf,
        find_root: bool,
        expanded: BTreeSet<PathBuf>,
    },
    Apply {
        root: PathBuf,
        changes: Vec<Change>,
    },
    Follow {
        root: PathBuf,
        expanded: BTreeSet<PathBuf>,
    },
}

enum ResultKind {
    Scan(Result<Explorer, String>),
    Follow(Option<Explorer>),
    Apply(Applied),
}

struct Applied {
    updates: Vec<(usize, Option<Entry>)>,
    total: usize,
    failure: Option<String>,
}

impl ExplorerRequest {
    pub async fn run(self) -> ExplorerReply {
        ExplorerReply(match self.0 {
            Job::Scan {
                start,
                find_root,
                expanded,
            } => ResultKind::Scan(
                files::scan(start, find_root, expanded)
                    .await
                    .map_err(|err| err.to_string()),
            ),
            Job::Apply { root, changes } => ResultKind::Apply(files::apply(root, changes).await),
            Job::Follow { root, expanded } => {
                ResultKind::Follow(files::scan(root, false, expanded).await.ok())
            }
        })
    }
}

impl Workspace {
    pub(crate) fn item_label(&self, id: DocumentId) -> Option<String> {
        self.terminal_label(id).or_else(|| {
            if self.document_by_id(id).is_some_and(Document::is_nest_draft) {
                return Some("Nest prompt".into());
            }
            if self.document_by_id(id).is_some_and(Document::is_pi_draft) {
                return Some("Pi prompt".into());
            }
            if self.diff_placeholder(id) {
                return Some("Git diff".into());
            }
            let root = &self.panes.explorers.items.get(&id)?.root;
            Some(format!(
                "Explorer: {}",
                root.file_name()
                    .unwrap_or(root.as_os_str())
                    .to_string_lossy()
            ))
        })
    }

    pub(crate) fn is_explorer(&self, id: DocumentId) -> bool {
        self.panes.explorers.items.contains_key(&id)
    }

    pub(in crate::workspace) fn explorer_root(&self) -> Option<&Path> {
        Some(
            &self
                .panes
                .explorers
                .items
                .get(&self.active_document_id())?
                .root,
        )
    }

    pub(in crate::workspace) fn explorer_name_start(&self, line: usize) -> Option<usize> {
        let row = self
            .panes
            .explorers
            .items
            .get(&self.active_document_id())?
            .rows
            .get(line)?;
        Some(self.document.line_start(line) + row.prefix_len())
    }

    pub(crate) fn explorer_row_status(
        &self,
        id: DocumentId,
        line: usize,
        text: &str,
    ) -> Option<ExplorerRow<'_>> {
        let explorer = self.panes.explorers.items.get(&id)?;
        let entry = explorer.rows.get(line)?;
        Some(ExplorerRow {
            name: &entry.name,
            prefix: entry.prefix_len(),
            followed: explorer.followed_line() == Some(line),
            kind: match entry.kind {
                Kind::Directory { expanded } => RowKind::Directory { expanded },
                Kind::New(Creation::File) => RowKind::NewFile,
                Kind::New(Creation::Directory) => RowKind::NewDirectory,
                Kind::File(_) if is_trashed(text, entry) => RowKind::Trash,
                Kind::File(_) if text.get(entry.prefix_len()..) != Some(&entry.name) => {
                    RowKind::Rename
                }
                Kind::File(_) => RowKind::File,
            },
            git: if matches!(
                entry.kind,
                Kind::Directory { expanded: true } | Kind::New(_)
            ) {
                None
            } else {
                explorer.git.mark(&entry.path)
            },
        })
    }

    fn explorer_origin(&self) -> Origin {
        Origin {
            pane: self.active_pane(),
            document: self.active_document_id(),
            revision: self.document.revision(),
        }
    }

    pub(super) fn open_explorer(&mut self, left: bool) -> Option<Effect> {
        let placement = if left {
            Placement::Left
        } else {
            Placement::Window
        };
        let root = self
            .project_root
            .as_deref()
            .or_else(|| self.comparison_root());
        if let Some(root) = root {
            if let Some(id) = self.explorer_for_root(root) {
                self.place_explorer(id, placement);
                return None;
            }
        } else if self.is_explorer(self.active_document_id()) {
            self.place_explorer(self.active_document_id(), placement);
            return None;
        }
        let (start, find_root) = if let Some(root) = root {
            (root.to_owned(), false)
        } else if let Some(parent) = self.document.local_source_path().and_then(Path::parent) {
            (parent.to_path_buf(), true)
        } else {
            match std::env::current_dir() {
                Ok(dir) => (dir, true),
                Err(error) => {
                    self.message = format!("Cannot open explorer: {error}");
                    return None;
                }
            }
        };
        if left && find_root {
            let root = crate::project_path::checkout(&start);
            if let Some(id) = self.explorer_for_root(root.as_deref().unwrap_or(&start)) {
                self.place_explorer(id, placement);
                return None;
            }
        }
        self.start_explorer_scan(start, find_root, BTreeSet::new(), placement, 0)
    }

    fn start_explorer_scan(
        &mut self,
        start: PathBuf,
        find_root: bool,
        expanded: BTreeSet<PathBuf>,
        placement: Placement,
        row: usize,
    ) -> Option<Effect> {
        if self.panes.explorers.scan.is_some() {
            self.message = "Explorer is already loading".into();
            return None;
        }
        self.cancel_open();
        self.cancel_explorer_follow();
        self.panes.explorers.scan = Some(ScanOrigin {
            origin: self.explorer_origin(),
            placement,
            row,
            canceled: false,
        });
        Some(Effect::Explorer(ExplorerRequest(Job::Scan {
            start,
            find_root,
            expanded,
        })))
    }

    pub(in crate::workspace) fn cancel_explorer_scan(&mut self) {
        if let Some(scan) = &mut self.panes.explorers.scan {
            scan.canceled = true;
        }
    }

    fn explorer_for_root(&self, root: &Path) -> Option<DocumentId> {
        self.panes.recent.iter().copied().find(|id| {
            self.panes
                .explorers
                .items
                .get(id)
                .is_some_and(|item| item.root == root)
        })
    }

    fn left_explorer_window(&self, id: DocumentId) -> Option<PaneId> {
        // Check the tree instead of the currently drawable areas: a temporarily
        // narrow terminal can hide other windows without changing their layout.
        match &self.panes.tree {
            super::Tree::Split {
                axis: crate::editing::panes::Axis::Columns,
                first,
                ..
            } => {
                if let super::Tree::Leaf(pane) = **first
                    && self.panes.explorer_left == Some(pane)
                    && self.pane_document_id(pane) == Some(id)
                {
                    Some(pane)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn visible_explorer_sidebar(&self) -> Option<PaneId> {
        let window = self.panes.explorer_left?;
        let id = self
            .pane_document_id(window)
            .filter(|&id| self.is_explorer(id))?;
        self.left_explorer_window(id)
    }

    fn explorer_split(&self) -> Option<super::Tree> {
        (self.pane_count() < super::MAX_PANES)
            .then(|| {
                self.panes
                    .tree
                    .prepend_sidebar(self.panes.bounds, self.panes.next_pane)
            })
            .flatten()
    }

    fn place_explorer(&mut self, id: DocumentId, placement: Placement) {
        if matches!(placement, Placement::Left) {
            if let Some(window) = self.visible_explorer_sidebar() {
                self.focus_existing_pane(window);
                self.switch_window_buffer(id);
            } else if let Some(tree) = self.explorer_split() {
                self.show_document(id, Some(tree));
                self.panes.explorer_left = Some(self.active_pane());
            } else {
                self.message = "Not enough room for the explorer split".into();
            }
        } else {
            self.switch_window_buffer(id);
        }
    }

    pub fn finish_explorer(&mut self, reply: ExplorerReply) {
        match reply.0 {
            ResultKind::Scan(result) => {
                let Some(pending) = self.panes.explorers.scan.take() else {
                    return;
                };
                if pending.canceled
                    || pending.origin != self.explorer_origin()
                    || self.modal.mode() != super::Mode::Normal
                    || self.prompt.is_some()
                    || self.picker.is_some()
                    || self.panes.explorers.review.is_some()
                    || self.explorer_is_applying()
                {
                    return;
                }
                let explorer = match result {
                    Ok(explorer) => explorer,
                    Err(error) => {
                        self.message = format!("Cannot open explorer: {error}");
                        return;
                    }
                };
                if matches!(pending.placement, Placement::Browse) {
                    self.browse_explorer(explorer, pending.row);
                } else if matches!(pending.placement, Placement::Refresh) {
                    let doc = Document::from_text(&explorer.text());
                    self.replace_explorer_listing(explorer, doc, pending.row);
                } else if let Some(id) = self.explorer_for_root(&explorer.root) {
                    self.place_explorer(id, pending.placement);
                } else if matches!(pending.placement, Placement::Left)
                    && self.visible_explorer_sidebar().is_none()
                    && self.explorer_split().is_none()
                {
                    self.message = "Not enough room for the explorer split".into();
                } else {
                    let id = self.insert_scratch_buffer();
                    self.panes
                        .documents
                        .get_mut(&id)
                        .expect("new scratch exists")
                        .document = Document::from_text(&explorer.text());
                    self.panes.explorers.items.insert(id, explorer);
                    self.place_explorer(id, pending.placement);
                    self.land_explorer_cursor(0);
                }
            }
            ResultKind::Apply(applied) => self.finish_explorer_apply(applied),
            ResultKind::Follow(explorer) => self.finish_explorer_follow(explorer),
        }
    }

    pub(super) fn jump_to_followed_file(&mut self) {
        let Some(explorer) = self.panes.explorers.items.get(&self.active_document_id()) else {
            return;
        };
        if let Some(row) = explorer.followed_line() {
            self.view.desired_column = None;
            self.land_explorer_cursor(row);
        } else {
            self.message = "No highlighted file in this explorer".into();
        }
    }

    fn land_explorer_cursor(&mut self, row: usize) {
        let id = self.active_document_id();
        let listing = &self.panes.explorers.items[&id];
        let index = row.min(listing.rows.len().saturating_sub(1));
        self.view.cursor = listing.rows.get(index).map_or(0, |entry| {
            self.document.line_start(index) + entry.prefix_len()
        });
        self.prepare_active_viewport();
    }

    fn replace_explorer_listing(&mut self, explorer: Explorer, mut document: Document, row: usize) {
        let id = self.active_document_id();
        document.resume_after_revision(self.document.revision());
        self.document = document;
        self.panes.explorers.items.insert(id, explorer);
        self.view = DocumentView::default();
        for view in self
            .panes
            .views
            .values_mut()
            .filter(|view| view.document == id)
        {
            view.view = DocumentView::default();
        }
        self.land_explorer_cursor(row);
    }

    pub(in crate::workspace) fn refresh_explorer(&mut self, discard_edits: bool) -> Option<Effect> {
        if self.document.is_dirty() && !discard_edits {
            self.message = ":w review · u undo · :e! discard pending explorer edits".into();
            return None;
        }
        let explorer = self.panes.explorers.items.get(&self.active_document_id())?;
        self.start_explorer_scan(
            explorer.root.clone(),
            false,
            explorer.expanded.clone(),
            Placement::Refresh,
            self.cursor_line(),
        )
    }

    pub(in crate::workspace) fn explorer_enter(&mut self) -> Option<Effect> {
        self.modal.cancel_pending();
        let row = self.cursor_line();
        let explorer = self.panes.explorers.items.get(&self.active_document_id())?;
        let entry = explorer.rows.get(row)?;
        match entry.kind {
            Kind::Directory { .. } => {
                let mut folders = explorer.expanded.clone();
                crate::workspace::tree_listing::toggle(&mut folders, &entry.path);
                self.start_explorer_scan(
                    explorer.root.clone(),
                    false,
                    folders,
                    Placement::Browse,
                    row,
                )
            }
            Kind::New(_) => {
                self.message = "Not yet created · :w review · u undo".into();
                None
            }
            Kind::File(_) => {
                if is_trashed(&self.document.line(row), entry) {
                    self.message = "Queued for Trash · :w review · u undo".into();
                    return None;
                }
                let intent = if self.left_explorer_window(self.active_document_id())
                    == Some(self.active_pane())
                {
                    let windows: Vec<_> = self
                        .panes
                        .ids()
                        .into_iter()
                        .filter(|&id| self.diff_viewer(id).is_none())
                        .collect();
                    if windows.len() == 1
                        && let Some(comparison) = self.tab_diff_pane()
                    {
                        return self.request_open(
                            entry.path.clone(),
                            Some(crate::editing::panes::Axis::Columns),
                            OpenIntent::ExplorerFile(comparison),
                        );
                    }
                    self.panes
                        .previous
                        .filter(|id| windows.contains(id) && *id != self.active_pane())
                        .or_else(|| windows.into_iter().find(|id| *id != self.active_pane()))
                        .map_or(OpenIntent::Existing, OpenIntent::ExplorerFile)
                } else {
                    OpenIntent::Existing
                };
                self.request_open(entry.path.clone(), None, intent)
            }
        }
    }

    pub(in crate::workspace) fn explorer_accepts_edits(
        &mut self,
        transaction: &Transaction,
    ) -> bool {
        let Some(explorer) = self.panes.explorers.items.get(&self.active_document_id()) else {
            return true;
        };
        if self.panes.explorers.marking {
            return true;
        }
        for edit in &transaction.edits {
            let start = self.document.line_of(edit.range.start);
            let valid = explorer.rows.get(start).is_some_and(|row| {
                matches!(row.kind, Kind::File(_) | Kind::New(_))
                    && edit.range.start >= self.document.line_start(start) + row.prefix_len()
                    && edit.range.end <= self.document.line_end(start)
                    && !is_trashed(&self.document.line(start), row)
                    && !edit.text.chars().any(forbidden)
                    && self.document.line_end(start)
                        - self.document.line_start(start)
                        - row.prefix_len()
                        - edit.range.len()
                        + edit.text.len()
                        <= 255
            });
            if !valid {
                self.message = "Edit names only (max 255 bytes); dd queues a file for Trash".into();
                return false;
            }
        }
        true
    }

    fn mark_explorer_rows(&mut self, start: usize, count: usize) {
        let explorer = &self.panes.explorers.items[&self.active_document_id()];
        let mut edits = Vec::new();
        for (line, row) in explorer.rows.iter().enumerate().skip(start).take(count) {
            if matches!(row.kind, Kind::New(_)) {
                self.message = "Not yet created · :w review · u undo".into();
                return;
            }
            if !matches!(row.kind, Kind::File(_)) {
                self.message = "Directory deletion is not supported by the explorer".into();
                return;
            }
            if !is_trashed(&self.document.line(line), row) {
                let at = self.document.line_start(line) + row.depth * 2;
                edits.push(Edit {
                    range: at..at + FILE.len_utf8(),
                    text: TRASHED.to_string(),
                });
            }
        }
        if !edits.is_empty() {
            self.panes.explorers.marking = true;
            self.apply_edits(Transaction { edits }, self.view.cursor);
            self.panes.explorers.marking = false;
        }
    }

    pub(in crate::workspace) fn explorer_command(&mut self, command: &Command) -> bool {
        if !self.is_explorer(self.active_document_id()) {
            return false;
        }
        match command {
            Command::Operate {
                operator: Operator::Delete,
                target: Target::Lines,
                count,
                ..
            } => self.mark_explorer_rows(self.cursor_line(), *count),
            Command::Save => self.review_explorer(),
            Command::SaveQuit => {
                self.message = "Use :w to review explorer changes before closing".into()
            }
            _ => return false,
        }
        true
    }

    fn review_explorer(&mut self) {
        let explorer = &self.panes.explorers.items[&self.active_document_id()];
        match plan(explorer, &self.document) {
            Ok(changes) if changes.is_empty() => {
                self.message = "No pending explorer changes".into()
            }
            Ok(changes) => {
                let labels = changes
                    .iter()
                    .map(|change| {
                        let display = |path: &Path| {
                            path.strip_prefix(&explorer.root)
                                .unwrap_or(path)
                                .display()
                                .to_string()
                        };
                        let from = display(&change.source);
                        match &change.action {
                            Action::Create(Creation::File) => format!("New file  {from}"),
                            Action::Create(Creation::Directory) => format!("New dir   {from}/"),
                            Action::Rename(to, _) => format!("Rename  {from} → {}", display(to)),
                            Action::Trash(_) => format!("Trash   {from}"),
                        }
                    })
                    .collect();
                self.cancel_open();
                self.panes.explorers.review = Some(Review {
                    origin: self.explorer_origin(),
                    changes,
                    labels,
                    offset: 0,
                });
            }
            Err(error) => self.message = error,
        }
    }

    pub fn reviewing_explorer(&self) -> bool {
        self.panes.explorers.review.is_some()
    }

    pub(crate) fn explorer_review_fits(&self) -> bool {
        let area = self.editing_area();
        area.width >= 26 && area.height >= 6
    }

    pub(crate) fn explorer_review(&self) -> Option<(&[String], usize)> {
        let review = self.panes.explorers.review.as_ref()?;
        Some((&review.labels, review.offset))
    }

    pub(in crate::workspace) fn explorer_is_applying(&self) -> bool {
        self.panes.explorers.applying.is_some()
    }

    pub(in crate::workspace) fn explorer_review_input(&mut self, input: Input) -> Option<Effect> {
        let mut review = self.panes.explorers.review.take()?;
        match input {
            Input::Escape | Input::Control('c') | Input::Char('q') => return None,
            Input::Char('j') | Input::Down => {
                review.offset = (review.offset + 1).min(review.labels.len() - 1)
            }
            Input::Char('k') | Input::Up => review.offset = review.offset.saturating_sub(1),
            Input::Char('g') if self.explorer_origin() == review.origin => {
                self.land_explorer_cursor(review.changes[review.offset].row);
                return None;
            }
            Input::Enter if self.explorer_review_fits() => {
                if self.explorer_origin() != review.origin {
                    self.message = "Explorer apply canceled: editing context changed".into();
                    return None;
                }
                for change in &review.changes {
                    let affected = self.open_documents().any(|(id, doc)| {
                        let Some(path) = doc.path() else {
                            return false;
                        };
                        let matches = path == change.source
                            || matches!(&change.action, Action::Rename(to, _) if path == to);
                        let saving = if id == self.active_document_id() {
                            self.saving
                        } else {
                            self.panes
                                .documents
                                .get(&id)
                                .is_some_and(|slot| slot.saving)
                        };
                        matches && (doc.is_dirty() || saving || self.is_reloading(id))
                    });
                    if affected {
                        self.message = format!(
                            "Apply refused: unsaved edits or file I/O for {}",
                            change.source.display()
                        );
                        return None;
                    }
                }
                let id = self.active_document_id();
                let root = self.panes.explorers.items.get(&id)?.root.clone();
                self.panes.explorers.applying = Some(Applying {
                    document: id,
                    labels: review.labels,
                });
                self.message = "Applying explorer changes…".into();
                self.cancel_explorer_follow();
                return Some(Effect::Explorer(ExplorerRequest(Job::Apply {
                    root,
                    changes: review.changes,
                })));
            }
            _ => {}
        }
        self.panes.explorers.review = Some(review);
        None
    }

    fn finish_explorer_apply(&mut self, applied: Applied) {
        let Some(running) = self.panes.explorers.applying.take() else {
            return;
        };
        if running.document != self.active_document_id() {
            return;
        }
        let done = applied.updates.len();
        if done > 0 {
            let id = self.active_document_id();
            let cursor = self.cursor_line();
            let mut explorer = self
                .panes
                .explorers
                .items
                .remove(&id)
                .expect("applying explorer exists");
            explorer.followed = None;
            let mut updates: BTreeMap<_, _> = applied.updates.into_iter().collect();
            let mut draft = Vec::new();
            explorer.rows = explorer
                .rows
                .into_iter()
                .enumerate()
                .filter_map(|(line, row)| {
                    if let Some(new) = updates.remove(&line) {
                        if let Some(new) = new {
                            draft.push(new.prefix() + &new.name);
                            return Some(new);
                        }
                        None
                    } else {
                        draft.push(self.document.line(line));
                        Some(row)
                    }
                })
                .collect();
            let doc = explorer.project_draft(draft);
            self.replace_explorer_listing(explorer, doc, cursor);
        }
        if let Some(error) = &applied.failure
            && done > 0
        {
            let mut rows = vec![
                format!("Stopped after {done}/{}: {error}", applied.total),
                String::new(),
            ];
            rows.extend(
                running
                    .labels
                    .into_iter()
                    .enumerate()
                    .map(|(index, label)| {
                        let status = if index < done {
                            "Applied"
                        } else {
                            "Not confirmed"
                        };
                        format!("{status}: {label}")
                    }),
            );
            self.show_explorer_result(rows);
        }
        self.message = applied.failure.map_or_else(
            || format!("Applied {done} explorer changes"),
            |error| format!("Applied {done}/{}; stopped: {error}", applied.total),
        );
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ExplorerRow<'a> {
    pub name: &'a str,
    pub prefix: usize,
    pub followed: bool,
    pub kind: RowKind,
    pub git: Option<GitMark>,
}

#[derive(Clone, Copy)]
pub(crate) enum RowKind {
    Directory { expanded: bool },
    File,
    NewFile,
    NewDirectory,
    Rename,
    Trash,
}

fn forbidden(ch: char) -> bool {
    ch.is_control() || matches!(ch, '/' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn is_trashed(line: &str, entry: &Entry) -> bool {
    line.get(entry.depth * 2..)
        .is_some_and(|tail| tail.starts_with(TRASHED))
}

fn plan(explorer: &Explorer, doc: &Document) -> Result<Vec<Change>, String> {
    let mut changes = Vec::new();
    for (index, row) in explorer.rows.iter().enumerate() {
        let line = doc.line(index);
        let name = line
            .get(row.prefix_len()..)
            .ok_or("Invalid explorer listing")?;
        let (source, action) = match &row.kind {
            Kind::Directory { .. } => continue,
            Kind::File(identity) if is_trashed(&line, row) => {
                (row.path.clone(), Action::Trash(identity.clone()))
            }
            Kind::File(_) if name == row.name => continue,
            _ if name.is_empty()
                || name == "."
                || name == ".."
                || name.eq_ignore_ascii_case(".git")
                || name.chars().any(forbidden)
                || name.len() > 255 =>
            {
                return Err(format!(
                    "Invalid name on explorer row {} · edit or u undo",
                    index + 1
                ));
            }
            Kind::New(kind) => (row.path.join(name), Action::Create(*kind)),
            Kind::File(identity) => (
                row.path.clone(),
                Action::Rename(row.path.with_file_name(name), identity.clone()),
            ),
        };
        if changes.len() == MAX_CHANGES {
            return Err(format!("Review at most {MAX_CHANGES} changes at a time"));
        }
        changes.push(Change {
            row: index,
            source,
            action,
        });
    }
    Ok(changes)
}
