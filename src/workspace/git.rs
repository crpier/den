//! Compare editor snapshots with the Git index. Only an explicit stage request
//! may modify the index; previews and signs never read unsaved text from disk.
mod bulk_stage;
mod index_lock;
mod project_stage;
pub use project_stage::GitStageOutcome;
use project_stage::{ProjectReview, ProjectStage};
mod read;
pub(super) mod viewer;
use super::{DocumentId, Effect, GitPreviewLine, PreviewContent, Workspace, subprocess};
use crate::document::{
    Document,
    rendered_markdown::{MarkdownSnapshot, Source},
};
use crop::Rope;
pub(crate) use read::{BlameTable, FullBlame};
pub use read::{GitRead, GitReadResult};
use std::{
    borrow::Cow,
    collections::{BTreeMap, VecDeque},
    ffi::{OsStr, OsString},
    io::{self, Read},
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use unicode_segmentation::UnicodeSegmentation;

const SOURCE_LIMIT: usize = 1024 * 1024;
const PATCH_LIMIT: usize = 2 * SOURCE_LIMIT + 256 * 1024;
const CACHED_BUFFERS: usize = 12;
const PREVIEW_LINES: usize = 512;
const PREVIEW_COLUMNS: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitSign {
    Added,
    Changed,
    Deleted,
    TopDeleted,
    ChangedDeleted,
}

#[derive(Clone, Debug)]
struct Mark {
    lines: Range<usize>,
    sign: GitSign,
}

#[derive(Clone, Debug)]
struct Hunk {
    patch: Range<usize>,
    earlier_marks: Vec<Mark>,
    last_mark: Mark,
}

impl Hunk {
    fn marks(&self) -> impl Iterator<Item = &Mark> {
        self.earlier_marks
            .iter()
            .chain(std::iter::once(&self.last_mark))
    }

    fn first_mark(&self) -> &Mark {
        self.earlier_marks.first().unwrap_or(&self.last_mark)
    }
}

#[derive(Default)]
pub struct GitChanges {
    index: IndexEntry,
    patch: Vec<u8>,
    hunks: Vec<Hunk>,
    projected: Option<ProjectedHunks>,
}

#[derive(Default)]
struct ProjectedHunks {
    signs: BTreeMap<usize, GitSign>,
    stops: Vec<usize>,
}

impl GitChanges {
    pub fn sign(&self, line: usize) -> Option<GitSign> {
        if let Some(projected) = &self.projected {
            return projected.signs.get(&line).copied();
        }
        let i = self
            .hunks
            .partition_point(|hunk| hunk.last_mark.lines.end <= line);
        self.hunks
            .get(i)?
            .marks()
            .find(|mark| mark.lines.contains(&line))
            .map(|mark| mark.sign)
    }

    fn stops(&self) -> Cow<'_, [usize]> {
        if let Some(projected) = &self.projected {
            return Cow::Borrowed(&projected.stops);
        }
        let mut lines: Vec<_> = self
            .hunks
            .iter()
            .map(|hunk| hunk.first_mark().lines.start)
            .collect();
        lines.dedup();
        Cow::Owned(lines)
    }

    fn on_line(&self, line: usize) -> Option<&Hunk> {
        self.hunks
            .iter()
            .find(|hunk| hunk.marks().any(|mark| mark.lines.contains(&line)))
    }
}

#[derive(Default)]
pub(super) struct GitState {
    generation: u64,
    cached: VecDeque<(GitSnapshot, Arc<GitChanges>)>,
    staging: Option<StageScope>,
    review: Option<ProjectReview>,
    pub(super) review_allowed: bool,
    read: read::State,
}

#[derive(Clone, PartialEq, Eq)]
pub struct GitSnapshot {
    id: DocumentId,
    revision: u64,
    path: PathBuf,
    generation: u64,
}

pub struct GitRefresh {
    snapshot: GitSnapshot,
    input: GitInput,
    lines: usize,
    previous: Option<Arc<GitChanges>>,
}

enum GitInput {
    Source(Rope),
    Reader(Arc<MarkdownSnapshot>),
}

impl GitInput {
    fn text(&self) -> &Rope {
        match self {
            Self::Source(text) => text,
            Self::Reader(snapshot) => &snapshot.text,
        }
    }
}

fn git_path(document: &Document) -> Option<&Path> {
    if let Some(reader) = document.rendered_markdown() {
        return match &reader.source {
            Source::Local(path) if reader.snapshot.is_some() => Some(path),
            _ => None,
        };
    }
    document.path()
}

impl GitSnapshot {
    fn matches(&self, document: &Document) -> bool {
        document.revision() == self.revision && git_path(document) == Some(&self.path)
    }
}

pub struct GitRefreshResult(GitSnapshot, Option<Arc<GitChanges>>);

pub struct GitStage(StageWork);

enum StageWork {
    Patch(PatchStage),
    Project(ProjectStage),
}

struct PatchStage {
    path: PathBuf,
    text: Rope,
    index: IndexEntry,
    selection: StageSelection,
}

#[derive(Clone, Copy)]
enum StageScope {
    Patch(PatchScope),
    Project,
}

#[derive(Clone, Copy)]
enum PatchScope {
    Hunk,
    All,
}

enum StageSelection {
    Hunk(Vec<u8>),
    All(Arc<GitChanges>),
}

#[derive(Clone, Default, PartialEq, Eq)]
struct IndexEntry {
    mode: String,
    oid: String,
}

