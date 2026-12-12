//! A comparison attached to a window. The working side is an ordinary buffer.
use super::{DocumentId, Effect, PaneId, Position, Workspace};
use crate::{
    editing::{
        Command, Input, Mode, Motion, PageSize,
        panes::{DiffColumns, DiffStage, Direction, GitDiffOptions, PaneCommand},
    },
    workspace::{
        coverage::{Scope, diff::locate},
        git::viewer::{Change, DiffData, DiffReply, DiffRequest, LineCounts, ReviewSpec},
        tree_listing,
    },
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
};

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
    review_target: Option<(PathBuf, usize)>,
    kind: Load,
}

enum Load {
    Open(GitDiffOptions),
    Refresh(GitDiffOptions),
    Review {
        spec: ReviewSpec,
        reuse: bool,
        ordinal: Option<usize>,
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
    pub(crate) selected_row: usize,
    tree_top: usize,
    tree_half_page: Option<(usize, usize)>,
    tree_query: Option<TreeQuery>,
    pub(crate) tree_focus: bool,
    pub(crate) hunk: usize,
    pub(crate) offset: usize,
    pub(crate) horizontal: usize,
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

pub(in crate::workspace) struct TreeSearchOrigin {
    pane: PaneId,
    location: Option<TreeLocation>,
    row: usize,
    top: usize,
}

#[derive(Clone)]
struct TreeQuery {
    needle: String,
    ignore_case: bool,
    backward: bool,
}

impl TreeQuery {
    fn new(text: &str, backward: bool) -> Self {
        let (text, ignore_case) = text.strip_prefix(r"\C").map_or_else(
            || (text, !text.chars().any(char::is_uppercase)),
            |literal| (literal, false),
        );
        Self {
            needle: if ignore_case {
                text.to_lowercase()
            } else {
                text.into()
            },
            ignore_case,
            backward,
        }
    }

    fn find(
        &self,
        viewer: &DiffViewer,
        anchor: usize,
        backward: bool,
        count: usize,
    ) -> Result<usize, &'static str> {
        if self.needle.is_empty() {
            return Err("Type a filename to search");
        }
        // A diff has at most 8192 changed files. Bound the additional work
        // for directory names and long paths independently of that limit.
        let mut remaining = 4 * 1024 * 1024_usize;
        let mut hits = Vec::new();
        for (index, row) in viewer.tree_rows.iter().enumerate() {
            let name = viewer.tree_label(row);
            remaining = remaining
                .checked_sub(name.len() + 1)
                .ok_or("Tree search size limit")?;
            let matched = if self.ignore_case {
                name.to_lowercase().contains(&self.needle)
            } else {
                name.contains(&self.needle)
            };
            if matched {
                hits.push(index);
            }
        }
        let len = hits.len();
        if len == 0 {
            return Err("No matching tree row");
        }
        let step = count.saturating_sub(1) % len;
        let index = if backward {
            (hits.partition_point(|&row| row < anchor) + len - 1 - step) % len
        } else {
            (hits.partition_point(|&row| row <= anchor) + step) % len
        };
        Ok(hits[index])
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
            selected_row: 0,
            tree_top: 0,
            tree_half_page: None,
            tree_query: None,
            tree_focus: false,
            hunk: 0,
            offset: 0,
            horizontal: 0,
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
            DiffColumns::SideBySide => true,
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

    pub(crate) fn working_columns(&self, width: u16) -> (u16, u16) {
        let (tree, split) = self.layout(width);
        let start = tree + u16::from(tree != 0);
        let comparison = width.saturating_sub(start);
        let start = if split {
            start + comparison.saturating_sub(1) / 2 + 1
        } else {
            start
        };
        (start, width.saturating_sub(start))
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
        );
    }

    fn row_index(&self, location: &TreeLocation) -> Option<usize> {
        self.tree_rows
            .iter()
            .position(|row| row.path == location.path && row.kind() == location.kind)
    }

    fn rebuild_tree(&mut self, select: Option<&TreeLocation>) {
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
        self.selected_row = select
            .and_then(|location| self.row_index(location))
            .unwrap_or(0);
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

    pub(crate) fn tree_top(&self, height: u16) -> usize {
        let rows = usize::from(height.saturating_sub(1).max(1));
        self.tree_top
            .min(self.selected_row)
            .max(self.selected_row.saturating_sub(rows - 1))
            .min(self.tree_rows.len().saturating_sub(rows))
    }

    fn move_tree_cursor(&mut self, row: usize, height: u16) {
        self.tree_top = self.tree_top(height);
        self.selected_row = row;
        self.tree_top = self.tree_top(height);
    }

    pub(super) fn reset_tree_scroll_on_resize(&mut self, height: u16) {
        let rows = usize::from(height.saturating_sub(1).max(1));
        if self
            .tree_half_page
            .is_some_and(|(old_rows, _)| old_rows != rows)
        {
            self.tree_half_page = None;
        }
    }

    fn scroll_tree(&mut self, down: bool, size: PageSize, count: Option<usize>, height: u16) {
        self.reset_tree_scroll_on_resize(height);
        let rows = usize::from(height.saturating_sub(1).max(1));
        let last = self.tree_rows.len().saturating_sub(1);
        let top = self.tree_top(height);
        let (top, row) = match size {
            PageSize::Half => {
                let distance = if let Some(count) = count {
                    let distance = count.clamp(1, rows);
                    self.tree_half_page = Some((rows, distance));
                    distance
                } else {
                    self.tree_half_page
                        .map_or((rows / 2).max(1), |(_, distance)| distance)
                };
                (
                    step(top, down, distance, last),
                    step(self.selected_row, down, distance, last),
                )
            }
            PageSize::Full => {
                let distance =
                    super::super::scroll::page_stride(top, rows, self.tree_rows.len(), down)
                        .saturating_mul(count.unwrap_or(1));
                let next = step(top, down, distance, last);
                if next == top {
                    return;
                }
                (
                    next,
                    if down {
                        next
                    } else {
                        (next + rows - 1).min(last)
                    },
                )
            }
        };
        self.selected_row = row;
        self.tree_top = top;
        self.tree_top = self.tree_top(height);
    }

    fn step(&mut self, down: bool, count: usize, width: u16, height: u16) {
        if self.tree_focus {
            let target = step(
                self.selected_row,
                down,
                count,
                self.tree_rows.len().saturating_sub(1),
            );
            self.move_tree_cursor(target, height);
            return;
        }
        let side_by_side = self.layout(width).1;
        for _ in 0..count {
            let Some(hunk) = self.hunks().get(self.hunk) else {
                break;
            };
            let last = visible_lines(hunk, side_by_side);
            self.offset = self.offset.min(last);
            if down {
                if self.offset < last {
                    self.offset += 1;
                } else if self.hunk + 1 < self.hunks().len() {
                    self.hunk += 1;
                    self.offset = 0;
                } else {
                    break;
                }
            } else if self.offset > 0 {
                self.offset -= 1;
            } else if self.hunk > 0 {
                self.hunk -= 1;
                self.offset = visible_lines(&self.hunks()[self.hunk], side_by_side);
            } else {
                break;
            }
        }
    }
}

pub(crate) fn visible_lines(hunk: &crate::workspace::git::viewer::DiffHunk, split: bool) -> usize {
    let changes = if split {
        hunk.old.len().max(hunk.new.len())
    } else {
        hunk.old.len() + hunk.new.len()
    };
    hunk.before.len() + changes + hunk.after.len()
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

fn step(at: usize, down: bool, count: usize, last: usize) -> usize {
    if down {
        at.saturating_add(count).min(last)
    } else {
        at.saturating_sub(count)
    }
}

impl Workspace {
    pub(crate) fn diff_viewer(&self, pane: PaneId) -> Option<&DiffViewer> {
        let viewer = self.panes.diffs.items.get(&pane)?;
        (self.pane_document_id(pane) == Some(viewer.document)).then_some(viewer)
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
        let area = self.active_pane_area();
        area.height >= 2
            && self
                .diff_viewer(self.active_pane())
                .is_some_and(|v| v.layout(area.width).0 > 0)
    }

    pub(crate) fn diff_tree_selected_path(&self) -> Option<&Path> {
        let viewer = self.diff_viewer(self.active_pane())?;
        let path = &viewer.tree_rows.get(viewer.selected_row)?.path;
        Some(path.strip_prefix(&viewer.data.root).unwrap_or(path))
    }

    pub(crate) fn diff_tree_focused(&self) -> bool {
        !self.quickfix_focused()
            && self
                .diff_viewer(self.active_pane())
                .is_some_and(|viewer| viewer.tree_focus)
    }

    pub(in crate::workspace) fn diff_tree_search_origin(&self) -> Option<TreeSearchOrigin> {
        if !self.diff_tree_focused() {
            return None;
        }
        let pane = self.active_pane();
        let viewer = self.diff_viewer(pane)?;
        Some(TreeSearchOrigin {
            pane,
            location: viewer
                .tree_rows
                .get(viewer.selected_row)
                .map(TreeRow::location),
            row: viewer.selected_row,
            top: viewer.tree_top(self.active_pane_area().height),
        })
    }

    pub(in crate::workspace) fn restore_diff_tree_search(&mut self, origin: &TreeSearchOrigin) {
        if let Some(viewer) = self.panes.diffs.items.get_mut(&origin.pane) {
            viewer.selected_row = origin
                .location
                .as_ref()
                .and_then(|location| viewer.row_index(location))
                .unwrap_or_else(|| origin.row.min(viewer.tree_rows.len().saturating_sub(1)));
            viewer.tree_top = origin.top;
        }
    }

    pub(in crate::workspace) fn search_diff_tree(
        &mut self,
        origin: &TreeSearchOrigin,
        text: &str,
        backward: bool,
        count: usize,
        submit: bool,
    ) -> Result<(), &'static str> {
        let area = self.active_pane_area();
        self.restore_diff_tree_search(origin);
        if self.active_pane() != origin.pane || !self.diff_tree_focused() {
            return Err("Tree search target closed");
        }
        let viewer = self
            .panes
            .diffs
            .items
            .get_mut(&origin.pane)
            .ok_or("Tree search target closed")?;
        if viewer.layout(area.width).0 == 0 || area.height < 2 {
            return Err("Resize to see the Changes tree");
        }
        let query = if text.is_empty() {
            if !submit {
                return Ok(());
            }
            let Some(query) = &viewer.tree_query else {
                return Err("No previous tree search");
            };
            TreeQuery {
                backward,
                ..query.clone()
            }
        } else {
            TreeQuery::new(text, backward)
        };
        let row = query.find(viewer, viewer.selected_row, backward, count)?;
        viewer.move_tree_cursor(row, area.height);
        if submit {
            viewer.tree_query = Some(query);
        }
        Ok(())
    }

    pub(super) fn diff_keeps_buffer(&self, id: DocumentId) -> bool {
        self.panes.diffs.items.values().any(|viewer| {
            viewer
                .restore
                .as_ref()
                .is_some_and(|restore| restore.document == id)
        })
    }

    pub(super) fn diff_placeholder(&self, id: DocumentId) -> bool {
        self.panes
            .diffs
            .items
            .values()
            .any(|viewer| viewer.document == id && !viewer.editable)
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
        let start = existing
            .map(|viewer| viewer.data.root.clone())
            .or_else(|| self.project_root.clone().filter(|_| options.all))
            .or_else(|| {
                self.explorer_root()
                    .filter(|_| options.all)
                    .map(Path::to_path_buf)
            })
            .or_else(|| {
                path.as_deref()
                    .and_then(Path::parent)
                    .map(Path::to_path_buf)
            })
            .or_else(|| std::env::current_dir().ok())?;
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
        target: Option<(PathBuf, usize)>,
    ) -> Option<Effect> {
        let preferred = if target.is_none() {
            self.fence_coverage();
            self.review_activation_path(&root, &spec)
                .map(Path::to_path_buf)
        } else {
            None
        };
        // The live editor has no caret on removed rows. Explicit review jumps
        // use the snapshot layout so either side can be positioned exactly.
        let reuse = self.focus_matching_review(&root, &spec, target.is_some());
        if reuse && self.quickfix_focused() {
            self.leave_quickfix_window();
        }
        if reuse
            && target.is_none()
            && (preferred.is_none()
                || self.review_selected_path() == self.review_activation_path(&root, &spec))
        {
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
        let (path, ordinal) = match target {
            Some((path, ordinal)) => (Some(path), Some(ordinal)),
            None => (
                preferred.or_else(|| self.document.path().map(Path::to_path_buf)),
                None,
            ),
        };
        Some(self.diff_request(
            root,
            path,
            true,
            first_changed,
            Load::Review {
                spec,
                reuse,
                ordinal,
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

    fn focus_matching_review(&mut self, root: &Path, spec: &ReviewSpec, exact: bool) -> bool {
        let matches = |viewer: &DiffViewer| {
            viewer.matches_review(root, spec)
                && (!exact || viewer.inspection || viewer.data.spec != ReviewSpec::Unstaged)
        };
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
        // A placeholder is generally private to its comparison. Do not route
        // through a buffer shared by other windows, which could focus a clone.
        let parked = self.panes.diffs.items.iter().find_map(|(&pane, _)| {
            let viewer = self.diff_viewer(pane).filter(|viewer| matches(viewer))?;
            let document = viewer.document;
            (document != self.active_document_id()
                && self
                    .panes
                    .views
                    .values()
                    .filter(|view| view.document == document)
                    .count()
                    == 1)
                .then_some((pane, document))
        });
        if let Some((pane, document)) = parked {
            return self.focus_buffer_window(document) && self.active_pane() == pane;
        }
        false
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
        let review_target = match kind {
            Load::Review {
                ordinal: Some(ordinal),
                ..
            } => path.clone().map(|path| (path, ordinal)),
            _ => None,
        };
        self.panes.diffs.pending = Some(Pending {
            serial,
            pane,
            document,
            revision,
            revisions,
            inspection,
            review_target,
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
            read_only: inspection || list_refresh,
            buffers,
        }
    }

    pub fn next_git_diff_update(&mut self) -> Option<DiffRequest> {
        if self.panes.diffs.items.is_empty() || self.panes.diffs.pending.is_some() {
            return None;
        }
        self.panes.areas().into_iter().find_map(|(pane, _)| {
            let viewer = self.diff_viewer(pane)?;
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
        if self
            .panes
            .diffs
            .pending
            .as_ref()
            .is_none_or(|pending| pending.serial != reply.serial)
        {
            return;
        }
        let Some(pending) = self.panes.diffs.pending.take() else {
            return;
        };
        let live = matches!(pending.kind, Load::Live);
        let automatic = matches!(pending.kind, Load::RefreshList { automatic: true });
        if self.pane_document_id(pending.pane) != Some(pending.document)
            || self
                .document_by_id(pending.document)
                .is_none_or(|doc| doc.revision() != pending.revision)
            || !live
                && !automatic
                && (self.active_pane() != pending.pane
                    || self.modal.mode() != Mode::Normal
                    || self.picker.is_some()
                    || self.prompt.is_some())
        {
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
                .get(viewer.selected_row)
                .map(TreeRow::location);
            viewer.data.selected = data.selected;
            viewer.compared_revision = Some(pending.revision);
            viewer.rebuild_tree(cursor.as_ref());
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
                        && viewer
                            .tree_rows
                            .get(viewer.selected_row)
                            .is_some_and(|row| {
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
        if let Some((path, ordinal)) = &pending.review_target
            && !selected.is_some_and(|file| {
                file.path == *path
                    && file
                        .hunks
                        .as_ref()
                        .is_ok_and(|hunks| locate(hunks, *ordinal, false).is_some())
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
            .filter(|file| {
                !pending.inspection && data.spec == ReviewSpec::Unstaged && file.conflict.is_none()
            })
            .map(|file| file.path.as_path());
        let existing = path.and_then(|path| {
            std::iter::once((self.active_document_id(), &self.document))
                .chain(
                    self.panes
                        .documents
                        .iter()
                        .map(|(&id, slot)| (id, &slot.document)),
                )
                .find_map(|(id, doc)| (doc.path() == Some(path)).then_some(id))
        });
        let registered =
            existing.or_else(|| data.loaded.take().map(|doc| self.register_diff_file(doc)));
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
        let ordinal = pending.review_target.map(|(_, ordinal)| ordinal);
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
                let restore = options.here.then(|| Restore {
                    document: self.active_document_id(),
                    position: Position::from(&self.view),
                });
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
                viewer.hunk = 0;
                viewer.offset = 0;
                viewer.horizontal = 0;
                viewer.reveal_selected();
                viewer
            }
            Load::Live | Load::RefreshList { .. } => {
                unreachable!("in-place replies were handled above")
            }
        };
        viewer.inspection = pending.inspection;
        viewer.compared_revision = compared;
        let first_hunk = compared
            .and_then(|_| viewer.hunks().first())
            .map(|h| h.new_start);
        if new_tab {
            self.open_tab_for(document);
        } else {
            self.panes.diffs.items.insert(pending.pane, viewer);
            self.show_document_for_diff(document);
            self.retire_diff_placeholder(pending.document, document, pending.pane);
            if editable
                && (changing_buffer || matches!(pending.kind, Load::Open(_)))
                && let Some(line) = first_hunk
            {
                self.land_at(
                    self.document
                        .line_start(line.min(self.document.line_count() - 1)),
                );
            }
            self.position_review_row(ordinal);
            self.bind_current_jumps();
            self.prepare_active_viewport();
            return;
        }
        self.panes.diffs.items.insert(self.active_pane(), viewer);
        self.position_review_row(ordinal);
        if editable && let Some(line) = first_hunk {
            self.land_at(
                self.document
                    .line_start(line.min(self.document.line_count() - 1)),
            );
        }
        self.prepare_active_viewport();
    }

    fn position_review_row(&mut self, ordinal: Option<usize>) {
        let Some(ordinal) = ordinal else { return };
        let pane = self.active_pane();
        let width = self.active_pane_area().width;
        if let Some(viewer) = self.panes.diffs.items.get_mut(&pane)
            && let Some((hunk, offset)) = locate(viewer.hunks(), ordinal, viewer.layout(width).1)
        {
            (viewer.hunk, viewer.offset) = (hunk, offset);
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
        let width = self
            .panes
            .areas()
            .into_iter()
            .find_map(|(pane, area)| (pane == pending.pane).then_some(area.width))
            .unwrap_or_default();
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
            .get(viewer.selected_row)
            .map(TreeRow::location);
        if viewer.editable {
            viewer.compared_revision = None;
        } else {
            let preserved = viewer.hunks().get(viewer.hunk).and_then(|current| {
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
            viewer.hunk = preserved
                .unwrap_or_else(|| viewer.hunk.min(viewer.hunks().len().saturating_sub(1)));
            let last = viewer
                .hunks()
                .get(viewer.hunk)
                .map_or(0, |hunk| visible_lines(hunk, viewer.layout(width).1));
            viewer.offset = viewer.offset.min(last);
        }
        viewer.data.changes = data.changes;
        viewer.data.renames = data.renames;
        viewer.data.counts = data.counts;
        viewer.rebuild_tree(current.as_ref());
        // Directory rows are synthesized from changed files, so only the
        // rebuilt rows can tell whether the old cursor path is still visible.
        if let Some(location) = cursor
            && let Some(row) = viewer.row_index(&location)
        {
            viewer.selected_row = row;
        }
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
            Some(viewer.hunk)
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

    fn register_diff_file(&mut self, mut document: super::Document) -> DocumentId {
        if let Some(prior) = document
            .path()
            .and_then(|path| self.panes.closed_revisions.remove(path))
        {
            document.resume_after_revision(prior);
        }
        let cursor = self.file_positions.cursor_for(&document);
        let id = self.panes.next_document;
        self.panes.next_document += 1;
        self.panes.documents.insert(
            id,
            super::ParkedDocument {
                document,
                saving: false,
                position: Position {
                    cursor,
                    ..Position::default()
                },
            },
        );
        id
    }

    pub(super) fn retire_diff_placeholder(
        &mut self,
        prior: DocumentId,
        current: DocumentId,
        pane: PaneId,
    ) {
        // A temporary missing-file/empty view is not another scratch file.
        if prior == current
            || !self.panes.diffs.placeholders.contains(&prior)
            || self.panes.views.values().any(|view| view.document == prior)
            || self.panes.tabs.open_elsewhere(prior)
        {
            return;
        }
        if self.diff_keeps_buffer(prior) {
            return;
        }
        self.panes.diffs.placeholders.remove(&prior);
        self.panes.recent.retain(|&id| id != prior);
        self.panes.alternate.retain(|_, id| *id != prior);
        debug_assert_eq!(self.active_pane(), pane);
        self.drop_parked_buffer(prior);
    }

    fn enter_diff_tree(&mut self) -> Option<Effect> {
        let pane = self.active_pane();
        let viewer = self.panes.diffs.items.get_mut(&pane)?;
        let row = viewer.tree_rows.get(viewer.selected_row)?;
        if row.kind() == TreeRowKind::Directory {
            let location = row.location();
            tree_listing::toggle(&mut viewer.expanded, &location.path);
            viewer.rebuild_tree(Some(&location));
            return None;
        }
        let start = viewer.data.root.clone();
        let path = Some(row.path.clone());
        Some(self.diff_request(start, path, false, false, Load::Select { from_tree: true }))
    }

    pub(in crate::workspace) fn diff_key(&mut self, input: Input) -> Option<Effect> {
        self.completion = None;
        match input {
            Input::Enter if self.modal.mode() == Mode::Normal => {
                if self.diff_tree_focused() {
                    self.modal.cancel_pending();
                    if self.diff_tree_visible() {
                        return self.enter_diff_tree();
                    }
                    self.message = "Resize to see the Changes tree".into();
                }
                None
            }
            Input::Char('q') if self.modal.is_idle_normal() => {
                self.modal.cancel_pending();
                self.execute(Command::Quit { force: false })
            }
            _ => self.handle_editing_key(input),
        }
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

    pub(in crate::workspace) fn route_diff_command(
        &mut self,
        command: &Command,
    ) -> Option<Option<Effect>> {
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
                return Some(self.show_or_focus_changes(pane));
            }
            // Never install Explorer over the comparison; keep both viewports.
            if in_comparison {
                return Some(self.open_explorer(true));
            }
        }
        let pane = self.active_pane();
        self.diff_viewer(pane)?;
        let area = self.active_pane_area();
        let quickfix_focused = self.quickfix_focused();
        let tree_visible = self.diff_tree_visible();
        let viewer = self.panes.diffs.items.get_mut(&pane)?;
        let tree_focus = viewer.tree_focus && !quickfix_focused;
        let (count, command) = match command {
            Command::Counted { count, command } => (*count, command.as_ref()),
            _ => (1, command),
        };
        match command {
            Command::Pane(PaneCommand::DiffStage(stage)) if !quickfix_focused => {
                if tree_focus {
                    self.message = "Focus the conflict comparison to switch sides".into();
                    return Some(None);
                }
                let Some(file) = viewer
                    .data
                    .selected
                    .as_ref()
                    .filter(|file| file.conflict.is_some())
                else {
                    self.message = "Open an unresolved file in the Git diff viewer".into();
                    return Some(None);
                };
                let (root, path) = (viewer.data.root.clone(), file.path.clone());
                self.invalidate_macro_recording();
                return Some(Some(self.diff_request(
                    root,
                    Some(path),
                    false,
                    false,
                    Load::Conflict(*stage),
                )));
            }
            Command::GitStageProject
                if !quickfix_focused
                    && !viewer.inspection
                    && viewer.data.spec == ReviewSpec::Unstaged =>
            {
                return None;
            }
            Command::Pane(PaneCommand::RefreshDiffList) if !quickfix_focused => {
                let root = viewer.data.root.clone();
                let path = viewer.refresh_path();
                self.invalidate_macro_recording();
                return Some(Some(self.diff_request(
                    root,
                    path,
                    true,
                    false,
                    Load::RefreshList { automatic: false },
                )));
            }
            Command::Reload { .. } if !quickfix_focused && (tree_focus || !viewer.editable) => {
                self.message = "Use :gitdiffrefresh to refresh changes".into();
            }
            Command::Pane(PaneCommand::Focus(direction, _)) if !quickfix_focused => match direction
            {
                Direction::Left if !tree_focus && tree_visible => {
                    viewer.tree_focus = true;
                    self.completion = None;
                }
                Direction::Right if tree_focus => viewer.tree_focus = false,
                _ => return None,
            },
            Command::Quit { .. } | Command::Pane(PaneCommand::Close)
                if !quickfix_focused && viewer.restore.is_some() =>
            {
                let restore = viewer
                    .restore
                    .clone()
                    .filter(|restore| self.panes.recent.contains(&restore.document))?;
                let placeholder = (!viewer.editable).then_some(viewer.document);
                self.panes.diffs.items.remove(&pane);
                self.show_document(restore.document, None);
                if let Some(id) = placeholder {
                    self.retire_diff_placeholder(id, restore.document, pane);
                }
                self.view = restore.position.into();
                self.view.normalize_positions(&self.document, true);
                self.bind_current_jumps();
                self.prepare_active_viewport();
            }
            Command::DiffFileJump { backward, count } if !quickfix_focused => {
                if !viewer.options.all || tree_focus {
                    self.message = "Focus the :gitdiffall comparison to jump between files".into();
                    return Some(None);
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
                    return Some(None);
                };
                let root = viewer.data.root.clone();
                return Some(Some(self.diff_request(
                    root,
                    Some(path),
                    false,
                    false,
                    Load::Select { from_tree: false },
                )));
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
                let viewer = self.diff_viewer(pane)?;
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
                return None;
            }
            _ if viewer.editable && !tree_focus => return None,
            Command::OpenPrompt {
                prefix: '/' | '?', ..
            } if tree_focus => return None,
            Command::OpenPrompt { prefix: ':', .. } | Command::RepeatEx => return None,
            Command::Move(_)
            | Command::RepeatSearch { .. }
            | Command::ScrollPage { .. }
            | Command::Pane(PaneCommand::FollowFile { .. })
                if tree_focus && !tree_visible =>
            {
                self.message = "Resize to see the Changes tree".into();
            }
            Command::Pane(PaneCommand::FollowFile {
                with_line: false, ..
            }) if tree_focus => {
                if viewer
                    .data
                    .selected
                    .as_ref()
                    .is_some_and(|file| viewer.data.changes.contains_key(&file.path))
                {
                    viewer.reveal_selected();
                    viewer.tree_top = viewer.tree_top(area.height);
                } else {
                    self.message = "The compared file is not listed".into();
                }
            }
            Command::Pane(PaneCommand::FollowFile {
                with_line: true, ..
            }) if tree_focus => {}
            Command::RepeatSearch { reverse, count } if tree_focus => {
                let result = viewer
                    .tree_query
                    .as_ref()
                    .ok_or("No previous tree search")
                    .and_then(|query| {
                        query.find(
                            viewer,
                            viewer.selected_row,
                            query.backward ^ reverse,
                            *count,
                        )
                    });
                match result {
                    Ok(row) => viewer.move_tree_cursor(row, area.height),
                    Err(error) => self.message = error.into(),
                }
            }
            Command::Move(Motion::Left | Motion::Right) if !tree_focus => {
                viewer.horizontal = step(
                    viewer.horizontal,
                    matches!(command, Command::Move(Motion::Right)),
                    count,
                    4096,
                );
            }
            Command::Move(Motion::Up | Motion::Down | Motion::ScreenUp | Motion::ScreenDown) => {
                viewer.step(
                    matches!(command, Command::Move(Motion::Down | Motion::ScreenDown)),
                    count,
                    area.width,
                    area.height,
                )
            }
            Command::Move(Motion::FirstLine | Motion::LastLine) => {
                let end = matches!(command, Command::Move(Motion::LastLine));
                if tree_focus {
                    let row = if end {
                        viewer.tree_rows.len().saturating_sub(1)
                    } else {
                        0
                    };
                    viewer.move_tree_cursor(row, area.height);
                } else {
                    viewer.hunk = if end {
                        viewer.hunks().len().saturating_sub(1)
                    } else {
                        0
                    };
                    viewer.offset = 0;
                }
            }
            Command::Move(Motion::Line(row)) if tree_focus => {
                viewer.move_tree_cursor(
                    (*row).min(viewer.tree_rows.len().saturating_sub(1)),
                    area.height,
                );
            }
            Command::ScrollPage { down, size, count } if tree_focus => {
                viewer.scroll_tree(*down, *size, *count, area.height);
            }
            Command::ScrollPage { down, .. } => viewer.step(
                *down,
                (usize::from(area.height) / 2).max(1),
                area.width,
                area.height,
            ),
            Command::GitJump { backward, count } if !viewer.editable && !tree_focus => {
                viewer.hunk = step(
                    viewer.hunk,
                    !backward,
                    *count,
                    viewer.hunks().len().saturating_sub(1),
                );
                viewer.offset = 0;
            }
            Command::Pane(_)
            | Command::Quit { .. }
            | Command::QuitAll { .. }
            | Command::PickDocuments
            | Command::PickKeybindings
            | Command::ProjectRoot(_)
            | Command::AutoProjectRoot
            | Command::ToggleBottomTerminal
            | Command::ShowUsage
            | Command::ShowMessages
            | Command::ShowHealth(_)
            | Command::Message(_)
            | Command::CancelSelection => return None,
            Command::CloseBuffer { .. } if !tree_focus => return None,
            _ => {
                self.message = if tree_focus {
                    "Changed-file tree is read-only"
                } else {
                    "Comparison is read-only"
                }
                .into()
            }
        }
        Some(None)
    }
}
