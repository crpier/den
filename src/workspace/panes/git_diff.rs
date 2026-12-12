//! A comparison attached to a window. The working side is an ordinary buffer.
use super::{DocumentId, Effect, OpenIntent, PaneArea, PaneId, Position, Workspace};
use crate::workspace::modal_target::{EditSession, ModalTarget};

mod input;
mod layout;
mod text;
use crate::{
    editing::{
        Command, Mode,
        panes::{DiffColumns, DiffStage, Direction, GitDiffOptions, PaneCommand},
    },
    workspace::{
        InputOwner, Routing,
        coverage::{Scope, diff::Visit},
        git::viewer::{Change, DiffData, DiffReply, DiffRequest, LineCounts, ReviewSpec},
        tree_listing,
    },
};
use input::is_global_diff_command;
use layout::{ChangeIndex, ChangedSide};
pub(crate) use layout::{Changes, WorkingLayout, WorkingRow};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
};
pub(crate) use text::{PatchKind, PatchText, review_gutter};

#[derive(Default)]
pub(super) struct Diffs {
    pub(super) items: BTreeMap<PaneId, DiffViewer>,
    pub(super) placeholders: BTreeSet<DocumentId>,
    pending: Option<Pending>,
    serial: u64,
}

#[derive(Clone)]
struct Restore {
    document: DocumentId,
    position: Position,
}

struct Pending {
    serial: u64,
    pane: PaneId,
    document: DocumentId,
    revision: u64,
    revisions: BTreeMap<PathBuf, (DocumentId, u64)>,
    inspection: bool,
    kind: Load,
}

enum Load {
    Open(GitDiffOptions),
    Refresh(GitDiffOptions),
    Review {
        spec: ReviewSpec,
        reuse: bool,
        target: Option<(PathBuf, Visit)>,
    },
    RefreshList {
        automatic: bool,
    },
    Conflict(DiffStage),
    ShowTree(GitDiffOptions),
    Select {
        from_tree: bool,
    },
    Live,
}

pub(crate) struct DiffViewer {
    pub(crate) editable: bool,
    pub(crate) compared_revision: Option<u64>,
    refresh_list: bool,
    inspection: bool,
    document: DocumentId,
    options: GitDiffOptions,
    pub(crate) data: DiffData,
    restore: Option<Restore>,
    expanded: BTreeSet<PathBuf>,
    pub(crate) tree_rows: Vec<TreeRow>,
    pub(crate) tree: Box<ModalTarget>,
    pub(crate) tree_focus: bool,
    pub(crate) snapshot: Option<Box<PatchText>>,
    change_index: ChangeIndex,
}

pub(crate) struct TreeRow {
    pub(crate) path: PathBuf,
    pub(crate) depth: usize,
    pub(crate) change: Option<Change>,
    pub(crate) expanded: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TreeRowKind {
    File,
    Directory,
}

#[derive(PartialEq, Eq)]
struct TreeLocation {
    path: PathBuf,
    kind: TreeRowKind,
}

impl TreeRow {
    fn kind(&self) -> TreeRowKind {
        if self.change.is_some() {
            TreeRowKind::File
        } else {
            TreeRowKind::Directory
        }
    }

    fn location(&self) -> TreeLocation {
        TreeLocation {
            path: self.path.clone(),
            kind: self.kind(),
        }
    }
}

impl TreeRow {
    pub(crate) fn name(&self) -> std::borrow::Cow<'_, str> {
        self.path
            .file_name()
            .unwrap_or(self.path.as_os_str())
            .to_string_lossy()
    }
}

impl DiffViewer {
    fn new(
        data: DiffData,
        options: GitDiffOptions,
        restore: Option<Restore>,
        document: DocumentId,
        editable: bool,
    ) -> Self {
        let mut viewer = Self {
            editable,
            compared_revision: None,
            refresh_list: false,
            inspection: false,
            document,
            data,
            options,
            restore,
            expanded: BTreeSet::new(),
            tree_rows: Vec::new(),
            tree: Box::new(text::generated("", 0, document)),
            tree_focus: false,
            snapshot: None,
            change_index: ChangeIndex::default(),
        };
        viewer.reveal_selected();
        viewer
    }

    pub(crate) fn layout(&self, width: u16) -> (u16, bool) {
        let tree = if self.options.tree && width >= 24 {
            (width / 3).clamp(12, 34)
        } else {
            0
        };
        let comparison = width.saturating_sub(tree + u16::from(tree != 0));
        let split = match self.options.columns {
            DiffColumns::Auto => comparison >= 104,
            DiffColumns::Unified => false,
            DiffColumns::SideBySide => comparison >= 17,
        };
        (tree, split)
    }

    fn refresh_path(&self) -> Option<PathBuf> {
        // Snapshots have no live editor buffer to schedule a follow-up diff.
        self.data
            .selected
            .as_ref()
            .filter(|_| !self.editable)
            .map(|file| file.path.clone())
    }

    pub(crate) fn review_spec(&self) -> ReviewSpec {
        self.data.spec.clone()
    }

    fn matches_review(&self, root: &Path, spec: &ReviewSpec) -> bool {
        self.data.root == root && self.data.spec == *spec
    }

    pub(super) fn document_id(&self) -> DocumentId {
        self.document
    }

    pub(crate) fn working_area(&self, area: PaneArea) -> PaneArea {
        let (tree, split) = self.layout(area.width);
        let mut start = tree + u16::from(tree != 0);
        if split {
            start += (area.width - start - 1) / 2 + 1;
        }
        let header = u16::from(area.height > 1);
        PaneArea {
            x: area.x + start,
            y: area.y + header,
            width: area.width - start,
            height: area.height - header,
        }
    }

    pub(crate) fn working_layout(
        &self,
        document: &crate::document::Document,
        view: &super::DocumentView,
        viewport: &super::Viewport,
        pane_width: u16,
    ) -> WorkingLayout {
        if self.compared_revision == Some(document.revision()) {
            self.changes()
                .working_layout(document, view, viewport, self.layout(pane_width).1)
        } else {
            // While an edit is being compared, stale patch coordinates must
            // not insert virtual rows into the new editor viewport.
            Changes::EMPTY.working_layout(document, view, viewport, false)
        }
    }