impl GitState {
    pub(super) fn cached_changes(
        &self,
        id: DocumentId,
        document: &Document,
    ) -> Option<&Arc<GitChanges>> {
        self.cached
            .iter()
            .find(|(snapshot, _)| snapshot.id == id && snapshot.matches(document))
            .map(|(_, changes)| changes)
    }
}

impl Workspace {
    pub fn git_snapshot(&self) -> Option<GitSnapshot> {
        let document = &self.document;
        // A local reader already bounds its source snapshot; padding in the
        // projected text does not count toward the Git snapshot limit.
        (document.rendered_markdown().is_some() || document.len() <= SOURCE_LIMIT).then_some(())?;
        let path = git_path(document)?.to_owned();
        (self.git.staging.is_none() && !self.switching_branch).then_some(GitSnapshot {
            id: self.active_document_id(),
            revision: self.document.revision(),
            path,
            generation: self.git.generation,
        })
    }

    pub fn git_refresh(&self, snapshot: GitSnapshot) -> Option<GitRefresh> {
        let document = self.document_by_id(snapshot.id)?;
        if self.git.staging.is_some()
            || self.switching_branch
            || self.git.generation != snapshot.generation
            || !snapshot.matches(document)
        {
            return None;
        }
        let previous = self.git_pane_changes(snapshot.id);
        let input = match document.rendered_markdown() {
            Some(reader) => GitInput::Reader(reader.snapshot.clone()?),
            None => GitInput::Source(document.snapshot()),
        };
        let lines = match &input {
            GitInput::Source(_) => document.line_count(),
            GitInput::Reader(source) => source.text.line_len(),
        };
        Some(GitRefresh {
            snapshot,
            input,
            lines,
            previous,
        })
    }

    pub fn finish_git_refresh(&mut self, GitRefreshResult(snapshot, changes): GitRefreshResult) {
        if self.git.staging.is_some()
            || self.switching_branch
            || self.git.generation != snapshot.generation
            || self
                .document_by_id(snapshot.id)
                .is_none_or(|document| !snapshot.matches(document))
        {
            return;
        }
        self.git
            .cached
            .retain(|(previous, _)| previous.id != snapshot.id);
        if let Some(changes) = changes {
            self.git.cached.push_front((snapshot, changes));
            self.git.cached.truncate(CACHED_BUFFERS);
        }
    }

    // Raw hunk actions must never treat a projected row as a source row.
    fn git_changes(&self, id: DocumentId) -> Option<&Arc<GitChanges>> {
        self.document_by_id(id)?.path()?;
        self.git_display_changes(id)
    }

    fn git_display_changes(&self, id: DocumentId) -> Option<&Arc<GitChanges>> {
        let document = self.document_by_id(id)?;
        self.git.cached_changes(id, document)
    }

    pub(crate) fn git_pane_changes(&self, id: DocumentId) -> Option<Arc<GitChanges>> {
        self.git_display_changes(id).cloned()
    }

    pub(super) fn jump_git(&mut self, backward: bool, count: usize) {
        let lines = self
            .git_display_changes(self.active_document_id())
            .map_or_else(Cow::default, |changes| changes.stops());
        let len = lines.len();
        if len == 0 {
            self.message = "No Git hunks in this buffer".into();
            return;
        }
        let line = self.cursor_line();
        let count = count.max(1);
        let target = if backward {
            (lines.partition_point(|&pos| pos < line) + len - count % len) % len
        } else {
            (lines.partition_point(|&pos| pos <= line) + (count - 1) % len) % len
        };
        self.view.cursor = crate::editing::motions::first_nonblank(&self.document, lines[target]);
        self.clamp_cursor();
        self.view.desired_column = None;
    }

    pub(super) fn show_git_hunk(&mut self) {
        let Some((changes, hunk)) = self.git_hunk() else {
            self.message = "No Git hunk on this line".into();
            return;
        };
        let index = changes
            .hunks
            .partition_point(|candidate| candidate.patch.start < hunk.patch.start);
        let title = format!("Hunk {} of {}", index + 1, changes.hunks.len());
        let lines = preview_lines(&changes.patch[hunk.patch.clone()]);
        self.show_preview(PreviewContent::Git { title, lines });
    }

    fn git_hunk(&self) -> Option<(&GitChanges, &Hunk)> {
        let changes = self.git_changes(self.active_document_id())?;
        Some((changes, changes.on_line(self.cursor_line())?))
    }

    pub(super) fn stage_git_hunk(&mut self) -> Option<Effect> {
        self.stage_git(PatchScope::Hunk)
    }

    pub(super) fn stage_all_git_hunks(&mut self) -> Option<Effect> {
        self.stage_git(PatchScope::All)
    }

    fn stage_git(&mut self, scope: PatchScope) -> Option<Effect> {
        if self.active_buffer().saving || self.git.staging.is_some() || self.switching_branch {
            self.message = "Wait for the save or Git operation before staging".into();
            return None;
        }
        if self.document.is_dirty() {
            self.message = match scope {
                PatchScope::Hunk => "Save before staging a Git hunk",
                PatchScope::All => "Save before staging all buffer hunks",
            }
            .into();
            return None;
        }
        let (changes, selection) = match scope {
            PatchScope::Hunk => {
                let Some((changes, hunk)) = self.git_hunk() else {
                    self.message = "No Git hunk on this line".into();
                    return None;
                };
                (
                    changes,
                    StageSelection::Hunk(changes.patch[hunk.patch.clone()].to_vec()),
                )
            }
            PatchScope::All => {
                let Some(changes) = self
                    .git_changes(self.active_document_id())
                    .filter(|changes| !changes.hunks.is_empty())
                else {
                    self.message = "No Git hunks in this buffer".into();
                    return None;
                };
                (changes.as_ref(), StageSelection::All(changes.clone()))
            }
        };
        let patch = PatchStage {
            path: self.document.path()?.to_owned(),
            text: self.document.snapshot(),
            index: changes.index.clone(),
            selection,
        };
        Some(self.start_git_stage(StageScope::Patch(scope), StageWork::Patch(patch)))
    }

