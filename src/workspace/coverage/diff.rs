//! Coverage addresses changes in patch order, independently of display layout.

use super::{FileCoverage, Scope};
pub(crate) use crate::workspace::git::viewer::ReviewSpec;
use crate::{
    document::Document,
    editing::{Mode, panes::DiffStage},
    workspace::{
        DiffHunk, DiffLine, DiffViewer, DocumentView, Effect, PatchText, PreviewContent, Viewport,
        Workspace,
    },
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, VecDeque},
    ops::Range,
    path::PathBuf,
    sync::{Arc, Mutex, Weak},
};

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Rows {
    fingerprints: Vec<u128>,
    layout: Vec<ChangedHunk>,
    // Renderer and coverage ticks commonly see the same immutable patch. Do
    // not rehash it each frame or keep obsolete comparison text alive.
    #[serde(skip)]
    checked: Mutex<Option<CheckedPatch>>,
}

impl Clone for Rows {
    fn clone(&self) -> Self {
        Self {
            fingerprints: self.fingerprints.clone(),
            layout: self.layout.clone(),
            checked: Mutex::default(),
        }
    }
}

struct CheckedPatch {
    hunks: Arc<[Weak<DiffHunk>]>,
    matches: bool,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ChangedHunk {
    old_start: usize,
    new_start: usize,
    removed: usize,
    added: usize,
}

impl From<&DiffHunk> for ChangedHunk {
    fn from(hunk: &DiffHunk) -> Self {
        Self {
            old_start: hunk.old_start,
            new_start: hunk.new_start,
            removed: hunk.old.len(),
            added: hunk.new.len(),
        }
    }
}

impl Rows {
    pub(super) fn new(hunks: &[Arc<DiffHunk>]) -> Self {
        Self {
            fingerprints: fingerprints(hunks).collect(),
            layout: hunks.iter().map(|hunk| hunk.as_ref().into()).collect(),
            checked: Mutex::default(),
        }
    }

    pub(super) fn len(&self) -> usize {
        self.fingerprints.len()
    }

    fn matches(&self, hunks: &[Arc<DiffHunk>]) -> bool {
        let mut checked = self.checked.lock().ok();
        if let Some(cache) = checked.as_deref().and_then(Option::as_ref)
            && cache.hunks.len() == hunks.len()
            && cache
                .hunks
                .iter()
                .zip(hunks)
                .all(|(old, new)| old.as_ptr() == Arc::as_ptr(new))
        {
            return cache.matches;
        }
        let matches = self
            .layout
            .iter()
            .cloned()
            .eq(hunks.iter().map(|hunk| hunk.as_ref().into()))
            && self.fingerprints.iter().copied().eq(fingerprints(hunks));
        if let Some(checked) = &mut checked {
            **checked = Some(CheckedPatch {
                hunks: hunks.iter().map(Arc::downgrade).collect(),
                matches,
            });
        }
        matches
    }
}

fn fingerprints(hunks: &[Arc<DiffHunk>]) -> impl Iterator<Item = u128> + '_ {
    hunks.iter().flat_map(|hunk| {
        hunk.old
            .iter()
            .map(|line| fingerprint(line, false))
            .chain(hunk.new.iter().map(|line| fingerprint(line, true)))
    })
}

fn fingerprint(line: &DiffLine, added: bool) -> u128 {
    let digest = Sha256::digest(line.text.as_bytes());
    let mut tag = [0; 16];
    tag.copy_from_slice(&digest[..16]);
    // Keep side and missing terminator distinct, independently of the hash.
    tag[0] = (tag[0] & 0x3f) | (u8::from(added) << 7) | (u8::from(line.no_newline) << 6);
    u128::from_be_bytes(tag)
}

pub(super) fn remap(old: &Rows, new: &Rows) -> Vec<(usize, usize)> {
    if old.layout == new.layout && old.fingerprints == new.fingerprints {
        return (0..old.len()).map(|i| (i, i)).collect();
    }
    fn unique(rows: &Rows) -> BTreeMap<u128, Option<usize>> {
        let mut matches = BTreeMap::new();
        for (index, &identity) in rows.fingerprints.iter().enumerate() {
            matches
                .entry(identity)
                .and_modify(|prior| *prior = None)
                .or_insert(Some(index));
        }
        matches
    }
    let previous = unique(old);
    let current = unique(new);
    old.fingerprints
        .iter()
        .enumerate()
        .filter_map(|(index, identity)| {
            let to = current.get(identity).copied().flatten()?;
            (previous.get(identity) == Some(&Some(index))).then_some((index, to))
        })
        .collect()
}

fn change_count(hunk: &DiffHunk) -> usize {
    hunk.old.len() + hunk.new.len()
}