    pub(crate) fn tree_name<'a>(&self, row: &'a TreeRow) -> std::borrow::Cow<'a, str> {
        if self.options.all {
            row.path
                .strip_prefix(&self.data.root)
                .unwrap_or(&row.path)
                .to_string_lossy()
        } else {
            row.name()
        }
    }

    pub(crate) fn tree_label<'a>(&self, row: &'a TreeRow) -> std::borrow::Cow<'a, str> {
        let name = self.tree_name(row);
        if row.change == Some(Change::Renamed)
            && let Some(old) = self.data.renames.get(&row.path)
        {
            let old = old.strip_prefix(&self.data.root).unwrap_or(old);
            format!("{} → {name}", old.to_string_lossy()).into()
        } else {
            name
        }
    }

    fn reveal_selected(&mut self) {
        let selected = self.data.selected.as_ref().map(|item| item.path.clone());
        if !self.options.all
            && let Some(path) = &selected
        {
            self.expanded.extend(
                path.ancestors()
                    .skip(1)
                    .take_while(|dir| *dir != self.data.root)
                    .map(Path::to_path_buf),
            );
        }
        self.rebuild_tree(
            selected
                .map(|path| TreeLocation {
                    path,
                    kind: TreeRowKind::File,
                })
                .as_ref(),
            None,
        );
    }

    fn row_index(&self, location: &TreeLocation) -> Option<usize> {
        self.tree_rows
            .iter()
            .position(|row| row.path == location.path && row.kind() == location.kind)
    }

    fn rebuild_tree(&mut self, select: Option<&TreeLocation>, fallback: Option<&TreeLocation>) {
        let old_row = self.tree.cursor_line();
        let old_location = self.tree_rows.get(old_row).map(TreeRow::location);
        let old_column = self.tree.view.cursor - self.tree.document.line_start(old_row);
        if self.options.all {
            self.tree_rows = self
                .data
                .changes
                .iter()
                .map(|(path, &change)| TreeRow {
                    path: path.clone(),
                    change: Some(change),
                    depth: 0,
                    expanded: false,
                })
                .collect();
        } else {
            self.rebuild_hierarchy();
        }
        let row = select
            .and_then(|location| self.row_index(location))
            .or_else(|| fallback.and_then(|location| self.row_index(location)))
            .unwrap_or(0);
        let mut labels = String::new();
        for (index, row) in self.tree_rows.iter().enumerate() {
            if index != 0 {
                labels.push('\n');
            }
            labels.extend(
                self.tree_label(row)
                    .chars()
                    .map(|ch| if ch.is_control() { '�' } else { ch }),
            );
        }
        let same_path = old_location == self.tree_rows.get(row).map(TreeRow::location);
        if self.tree.document.len() != labels.len()
            || self.tree.document.slice(0..labels.len()) != labels
        {
            self.tree.dismiss_local_search();
            let id = self.tree.window.document.wrapping_add(1);
            let mut replacement = text::generated(&labels, self.tree.window.pane, id);
            replacement.view.top_line = self.tree.view.top_line;
            replacement.view.left_column = self.tree.view.left_column;
            replacement.view.keep_search_query_from(&mut self.tree.view);
            *self.tree = replacement;
        } else if old_row == row && same_path {
            return;
        }
        let column = if same_path { old_column } else { 0 };
        text::land(&mut self.tree, row, column);
    }

    fn rebuild_hierarchy(&mut self) {
        let mut paths: Vec<_> = self.data.changes.iter().collect();
        paths.sort_unstable_by(|(a, _), (b, _)| tree_listing::compare_paths(a, b));
        self.tree_rows.clear();
        let mut seen = BTreeSet::new();
        for (path, &change) in paths {
            let parents: Vec<_> = path
                .ancestors()
                .skip(1)
                .take_while(|dir| *dir != self.data.root)
                .collect();
            let mut blocked = false;
            for (depth, dir) in parents.iter().rev().enumerate() {
                let expanded = self.expanded.contains(*dir);
                if seen.insert(*dir) {
                    self.tree_rows.push(TreeRow {
                        path: dir.to_path_buf(),
                        depth,
                        change: None,
                        expanded,
                    });
                }
                if !expanded {
                    blocked = true;
                    break;
                }
            }
            if !blocked {
                self.tree_rows.push(TreeRow {
                    path: path.clone(),
                    depth: parents.len(),
                    change: Some(change),
                    expanded: false,
                });
            }
        }
    }

    fn changed_file(&self, backward: bool, count: usize) -> Option<&Path> {
        let Some(current) = self.data.selected.as_ref().map(|file| &file.path) else {
            let index = if backward {
                self.tree_rows.len().checked_sub(count)?
            } else {
                count.checked_sub(1)?
            };
            return Some(&self.tree_rows.get(index)?.path);
        };
        let index = self.tree_rows.partition_point(|row| row.path < *current);
        let next = if backward {
            index.checked_sub(count)?
        } else {
            let skip_current = self
                .tree_rows
                .get(index)
                .is_some_and(|row| row.path == *current);
            index.checked_add(count - usize::from(!skip_current))?
        };
        Some(&self.tree_rows.get(next)?.path)
    }

    pub(crate) fn hunks(&self) -> &[Arc<crate::workspace::DiffHunk>] {
        self.data
            .selected
            .as_ref()
            .and_then(|selected| selected.hunks.as_deref().ok())
            .unwrap_or_default()
    }

    pub(crate) fn changes(&self) -> Changes<'_> {
        self.change_index.with(self.hunks())
    }

    pub(crate) fn pinned_hunk_start(
        &self,
        number: usize,
        hunk: &Arc<crate::workspace::DiffHunk>,
    ) -> Option<usize> {
        let at = number.checked_sub(1)?;
        Arc::ptr_eq(self.hunks().get(at)?, hunk).then(|| self.changes().first(at))
    }

    pub(crate) fn tree_row(&self) -> usize {
        self.tree.cursor_line()
    }

    pub(crate) fn tree_label_columns(&self, row: &TreeRow, width: u16) -> (u16, u16, u16) {
        let indent = (row.depth.saturating_mul(2)).min(usize::from(width.saturating_sub(6))) as u16;
        let available = width.saturating_sub(indent + 4);
        let counts = self
            .data
            .counts
            .get(&row.path)
            .filter(|_| row.change.is_some());
        let count_width = counts.map_or(0, |c| {
            (c.added.max(1).ilog10() + c.removed.max(1).ilog10() + 6) as u16
        });
        let counts = if count_width > 0 && available.saturating_sub(count_width) >= 8 {
            count_width
        } else {
            0
        };
        (indent + 2, available - counts, counts)
    }

    pub(crate) fn snapshot_splits(&self, width: u16) -> bool {
        let (_, split) = self.layout(width);
        // Auto keeps mixed hunks compact. An explicit split paints each
        // changed row on its own side, preserving the patch's line order.
        split
            && (self.options.columns == DiffColumns::SideBySide
                || !self.change_index.has_replacements)
    }

    fn tree_visible(&self, area: PaneArea) -> bool {
        area.height >= 2 && self.layout(area.width).0 != 0
    }

    fn prepare_text(&mut self, pane: PaneId, area: PaneArea) {
        let (tree, _) = self.layout(area.width);
        self.tree.window.pane = pane;
        if self.tree_visible(area) {
            let width = self
                .tree_rows
                .get(self.tree_row())
                .map_or(tree, |row| self.tree_label_columns(row, tree).1);
            text::resize(&mut self.tree, width, area.height.saturating_sub(1));
        }
        let width = area.width.saturating_sub(tree + u16::from(tree != 0));
        let width = if self.snapshot_splits(area.width) {
            (width - 1) / 2
        } else {
            width
        };
        if let Some(snapshot) = &mut self.snapshot {
            snapshot.buffer.window.pane = pane;
            text::resize(
                &mut snapshot.buffer,
                width - review_gutter(width),
                area.height.saturating_sub(u16::from(area.height > 1)),
            );
        }
    }

    pub(super) fn text_target(&self) -> Option<&ModalTarget> {
        if self.tree_focus {
            Some(&self.tree)
        } else {
            self.snapshot.as_ref().map(|patch| &patch.buffer)
        }
    }

    fn owns_pending_text_input(&self) -> bool {
        self.text_target().is_some_and(|target| {
            !target.modal.is_idle_normal() || target.direct_search_feedback().is_some()
        })
    }

    pub(crate) fn snapshot_position(&self) -> (usize, usize) {
        self.snapshot
            .as_ref()
            .map_or((0, 0), |patch| patch.position())
    }

    fn rebuild_patch_layout(&mut self, pane: PaneId) {
        self.change_index = ChangeIndex::new(self.hunks());
        self.snapshot = if self.editable {
            None
        } else {
            Some(Box::new(PatchText::new(
                self.hunks(),
                true,
                pane,
                self.document,
            )))
        };
    }
}