    fn start_git_stage(&mut self, scope: StageScope, work: StageWork) -> Effect {
        self.git.staging = Some(scope);
        self.git.generation = self.git.generation.wrapping_add(1);
        Effect::GitStage(GitStage(work))
    }

    pub(super) fn git_staging(&self) -> bool {
        self.git.staging.is_some()
    }

    pub(super) fn invalidate_git(&mut self) {
        self.git.generation = self.git.generation.wrapping_add(1);
        self.git.cached.clear();
    }

    pub fn finish_git_stage(&mut self, result: Result<GitStageOutcome, String>) {
        let Some(scope) = self.git.staging.take() else {
            return;
        };
        let result = match result {
            Ok(GitStageOutcome::Review(review)) => {
                if self.git.review_allowed {
                    self.git.review = Some(review);
                    self.renew_confirmation();
                } else {
                    self.message = "Project staging canceled; press Space ga to review".into();
                }
                return;
            }
            Ok(GitStageOutcome::Nothing) => {
                self.message = "No saved changes to stage; unsaved edits are not included".into();
                return;
            }
            Ok(GitStageOutcome::Staged) => {
                self.refresh_git_diffs();
                Ok(())
            }
            Err(error) => Err(error),
        };
        self.git.cached.clear();
        self.message = match (scope, result) {
            (StageScope::Project, Ok(())) => {
                "Project changes staged from disk · :gitdiffall --staged to review".into()
            }
            (StageScope::Project, Err(error)) => format!("Cannot stage project changes: {error}"),
            (StageScope::Patch(PatchScope::All), Ok(())) => "All buffer hunks staged".into(),
            (StageScope::Patch(PatchScope::All), Err(error)) => {
                format!("Cannot stage buffer hunks: {error}")
            }
            (StageScope::Patch(PatchScope::Hunk), Ok(())) => "Git hunk staged".into(),
            (StageScope::Patch(PatchScope::Hunk), Err(error)) => {
                format!("Cannot stage Git hunk: {error}")
            }
        };
    }
}

fn preview_lines(patch: &[u8]) -> Vec<GitPreviewLine> {
    let diff = String::from_utf8_lossy(patch);
    let mut rows = diff.lines().skip(1);
    let mut lines: Vec<_> = rows
        .by_ref()
        .take(PREVIEW_LINES)
        .map(|line| {
            let mut chars = line.chars();
            let mut text: String = chars.by_ref().take(PREVIEW_COLUMNS).collect();
            if chars.next().is_some() {
                text.push('…');
            }
            GitPreviewLine {
                text,
                inline: None,
                inserted: false,
            }
        })
        .collect();
    let removed: Vec<_> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.text.starts_with('-'))
        .map(|(i, _)| i)
        .collect();
    let added: Vec<_> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.text.starts_with('+'))
        .map(|(i, _)| i)
        .collect();
    if removed.len() == added.len() {
        for (old, new) in removed.into_iter().zip(added) {
            let (from, to) = changed_text(&lines[old].text[1..], &lines[new].text[1..]);
            lines[old].inline = (!from.is_empty()).then_some(from.start + 1..from.end + 1);
            lines[new].inline = (!to.is_empty()).then_some(to.start + 1..to.end + 1);
            lines[new].inserted = from.is_empty();
        }
    }
    if rows.next().is_some() {
        lines.push(GitPreviewLine {
            text: "… preview truncated".into(),
            inline: None,
            inserted: false,
        });
    }
    lines
}

fn changed_text(old: &str, new: &str) -> (Range<usize>, Range<usize>) {
    let start = old
        .graphemes(true)
        .zip(new.graphemes(true))
        .take_while(|(a, b)| a == b)
        .map(|(g, _)| g.len())
        .sum::<usize>();
    let suffix = old[start..]
        .graphemes(true)
        .rev()
        .zip(new[start..].graphemes(true).rev())
        .take_while(|(a, b)| a == b)
        .map(|(g, _)| g.len())
        .sum::<usize>();
    (start..old.len() - suffix, start..new.len() - suffix)
}

impl GitRefresh {
    pub async fn run(self) -> GitRefreshResult {
        let changes = tokio::time::timeout(Duration::from_secs(3), self.diff())
            .await
            .ok()
            .and_then(Result::ok);
        GitRefreshResult(self.snapshot, changes)
    }