pub(crate) fn locate(
    hunks: &[Arc<DiffHunk>],
    mut ordinal: usize,
    split: bool,
) -> Option<(usize, usize)> {
    for (index, hunk) in hunks.iter().enumerate() {
        let count = change_count(hunk);
        if ordinal < count {
            let slot = if split && ordinal >= hunk.old.len() {
                ordinal - hunk.old.len()
            } else {
                ordinal
            };
            return Some((index, hunk.before.len() + 1 + slot));
        }
        ordinal -= count;
    }
    None
}

/// The two change ordinals on a painted row. Offset zero is the hunk header.
#[cfg(test)]
fn display_changes(
    hunk: &DiffHunk,
    first: usize,
    offset: usize,
    split: bool,
) -> (Option<usize>, Option<usize>) {
    let Some(slot) = offset.checked_sub(hunk.before.len() + 1) else {
        return (None, None);
    };
    let removed = (slot < hunk.old.len()).then_some(first + slot);
    let added = if split {
        (slot < hunk.new.len()).then_some(first + hunk.old.len() + slot)
    } else {
        (slot >= hunk.old.len() && slot < change_count(hunk)).then_some(first + slot)
    };
    (removed, added)
}

#[derive(Clone, Eq, PartialEq)]
pub(super) struct DiffSample {
    pub(super) path: PathBuf,
    pub(super) cursor: (usize, usize),
    pub(super) lines: Vec<usize>,
}

#[derive(Clone, Copy)]
pub(in crate::workspace) enum Visit {
    File { first_unseen: Option<usize> },
    Row(usize),
}

impl Visit {
    pub(in crate::workspace) fn ordinal(self) -> usize {
        match self {
            Self::File { first_unseen } => first_unseen.unwrap_or(0),
            Self::Row(ordinal) => ordinal,
        }
    }
}

impl Workspace {
    pub(in crate::workspace) fn open_coverage_diff(
        &mut self,
        root: PathBuf,
        spec: ReviewSpec,
        target: Option<(PathBuf, Visit)>,
    ) -> Option<Effect> {
        self.show_review_diff(root, spec, target)
    }

    pub(super) fn refresh_coverage_diff(&mut self) {
        let Some(coverage) = self.active_coverage() else {
            return;
        };
        if let Scope::Diff(spec) = &coverage.scope {
            let (root, spec) = (coverage.root.clone(), spec.clone());
            self.refresh_review_diff(&root, &spec);
        }
    }

    /// Only expose visits against the exact patch being drawn, not the last
    /// result for the same path or a comparison against another baseline.
    pub(crate) fn diff_coverage_file(&self, viewer: &DiffViewer) -> Option<&FileCoverage> {
        let coverage = self.active_coverage()?;
        let Scope::Diff(spec) = &coverage.scope else {
            return None;
        };
        let file = viewer.data.selected.as_ref()?;
        if coverage.root != viewer.data.root
            || *spec != viewer.review_spec()
            || file
                .conflict
                .is_some_and(|side| side.stage != DiffStage::Ours)
            || file
                .path
                .ancestors()
                .any(|path| coverage.excluded.contains(path))
        {
            return None;
        }
        let visits = coverage.files.get(&file.path)?;
        visits
            .rows()?
            .matches(file.hunks.as_ref().ok()?)
            .then_some(visits)
    }

    fn focused_coverage_diff(&self) -> Option<&DiffViewer> {
        let viewer = self.diff_viewer(self.active_pane())?;
        if viewer.tree_focus
            || !self.coverage_target_focused()
            || (viewer.editable && viewer.compared_revision != Some(self.document.revision()))
        {
            return None;
        }
        self.diff_coverage_file(viewer)?;
        Some(viewer)
    }

    pub(super) fn diff_coverage_sample(&self) -> Option<DiffSample> {
        if !self.modal.is_idle_normal()
            || self
                .diff_text()
                .is_some_and(|target| !target.modal.is_idle_normal())
        {
            return None;
        }
        let viewer = self.focused_coverage_diff()?;
        let path = viewer.data.selected.as_ref()?.path.clone();
        let area = self.active_pane_area();
        let (tree, split) = viewer.layout(area.width);
        let width = area.width.saturating_sub(tree + u16::from(tree != 0));
        if width == 0 || area.height == 0 {
            return None;
        }
        let height = usize::from(area.height.saturating_sub(u16::from(area.height > 1)));
        let (cursor, lines) = if let Some((patch, first)) = self.shown_review_patch(viewer) {
            let lines = patch_sample(patch, height)?
                .into_iter()
                .map(|ordinal| first + ordinal)
                .collect();
            (
                (patch.buffer.cursor_line(), patch.buffer.view.cursor),
                lines,
            )
        } else if viewer.editable && self.preview().is_none() {
            let (document, view, viewport) = self.pane_document_viewport(self.active_pane())?;
            let (_, base) = viewport.caret?;
            let rows = working_rows(
                document,
                view,
                viewport,
                viewer.hunks(),
                split,
                height,
                true,
            );
            let lines = working_sample(&rows, usize::from(base), !split || width >= 3)?;
            ((self.cursor_line(), self.view.cursor), lines)
        } else {
            return None;
        };
        Some(DiffSample {
            path,
            cursor,
            lines,
        })
    }