fn same_change(
    a: &crate::workspace::git::viewer::DiffHunk,
    b: &crate::workspace::git::viewer::DiffHunk,
) -> bool {
    let rows = |a: &[crate::workspace::git::viewer::DiffLine],
                b: &[crate::workspace::git::viewer::DiffLine]| {
        a.len() == b.len()
            && a.iter()
                .zip(b)
                .all(|(a, b)| a.text == b.text && a.no_newline == b.no_newline)
    };
    rows(&a.old, &b.old) && rows(&a.new, &b.new)
}

impl super::Panes {
    pub(in crate::workspace) fn comparison(
        &self,
        pane: PaneId,
        document: DocumentId,
    ) -> Option<&DiffViewer> {
        let viewer = self.diffs.items.get(&pane)?;
        (document == viewer.document).then_some(viewer)
    }
}

impl Workspace {
    pub(crate) fn diff_viewer(&self, pane: PaneId) -> Option<&DiffViewer> {
        self.panes.comparison(pane, self.pane_document_id(pane)?)
    }

    pub(crate) fn diff_tool_focus(&self) -> bool {
        self.diff_viewer(self.active_pane())
            .is_some_and(|viewer| !viewer.editable || viewer.tree_focus)
    }

    pub fn diff_tree_loading(&self) -> bool {
        self.panes.diffs.pending.as_ref().is_some_and(|pending| {
            pending.pane == self.active_pane()
                && matches!(
                    pending.kind,
                    Load::RefreshList { automatic: false }
                        | Load::Review { .. }
                        | Load::Conflict(_)
                        | Load::ShowTree(_)
                        | Load::Select { .. }
                )
        })
    }

    pub fn guarded_diff_reply(&self, reply: &DiffReply) -> bool {
        self.diff_tree_loading()
            && self
                .panes
                .diffs
                .pending
                .as_ref()
                .is_some_and(|pending| pending.serial == reply.serial)
    }

    pub(crate) fn diff_tree_visible(&self) -> bool {
        self.diff_viewer(self.active_pane())
            .is_some_and(|viewer| viewer.tree_visible(self.active_pane_area()))
    }

    pub(crate) fn diff_tree_selected_path(&self) -> Option<&Path> {
        let viewer = self.diff_viewer(self.active_pane())?;
        let path = &viewer.tree_rows.get(viewer.tree_row())?.path;
        Some(path.strip_prefix(&viewer.data.root).unwrap_or(path))
    }

    pub(crate) fn diff_tree_focused(&self) -> bool {
        !self.quickfix_focused()
            && self
                .diff_viewer(self.active_pane())
                .is_some_and(|viewer| viewer.tree_focus)
    }

    pub(super) fn prepare_diff_text(&mut self, pane: PaneId, area: PaneArea) {
        if let Some(viewer) = self.panes.diffs.items.get_mut(&pane) {
            viewer.prepare_text(pane, area);
            let suspended = !viewer.tree_visible(area);
            let mut session = EditSession::new(
                &mut self.registers,
                &mut self.macro_slots,
                &mut self.usage.delta,
            );
            viewer
                .tree
                .set_local_search_preview_suspended(suspended, &mut session);
        }
        if pane == self.active_pane() {
            let tree = self
                .diff_viewer(pane)
                .map_or(0, |viewer| viewer.layout(area.width).0);
            let width = area.width.saturating_sub(tree + u16::from(tree != 0));
            if let Some(reader) = self
                .preview
                .as_mut()
                .and_then(|preview| preview.comparison.as_mut())
            {
                text::resize(
                    &mut reader.buffer,
                    width - review_gutter(width),
                    area.height.saturating_sub(u16::from(area.height > 1)),
                );
            }
        }
    }

    pub(super) fn diff_keeps_buffer(&self, id: DocumentId) -> bool {
        self.panes.diffs.items.values().any(|viewer| {
            viewer
                .restore
                .as_ref()
                .is_some_and(|restore| restore.document == id)
        })
    }

    pub(super) fn start_git_diff(&mut self, options: GitDiffOptions) -> Option<Effect> {
        let existing = self.diff_viewer(self.active_pane());
        let path = self.document.path().map(Path::to_path_buf).or_else(|| {
            existing?
                .data
                .selected
                .as_ref()
                .map(|selected| selected.path.clone())
        });
        if !options.all && path.is_none() {
            self.message = "Git diff needs a local file".into();
            return None;
        }
        let start = self
            .project_facts()
            .git_comparison_start(options.all)?
            .to_owned();
        let kind = if options.here && existing.is_some() {
            Load::Refresh(options)
        } else {
            if !options.here && !self.can_add_tab() {
                return None;
            }
            Load::Open(options)
        };
        Some(self.diff_request(start, path, options.tree, options.all, kind))
    }