    async fn diff(&self) -> Result<Arc<GitChanges>, String> {
        let (directory, name) = location(&self.snapshot.path)?;
        let index = index_blob(directory, name).await?;
        if let Some(previous) = self
            .previous
            .as_ref()
            .filter(|previous| previous.index == index)
        {
            return Ok(previous.clone());
        }
        let baseline = checked_git(
            directory,
            &["cat-file", "blob", &index.oid],
            None,
            SOURCE_LIMIT,
        )
        .await?;
        let text = self.input.text().clone();
        let patch = compare(
            baseline,
            move |_| Ok(text.to_string().into_bytes()),
            "--unified=0",
        )
        .await?;
        let (_, hunks) = parse_patch(&patch, self.lines);
        let changes = match &self.input {
            GitInput::Source(_) => GitChanges {
                index,
                patch,
                hunks,
                projected: None,
            },
            GitInput::Reader(source) => GitChanges {
                index,
                projected: Some(project_hunks(&hunks, &source.rows)),
                ..GitChanges::default()
            },
        };
        Ok(Arc::new(changes))
    }
}

fn project_hunks(hunks: &[Hunk], rows: &[(usize, usize)]) -> ProjectedHunks {
    fn priority(sign: GitSign) -> u8 {
        match sign {
            GitSign::ChangedDeleted => 4,
            GitSign::Changed => 3,
            GitSign::Added => 2,
            GitSign::Deleted | GitSign::TopDeleted => 1,
        }
    }

    let mut projected = ProjectedHunks::default();
    for hunk in hunks {
        let mut first = None;
        for mark in hunk.marks() {
            let start = rows.partition_point(|&(src, _)| src < mark.lines.start);
            let end = rows.partition_point(|&(src, _)| src < mark.lines.end);
            let mapped = &rows[start..end];
            // Use only the exact old anchor, never an unrelated visible
            // neighbor. If it spans rows, use its edge against the deletion.
            let mapped = match mark.sign {
                GitSign::Deleted if !mapped.is_empty() => &mapped[mapped.len() - 1..],
                GitSign::TopDeleted if !mapped.is_empty() => &mapped[..1],
                _ => mapped,
            };
            for &(_, row) in mapped {
                projected
                    .signs
                    .entry(row)
                    .and_modify(|sign| {
                        if priority(mark.sign) > priority(*sign) {
                            *sign = mark.sign;
                        }
                    })
                    .or_insert(mark.sign);
                first = Some(first.map_or(row, |pos: usize| pos.min(row)));
            }
        }
        projected.stops.extend(first);
    }
    projected.stops.sort_unstable();
    projected.stops.dedup();
    projected
}

impl GitStage {
    pub async fn run(self) -> Result<GitStageOutcome, String> {
        let budget = match &self.0 {
            StageWork::Patch(_) => Duration::from_secs(5),
            StageWork::Project(_) => Duration::from_secs(30),
        };
        tokio::time::timeout(budget, async {
            match self.0 {
                StageWork::Patch(patch) => patch.stage().await.map(|()| GitStageOutcome::Staged),
                StageWork::Project(request) => request.run().await,
            }
        })
        .await
        .map_err(|_| "Git timed out".to_owned())?
    }
}

impl PatchStage {
    async fn stage(self) -> Result<(), String> {
        let (parent, name) = location(&self.path)?;
        let root = checked_git(parent, &["rev-parse", "--show-toplevel"], None, 16 * 1024).await?;
        use std::os::unix::ffi::OsStrExt;
        let root = Path::new(OsStr::from_bytes(
            root.strip_suffix(b"\n").ok_or("invalid Git root")?,
        ));
        let relative = self
            .path
            .strip_prefix(root)
            .map_err(|_| "file is outside the Git worktree")?;
        let hunk = match self.selection {
            StageSelection::Hunk(hunk) => hunk,
            StageSelection::All(changes) => {
                return bulk_stage::stage(root, relative, &self.path, self.text, &changes).await;
            }
        };
        let lines = self.text.line_len();
        if index_blob(parent, name).await? != self.index {
            return Err("index changed; try again".into());
        }
        check_saved(self.path.clone(), self.text.clone()).await?;
        let mut args: Vec<OsString> = diff_args("--unified=0")
            .into_iter()
            .map(Into::into)
            .collect();
        args.extend([OsString::from("--"), relative.as_os_str().to_os_string()]);
        let patch = checked_git(root, &args, None, PATCH_LIMIT).await?;
        let (header, hunks) = parse_patch(&patch, lines);
        let index_prefix = format!("index {}..", self.index.oid);
        if !header
            .split(|&byte| byte == b'\n')
            .any(|line| line.starts_with(index_prefix.as_bytes()))
        {
            return Err("index or saved changes no longer match; try again".into());
        }
        let mut matching = hunks.iter().filter(|candidate| {
            hunk_content(&patch[candidate.patch.clone()]) == hunk_content(&hunk)
        });
        let hunk = matching
            .next()
            .filter(|_| matching.next().is_none())
            .ok_or("saved hunk no longer matches the preview")?;
        // Don't apply file-wide metadata while staging a text hunk.
        if header
            .split(|&b| b == b'\n')
            .any(|line| line.starts_with(b"old mode ") || line.starts_with(b"new mode "))
        {
            return Err("file mode also changed; stage it in Git".into());
        }
        let baseline = checked_git(
            root,
            &["cat-file", "blob", &self.index.oid],
            None,
            SOURCE_LIMIT,
        )
        .await?;
        // Construct the index image with just the selected zero-context edit.
        // Rediff that image with context for git apply, without also picking up
        // nearby worktree edits or trusting a zero-context index update.
        let edit = patch[hunk.patch.clone()].to_vec();
        let contextual = compare(baseline, move |old| one_edit(old, &edit), "--unified=3").await?;
        let header_end = parse_patch(&contextual, lines).0.len();
        if header_end == contextual.len() {
            return Err("could not prepare a contextual patch".into());
        }
        let mut selected = header.to_vec();
        selected.extend_from_slice(&contextual[header_end..]);
        // Recheck and publish under the same index lock; another Git writer
        // could otherwise change this path between validation and git apply.
        let locked = index_lock::LockedIndex::acquire(root).await?;
        if index_blob(parent, name).await? != self.index {
            return Err("index changed; try again".into());
        }
        locked
            .git(
                root,
                &["apply", "--cached", "--whitespace=nowarn", "-"].map(OsStr::new),
                Some(&selected),
            )
            .await?;
        check_saved(self.path, self.text).await?;
        locked.publish().map_err(|error| error.to_string())
    }
}