    /// A focused reader pins its hunk. After reload or refresh it is still
    /// readable, but does not count towards a different live comparison.
    fn shown_review_patch<'a>(&'a self, viewer: &'a DiffViewer) -> Option<(&'a PatchText, usize)> {
        let Some(preview) = self.preview() else {
            return Some((viewer.snapshot.as_ref()?, 0));
        };
        let PreviewContent::ComparisonHunk { index, hunk, .. } = &preview.content else {
            return None;
        };
        let index = index.checked_sub(1)?;
        let hunks = viewer.hunks();
        if !Arc::ptr_eq(hunks.get(index)?, hunk) {
            return None;
        }
        let first = hunks[..index].iter().map(|h| change_count(h)).sum();
        Some((preview.comparison.as_ref()?, first))
    }

    pub(super) fn diff_coverage_selection(&self) -> Option<(PathBuf, Option<Range<usize>>)> {
        let viewer = self.focused_coverage_diff()?;
        let path = viewer.data.selected.as_ref()?.path.clone();
        if let Some((patch, first)) = self.shown_review_patch(viewer) {
            let buffer = &patch.buffer;
            return match buffer.modal.mode() {
                Mode::Normal => Some((path, None)),
                Mode::Visual(_) => {
                    let a = buffer.document.line_of(buffer.view.selection?.anchor);
                    let b = buffer.cursor_line();
                    let mut ordinals = patch.rows[a.min(b)..=a.max(b)]
                        .iter()
                        .filter_map(|row| row.ordinal);
                    let start = ordinals.next()?;
                    let end = ordinals.next_back().unwrap_or(start) + 1;
                    Some((path, Some(first + start..first + end)))
                }
                _ => None,
            };
        }
        if self.preview().is_some() || !viewer.editable {
            return None;
        }
        match self.modal.mode() {
            Mode::Normal => Some((path, None)),
            Mode::Visual(_) => {
                let a = self.document.line_of(self.view.selection?.anchor);
                let b = self.cursor_line();
                let range = visual_range(viewer.hunks(), a.min(b)..a.max(b) + 1)?;
                Some((path, Some(range)))
            }
            _ => None,
        }
    }

    pub(super) fn diff_coverage_position(&self) -> Option<(PathBuf, usize)> {
        let viewer = self.focused_coverage_diff()?;
        let ordinal = if let Some((patch, first)) = self.shown_review_patch(viewer) {
            patch
                .ordinal_at_or_before_cursor()
                .map_or_else(|| first.checked_sub(1), |ordinal| Some(first + ordinal))?
        } else if viewer.editable && self.preview().is_none() {
            working_position(viewer.hunks(), self.cursor_line())?
        } else {
            return None;
        };
        Some((viewer.data.selected.as_ref()?.path.clone(), ordinal))
    }

    /// The caret can already be on an unseen addition in the only remaining
    /// region, without being able to inspect its removed text inline.
    pub(super) fn unseen_removed_in_working_hunk(
        &self,
        backward: bool,
    ) -> Option<(PathBuf, usize)> {
        let viewer = self
            .focused_coverage_diff()
            .filter(|viewer| viewer.editable)?;
        if self.preview().is_some() {
            return None;
        }
        let file = self.diff_coverage_file(viewer)?;
        let current = self.cursor_line();
        let mut first = 0;
        for hunk in viewer.hunks() {
            if (hunk.new_start..hunk.new_start + hunk.new.len()).contains(&current) {
                let added = first + hunk.old.len() + current - hunk.new_start;
                let unseen = file.unseen().find(|region| region.contains(&added))?;
                let start = unseen.start.max(first);
                let end = unseen.end.min(first + hunk.old.len());
                return (start < end).then(|| {
                    (
                        viewer
                            .data
                            .selected
                            .as_ref()
                            .expect("focused comparison has a file")
                            .path
                            .clone(),
                        if backward { end - 1 } else { start },
                    )
                });
            }
            first += change_count(hunk);
        }
        None
    }
}

fn patch_sample(patch: &PatchText, height: usize) -> Option<Vec<usize>> {
    let (document, view) = (&patch.buffer.document, &patch.buffer.view);
    view.viewport()?.caret?;
    let row = document.line_of(view.cursor);
    let start = row.saturating_sub(4).max(view.top_line);
    let end = (row + 5).min(view.top_line + height).min(patch.rows.len());
    Some(
        patch
            .rows
            .get(start..end)?
            .iter()
            .filter_map(|row| row.ordinal)
            .collect(),
    )
}