    pub(in crate::workspace) fn show_review_diff(
        &mut self,
        root: PathBuf,
        spec: ReviewSpec,
        target: Option<(PathBuf, Visit)>,
    ) -> Option<Effect> {
        let preferred = if target.is_none() {
            self.fence_coverage();
            self.review_activation_path(&root, &spec)
                .map(Path::to_path_buf)
        } else {
            None
        };
        let reuse = self.focus_matching_review(&root, &spec);
        if reuse && self.quickfix_focused() {
            self.leave_quickfix_window();
        }
        if reuse
            && target.is_none()
            && self
                .diff_viewer(self.active_pane())
                .is_some_and(|viewer| viewer.options.all && viewer.options.tree)
            && (preferred.is_none()
                || self.review_selected_path() == self.review_activation_path(&root, &spec))
        {
            self.dismiss_comparison_hunk();
            let pane = self.active_pane();
            if let Some(viewer) = self.panes.diffs.items.get_mut(&pane) {
                viewer.tree_focus = false;
            }
            self.refresh_review_diff(&root, &spec);
            self.prepare_active_viewport();
            return None;
        }
        if !reuse && !self.can_add_tab() {
            return None;
        }
        let first_changed = target.is_none() && preferred.is_none();
        let path = match &target {
            Some((path, _)) => Some(path.clone()),
            None => preferred.or_else(|| self.document.path().map(Path::to_path_buf)),
        };
        Some(self.diff_request(
            root,
            path,
            true,
            first_changed,
            Load::Review {
                spec,
                reuse,
                target,
            },
        ))
    }

    fn review_selected_path(&self) -> Option<&Path> {
        let file = self
            .diff_viewer(self.active_pane())?
            .data
            .selected
            .as_ref()?;
        Some(&file.path)
    }

    fn review_activation_path(&self, root: &Path, spec: &ReviewSpec) -> Option<&Path> {
        let set = self.active_coverage()?;
        if set.root != root || !matches!(&set.scope, Scope::Diff(active) if active == spec) {
            return None;
        }
        let eligible = |path: &Path| {
            set.files.contains_key(path)
                && !path
                    .ancestors()
                    .any(|ancestor| set.excluded.contains(ancestor))
        };
        self.review_selected_path()
            .or_else(|| self.document.path())
            .filter(|path| eligible(path))
            .or_else(|| {
                set.files
                    .keys()
                    .map(PathBuf::as_path)
                    .find(|path| eligible(path))
            })
    }

    fn focus_matching_review(&mut self, root: &Path, spec: &ReviewSpec) -> bool {
        let matches = |viewer: &DiffViewer| viewer.matches_review(root, spec);
        let active = self.active_pane();
        let pane = std::iter::once(active)
            .chain(self.panes.ids())
            .find(|&pane| self.diff_viewer(pane).is_some_and(matches));
        if let Some(pane) = pane {
            if pane != active {
                self.focus_existing_pane(pane);
            }
            return true;
        }
        // The comparison belongs to its pane, not to the shared file buffer.
        let parked = self
            .panes
            .diffs
            .items
            .keys()
            .copied()
            .find(|&pane| self.diff_viewer(pane).is_some_and(matches));
        parked.is_some_and(|pane| self.focus_pane_in_parked_tab(pane))
    }

    pub(in crate::workspace) fn refresh_review_diff(&mut self, root: &Path, spec: &ReviewSpec) {
        for viewer in self.panes.diffs.items.values_mut() {
            if viewer.matches_review(root, spec) {
                if viewer.options.all || viewer.options.tree || !viewer.editable {
                    viewer.refresh_list = true;
                } else {
                    viewer.compared_revision = None;
                }
            }
        }
    }

    pub(in crate::workspace) fn cancel_diff_request(&mut self) {
        self.panes.diffs.pending = None;
    }

    fn diff_request(
        &mut self,
        start: PathBuf,
        path: Option<PathBuf>,
        tree: bool,
        first_changed: bool,
        kind: Load,
    ) -> Effect {
        self.cancel_open();
        Effect::GitDiff(self.diff_job(self.active_pane(), start, path, tree, first_changed, kind))
    }

    fn diff_job(
        &mut self,
        pane: PaneId,
        start: PathBuf,
        path: Option<PathBuf>,
        tree: bool,
        first_changed: bool,
        kind: Load,
    ) -> DiffRequest {
        let serial = self.panes.diffs.serial + 1;
        self.panes.diffs.serial = serial;
        let document = self.pane_document_id(pane).expect("diff window exists");
        let revision = self
            .document_by_id(document)
            .expect("window has a buffer")
            .revision();
        let viewer = self.diff_viewer(pane);
        let spec = match &kind {
            Load::Open(options) | Load::Refresh(options) if options.staged => ReviewSpec::Staged,
            Load::Open(_) | Load::Refresh(_) => ReviewSpec::Unstaged,
            Load::Review { spec, .. } => spec.clone(),
            _ => viewer.map_or(ReviewSpec::Unstaged, DiffViewer::review_spec),
        };
        let inspection = match kind {
            Load::Open(_) | Load::Refresh(_) => false,
            Load::Review { .. } => true,
            _ => viewer.is_some_and(|viewer| viewer.inspection),
        };
        let mut revisions = BTreeMap::new();
        let buffers = self
            .open_documents()
            .filter(|_| spec == ReviewSpec::Unstaged)
            .filter_map(|(id, doc)| {
                let path = doc.path()?;
                revisions.insert(path.to_owned(), (id, doc.revision()));
                Some((path.to_owned(), doc.snapshot()))
            })
            .collect();
        let rename_from = if matches!(kind, Load::Select { .. } | Load::Live) {
            path.as_ref()
                .and_then(|path| viewer?.data.renames.get(path))
                .cloned()
        } else {
            None
        };
        let stage = match kind {
            Load::Conflict(stage) => stage,
            Load::ShowTree(_) | Load::Refresh(_) | Load::RefreshList { .. } => viewer
                .and_then(|viewer| viewer.data.selected.as_ref()?.conflict)
                .map_or(DiffStage::Ours, |side| side.stage),
            _ => DiffStage::Ours,
        };
        let list_refresh = matches!(kind, Load::RefreshList { .. });
        if list_refresh && let Some(viewer) = self.panes.diffs.items.get_mut(&pane) {
            viewer.refresh_list = false;
        }
        self.panes.diffs.pending = Some(Pending {
            serial,
            pane,
            document,
            revision,
            revisions,
            inspection,
            kind,
        });
        DiffRequest {
            serial,
            start,
            path,
            tree,
            first_changed,
            rename_from,
            stage,
            spec,
            read_only: list_refresh,
            buffers,
        }
    }

    pub fn next_git_diff_update(&mut self) -> Option<DiffRequest> {
        if self.panes.diffs.items.is_empty() || self.panes.diffs.pending.is_some() {
            return None;
        }
        self.panes.areas().into_iter().find_map(|(pane, _)| {
            let viewer = self.diff_viewer(pane)?;
            if viewer.owns_pending_text_input() {
                return None;
            }
            if viewer.refresh_list {
                let root = viewer.data.root.clone();
                let path = viewer.refresh_path();
                return Some(self.diff_job(
                    pane,
                    root,
                    path,
                    true,
                    false,
                    Load::RefreshList { automatic: true },
                ));
            }
            if !viewer.editable {
                return None;
            }
            let document = self.document_by_id(viewer.document)?;
            if viewer.compared_revision == Some(document.revision()) {
                return None;
            }
            let start = viewer.data.root.clone();
            let path = document.path()?.to_owned();
            Some(self.diff_job(pane, start, Some(path), false, false, Load::Live))
        })
    }