async fn compare(
    old: Vec<u8>,
    new: impl FnOnce(&[u8]) -> io::Result<Vec<u8>> + Send + 'static,
    context: &'static str,
) -> Result<Vec<u8>, String> {
    let temp = tokio::task::spawn_blocking(move || {
        let new = new(&old)?;
        if old.contains(&0) || new.contains(&0) {
            return Err(io::Error::other("binary document"));
        }
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join("old"), old)?;
        std::fs::write(dir.path().join("new"), new)?;
        Ok::<_, io::Error>(dir)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;
    let mut args = diff_args(context);
    args.extend(["--no-index", "--", "old", "new"]);
    let output = git(temp.path(), &args, None, PATCH_LIMIT).await?;
    if output.status.success() || output.status.code() == Some(1) {
        Ok(output.stdout)
    } else {
        Err("git diff failed".into())
    }
}

fn one_edit(old: &[u8], patch: &[u8]) -> io::Result<Vec<u8>> {
    let (range, replacement) = hunk_edit(old, patch, false)?;
    let mut text = old.to_vec();
    text.splice(range, replacement);
    Ok(text)
}

fn hunk_edit(old: &[u8], patch: &[u8], reverse: bool) -> io::Result<(Range<usize>, Vec<u8>)> {
    let invalid = || io::Error::other("invalid Git hunk");
    let mut rows = patch.split_inclusive(|&b| b == b'\n');
    let header = rows.next().ok_or_else(invalid)?;
    let mut coordinates = header.split(|&b| b == b' ').skip(1);
    let remove = hunk_span(coordinates.next().ok_or_else(invalid)?, b"-").ok_or_else(invalid)?;
    let add = hunk_span(coordinates.next().ok_or_else(invalid)?, b"+").ok_or_else(invalid)?;
    let (remove, add) = if reverse {
        (add, remove)
    } else {
        (remove, add)
    };
    let (remove_sign, add_sign) = if reverse { (b'+', b'-') } else { (b'-', b'+') };
    let mut old_rows = old.split_inclusive(|&b| b == b'\n');
    let start = (0..remove.start).try_fold(0, |offset, _| {
        old_rows
            .next()
            .map(|line| offset + line.len())
            .ok_or_else(invalid)
    })?;
    let mut end = start;
    let mut replacement = Vec::new();
    let (mut removed, mut added) = (0usize, 0usize);
    let physical_line = |row: &[u8], annotated| -> usize {
        row.len() - usize::from(annotated && row.ends_with(b"\n"))
    };
    let mut rows = rows.peekable();
    while let Some(row) = rows.next() {
        let annotated = rows.peek().is_some_and(|line| line.starts_with(b"\\"));
        match row.first() {
            Some(sign) if *sign == remove_sign => {
                let old_row = old_rows.next().ok_or_else(invalid)?;
                if old_row != &row[1..physical_line(row, annotated)] {
                    return Err(invalid());
                }
                end += old_row.len();
                removed += 1;
            }
            Some(sign) if *sign == add_sign => {
                replacement.extend_from_slice(&row[1..physical_line(row, annotated)]);
                added += 1;
            }
            _ => return Err(invalid()),
        }
        if annotated {
            rows.next();
        }
    }
    if (removed, added) != (remove.len(), add.len()) {
        return Err(invalid());
    }
    Ok((start..end, replacement))
}

fn added_rows(header: &[u8]) -> Option<Range<usize>> {
    hunk_span(header.split(|&b| b == b' ').nth(2)?, b"+")
}

fn hunk_span(field: &[u8], prefix: &[u8]) -> Option<Range<usize>> {
    let field = std::str::from_utf8(field.strip_prefix(prefix)?).ok()?;
    let (start, len) = field.split_once(',').unwrap_or((field, "1"));
    let start: usize = start.parse().ok()?;
    let len: usize = len.parse().ok()?;
    let start = if len == 0 {
        start
    } else {
        start.checked_sub(1)?
    };
    Some(start..start.checked_add(len)?)
}

fn location(path: &Path) -> Result<(&Path, &OsStr), String> {
    path.parent()
        .zip(path.file_name())
        .ok_or_else(|| "buffer has no file path".into())
}

async fn check_saved(path: PathBuf, text: Rope) -> Result<(), String> {
    let matches = tokio::task::spawn_blocking(move || -> io::Result<bool> {
        if !std::fs::symlink_metadata(&path)?.is_file() {
            return Ok(false);
        }
        let mut bytes = Vec::new();
        std::fs::File::open(path)?
            .take(SOURCE_LIMIT as u64 + 1)
            .read_to_end(&mut bytes)?;
        let text = text.to_string();
        Ok(bytes == text.as_bytes())
    })
    .await
    .map_err(|error| error.to_string())?
    .map_err(|error| error.to_string())?;
    matches
        .then_some(())
        .ok_or_else(|| "file changed on disk; reload before staging".into())
}

async fn index_blob(directory: &Path, name: &OsStr) -> Result<IndexEntry, String> {
    let data = checked_git(
        directory,
        &[
            OsStr::new("ls-files"),
            OsStr::new("--stage"),
            OsStr::new("-z"),
            OsStr::new("--"),
            name,
        ],
        None,
        16 * 1024,
    )
    .await?;
    parse_index_entry(&data, name)
}

fn parse_index_entry(data: &[u8], name: &OsStr) -> Result<IndexEntry, String> {
    let mut records = data.split(|&b| b == 0);
    let record = records
        .next()
        .filter(|record| !record.is_empty())
        .ok_or("file is not tracked")?;
    if records.next() != Some(&[][..]) || records.next().is_some() {
        return Err("file has unresolved index stages".into());
    }
    parse_index_stage(record, name, "0")
}

fn parse_index_stage(record: &[u8], name: &OsStr, stage: &str) -> Result<IndexEntry, String> {
    use std::os::unix::ffi::OsStrExt;
    let mut record = record.splitn(2, |&b| b == b'\t');
    let entry = record.next().ok_or("invalid Git index entry")?;
    if record.next() != Some(name.as_bytes()) {
        return Err("Git returned an unexpected index path".into());
    }
    let mut fields = std::str::from_utf8(entry)
        .map_err(|_| "invalid Git index entry")?
        .split(' ');
    let mode = fields
        .next()
        .filter(|mode| matches!(*mode, "100644" | "100755"))
        .ok_or("not a regular tracked file")?;
    let oid = fields
        .next()
        .filter(|oid| matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or("invalid Git index object")?;
    if fields.next() != Some(stage) || fields.next().is_some() {
        return Err("file has unresolved index stages".into());
    }
    Ok(IndexEntry {
        mode: mode.into(),
        oid: oid.into(),
    })
}

fn diff_args(context: &'static str) -> Vec<&'static str> {
    vec![
        "-c",
        "diff.suppressBlankEmpty=false",
        "-c",
        "diff.wsErrorHighlight=none",
        "diff",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        "--text",
        "--full-index",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
        "--no-relative",
        "--no-indent-heuristic",
        "--diff-algorithm=myers",
        "--inter-hunk-context=0",
        context,
        "--output-indicator-new=+",
        "--output-indicator-old=-",
        "--output-indicator-context= ",
    ]
}

async fn git(
    directory: &Path,
    args: &[impl AsRef<OsStr>],
    input: Option<&[u8]>,
    limit: usize,
) -> Result<std::process::Output, String> {
    let command: Vec<_> = std::iter::once(OsStr::new("--literal-pathspecs"))
        .chain(args.iter().map(AsRef::as_ref))
        .collect();
    subprocess::run("git", &command, directory, input, limit).await
}

async fn checked_git(
    directory: &Path,
    args: &[impl AsRef<OsStr>],
    input: Option<&[u8]>,
    limit: usize,
) -> Result<Vec<u8>, String> {
    let output = git(directory, args, input, limit).await?;
    if output.status.success() {
        return Ok(output.stdout);
    }
    Err(String::from_utf8_lossy(&output.stderr)
        .lines()
        .next()
        .filter(|line| !line.is_empty())
        .unwrap_or("Git command failed")
        .chars()
        .take(160)
        .collect())
}

// A path-specific Git diff driver can change the trailing function label in
// a hunk header. Match the exact ranges and body, not the descriptive label.
fn hunk_content(bytes: &[u8]) -> (&[u8], &[u8]) {
    let end = bytes
        .iter()
        .position(|&byte| byte == b'\n')
        .unwrap_or(bytes.len());
    let coordinates = bytes[..end]
        .windows(3)
        .position(|window| window == b" @@")
        .map_or(end, |i| i + 3);
    (&bytes[..coordinates], &bytes[end..])
}

fn parse_patch(bytes: &[u8], lines: usize) -> (&[u8], Vec<Hunk>) {
    let mut hunks = Vec::new();
    let mut offset = 0;
    let mut header_end = bytes.len();
    let mut previous = None;
    for line in bytes.split_inclusive(|&byte| byte == b'\n') {
        if line.starts_with(b"@@ ") {
            if let Some(start) = previous {
                push_hunk(bytes, start..offset, lines, &mut hunks);
            }
            header_end = header_end.min(offset);
            previous = Some(offset);
        }
        offset += line.len();
    }
    if let Some(start) = previous {
        push_hunk(bytes, start..offset, lines, &mut hunks);
    }
    (&bytes[..header_end], hunks)
}

fn push_hunk(bytes: &[u8], patch: Range<usize>, lines: usize, hunks: &mut Vec<Hunk>) {
    let mut rows = bytes[patch.clone()].split_inclusive(|&byte| byte == b'\n');
    let pos = rows
        .next()
        .and_then(|row| row.split(|&b| b == b' ').nth(2))
        .and_then(|field| hunk_span(field, b"+").map(|span| span.start));
    let Some(mut line) = pos else {
        return;
    };
    let mut marks = Vec::new();
    let mut removed = 0;
    let mut added = 0;
    let flush = |marks: &mut Vec<Mark>, line: usize, removed: &mut usize, added: &mut usize| {
        let mut mark = |start: usize, end: usize, sign| {
            let start = start.min(lines.saturating_sub(1));
            let end = end.min(lines.max(1));
            if start < end {
                marks.push(Mark {
                    lines: start..end,
                    sign,
                });
            }
        };
        if *added == 0 && *removed > 0 {
            let anchor = line.saturating_sub(1);
            mark(
                anchor,
                anchor + 1,
                if line == 0 {
                    GitSign::TopDeleted
                } else {
                    GitSign::Deleted
                },
            );
        } else if *added > 0 {
            let start = line - *added;
            let changed = (*removed).min(*added);
            let shortened = *removed > *added;
            if changed > usize::from(shortened) {
                mark(
                    start,
                    start + changed - usize::from(shortened),
                    GitSign::Changed,
                );
            }
            if shortened {
                mark(line - 1, line, GitSign::ChangedDeleted);
            }
            if *added > changed {
                mark(start + changed, line, GitSign::Added);
            }
        }
        *removed = 0;
        *added = 0;
    };
    for row in rows {
        match row.first() {
            Some(b'-') => removed += 1,
            Some(b'+') => {
                added += 1;
                line += 1;
            }
            Some(b' ') => {
                flush(&mut marks, line, &mut removed, &mut added);
                line += 1;
            }
            Some(b'\\') => {} // Git's missing-final-newline annotation.
            _ => return,
        }
    }
    flush(&mut marks, line, &mut removed, &mut added);
    if let Some(last_mark) = marks.pop() {
        hunks.push(Hunk {
            patch,
            earlier_marks: marks,
            last_mark,
        });
    }
}

pub(super) fn git_hunk_object(
    changes: Option<&GitChanges>,
    document: &Document,
    row: usize,
    count: usize,
) -> Result<Range<usize>, &'static str> {
    if count != 1 {
        return Err("Select one Git hunk at a time");
    }
    let missing = "No added or modified Git hunk lines here";
    let changes = changes.ok_or(missing)?;
    for hunk in &changes.hunks {
        // The live patch has zero context. A deletion sign is only an
        // anchor; it never stands for selectable buffer text.
        let header = changes.patch[hunk.patch.clone()]
            .split(|&b| b == b'\n')
            .next();
        let Some(rows) = header.and_then(added_rows) else {
            continue;
        };
        if rows.contains(&row) {
            return Ok(document.line_start(rows.start)..document.line_start(rows.end));
        }
    }
    Err(missing)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_distinguish_changes_from_context_and_anchor_deletions() {
        let patch = b"diff --git a/old b/new\n@@ -1,8 +1,8 @@\n same\n-old\n+new\n context\n-deleted\n keep\n+inserted\n unchanged\n tail\n";
        let (_, hunks) = parse_patch(patch, 8);
        let changes = GitChanges {
            hunks,
            ..GitChanges::default()
        };
        assert_eq!(changes.sign(0), None);
        assert_eq!(changes.sign(1), Some(GitSign::Changed));
        assert_eq!(changes.sign(2), Some(GitSign::Deleted));
        assert_eq!(changes.sign(3), None);
        assert_eq!(changes.sign(4), Some(GitSign::Added));
        assert_eq!(changes.sign(5), None);
        let (_, hunks) = parse_patch(
            b"@@ -1 +0,0 @@\n-only line\n\\ No newline at end of file\n",
            0,
        );
        assert_eq!(hunks[0].first_mark().lines, 0..1);
        assert_eq!(hunks[0].first_mark().sign, GitSign::TopDeleted);
    }

    #[test]
    fn projection_keeps_exact_deletion_anchors_and_merges_hunk_collisions() {
        let patch = b"@@ -1 +0,0 @@\n-top\n@@ -4 +3,0 @@\n-after hidden markup\n@@ -6 +5,0 @@\n-after visible content\n@@ -7,2 +6 @@\n-old first\n-old second\n+shorter\n@@ -9 +8 @@\n-old\n+changed\n@@ -11,0 +11 @@\n+added\n";
        let (_, hunks) = parse_patch(patch, 13);
        let rows = [(0, 0), (0, 1), (4, 2), (4, 3), (5, 4), (7, 4), (10, 4)];
        let projected = project_hunks(&hunks, &rows);
        assert_eq!(
            projected.signs,
            BTreeMap::from([
                (0, GitSign::TopDeleted),
                (3, GitSign::Deleted),
                (4, GitSign::ChangedDeleted),
            ])
        );
        assert_eq!(projected.stops, [0, 3, 4]);
    }

    #[test]
    fn preview_omits_patch_coordinates_and_accents_complete_graphemes() {
        let lines =
            preview_lines("@@ -1 +1 @@ section\n-keep 🤦🏽‍♂️ tail\n+keep e\u{301} tail\n".as_bytes());
        assert_eq!(lines.len(), 2);
        assert_eq!(&lines[0].text[lines[0].inline.clone().unwrap()], "🤦🏽‍♂️");
        assert_eq!(&lines[1].text[lines[1].inline.clone().unwrap()], "e\u{301}");
    }

    #[test]
    fn selected_hunk_uses_old_coordinates_and_preserves_final_newline_bytes() {
        let patch = b"@@ -2 +5 @@\n-before\n\\ No newline at end of file\n+after\n\\ No newline at end of file\n";
        assert_eq!(
            one_edit(b"first\r\nbefore", patch).unwrap(),
            b"first\r\nafter"
        );
        assert!(one_edit(b"first\r\ndifferent", patch).is_err());
        let insertion = b"@@ -1,0 +2 @@\n+inserted\r\n";
        assert_eq!(
            one_edit(b"first\r\nlast\r\n", insertion).unwrap(),
            b"first\r\ninserted\r\nlast\r\n"
        );
    }

    #[tokio::test]
    async fn project_stage_uses_saved_files_across_the_worktree_and_leaves_unsaved_text_alone() {
        use crate::editing::Input;

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .args(args)
                .current_dir(root)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            output.stdout
        };
        let subdir = root.join("src");
        std::fs::create_dir(&subdir).unwrap();
        let focus = subdir.join("active.txt");
        std::fs::write(&focus, "baseline\n").unwrap();
        std::fs::write(root.join("removed.txt"), "remove me\n").unwrap();
        std::fs::write(root.join(".gitignore"), "*.ignored\n").unwrap();
        git(&["init", "-q"]);
        git(&["add", "--all"]);
        let baseline = String::from_utf8(git(&["write-tree"])).unwrap();
        let staged = || git(&["diff", "--cached", "--name-status", baseline.trim()]);

        std::fs::write(&focus, "saved change\n").unwrap();
        std::fs::remove_file(root.join("removed.txt")).unwrap();
        std::fs::write(root.join("new.txt"), "new file\n").unwrap();
        std::fs::write(root.join("local.ignored"), "ignored\n").unwrap();
        let mut workspace = Workspace::open(&focus).unwrap();
        workspace.handle(Input::Char('i'));
        workspace.handle(Input::Paste("unsaved ".into()));
        workspace.handle(Input::Escape);
        let stage = |workspace: &mut Workspace| {
            assert!(workspace.handle(Input::Char(' ')).is_none());
            assert!(workspace.handle(Input::Char('g')).is_none());
            workspace.handle(Input::Char('a'))
        };
        let Some(Effect::GitStage(request)) = stage(&mut workspace) else {
            panic!("expected a project stage request")
        };
        assert!(
            workspace.stage_git_project().is_none(),
            "do not start a second Git writer"
        );
        workspace.finish_git_stage(request.run().await);
        assert!(staged().is_empty());
        let rows = workspace.git_stage_review().unwrap().0.join("\n");
        assert!(rows.contains("Unsaved") && rows.contains("src/active.txt"));
        assert!(rows.contains("removed.txt") && rows.contains("new.txt"));
        assert!(!rows.contains("local.ignored"));
        let Some(Effect::GitStage(request)) = workspace.handle(Input::Char('s')) else {
            panic!("expected confirmation to stage saved files")
        };
        workspace.finish_git_stage(request.run().await);
        assert!(
            workspace.message.contains(":gitdiffall --staged"),
            "{}",
            workspace.message
        );
        assert_eq!(staged(), b"A\tnew.txt\nD\tremoved.txt\nM\tsrc/active.txt\n");
        assert_eq!(git(&["show", ":src/active.txt"]), b"saved change\n");
        assert_eq!(std::fs::read(&focus).unwrap(), b"saved change\n");
        assert_eq!(
            workspace.document.snapshot().to_string(),
            "unsaved saved change\n"
        );
        assert!(workspace.document.is_dirty());
    }

    #[tokio::test]
    async fn stage_rechecks_disk_and_index_without_modifying_either() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let file = dir.join("file.txt");
        let command = |args: &[&str]| {
            let result = std::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            result.stdout
        };
        async fn refresh(workspace: &mut Workspace) {
            let request = workspace
                .git_refresh(workspace.git_snapshot().unwrap())
                .unwrap();
            workspace.finish_git_refresh(request.run().await);
        }
        command(&["init", "-q"]);
        std::fs::write(&file, "original\n").unwrap();
        command(&["add", "--", "file.txt"]);
        std::fs::write(&file, "saved\n").unwrap();
        let mut workspace = Workspace::open(&file).unwrap();
        refresh(&mut workspace).await;
        let Some(Effect::GitStage(request)) = workspace.stage_git_hunk() else {
            panic!("expected a tracked change")
        };
        std::fs::write(&file, "external\n").unwrap();
        let error = request.run().await.unwrap_err();
        assert!(error.contains("changed on disk"), "{error}");
        assert_eq!(command(&["show", ":file.txt"]), b"original\n");
        assert_eq!(std::fs::read(&file).unwrap(), b"external\n");
        workspace.finish_git_stage(Err(error));

        std::fs::write(&file, "saved\n").unwrap();
        refresh(&mut workspace).await;
        let Some(Effect::GitStage(request)) = workspace.stage_git_hunk() else {
            panic!("expected a tracked change")
        };
        std::fs::write(&file, "other staged change\n").unwrap();
        command(&["add", "--", "file.txt"]);
        std::fs::write(&file, "saved\n").unwrap();
        let error = request.run().await.unwrap_err();
        assert_eq!(error, "index changed; try again");
        assert_eq!(command(&["show", ":file.txt"]), b"other staged change\n");
        assert_eq!(std::fs::read(&file).unwrap(), b"saved\n");
        workspace.finish_git_stage(Err(error));

        refresh(&mut workspace).await;
        let Some(Effect::GitStage(request)) = workspace.stage_git_hunk() else {
            panic!("expected a tracked change");
        };
        let lock = temp.path().join(".git/index.lock");
        std::fs::write(&lock, "another Git writer").unwrap();
        let error = request.run().await.unwrap_err();
        assert!(error.contains("cannot lock"), "{error}");
        assert_eq!(std::fs::read(&lock).unwrap(), b"another Git writer");
        assert_eq!(command(&["show", ":file.txt"]), b"other staged change\n");
    }
}