fn working_position(hunks: &[Arc<DiffHunk>], line: usize) -> Option<usize> {
    let mut first = 0;
    for hunk in hunks {
        if line < hunk.new_start || (line == hunk.new_start && hunk.new.is_empty()) {
            break;
        }
        if line < hunk.new_start + hunk.new.len() {
            return Some(first + hunk.old.len() + line - hunk.new_start);
        }
        first += change_count(hunk);
    }
    first.checked_sub(1)
}

fn visual_range(hunks: &[Arc<DiffHunk>], lines: Range<usize>) -> Option<Range<usize>> {
    let mut first = 0;
    let mut range: Option<Range<usize>> = None;
    for hunk in hunks {
        let start = lines.start.max(hunk.new_start);
        let end = lines.end.min(hunk.new_start + hunk.new.len());
        if start < end {
            let added = first + hunk.old.len();
            let start = added + start - hunk.new_start;
            let end = added + end - hunk.new_start;
            range = Some(range.map_or(start..end, |range| range.start..end));
        }
        first += change_count(hunk);
    }
    range
}

/// Display projection shared by paint and exposure. A working row refers to a
/// prepared editor row, while changes use stable patch ordinals.
pub(crate) struct WorkingRow {
    pub(crate) working: Option<usize>,
    pub(crate) changed: bool,
    pub(crate) old: Option<usize>,
    pub(crate) old_changed: bool,
    pub(crate) removed: Option<usize>,
    pub(crate) added: Option<usize>,
    logical_line: Option<usize>,
}

pub(crate) fn working_rows(
    document: &Document,
    view: &DocumentView,
    viewport: &Viewport,
    hunks: &[Arc<DiffHunk>],
    split: bool,
    height: usize,
    coverage: bool,
) -> Vec<WorkingRow> {
    if height == 0 {
        return Vec::new();
    }
    let caret = viewport.caret.map_or(0, |(_, y)| usize::from(y));
    let mut rows = VecDeque::with_capacity(height);
    let mut showed_caret = false;
    let mut push = |row: WorkingRow| {
        if rows.len() == height {
            if showed_caret {
                return;
            }
            rows.pop_front();
        }
        showed_caret |= row.working == Some(caret);
        rows.push_back(row);
    };
    let ordinals = coverage.then(|| {
        let mut first = 0;
        hunks
            .iter()
            .map(|hunk| {
                let start = first;
                first += change_count(hunk);
                start
            })
            .collect::<Vec<_>>()
    });
    let first = |index| {
        ordinals
            .as_ref()
            .and_then(|offsets| offsets.get(index).copied())
    };
    let wrapped = viewport.wrapped.as_ref();
    let base_rows = wrapped.map_or_else(
        || height.min(document.line_count().saturating_sub(view.top_line)),
        |layout| layout.rows.len(),
    );
    for base in 0..=base_rows {
        let (line, leading) = if base == base_rows {
            // A deletion after the final working line has no editable row.
            let following = wrapped
                .and_then(|layout| layout.rows.last())
                .map_or(view.top_line + base, |segment| {
                    segment.start.line + usize::from(segment.last)
                });
            if following != document.line_count() {
                break;
            }
            (following, true)
        } else {
            wrapped.map_or((view.top_line + base, true), |layout| {
                let start = layout.rows[base].start;
                (start.line, start.byte == 0)
            })
        };
        let finished = hunks.partition_point(|h| h.new_start + h.new.len() <= line);
        let prior = finished.checked_sub(1).and_then(|i| hunks.get(i));
        let current = hunks.get(finished).filter(|h| h.new_start <= line);
        if leading {
            let mut push_old = |hunk: &DiffHunk, begin: Option<usize>, skipped: usize| {
                let from = skipped.max(hunk.old.len().saturating_sub(height));
                for index in from..hunk.old.len() {
                    push(WorkingRow {
                        working: None,
                        changed: false,
                        old: Some(hunk.old_start + index),
                        old_changed: true,
                        removed: begin.map(|first| first + index),
                        added: None,
                        logical_line: None,
                    });
                }
            };
            if let Some(h) = prior.filter(|h| h.new_start + h.new.len() == line) {
                let skipped = if split {
                    h.new.len()
                } else if h.new.is_empty() {
                    0
                } else {
                    h.old.len()
                };
                push_old(h, first(finished - 1), skipped);
            }
            if !split && let Some(h) = current.filter(|h| h.new_start == line) {
                push_old(h, first(finished), 0);
            }
        }
        if base == base_rows {
            break;
        }
        let (old, removed) = if !leading {
            (None, None)
        } else if let Some(h) = current {
            let index = line - h.new_start;
            let old = (index < h.old.len()).then_some(h.old_start + index);
            let removed = first(finished)
                .filter(|_| split && old.is_some())
                .map(|first| first + index);
            (old, removed)
        } else {
            let line = prior.map_or(line, |h| {
                h.old_start + h.old.len() + line - (h.new_start + h.new.len())
            });
            (Some(line), None)
        };
        push(WorkingRow {
            working: Some(base),
            changed: current.is_some(),
            old,
            old_changed: leading && current.is_some(),
            removed,
            added: current
                .zip(first(finished))
                .map(|(h, first)| first + h.old.len() + line - h.new_start),
            logical_line: Some(line),
        });
    }
    rows.into()
}