    /// Queue a rescan for each visible or parked comparison. Never preempt a
    /// user-initiated file jump, prompt or guarded load on focus return.
    pub fn refresh_git_diffs(&mut self) {
        if self.panes.diffs.pending.as_ref().is_some_and(|job| {
            matches!(job.kind, Load::Live | Load::RefreshList { automatic: true })
        }) {
            self.cancel_diff_request();
        }
        for diff in self.panes.diffs.items.values_mut() {
            diff.refresh_list = diff.options.tree || diff.options.all || diff.inspection;
            diff.compared_revision = None;
        }
    }

    pub fn finish_git_diff(&mut self, reply: DiffReply) {
        let Some(pending) = self
            .panes
            .diffs
            .pending
            .as_ref()
            .filter(|p| p.serial == reply.serial)
        else {
            return;
        };
        let live = matches!(pending.kind, Load::Live);
        let automatic = matches!(pending.kind, Load::RefreshList { automatic: true });
        let may_land = live || automatic || {
            let owner = self.input_owner();
            owner.uses_window_modal()
                // Unlike a guarded picker open, a diff load does not retain
                // a picker or prompt as part of its handoff.
                || owner == InputOwner::DiffLoad && self.picker.is_none() && self.prompt.is_none()
        };
        let pending = self
            .panes
            .diffs
            .pending
            .take()
            .expect("matching diff request");
        if self.pane_document_id(pending.pane) != Some(pending.document)
            || self
                .document_by_id(pending.document)
                .is_none_or(|doc| doc.revision() != pending.revision)
            || !may_land
            || !live
                && !automatic
                && (self.active_pane() != pending.pane || self.modal.mode() != Mode::Normal)
        {
            return;
        }
        if (live || automatic)
            && let Some(viewer) = self.panes.diffs.items.get_mut(&pending.pane)
            && viewer.owns_pending_text_input()
        {
            // Rebuilding the target could discard a search, selection or
            // rejected insert body and reinterpret its remaining keys.
            viewer.refresh_list |= automatic;
            return;
        }
        let mut data = match reply.result {
            Ok(data) => data,
            Err(error) => {
                if live {
                    if let Some(viewer) = self.panes.diffs.items.get_mut(&pending.pane) {
                        viewer.compared_revision = Some(pending.revision);
                        if let Some(file) = &mut viewer.data.selected {
                            file.hunks = Err(error);
                        }
                        viewer.rebuild_patch_layout(pending.pane);
                    }
                } else if matches!(pending.kind, Load::RefreshList { .. }) {
                    if !automatic {
                        self.message = format!("Cannot refresh changed files: {error}");
                    }
                } else {
                    self.message = format!("Cannot open Git diff: {error}");
                }
                return;
            }
        };
        if matches!(pending.kind, Load::RefreshList { .. }) {
            self.finish_diff_list_refresh(pending, data);
            return;
        }
        if live {
            let Some(viewer) = self.panes.diffs.items.get_mut(&pending.pane) else {
                return;
            };
            if (viewer.options.tree || viewer.options.all)
                && let Some(selected) = &data.selected
            {
                viewer.data.counts.remove(&selected.path);
                if selected.conflict.is_some() {
                    viewer
                        .data
                        .changes
                        .insert(selected.path.clone(), Change::Conflict);
                } else if let Ok(hunks) = &selected.hunks {
                    if hunks.is_empty() && selected.tracked && selected.rename_from.is_none() {
                        viewer.data.changes.remove(&selected.path);
                    } else {
                        let change = if selected.rename_from.is_some() {
                            Change::Renamed
                        } else if selected.tracked {
                            Change::Modified
                        } else {
                            Change::Added
                        };
                        viewer.data.changes.insert(selected.path.clone(), change);
                        viewer
                            .data
                            .counts
                            .insert(selected.path.clone(), LineCounts::from_hunks(hunks));
                    }
                }
            }
            if let Some(selected) = data
                .selected
                .as_mut()
                .filter(|file| file.conflict.is_some())
            {
                // A background reply cannot replace a live editing window with a snapshot.
                selected.conflict = None;
                selected.hunks =
                    Err("Unresolved conflict; reopen the diff to inspect index stages".into());
            }
            let cursor = viewer
                .tree_rows
                .get(viewer.tree_row())
                .map(TreeRow::location);
            viewer.data.selected = data.selected;
            viewer.rebuild_patch_layout(pending.pane);
            viewer.compared_revision = Some(pending.revision);
            viewer.rebuild_tree(cursor.as_ref(), None);
            return;
        }
        if let Load::Select { from_tree } = pending.kind
            && !self.diff_viewer(pending.pane).is_some_and(|viewer| {
                let Some(selected) = &data.selected else {
                    return false;
                };
                if from_tree {
                    viewer.tree_focus
                        && self.diff_tree_visible()
                        && viewer.tree_rows.get(viewer.tree_row()).is_some_and(|row| {
                            row.kind() == TreeRowKind::File && selected.path == row.path
                        })
                } else {
                    viewer.options.all
                        && !viewer.tree_focus
                        && viewer.data.changes.contains_key(&selected.path)
                }
            })
        {
            return;
        }
        let selected = data.selected.as_ref();
        if matches!(pending.kind, Load::Conflict(_))
            && selected.is_none_or(|file| file.conflict.is_none())
        {
            self.message = "Conflict stages changed; reload the comparison".into();
            return;
        }
        if let Some(file) = selected
            && file.conflict.is_some()
            && pending
                .revisions
                .get(&file.path)
                .is_some_and(|&(id, revision)| {
                    self.document_by_id(id).is_none_or(|doc| {
                        doc.revision() != revision || doc.path() != Some(&file.path)
                    })
                })
        {
            self.message = "Working buffer changed; reopen the conflict comparison".into();
            return;
        }
        if let Load::Review {
            target: Some((path, visit)),
            ..
        } = &pending.kind
            && !selected.is_some_and(|file| {
                file.path == *path
                    && file.hunks.as_ref().is_ok_and(|hunks| {
                        let counts = LineCounts::from_hunks(hunks);
                        visit.ordinal() < counts.added + counts.removed
                    })
                    && pending.revisions.get(path).is_none_or(|&(id, revision)| {
                        self.document_by_id(id).is_some_and(|doc| {
                            doc.revision() == revision && doc.path() == Some(path)
                        })
                    })
            })
        {
            self.message = "That Git review region changed; refresh the exploration".into();
            return;
        }
        self.message.clear();
        let new_tab = matches!(pending.kind, Load::Open(options) if !options.here)
            || matches!(pending.kind, Load::Review { reuse: false, .. });
        if new_tab && !self.can_add_tab() {
            return;
        }
        let path = selected
            .filter(|file| data.spec == ReviewSpec::Unstaged && file.conflict.is_none())
            .map(|file| file.path.as_path());
        let existing = path.and_then(|path| {
            self.open_documents()
                .find_map(|(id, doc)| (doc.path() == Some(path)).then_some(id))
        });
        self.dismiss_comparison_hunk();
        let registered = existing.or_else(|| {
            let (id, warning) = self.register_open_document(data.loaded.take()?, true);
            self.message = warning.unwrap_or_default();
            Some(id)
        });
        let editable = registered.is_some();
        let document = registered.unwrap_or_else(|| {
            self.diff_viewer(pending.pane)
                .filter(|viewer| !viewer.editable && !new_tab)
                .map(|viewer| viewer.document)
                .unwrap_or_else(|| {
                    let id = self.insert_scratch_buffer();
                    self.panes.diffs.placeholders.insert(id);
                    id
                })
        });
        let compared = self
            .document_by_id(document)
            .map(|doc| doc.revision())
            .filter(|revision| {
                !editable
                    || existing.is_none()
                    || path.and_then(|path| pending.revisions.get(path))
                        == Some(&(document, *revision))
            });
        let changing_buffer = document != pending.document;
        let visit = match &pending.kind {
            Load::Review { target, .. } => target.as_ref().map(|(_, visit)| *visit),
            _ => None,
        };
        let mut viewer = match pending.kind {
            Load::Review { reuse: false, .. } => {
                let options = GitDiffOptions {
                    all: true,
                    tree: true,
                    here: false,
                    staged: false,
                    columns: DiffColumns::Auto,
                };
                DiffViewer::new(data, options, None, document, editable)
            }
            Load::Open(options) => {
                let restore = if !options.here {
                    None
                } else if self.panes.diffs.placeholders.contains(&pending.document) {
                    // Replacing a snapshot cannot make its backing placeholder
                    // the previous editor view.
                    self.diff_viewer(pending.pane)
                        .and_then(|viewer| viewer.restore.clone())
                } else {
                    Some(Restore {
                        document: pending.document,
                        position: Position::from(&self.view),
                    })
                };
                DiffViewer::new(data, options, restore, document, editable)
            }
            Load::Review { reuse: true, .. }
            | Load::Refresh(_)
            | Load::ShowTree(_)
            | Load::Select { .. }
            | Load::Conflict(_) => {
                let Some(mut viewer) = self.panes.diffs.items.remove(&pending.pane) else {
                    return;
                };
                match pending.kind {
                    Load::Review { .. } => {
                        viewer.options.all = true;
                        viewer.options.tree = true;
                        viewer.data = data;
                        viewer.tree_focus = false;
                    }
                    Load::Refresh(options) | Load::ShowTree(options) => {
                        viewer.options = options;
                        viewer.data = data;
                        if matches!(pending.kind, Load::ShowTree(_)) {
                            viewer.tree_focus = true;
                        }
                    }
                    _ => {
                        if let Some(file) = &data.selected
                            && viewer.data.changes.contains_key(&file.path)
                        {
                            viewer.data.counts.remove(&file.path);
                            if file.conflict.is_none()
                                && let Ok(hunks) = &file.hunks
                            {
                                viewer
                                    .data
                                    .counts
                                    .insert(file.path.clone(), LineCounts::from_hunks(hunks));
                            }
                        }
                        viewer.data.selected = data.selected;
                    }
                }
                viewer.document = document;
                viewer.editable = editable;
                viewer.tree_focus &= viewer.options.tree
                    && !matches!(pending.kind, Load::Select { from_tree: true });
                viewer.reveal_selected();
                viewer
            }
            Load::Live | Load::RefreshList { .. } => {
                unreachable!("in-place replies were handled above")
            }
        };
        viewer.inspection = pending.inspection;
        viewer.compared_revision = compared;
        viewer.rebuild_patch_layout(pending.pane);
        let first_hunk = compared
            .and_then(|_| viewer.hunks().first())
            .map(|h| h.new_start);
        if new_tab {
            self.open_tab_for(document);
        } else {
            self.panes.diffs.items.insert(pending.pane, viewer);
            self.show_document_for_diff(document);
            if editable
                && (changing_buffer || matches!(pending.kind, Load::Open(_)))
                && let Some(line) = first_hunk
            {
                self.land_at(
                    self.document
                        .line_start(line.min(self.document.line_count() - 1)),
                );
            }
            self.position_review_visit(visit);
            self.bind_current_jumps();
            self.prepare_active_viewport();
            return;
        }
        self.panes.diffs.items.insert(self.active_pane(), viewer);
        if editable && let Some(line) = first_hunk {
            self.land_at(
                self.document
                    .line_start(line.min(self.document.line_count() - 1)),
            );
        }
        self.position_review_visit(visit);
        self.prepare_active_viewport();
    }

