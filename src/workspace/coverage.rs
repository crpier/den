//! Independent, opt-in explorations of source files or a Git comparison.
mod commands;
pub use commands::CoverageCommand;
pub(crate) mod diff;
mod file;
pub(super) mod menu;
mod source;
mod store;
mod worker;

pub(crate) use file::FileCoverage;
pub use store::{CoverageChanges, CoverageState};
pub use worker::{CoverageScan, CoverageScanReply};

use std::{
    cell::OnceCell,
    collections::{BTreeMap, BTreeSet, hash_map::RandomState},
    hash::BuildHasher,
    ops::Range,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use super::{
    DiffReply, Document, DocumentId, Effect, Mode, PaneId, PreviewContent, Workspace,
    git::viewer::ReviewSpec,
};
use file::Stamp;

const MAX_SETS: usize = 64;
const MAX_EXPLICIT_FILES: usize = 256;
const MAX_LINES: usize = 256 * 1024;
const MAX_SOURCE_BYTES: usize = 4 * 1024 * 1024;
const NEARBY: usize = 4;
const DWELL: Duration = Duration::from_millis(350);
const COMPLETE_FEEDBACK: &str = "Exploration complete: 100% visited";

#[derive(Debug, Eq, PartialEq)]
pub enum CoverageTick {
    Idle,
    Wait(Instant),
    Changed,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(in crate::workspace) enum Scope {
    Files,
    Project,
    Diff(ReviewSpec),
}

pub(crate) enum ProgressUnit {
    Lines,
    ChangedRows,
}

impl ProgressUnit {
    pub(crate) fn label(&self) -> &'static str {
        match self {
            Self::Lines => "lines",
            Self::ChangedRows => "changed rows",
        }
    }
}

pub(crate) struct ExplorationProgress {
    pub(crate) seen: usize,
    pub(crate) total: usize,
    pub(crate) visited_files: usize,
    pub(crate) total_files: usize,
    pub(crate) unit: ProgressUnit,
}

impl ExplorationProgress {
    pub(crate) fn percent(&self) -> usize {
        percent(self.seen, self.total)
    }
}

fn percent(seen: usize, total: usize) -> usize {
    seen.saturating_mul(100)
        .checked_div(total)
        .unwrap_or_default()
}

#[derive(Clone, Copy)]
struct ScannedFile {
    pub lines: usize,
    pub digest: [u8; 32],
}

pub(in crate::workspace) struct Coverage {
    pub id: u64,
    pub root: PathBuf,
    pub scope: Scope,
    pub files: BTreeMap<PathBuf, FileCoverage>,
    pub excluded: BTreeSet<PathBuf>,
    paths: Vec<PathBuf>,
    ready: bool,
    requested: bool,
    generation: u64,
    due: Option<Instant>,
    signature: Option<u64>,
    // Last observed rows on the other side of the index. They establish that
    // a matching destination row is newly present, not already reviewed there.
    counterpart: Option<BTreeMap<PathBuf, diff::Rows>>,
    counterpart_signature: Option<u64>,
}

impl Coverage {
    fn new(id: u64, root: PathBuf, scope: Scope, paths: Vec<PathBuf>) -> Self {
        Self {
            id,
            root,
            scope,
            files: BTreeMap::new(),
            excluded: BTreeSet::new(),
            paths,
            ready: false,
            requested: false,
            generation: 0,
            due: None,
            signature: None,
            counterpart: None,
            counterpart_signature: None,
        }
    }

    pub fn label(&self) -> String {
        match &self.scope {
            Scope::Files => match self.paths.as_slice() {
                [path] => format!(
                    "File · {}",
                    path.file_name()
                        .unwrap_or(path.as_os_str())
                        .to_string_lossy()
                ),
                paths => format!("Files · {} selected", paths.len()),
            },
            Scope::Project => "Project".into(),
            Scope::Diff(spec) => match spec {
                ReviewSpec::Unstaged => "Unstaged changes".into(),
                ReviewSpec::Staged => "Staged changes".into(),
                ReviewSpec::Commit(rev) => {
                    format!("Commit {}", rev.chars().take(12).collect::<String>())
                }
                ReviewSpec::Compare(revs) => format!("Compare {revs}"),
            },
        }
    }

    fn progress(&self) -> ExplorationProgress {
        let mut progress = ExplorationProgress {
            seen: 0,
            total: 0,
            visited_files: 0,
            total_files: self.files.len(),
            unit: match self.scope {
                Scope::Files | Scope::Project => ProgressUnit::Lines,
                Scope::Diff(_) => ProgressUnit::ChangedRows,
            },
        };
        for file in self.files.values() {
            let (seen, total) = file.counts();
            progress.seen += seen;
            progress.total += total;
            progress.visited_files += usize::from(seen > 0);
        }
        progress
    }

    fn complete(&self) -> bool {
        !self.files.is_empty() && self.files.values().all(FileCoverage::complete)
    }

    fn request(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.requested = true;
    }
}

#[derive(Clone, Eq, PartialEq)]
struct Location {
    pane: PaneId,
    document: Stamp,
    cursor: Cursor,
}

#[derive(Clone, Eq, PartialEq)]
enum Cursor {
    Source(usize),
    Diff { path: PathBuf, surface: DiffSurface },
}

#[derive(Clone, Eq, PartialEq)]
enum DiffSurface {
    Working(usize),
    Snapshot(usize),
    Hunk(usize),
    Tree,
}

#[derive(Eq, PartialEq)]
enum Sample {
    Source(Range<usize>),
    Diff(diff::DiffSample),
}

#[derive(Clone, Copy)]
struct BeforeStart {
    active: Option<u64>,
    suspended: Option<u64>,
    previous: Option<u64>,
}

#[derive(Default)]
pub(super) struct Explorations {
    sets: BTreeMap<u64, Coverage>,
    show_coverage_shading: bool,
    active: Option<u64>,
    suspended: Option<u64>,
    previous: Option<u64>,
    created: BTreeSet<u64>,
    dirty: BTreeSet<u64>,
    deleted: BTreeSet<u64>,
    movement: Option<Location>,
    pending: Option<(Location, Sample, Instant)>,
    open_after_scan: Option<(u64, Location)>,
    pending_open: Option<(u64, PathBuf, ReviewSpec)>,
    activation_request: Option<u64>,
    // Present only while the active diff awaits a successful first scan.
    before_start: Option<BeforeStart>,
}

impl Explorations {
    fn active_mut(&mut self) -> Option<&mut Coverage> {
        self.sets.get_mut(&self.active?)
    }

    fn insert_new(&mut self, set: Coverage) {
        self.created.insert(set.id);
        self.dirty.insert(set.id);
        self.sets.insert(set.id, set);
    }

    fn fresh_id(&self) -> u64 {
        // Keep new sets roughly time-ordered in the picker across editors.
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let nonce = RandomState::new().hash_one((std::process::id(), Instant::now()));
        let mut id = (millis << 20) | (nonce & ((1 << 20) - 1));
        while self.sets.contains_key(&id) || self.deleted.contains(&id) {
            id = id.wrapping_add(1);
        }
        id
    }

    fn restore_before_start(&mut self) {
        if let Some(before) = self.before_start.take() {
            let exists = |id: &u64| self.sets.contains_key(id);
            self.active = before.active.filter(exists);
            self.suspended = before.suspended.filter(exists);
            self.previous = before.previous.filter(exists);
        }
    }
}

impl Workspace {
    pub(in crate::workspace) fn active_coverage(&self) -> Option<&Coverage> {
        self.explorations.sets.get(&self.explorations.active?)
    }

    pub(in crate::workspace) fn coverage_sets(&self) -> impl Iterator<Item = &Coverage> {
        self.explorations.sets.values()
    }

    pub(crate) fn show_coverage_shading(&self) -> bool {
        self.explorations.show_coverage_shading
    }

    pub(super) fn coverage_command(&mut self, command: CoverageCommand) {
        match command {
            CoverageCommand::File | CoverageCommand::Quickfix => {
                let paths = if command == CoverageCommand::File {
                    let Some(path) = self.source_coverage_path(self.active_pane()) else {
                        self.message = "Focus a source file to start exploration".into();
                        return;
                    };
                    vec![path.to_owned()]
                } else {
                    self.panes.tabs.layout.quickfix.file_paths()
                };
                let Some(root) = self.project_facts().exploration_file_directory() else {
                    self.message = "No directory for exploration".into();
                    return;
                };
                self.start_coverage(root.to_owned(), Scope::Files, paths);
            }
            CoverageCommand::Previous => {
                if let Some(id) = self.explorations.previous.or(self.explorations.suspended) {
                    self.resume_coverage(id);
                } else {
                    self.message = "No previous exploration".into();
                }
            }
            CoverageCommand::Status => {
                self.sync_coverage();
                self.message = self.coverage_status().map_or_else(
                    || "No exploration in progress".into(),
                    |status| format!("Exploration: {status}"),
                );
            }
            CoverageCommand::ToggleShading => {
                if self.active_coverage().is_none() {
                    self.message = "No active exploration; use Space xx".into();
                } else {
                    self.explorations.show_coverage_shading =
                        !self.explorations.show_coverage_shading;
                }
            }
            CoverageCommand::Stop => {
                if let Some(id) = self.explorations.active {
                    self.delete_coverage(id);
                    self.message = "Exploration ended".into();
                } else {
                    self.message = "No exploration in progress".into();
                }
            }
            CoverageCommand::Pause => {
                self.sync_coverage();
                if let Some(id) = self.explorations.active.take() {
                    self.explorations.before_start = None;
                    self.explorations.suspended = Some(id);
                    self.cancel_coverage_open();
                    self.fence_coverage();
                    self.message = "Exploration paused".into();
                } else if let Some(id) = self.explorations.suspended {
                    self.resume_coverage(id);
                } else {
                    self.message = "Resume an exploration from the exploration picker".into();
                }
            }
            CoverageCommand::Refresh => {
                if let Some(set) = self.explorations.active_mut() {
                    set.request();
                    self.message = "Refreshing exploration…".into();
                } else {
                    self.message = "No active exploration".into();
                }
            }
            CoverageCommand::Mark(seen) => self.mark_coverage(seen),
            _ => {}
        }
    }

    pub(in crate::workspace) fn start_coverage(
        &mut self,
        root: PathBuf,
        scope: Scope,
        mut paths: Vec<PathBuf>,
    ) {
        if self.explorations.sets.len() >= MAX_SETS {
            self.message = format!("Exploration limit reached ({MAX_SETS}); delete a set first");
            return;
        }
        if scope == Scope::Files {
            paths.sort_unstable();
            paths.dedup();
            if paths.is_empty() {
                self.message = "Pin files to Quickfix with Ctrl-q first".into();
                return;
            }
            if paths.len() > MAX_EXPLICIT_FILES {
                self.message =
                    format!("An explicit exploration is limited to {MAX_EXPLICIT_FILES} files");
                return;
            }
        }
        self.sync_coverage();
        let id = self.explorations.fresh_id();
        let mut set = Coverage::new(id, root, scope, paths);
        // Loaded explicit files can be used immediately; enumerate everything
        // else off the editor thread. The scan owns final eligibility.
        for (doc_id, doc) in self.open_documents() {
            if let Some(path) = doc.path()
                && set
                    .paths
                    .binary_search_by(|candidate| candidate.as_path().cmp(path))
                    .is_ok()
                && eligible_document(doc)
                && !doc
                    .snapshot()
                    .chunks()
                    .any(|chunk| chunk.as_bytes().contains(&0))
            {
                let mut file = FileCoverage::UNSEEN;
                file.sync(Stamp::new(doc_id, doc), doc, || {
                    source::digest(&doc.snapshot())
                });
                set.files.insert(path.to_owned(), file);
            }
        }
        self.message = if set.scope == Scope::Files {
            format!("Exploration started: {} file(s)", set.paths.len())
        } else {
            format!("Exploration started: {}", set.label())
        };
        self.explorations.insert_new(set);
        self.activate_coverage(id);
    }

    fn activate_coverage(&mut self, id: u64) {
        self.fence_coverage();
        self.cancel_coverage_open();
        // A superseded first scan may still succeed and be saved paused, but
        // it must not become the rollback destination of a later start.
        self.explorations.restore_before_start();
        if self
            .explorations
            .sets
            .get(&id)
            .is_some_and(unverified_review)
        {
            self.explorations.before_start = Some(BeforeStart {
                active: self.explorations.active,
                suspended: self.explorations.suspended,
                previous: self.explorations.previous,
            });
        }
        let old = self
            .explorations
            .active
            .replace(id)
            .or(self.explorations.suspended.take());
        if old.is_some_and(|old| old != id) {
            self.explorations.previous = old;
        }
        let origin = self.coverage_location();
        if let Some(set) = self.explorations.active_mut() {
            set.request();
            if let Scope::Diff(spec) = &set.scope {
                if set.ready {
                    self.explorations.pending_open = Some((id, set.root.clone(), spec.clone()));
                } else {
                    self.explorations.open_after_scan = Some((id, origin));
                }
            }
        }
    }

    pub(in crate::workspace) fn resume_coverage(&mut self, id: u64) {
        if self.explorations.sets.contains_key(&id) {
            self.sync_coverage();
            self.activate_coverage(id);
            self.coverage_command(CoverageCommand::Status);
        }
    }

    pub(in crate::workspace) fn reset_coverage(&mut self, id: u64) {
        let Some(set) = self.explorations.sets.get_mut(&id) else {
            return;
        };
        for file in set.files.values_mut() {
            file.clear();
        }
        set.counterpart = None;
        set.request();
        self.explorations.dirty.insert(id);
        if self.explorations.active == Some(id) {
            self.fence_coverage();
        }
        self.message = "Exploration progress reset".into();
    }

    pub(in crate::workspace) fn delete_coverage(&mut self, id: u64) {
        if self.remove_coverage(id) {
            self.message = "Exploration deleted".into();
        }
    }

    fn remove_coverage(&mut self, id: u64) -> bool {
        if self.explorations.sets.remove(&id).is_none() {
            return false;
        }
        if self.explorations.active == Some(id) {
            self.explorations.active = None;
            self.explorations.before_start = None;
            self.fence_coverage();
            self.cancel_coverage_open();
        }
        if self.explorations.suspended == Some(id) {
            self.explorations.suspended = None;
        }
        if self.explorations.previous == Some(id) {
            self.explorations.previous = None;
        }
        if !self.explorations.created.remove(&id) {
            self.explorations.deleted.insert(id);
        }
        self.explorations.dirty.remove(&id);
        true
    }

    fn reject_coverage_start(&mut self, id: u64, error: &str) {
        if let Some(set) = self.active_coverage().filter(|set| set.id == id) {
            self.message = format!("Cannot start exploration: {}: {error}", set.label());
            self.explorations.restore_before_start();
            self.fence_coverage();
            self.cancel_coverage_open();
        }
        self.remove_coverage(id);
    }

    pub(in crate::workspace) fn exclude_coverage(&mut self, path: PathBuf) {
        let Some(set) = self.explorations.active_mut() else {
            self.message = "No active exploration".into();
            return;
        };
        if !path.is_absolute() {
            self.message = "Choose an absolute file or directory to exclude".into();
            return;
        }
        let was_complete = set.complete();
        set.files.retain(|file, _| !file.starts_with(&path));
        let message = format!("Excluded {} from this exploration", path.display());
        set.excluded.insert(path);
        set.request();
        let (id, completed) = (set.id, !was_complete && set.complete());
        self.explorations.dirty.insert(id);
        self.fence_coverage();
        self.message = message;
        self.notify_coverage_complete(completed);
    }

    pub(super) fn sync_coverage(&mut self) {
        if self.explorations.sets.is_empty() {
            return;
        }
        let mut sets = std::mem::take(&mut self.explorations.sets);
        let mut dirty = std::mem::take(&mut self.explorations.dirty);
        for (id, document) in self.open_documents() {
            let Some(path) = document.path() else {
                continue;
            };
            let digest = OnceCell::new();
            for set in sets
                .values_mut()
                .filter(|set| !matches!(set.scope, Scope::Diff(_)))
            {
                if !eligible_document(document) {
                    if set.files.remove(path).is_some() {
                        dirty.insert(set.id);
                    }
                } else if let Some(file) = set.files.get_mut(path)
                    && file.sync(Stamp::new(id, document), document, || {
                        *digest.get_or_init(|| source::digest(&document.snapshot()))
                    })
                {
                    dirty.insert(set.id);
                }
            }
        }
        self.explorations.sets = sets;
        self.explorations.dirty = dirty;
        self.clear_stale_coverage_feedback();
    }

    pub(super) fn park_coverage(&mut self, id: DocumentId, document: &Document) {
        let Some(path) = document.path() else { return };
        let digest = OnceCell::new();
        for set in self
            .explorations
            .sets
            .values_mut()
            .filter(|set| !matches!(set.scope, Scope::Diff(_)))
        {
            let changed = if !eligible_document(document) {
                set.files.remove(path).is_some()
            } else if let Some(file) = set.files.get_mut(path) {
                let changed = file.sync(Stamp::new(id, document), document, || {
                    *digest.get_or_init(|| source::digest(&document.snapshot()))
                });
                file.park();
                changed
            } else {
                false
            };
            if changed {
                self.explorations.dirty.insert(set.id);
            }
        }
    }

    fn source_coverage_path(&self, pane: PaneId) -> Option<&Path> {
        if self.diff_viewer(pane).is_some() || self.is_quickfix_window(pane) {
            return None;
        }
        let document = self.document_by_id(self.pane_document_id(pane)?)?;
        document.path().filter(|_| eligible_document(document))
    }

    fn coverage_location(&self) -> Location {
        let pane = self.active_pane();
        let cursor = self
            .diff_viewer(pane)
            .and_then(|viewer| {
                let surface = if viewer.tree_focus {
                    DiffSurface::Tree
                } else if let Some(reader) = self
                    .preview()
                    .and_then(|preview| preview.comparison.as_ref())
                {
                    DiffSurface::Hunk(reader.buffer.view.search_origin_or_cursor())
                } else if let Some(snapshot) = &viewer.snapshot {
                    DiffSurface::Snapshot(snapshot.buffer.view.search_origin_or_cursor())
                } else {
                    DiffSurface::Working(self.view.cursor)
                };
                Some(Cursor::Diff {
                    path: viewer.data.selected.as_ref()?.path.clone(),
                    surface,
                })
            })
            .unwrap_or(Cursor::Source(self.view.cursor));
        Location {
            pane,
            document: Stamp::new(self.active_document_id(), &self.document),
            cursor,
        }
    }

    /// Wrap user input, not draws or passive replies. Synchronous focus changes
    /// are not caret motion; async, user-requested opens can land in a split.
    pub(super) fn track_coverage_input<T>(&mut self, apply: impl FnOnce(&mut Self) -> T) -> T {
        self.cancel_coverage_open();
        self.fence_coverage();
        self.track_coverage_move(false, apply)
    }

    pub fn track_coverage_jump<T>(&mut self, apply: impl FnOnce(&mut Self) -> T) -> T {
        self.track_coverage_move(true, apply)
    }

    pub fn finish_coverage_diff_jump(&mut self, reply: DiffReply) {
        if self.explorations.activation_request == Some(reply.serial) {
            self.explorations.activation_request = None;
            self.finish_git_diff(reply);
        } else {
            self.track_coverage_jump(|workspace| workspace.finish_git_diff(reply));
        }
    }

    fn track_coverage_move<T>(
        &mut self,
        async_jump: bool,
        apply: impl FnOnce(&mut Self) -> T,
    ) -> T {
        // A live search may have moved the displayed caret already. Neither
        // that preview nor restoring its origin on cancellation is a visit.
        // Acceptance measures its own jump from the restored origin, even
        // when Keymaps temporarily owns input over the search prompt.
        let before = self
            .explorations
            .active
            .filter(|_| self.search_drafts.is_none())
            .map(|id| (id, self.coverage_location()));
        let mode = self
            .diff_text()
            .map_or_else(|| self.modal.mode(), |target| target.modal.mode());
        let was_visual = matches!(mode, Mode::Visual(_));
        let result = apply(self);
        if let Some((id, before)) = before
            && (async_jump || !was_visual)
            && self.explorations.active == Some(id)
            && self.coverage_focused()
        {
            let after = self.coverage_location();
            let changed_document = before.document.document != after.document.document;
            // Changes to the same buffer can displace the caret mechanically.
            if after != before
                && (async_jump || before.pane == after.pane)
                && (changed_document || before.document == after.document)
                && (async_jump || same_view_kind(&before.cursor, &after.cursor))
            {
                self.explorations.pending = None;
                self.explorations.movement = Some(after);
            }
        }
        result
    }

    fn coverage_focused(&self) -> bool {
        self.modal.is_idle_normal()
            && self
                .diff_text()
                .is_none_or(|target| target.modal.is_idle_normal())
            && self.coverage_target_focused()
    }

    fn coverage_target_focused(&self) -> bool {
        use super::InputOwner;
        match self.input_owner() {
            InputOwner::Editor | InputOwner::Diff => self.preview().is_none(),
            InputOwner::Preview => self.preview().is_some_and(|preview| {
                matches!(preview.content, PreviewContent::ComparisonHunk { .. })
            }),
            _ => false,
        }
    }

    fn coverage_sample(&self) -> Option<Sample> {
        if !self.coverage_focused() {
            return None;
        }
        if matches!(self.active_coverage()?.scope, Scope::Diff(_)) {
            return self.diff_coverage_sample().map(Sample::Diff);
        }
        if self.preview().is_some() {
            return None;
        }
        let pane = self.active_pane();
        self.coverage_file(pane)?;
        let (document, view, viewport) = self.pane_document_viewport(pane)?;
        viewport.caret?;
        let cursor = document.line_of(view.cursor);
        let visible = if let Some(wrapped) = &viewport.wrapped {
            wrapped.rows.first()?.start.line..wrapped.rows.last()?.start.line + 1
        } else {
            let height = usize::from(self.active_pane_area().height);
            view.top_line..view.top_line.saturating_add(height)
        };
        let lines = cursor.saturating_sub(NEARBY).max(visible.start)
            ..(cursor + NEARBY + 1)
                .min(visible.end)
                .min(document.line_count());
        (!lines.is_empty()).then_some(Sample::Source(lines))
    }

    /// Run after the frontend has prepared and drawn the focused viewport.
    pub fn tick_coverage(&mut self, now: Instant) -> CoverageTick {
        let movement = self.explorations.movement.take();
        let pending = self.explorations.pending.take();
        if movement.is_none() && pending.is_none() {
            return CoverageTick::Idle;
        }
        let Some(sample) = self.coverage_sample() else {
            return CoverageTick::Idle;
        };
        let at = self.coverage_location();
        let deadline = if movement.as_ref() == Some(&at) {
            now + DWELL
        } else if let Some((previous, before, deadline)) = pending
            && previous == at
            && before == sample
        {
            deadline
        } else {
            return CoverageTick::Idle;
        };
        let path = match &sample {
            Sample::Source(_) => self.document.path().map(Path::to_owned),
            Sample::Diff(sample) => Some(sample.path.clone()),
        };
        let Some(set) = self.explorations.active_mut() else {
            return CoverageTick::Idle;
        };
        let was_complete = set.complete();
        let Some(file) = path.and_then(|path| set.files.get_mut(&path)) else {
            return CoverageTick::Idle;
        };
        let has_unseen = match &sample {
            Sample::Source(lines) => lines.clone().any(|line| !file.seen(line)),
            Sample::Diff(sample) => sample.lines.iter().any(|&line| !file.seen(line)),
        };
        if !has_unseen {
            return CoverageTick::Idle;
        }
        if now < deadline {
            self.explorations.pending = Some((at, sample, deadline));
            return CoverageTick::Wait(deadline);
        }
        let changed = match sample {
            Sample::Source(lines) => file.set_seen(lines, true),
            Sample::Diff(sample) => file.mark_rows(sample.lines),
        };
        if !changed {
            return CoverageTick::Idle;
        }
        let (id, completed) = (set.id, !was_complete && set.complete());
        self.explorations.dirty.insert(id);
        self.notify_coverage_complete(completed);
        CoverageTick::Changed
    }

    /// Clear even if a burst leaves the caret where it started.
    pub(super) fn fence_coverage(&mut self) {
        self.explorations.pending = None;
        self.explorations.movement = None;
    }

    fn cancel_coverage_open(&mut self) {
        self.explorations.open_after_scan = None;
        self.explorations.pending_open = None;
    }

    /// Starting / resuming can open a review; automatic refresh never does.
    pub fn next_coverage_open(&mut self) -> Option<Effect> {
        let (id, root, spec) = self.explorations.pending_open.take()?;
        if self.explorations.active == Some(id) {
            let effect = self.show_review_diff(root, spec, None);
            self.explorations.activation_request = match &effect {
                Some(Effect::GitDiff(request)) => Some(request.serial),
                _ => None,
            };
            return effect;
        }
        None
    }

    fn mark_coverage(&mut self, seen: bool) {
        self.fence_coverage();
        self.sync_coverage();
        let Some(set) = self.active_coverage() else {
            self.message = "No active exploration".into();
            return;
        };
        let target = if matches!(set.scope, Scope::Diff(_)) {
            self.diff_coverage_selection()
        } else {
            self.source_coverage_path(self.active_pane()).map(|path| {
                let lines = self
                    .view
                    .selection
                    .filter(|_| matches!(self.modal.mode(), Mode::Visual(_)))
                    .map(|selection| {
                        let start = self.document.line_of(selection.anchor);
                        let end = self.cursor_line();
                        start.min(end)..start.max(end) + 1
                    });
                (path.to_owned(), lines)
            })
        };
        let Some((path, lines)) = target else {
            self.message = "Focus a file in this exploration to mark visits".into();
            return;
        };
        let Some(set) = self.explorations.active_mut() else {
            return;
        };
        let was_complete = set.complete();
        let Some(file) = set.files.get_mut(&path) else {
            self.message = "This file is not in the active exploration".into();
            return;
        };
        let visual = lines.is_some();
        let changed = file.set_seen(lines.unwrap_or(0..file.counts().1), seen);
        let (id, completed) = (set.id, !was_complete && set.complete());
        if changed {
            self.explorations.dirty.insert(id);
        }
        if visual {
            if let Some(target) = self.diff_text_mut() {
                super::modal_target::take_selection(&mut target.view, &mut target.modal);
                target.view.cursor = super::modal_target::clamped_cursor(
                    &target.document,
                    target.view.cursor,
                    Mode::Normal,
                    false,
                    None,
                );
                target.prepare_viewport();
            } else {
                self.take_selection();
                self.clamp_cursor();
            }
        }
        self.message = if seen {
            "Marked visited".into()
        } else {
            "Marked unvisited".into()
        };
        self.notify_coverage_complete(completed);
    }

    fn notify_coverage_complete(&mut self, complete: bool) {
        if complete {
            self.message = COMPLETE_FEEDBACK.into();
        }
    }

    /// Completion feedback describes current progress, not the last scan.
    pub(crate) fn coverage_feedback_stale(&self, feedback: &str) -> bool {
        feedback == COMPLETE_FEEDBACK && !self.active_coverage().is_some_and(Coverage::complete)
    }

    fn clear_stale_coverage_feedback(&mut self) {
        if self.coverage_feedback_stale(&self.message) {
            self.message.clear();
        }
    }

    pub(crate) fn coverage_file(&self, pane: PaneId) -> Option<&FileCoverage> {
        let set = self.active_coverage()?;
        if matches!(set.scope, Scope::Diff(_)) {
            return None;
        }
        let file = set.files.get(self.source_coverage_path(pane)?)?;
        let id = self.pane_document_id(pane)?;
        let stamp = Stamp::new(id, self.document_by_id(id)?);
        // Never show stale visits before layout reconciles the revision.
        static UNSEEN: FileCoverage = FileCoverage::UNSEEN;
        Some(if file.stamp == Some(stamp) {
            file
        } else {
            &UNSEEN
        })
    }

    pub(crate) fn exploration_progress(&self) -> Option<ExplorationProgress> {
        self.active_coverage().map(Coverage::progress)
    }

    pub(crate) fn coverage_status(&self) -> Option<String> {
        let set = self.active_coverage()?;
        let ExplorationProgress {
            seen,
            total,
            visited_files,
            total_files,
            unit,
        } = set.progress();
        let unit = unit.label();
        Some(if set.scope == Scope::Files && set.paths.len() == 1 {
            format!("Seen {seen}/{total} {unit}")
        } else {
            format!("Seen {seen}/{total} {unit} · {visited_files}/{total_files} files visited")
        })
    }

    pub(in crate::workspace) fn coverage_target(&self, backward: bool) -> Option<(PathBuf, usize)> {
        let set = self.active_coverage()?;
        let position = if let Scope::Diff(spec) = &set.scope {
            self.diff_coverage_position()
                .map(|(path, line)| (path, Some(line)))
                .or_else(|| {
                    // A header or leading context can be before the first
                    // changed row, yet still belongs to this file.
                    let viewer = self.diff_viewer(self.active_pane())?;
                    if viewer.data.root != set.root || viewer.review_spec() != *spec {
                        return None;
                    }
                    Some((viewer.data.selected.as_ref()?.path.clone(), None))
                })
        } else {
            self.source_coverage_path(self.active_pane())
                .map(|path| (path.to_owned(), Some(self.cursor_line())))
        };
        let mut directional = None;
        let mut wrap = None;
        for (path, file) in &set.files {
            for region in file.unseen() {
                let relative = position.as_ref().map(|(at, line)| {
                    path.cmp(at).then_with(|| match line {
                        Some(line) if region.contains(line) => std::cmp::Ordering::Equal,
                        Some(line) => region.start.cmp(line),
                        None => std::cmp::Ordering::Greater,
                    })
                });
                let candidate = (path, region.start);
                match relative {
                    None => {
                        if !backward {
                            return Some((path.clone(), region.start));
                        }
                        directional = Some(candidate);
                    }
                    Some(std::cmp::Ordering::Greater) if !backward => {
                        return Some((path.clone(), region.start));
                    }
                    Some(std::cmp::Ordering::Less) if backward => directional = Some(candidate),
                    Some(std::cmp::Ordering::Equal) => {}
                    _ if backward || wrap.is_none() => wrap = Some(candidate),
                    _ => {}
                }
            }
        }
        directional
            .or(wrap)
            .map(|(path, line)| (path.clone(), line))
            .or_else(|| self.unseen_removed_in_working_hunk(backward))
    }
}

fn same_view_kind(before: &Cursor, after: &Cursor) -> bool {
    match (before, after) {
        (Cursor::Source(_), Cursor::Source(_)) => true,
        (
            Cursor::Diff {
                surface: before, ..
            },
            Cursor::Diff { surface: after, .. },
        ) => {
            !matches!(before, DiffSurface::Tree)
                && std::mem::discriminant(before) == std::mem::discriminant(after)
        }
        _ => false,
    }
}

fn unverified_review(set: &Coverage) -> bool {
    !set.ready && matches!(set.scope, Scope::Diff(_))
}

fn eligible_document(document: &Document) -> bool {
    document.len() <= MAX_SOURCE_BYTES && document.line_count() <= MAX_LINES
}

#[cfg(test)]
mod tests;