fn working_sample(rows: &[WorkingRow], base: usize, show_removed: bool) -> Option<Vec<usize>> {
    let caret = rows.iter().position(|row| row.working == Some(base))?;
    let same_line = |left: &WorkingRow, right: &WorkingRow| {
        left.logical_line.is_some() && left.logical_line == right.logical_line
    };
    let mut start = caret;
    let mut end = caret;
    for distance in 0..=4 {
        while start > 0 && same_line(&rows[start - 1], &rows[start]) {
            start -= 1;
        }
        while end + 1 < rows.len() && same_line(&rows[end], &rows[end + 1]) {
            end += 1;
        }
        if distance < 4 {
            start = start.saturating_sub(1);
            end = (end + 1).min(rows.len() - 1);
        }
    }
    let mut lines = Vec::new();
    for row in &rows[start..=end] {
        if show_removed {
            lines.extend(row.removed);
        }
        lines.extend(row.added);
    }
    lines.sort_unstable();
    lines.dedup();
    Some(lines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{editing::Input, terminal_ui, theme::Theme, workspace::DiffContextLine};
    use ratatui::{Terminal, backend::TestBackend};
    use std::{
        fs,
        path::Path,
        process::Command,
        time::{Duration, Instant},
    };

    fn hunk(at: usize, old: &[&str], new: &[&str]) -> Arc<DiffHunk> {
        let lines = |text: &[&str]| {
            text.iter()
                .enumerate()
                .map(|(i, text)| DiffLine {
                    number: at + i + 1,
                    text: (*text).into(),
                    no_newline: false,
                })
                .collect()
        };
        let context = |number| DiffContextLine {
            old_number: number,
            new_number: number,
            text: "context".into(),
        };
        Arc::new(DiffHunk {
            header: "@@".into(),
            old_start: at,
            new_start: at,
            before: vec![context(at)],
            old: lines(old),
            new: lines(new),
            after: vec![context(at + old.len().max(new.len()) + 1)],
        })
    }

    #[test]
    fn patch_remapping_matches_only_unique_unchanged_rows_on_the_same_side() {
        let old = Rows::new(&[hunk(
            2,
            &["removed", "flip", "same", "same"],
            &["added", "gone"],
        )]);
        let new = Rows::new(&[hunk(12, &["same", "removed"], &["fresh", "flip", "added"])]);
        assert_eq!(remap(&old, &new), [(0, 1), (4, 4)]);
        assert_eq!(remap(&new, &old), [(1, 0), (4, 4)]);

        let duplicate = Rows::new(&[hunk(12, &["removed", "removed"], &["added"])]);
        assert_eq!(remap(&old, &duplicate), [(4, 2)]);
    }

    #[test]
    fn duplicate_visits_are_kept_only_for_an_identical_patch() {
        let patch = [hunk(2, &["repeat", "repeat"], &["added"])];
        let original = Rows::new(&patch);
        let saved = serde_json::to_string(&original).unwrap();
        assert!(!saved.contains("repeat"));
        let restored: Rows = serde_json::from_str(&saved).unwrap();
        assert_eq!(restored.len(), 3);
        assert_eq!(remap(&original, &restored), [(0, 0), (1, 1), (2, 2)]);
        assert!(restored.matches(&patch));
        assert!(restored.matches(&[hunk(2, &["repeat", "repeat"], &["added"])]));
        let moved = [hunk(7, &["repeat", "repeat"], &["added"])];
        assert!(!restored.matches(&moved));
        assert!(!restored.matches(&moved));
        assert_eq!(remap(&original, &Rows::new(&moved)), [(2, 2)]);
        assert!(restored.matches(&patch));
    }

    #[test]
    fn changed_line_termination_is_a_new_row() {
        let original = Rows::new(&[hunk(2, &[], &["text"])]);
        let mut changed = hunk(2, &[], &["text"]);
        Arc::get_mut(&mut changed).unwrap().new[0].no_newline = true;
        assert!(!original.matches(std::slice::from_ref(&changed)));
        assert!(remap(&original, &Rows::new(&[changed])).is_empty());
    }

    #[test]
    fn patch_ordinals_round_trip_through_both_layouts() {
        let hunks = [hunk(2, &["x", "y"], &["z"]), hunk(9, &[], &["a", "b"])];
        for split in [true, false] {
            for ordinal in 0..5 {
                let (i, offset) = locate(&hunks, ordinal, split).unwrap();
                let (old, new) =
                    display_changes(&hunks[i], if i == 0 { 0 } else { 3 }, offset, split);
                assert!(old == Some(ordinal) || new == Some(ordinal));
            }
            assert_eq!(locate(&hunks, 5, split), None);
            assert_eq!(display_changes(&hunks[0], 0, 0, split), (None, None));
            assert_eq!(display_changes(&hunks[0], 0, 1, split), (None, None));
        }
        assert_eq!(locate(&hunks, 2, true), Some((0, 2)));
        assert_eq!(locate(&hunks, 2, false), Some((0, 4)));
    }

    #[test]
    fn live_projection_samples_only_painted_change_rows() {
        let document = Document::from_text("zero\none\ntwo\nthree\nfour\nfive\nsix\n");
        let mut workspace = Workspace::new(document);
        workspace.layout_panes(80, 12);
        let (document, view, viewport) = workspace
            .pane_document_viewport(workspace.active_pane())
            .unwrap();
        assert_eq!(viewport.caret.unwrap().1, 0);
        let hunks = [hunk(1, &["old one", "extra"], &["one"])];
        let unified = working_rows(document, view, viewport, &hunks, false, 4, true);
        assert_eq!(working_sample(&unified, 0, true), Some(vec![0, 1, 2]));
        let split = working_rows(document, view, viewport, &hunks, true, 2, true);
        assert_eq!(working_sample(&split, 0, true), Some(vec![0, 2]));
        assert_eq!(working_sample(&split, 0, false), Some(vec![2]));
        assert!(working_sample(&split, 4, true).is_none());
    }

    #[test]
    fn visual_range_requires_changed_working_lines_and_keeps_patch_order() {
        let hunks = [hunk(2, &["a"], &["b", "c"]), hunk(9, &["d"], &["e"])];
        assert_eq!(visual_range(&hunks, 3..4), Some(2..3));
        assert_eq!(visual_range(&hunks, 3..10), Some(2..5));
        assert_eq!(visual_range(&hunks, 4..9), None);
        assert_eq!(working_position(&hunks, 0), None);
        assert_eq!(working_position(&hunks, 3), Some(2));
        assert_eq!(working_position(&hunks, 7), Some(2));
    }

    fn git(root: &Path, args: &[&str]) {
        let output = Command::new("git")
            .current_dir(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    // Return the number of cells shaded explored and unexplored, respectively.
    fn shaded_cells(
        terminal: &mut Terminal<TestBackend>,
        workspace: &mut Workspace,
    ) -> (usize, usize) {
        let theme = Theme::default();
        terminal
            .draw(|frame| terminal_ui::render_with_theme(frame, workspace, &theme))
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .fold((0, 0), |(explored, unexplored), cell| {
                (
                    explored + usize::from(cell.bg == theme.exploration.explored_background.into()),
                    unexplored
                        + usize::from(cell.bg == theme.exploration.unexplored_background.into()),
                )
            })
    }

    #[tokio::test]
    async fn diff_shading_matches_added_and_removed_ordinals_in_both_layouts() {
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path().canonicalize().unwrap();
        let path = root.join("sample.txt");
        git(&root, &["init", "-q"]);
        let tail = "context\n".repeat(10);
        fs::write(
            &path,
            format!("keep before\nold seen\nold unseen\nkeep after\n{tail}"),
        )
        .unwrap();
        git(&root, &["add", "--", "sample.txt"]);
        git(
            &root,
            &[
                "-c",
                "user.name=Review Test",
                "-c",
                "user.email=review@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "base",
            ],
        );
        fs::write(
            &path,
            format!(
                "keep before\nnew unseen\nnew seen{}\nkeep after\n{tail}",
                "a".repeat(34)
            ),
        )
        .unwrap();

        let theme = Theme::default();
        let width = 72;
        for (spec, command) in [
            (ReviewSpec::Unstaged, "gitdiff"),
            (ReviewSpec::Staged, "gitdiffall --staged"),
        ] {
            let live = spec == ReviewSpec::Unstaged;
            if !live {
                git(&root, &["add", "--", "sample.txt"]);
            }
            for (columns, split) in [("--unified", false), ("--side-by-side", true)] {
                let mut workspace = Workspace::open(&path).unwrap();
                let mut terminal = Terminal::new(TestBackend::new(width, 14)).unwrap();
                workspace.start_coverage(root.clone(), Scope::Diff(spec.clone()), Vec::new());
                let now = Instant::now();
                let scan = workspace.next_coverage_scan(now).0.unwrap();
                workspace.finish_coverage_scan(scan.run().await, now);
                workspace.handle(Input::Char(':'));
                workspace.handle(Input::Paste(format!("{command} --no-tree {columns}")));
                let Some(Effect::GitDiff(open)) = workspace.handle(Input::Enter) else {
                    panic!("expected a diff request: {}", workspace.message);
                };
                workspace.finish_git_diff(open.run().await);
                if live {
                    let refresh = workspace
                        .git_refresh(workspace.git_snapshot().unwrap())
                        .unwrap();
                    workspace.finish_git_refresh(refresh.run().await);
                    workspace.set_soft_wrap(Some(true));
                }
                let file = workspace
                    .explorations
                    .active_mut()
                    .unwrap()
                    .files
                    .get_mut(&path)
                    .unwrap();
                assert_eq!(file.counts(), (0, 4));
                assert!(file.mark_rows([0, 3]));
                workspace.take_feedback();
                assert_eq!(shaded_cells(&mut terminal, &mut workspace), (0, 0));
                let before = terminal.backend().buffer().clone();

                for key in " x".chars() {
                    workspace.handle(Input::Char(key));
                }
                assert!(
                    workspace
                        .prefix_suggestions(workspace.prefix_deadline().unwrap())
                        .iter()
                        .any(|hint| hint.starts_with("Space xs "))
                );
                workspace.handle(Input::Char('s'));
                assert!(workspace.take_feedback().is_empty());
                let shaded = if live { 6 } else { 8 };
                let continuation = if live && split { 2 } else { 0 };
                assert_eq!(
                    shaded_cells(&mut terminal, &mut workspace),
                    (shaded + continuation, shaded)
                );
                let buffer = terminal.backend().buffer();
                let body_width = usize::from(width);
                let added_sign = if live { "┃" } else { "+" };
                for (line, added, visited, sign) in [
                    ("old seen", false, true, Some("-")),
                    ("old unseen", false, false, Some("-")),
                    ("new unseen", true, false, Some(added_sign)),
                    ("new seen", true, true, Some(added_sign)),
                    ("keep before", false, false, None),
                    ("keep after", false, false, None),
                ] {
                    let side = if split && added {
                        usize::from(width.div_ceil(2))
                    } else {
                        0
                    };
                    let number_width = if live && added { 2 } else { 4 };
                    let (y, column) = buffer
                        .content()
                        .chunks(body_width)
                        .enumerate()
                        .find_map(|(y, row)| {
                            let column = row[side..].windows(line.len()).position(|cells| {
                                cells
                                    .iter()
                                    .zip(line.bytes())
                                    .all(|(cell, byte)| cell.symbol().as_bytes() == [byte])
                            })?;
                            Some((y, side + column))
                        })
                        .unwrap_or_else(|| panic!("missing {line:?} for {spec:?} {columns}"));
                    if continuation != 0 && line == "new seen" {
                        let next = (y + 1) * body_width + side;
                        let next_row = &buffer.content()[next..next + number_width + 2];
                        assert!(next_row[..number_width].iter().all(|cell| {
                            cell.symbol() == " "
                                && cell.bg == theme.exploration.explored_background.into()
                        }));
                        assert_eq!(next_row[number_width].symbol(), "┃");
                        assert_eq!(next_row[number_width].bg, theme.git.added_background.into());
                        assert_eq!(next_row[number_width + 1].symbol(), "a");
                    }
                    let start = y * body_width + side;
                    let text = y * body_width + column;
                    let row = &buffer.content()[start..text + line.len()];
                    let original = &before.content()[start..text + line.len()];
                    if let Some(sign) = sign {
                        assert!(
                            row[number_width..text - start]
                                .iter()
                                .any(|cell| cell.symbol() == sign)
                        );
                    }
                    let palette = theme.exploration;
                    for (i, (actual, old)) in row.iter().zip(original).enumerate() {
                        if sign.is_some() && i < number_width {
                            let bg = if visited {
                                palette.explored_background
                            } else {
                                palette.unexplored_background
                            };
                            assert_eq!(actual.bg, bg.into(), "{spec:?} {columns}: {line}");
                            assert_eq!(actual.symbol(), old.symbol());
                            assert_eq!(actual.modifier, old.modifier);
                            assert!(
                                actual.fg == palette.line_number.into()
                                    || actual.fg == palette.current_line_number.into()
                            );
                        } else {
                            assert_eq!(actual, old, "{spec:?} {columns}: {line}");
                        }
                    }
                }
                workspace.handle(Input::Char(':'));
                workspace.handle(Input::Paste("coverage show".into()));
                workspace.handle(Input::Enter);
                assert!(workspace.take_feedback().is_empty());
                assert_eq!(shaded_cells(&mut terminal, &mut workspace), (0, 0));
                let hidden = terminal.backend().buffer();
                let body_end = before.content().len() - body_width;
                assert_eq!(&hidden.content()[..body_end], &before.content()[..body_end]);

                if !live {
                    // Seven cells of signed prefix are dropped entirely when the
                    // snapshot has too little room for both numbers and text.
                    let narrow = if split { 17 } else { 8 };
                    let mut terminal = Terminal::new(TestBackend::new(narrow, 14)).unwrap();
                    assert_eq!(shaded_cells(&mut terminal, &mut workspace), (0, 0));
                    let before = terminal.backend().buffer().clone();
                    workspace.coverage_command(super::super::CoverageCommand::ToggleShading);
                    assert_eq!(shaded_cells(&mut terminal, &mut workspace), (0, 0));
                    assert_eq!(terminal.backend().buffer(), &before);
                }
            }
        }
    }

    #[tokio::test]
    async fn staged_exposure_and_shading_follow_only_the_matching_comparison() {
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path().canonicalize().unwrap();
        let file = root.join("sample.txt");
        git(&root, &["init", "-b", "main"]);
        fs::write(&file, "keep before\nold\nkeep after\n").unwrap();
        git(&root, &["add", "--", "sample.txt"]);
        git(
            &root,
            &[
                "-c",
                "user.name=Review Test",
                "-c",
                "user.email=review@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-m",
                "base",
            ],
        );
        fs::write(&file, "keep before\nnew\nkeep after\n").unwrap();
        git(&root, &["add", "--", "sample.txt"]);

        let mut workspace = Workspace::open(&file).unwrap();
        let mut terminal = Terminal::new(TestBackend::new(92, 14)).unwrap();
        assert_eq!(shaded_cells(&mut terminal, &mut workspace), (0, 0));
        workspace.start_coverage(root.clone(), Scope::Diff(ReviewSpec::Staged), Vec::new());
        let now = Instant::now();
        let scan = workspace.next_coverage_scan(now).0.unwrap();
        workspace.finish_coverage_scan(scan.run().await, now);
        assert!(workspace.diff_coverage_sample().is_none());
        let Some(Effect::GitDiff(request)) = workspace.next_coverage_open() else {
            panic!("expected a staged comparison request");
        };
        workspace.finish_git_diff(request.run().await);
        assert_eq!(shaded_cells(&mut terminal, &mut workspace), (0, 0));
        assert_eq!(workspace.diff_coverage_sample().unwrap().lines, [0, 1]);
        workspace.coverage_command(super::super::CoverageCommand::ToggleShading);

        workspace.show_messages();
        assert!(workspace.diff_coverage_selection().is_none());
        assert!(workspace.diff_coverage_sample().is_none());
        workspace.handle(Input::Escape);
        assert!(workspace.diff_coverage_selection().is_some());

        workspace.handle(Input::Control('h'));
        assert!(workspace.diff_coverage_sample().is_none());
        workspace.handle(Input::Control('l'));
        assert!(workspace.diff_coverage_sample().is_some());
        for key in ['g', '/'] {
            workspace.handle(Input::Char(key));
        }
        assert!(workspace.preview().is_some());
        assert!(workspace.diff_coverage_sample().is_none());
        for key in ['g', '/'] {
            workspace.handle(Input::Char(key));
        }
        assert!(
            workspace
                .preview()
                .is_some_and(|preview| preview.cursor.focused)
        );
        assert_eq!(shaded_cells(&mut terminal, &mut workspace), (0, 8));
        assert_eq!(
            workspace.tick_coverage(now),
            super::super::CoverageTick::Idle
        );
        workspace.handle(Input::Char('j'));
        assert_eq!(workspace.diff_coverage_sample().unwrap().lines, [0, 1]);
        let deadline = now + Duration::from_millis(350);
        assert_eq!(
            workspace.tick_coverage(now),
            super::super::CoverageTick::Wait(deadline)
        );
        assert_eq!(
            workspace.tick_coverage(deadline),
            super::super::CoverageTick::Changed
        );
        assert_eq!(shaded_cells(&mut terminal, &mut workspace), (8, 0));
        workspace.handle(Input::Escape);

        workspace.coverage_command(super::super::CoverageCommand::Mark(false));
        assert_eq!(shaded_cells(&mut terminal, &mut workspace), (0, 8));
        workspace.coverage_command(super::super::CoverageCommand::Mark(true));
        assert_eq!(shaded_cells(&mut terminal, &mut workspace), (8, 0));

        // The viewer may update before the scan. Even though the file path
        // and review specification still agree, its rows no longer match.
        fs::write(&file, "keep before\nnewer\nkeep after\n").unwrap();
        git(&root, &["add", "--", "sample.txt"]);
        workspace.refresh_review_diff(&root, &ReviewSpec::Staged);
        let request = workspace.next_git_diff_update().unwrap();
        workspace.finish_git_diff(request.run().await);
        let viewer = workspace.diff_viewer(workspace.active_pane()).unwrap();
        assert_eq!(viewer.hunks()[0].new[0].text, "newer");
        assert!(workspace.diff_coverage_file(viewer).is_none());
        assert!(workspace.diff_coverage_sample().is_none());
        assert_eq!(shaded_cells(&mut terminal, &mut workspace), (0, 0));
    }
}