    fn position_review_visit(&mut self, visit: Option<Visit>) {
        let Some(visit) = visit else { return };
        let pane = self.active_pane();
        let Some(viewer) = self.panes.diffs.items.get_mut(&pane) else {
            return;
        };
        let Some(location) = viewer.changes().locate(visit.ordinal()) else {
            return;
        };
        let index = location.hunk;
        let offset = location.patch_row(&viewer.hunks()[index]);
        if let Some(patch) = &mut viewer.snapshot {
            patch.land_at(index, offset);
            patch.buffer.view.top_line = patch.buffer.cursor_line();
            return;
        }
        if matches!(visit, Visit::File { first_unseen: None }) {
            self.land_at(0);
            return;
        }
        let hunks = viewer.hunks();
        let hunk = &hunks[index];
        let removed = matches!(location.side, ChangedSide::Removed);
        let line = hunk.new_start + if removed { 0 } else { location.offset };
        let reader = (matches!(visit, Visit::Row(_)) && removed).then(|| {
            crate::workspace::PreviewContent::ComparisonHunk {
                index: index + 1,
                total: hunks.len(),
                hunk: Arc::clone(hunk),
            }
        });
        self.land_at(
            self.document
                .line_start(line.min(self.document.line_count() - 1)),
        );
        if let Some(reader) = reader {
            self.show_preview(reader);
            self.focus_comparison_hunk(offset - 1);
        }
    }

    fn finish_diff_list_refresh(&mut self, pending: Pending, data: DiffData) {
        let Some(viewer) = self.diff_viewer(pending.pane) else {
            return;
        };
        let automatic = matches!(pending.kind, Load::RefreshList { automatic: true });
        if viewer.data.root != data.root || viewer.data.spec != data.spec {
            if !automatic {
                self.message = "Cannot refresh changed files: repository root changed".into();
            }
            return;
        }
        if pending.revisions.iter().any(|(path, &(id, revision))| {
            path.starts_with(&data.root)
                && self
                    .document_by_id(id)
                    .is_none_or(|doc| doc.revision() != revision || doc.path() != Some(path))
        }) {
            if !automatic {
                self.message =
                    "Cannot refresh changed files: an open buffer changed; try again".into();
            }
            return;
        }
        let Some(viewer) = self.panes.diffs.items.get_mut(&pending.pane) else {
            return;
        };
        let current = viewer.data.selected.as_ref().map(|file| TreeLocation {
            path: file.path.clone(),
            kind: TreeRowKind::File,
        });
        let current_unlisted = current
            .as_ref()
            .is_some_and(|file| !data.changes.contains_key(&file.path));
        let cursor = viewer
            .tree_rows
            .get(viewer.tree_row())
            .map(TreeRow::location);
        if viewer.editable {
            viewer.compared_revision = None;
        } else {
            let (hunk, offset) = viewer.snapshot_position();
            let preserved = viewer.hunks().get(hunk).and_then(|current| {
                let mut matches = data
                    .selected
                    .as_ref()?
                    .hunks
                    .as_ref()
                    .ok()?
                    .iter()
                    .enumerate()
                    .filter(|(_, hunk)| same_change(current, hunk));
                let (index, _) = matches.next()?;
                matches.next().is_none().then_some(index)
            });
            viewer.data.selected = data.selected;
            let hunk =
                preserved.unwrap_or_else(|| hunk.min(viewer.hunks().len().saturating_sub(1)));
            let previous = viewer.snapshot.take();
            viewer.rebuild_patch_layout(pending.pane);
            if let (Some(patch), Some(mut old)) = (&mut viewer.snapshot, previous) {
                if patch.buffer.document.snapshot() == old.buffer.document.snapshot() {
                    patch.buffer = old.buffer;
                } else {
                    patch.land_at(hunk, offset);
                    let old_row = old.buffer.cursor_line();
                    let row = patch.buffer.cursor_line();
                    let column = old.buffer.view.cursor - old.buffer.document.line_start(old_row);
                    text::land(&mut patch.buffer, row, column);
                    patch.buffer.view.top_line =
                        row.saturating_sub(old_row.saturating_sub(old.buffer.view.top_line));
                    patch.buffer.view.left_column = old.buffer.view.left_column;
                    patch
                        .buffer
                        .view
                        .keep_search_query_from(&mut old.buffer.view);
                }
            }
        }
        viewer.data.changes = data.changes;
        viewer.data.renames = data.renames;
        viewer.data.counts = data.counts;
        viewer.rebuild_tree(cursor.as_ref(), current.as_ref());
        if automatic {
            return;
        }
        self.message = if current_unlisted {
            "List refreshed; current file is no longer listed".into()
        } else {
            format!("Changed files refreshed ({})", viewer.data.changes.len())
        };
    }

    fn preview_comparison_hunk(&mut self, pane: PaneId) {
        let Some(viewer) = self.diff_viewer(pane) else {
            return;
        };
        if viewer.editable && viewer.compared_revision != Some(self.document.revision()) {
            self.message = "Git comparison is updating; try again".into();
            return;
        }
        let hunks = viewer.hunks();
        let hit = if viewer.editable {
            let line = self.cursor_line();
            let last = self.document.line_count().saturating_sub(1);
            hunks.iter().position(|hunk| {
                let first = hunk.new_start.min(last);
                (first..first.saturating_add(hunk.new.len().max(1))).contains(&line)
            })
        } else {
            Some(viewer.snapshot_position().0)
        };
        let Some((index, hunk)) = hit.and_then(|index| hunks.get(index).map(|hunk| (index, hunk)))
        else {
            self.message = "No Git comparison hunk on this line".into();
            return;
        };
        self.show_preview(crate::workspace::PreviewContent::ComparisonHunk {
            index: index + 1,
            total: hunks.len(),
            hunk: Arc::clone(hunk),
        });
    }

    fn enter_diff_tree(&mut self) -> Option<Effect> {
        let pane = self.active_pane();
        let viewer = self.panes.diffs.items.get_mut(&pane)?;
        let row = viewer.tree_rows.get(viewer.tree_row())?;
        if row.kind() == TreeRowKind::Directory {
            let location = row.location();
            tree_listing::toggle(&mut viewer.expanded, &location.path);
            viewer.rebuild_tree(Some(&location), None);
            return None;
        }
        let start = viewer.data.root.clone();
        let path = Some(row.path.clone());
        Some(self.diff_request(start, path, false, false, Load::Select { from_tree: true }))
    }

    pub(in crate::workspace) fn comparison_root(&self) -> Option<&Path> {
        Some(&self.diff_viewer(self.active_pane())?.data.root)
    }

    pub(crate) fn tab_diff_pane(&self) -> Option<PaneId> {
        let active = self.active_pane();
        if self.diff_viewer(active).is_some() {
            return Some(active);
        }
        self.panes
            .ids()
            .into_iter()
            .find(|&pane| self.diff_viewer(pane).is_some())
    }

    fn show_or_focus_changes(&mut self, pane: PaneId) -> Option<Effect> {
        if pane != self.active_pane() {
            self.focus_existing_pane(pane);
            self.prepare_active_viewport();
        }
        let viewer = self.panes.diffs.items.get_mut(&pane)?;
        if viewer.options.tree {
            viewer.tree_focus = true;
            return None;
        }
        let options = GitDiffOptions {
            tree: true,
            ..viewer.options
        };
        let root = viewer.data.root.clone();
        let path = viewer
            .data
            .selected
            .as_ref()
            .map(|selected| selected.path.clone());
        Some(self.diff_request(root, path, true, false, Load::ShowTree(options)))
    }

    pub(in crate::workspace) fn route_diff_command(&mut self, command: &Command) -> Routing {
        if let Command::Pane(
            action @ (PaneCommand::ContextExplorer { .. } | PaneCommand::Explorer { .. }),
        ) = command
            && self.modal.mode() == Mode::Normal
            && self.history_selection.is_none()
            && !self.quickfix_focused()
            && let Some(pane) = self.tab_diff_pane()
        {
            let in_comparison = pane == self.active_pane();
            if matches!(action, PaneCommand::ContextExplorer { left: true })
                && (in_comparison || self.is_explorer(self.active_document_id()))
            {
                return Routing::handled(self.show_or_focus_changes(pane));
            }
            // Never install Explorer over the comparison; keep both viewports.
            if in_comparison {
                return Routing::handled(self.open_explorer(true));
            }
        }
        let pane = self.active_pane();
        if self.diff_viewer(pane).is_none() {
            return Routing::PassThrough;
        }
        let quickfix_focused = self.quickfix_focused();
        let tree_visible = self.diff_tree_visible();
        let Some(viewer) = self.panes.diffs.items.get_mut(&pane) else {
            return Routing::PassThrough;
        };
        let tree_focus = viewer.tree_focus && !quickfix_focused;
        if quickfix_focused {
            return Routing::PassThrough;
        }
        match command {
            Command::Pane(PaneCommand::DiffStage(stage)) if !quickfix_focused => {
                if tree_focus {
                    self.message = "Focus the conflict comparison to switch sides".into();
                    return Routing::Handled;
                }
                let Some(file) = viewer
                    .data
                    .selected
                    .as_ref()
                    .filter(|file| file.conflict.is_some())
                else {
                    self.message = "Open an unresolved file in the Git diff viewer".into();
                    return Routing::Handled;
                };
                let (root, path) = (viewer.data.root.clone(), file.path.clone());
                self.invalidate_macro_recording();
                return Routing::Effect(self.diff_request(
                    root,
                    Some(path),
                    false,
                    false,
                    Load::Conflict(*stage),
                ));
            }
            Command::GitStageProject
                if !quickfix_focused
                    && !viewer.inspection
                    && viewer.data.spec == ReviewSpec::Unstaged =>
            {
                return Routing::PassThrough;
            }
            Command::Pane(PaneCommand::RefreshDiffList) if !quickfix_focused => {
                let root = viewer.data.root.clone();
                let path = viewer.refresh_path();
                self.invalidate_macro_recording();
                return Routing::Effect(self.diff_request(
                    root,
                    path,
                    true,
                    false,
                    Load::RefreshList { automatic: false },
                ));
            }
            Command::Reload { .. } if tree_focus => {
                let root = viewer.data.root.clone();
                let path = viewer.refresh_path();
                return Routing::Effect(self.diff_request(
                    root,
                    path,
                    true,
                    false,
                    Load::RefreshList { automatic: false },
                ));
            }
            Command::Reload { .. } if !viewer.editable => {
                self.message = "Use :gitdiffrefresh to refresh changes".into();
            }
            Command::Pane(PaneCommand::Focus(direction, _)) if !quickfix_focused => match direction
            {
                Direction::Left if !tree_focus && tree_visible => {
                    viewer.tree_focus = true;
                    self.completion = None;
                }
                Direction::Right if tree_focus => viewer.tree_focus = false,
                _ => return Routing::PassThrough,
            },
            Command::Quit { .. } | Command::Pane(PaneCommand::Close)
                if !quickfix_focused && viewer.restore.is_some() =>
            {
                let Some(restore) = viewer
                    .restore
                    .clone()
                    .filter(|restore| self.panes.tabs.layout.recent.contains(&restore.document))
                else {
                    return Routing::PassThrough;
                };
                self.panes.diffs.items.remove(&pane);
                self.show_document(restore.document, None);
                self.view = restore.position.into();
                self.view.normalize_positions(&self.document, true);
                self.bind_current_jumps();
                self.prepare_active_viewport();
            }
            Command::DiffFileJump { backward, count } if !quickfix_focused => {
                if !viewer.options.all || tree_focus {
                    self.message = "Focus the :gitdiffall comparison to jump between files".into();
                    return Routing::Handled;
                }
                let Some(path) = viewer
                    .changed_file(*backward, (*count).max(1))
                    .map(Path::to_path_buf)
                else {
                    self.message = if *backward {
                        "No previous changed file"
                    } else {
                        "No next changed file"
                    }
                    .into();
                    return Routing::Handled;
                };
                let root = viewer.data.root.clone();
                return Routing::Effect(self.diff_request(
                    root,
                    Some(path),
                    false,
                    false,
                    Load::Select { from_tree: false },
                ));
            }
            Command::GitStage | Command::GitStageAll | Command::GitReset | Command::GitResetAll
                if !tree_focus
                    && !quickfix_focused
                    && viewer
                        .data
                        .selected
                        .as_ref()
                        .is_some_and(|file| file.rename_from.is_some()) =>
            {
                self.message = "Git hunk actions use the current path's index; leave the rename comparison first".into();
            }
            Command::GitPreview
                if !tree_focus && !quickfix_focused && self.modal.mode() == Mode::Normal =>
            {
                self.preview_comparison_hunk(pane);
            }
            Command::GitJump { backward, count }
                if viewer.editable
                    && !tree_focus
                    && viewer.compared_revision == Some(self.document.revision()) =>
            {
                let current = self.cursor_line();
                let viewer = self.diff_viewer(pane).expect("current comparison");
                let last = self.document.line_count().saturating_sub(1);
                let anchors = viewer.hunks().iter().map(|h| h.new_start.min(last));
                let target = if *backward {
                    anchors
                        .rev()
                        .filter(|&line| line < current)
                        .take(*count)
                        .last()
                } else {
                    anchors.filter(|&line| line > current).take(*count).last()
                };
                if let Some(line) = target {
                    self.land_at(self.document.line_start(line));
                }
            }
            Command::Reload { .. } if viewer.editable && !tree_focus => {
                viewer.compared_revision = None;
                return Routing::PassThrough;
            }
            _ if viewer.editable && !tree_focus => return Routing::PassThrough,
            Command::CloseBuffer { .. } if tree_focus => {
                self.message = "Focus the comparison to close its buffer".into();
            }
            Command::Pane(PaneCommand::FollowFile {
                with_line: false, ..
            }) if tree_focus => {
                if !tree_visible {
                    self.message = "Resize to see the Changes tree".into();
                } else if viewer
                    .data
                    .selected
                    .as_ref()
                    .is_some_and(|file| viewer.data.changes.contains_key(&file.path))
                {
                    viewer.reveal_selected();
                } else {
                    self.message = "The compared file is not listed".into();
                }
            }
            Command::Pane(PaneCommand::FollowFile { .. }) if !tree_focus => {
                return Routing::handled(self.follow_comparison_file());
            }
            Command::GitJump { backward, count } if !tree_focus => {
                let (hunk, _) = viewer.snapshot_position();
                let target = if *backward {
                    hunk.saturating_sub(*count)
                } else {
                    hunk.saturating_add(*count)
                        .min(viewer.hunks().len().saturating_sub(1))
                };
                if let Some(patch) = &mut viewer.snapshot {
                    patch.land_at(target, 0);
                }
            }
            command if is_global_diff_command(command) => return Routing::PassThrough,
            command => return Routing::handled(self.execute_diff_text(command.clone())),
        }
        Routing::Handled
    }
}
