//! Worktree, index, and commit comparisons. Git defines the hunk boundaries.
mod review;
mod revisions;
#[cfg(test)]
mod tests;
use super::{SOURCE_LIMIT, checked_git, compare, hunk_span, parse_index_entry, parse_index_stage};
use crate::editing::panes::DiffStage;
use crop::Rope;
pub(crate) use review::review_files;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs,
    io::{self, Read},
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::Duration,
};

const STATUS_LIMIT: usize = 4 * 1024 * 1024;
const MAX_FILES: usize = 8192;
const DETAIL_FILES: usize = 64;
const RENAME_BYTES: usize = 16 * SOURCE_LIMIT;
const DIFF_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) enum ReviewSpec {
    Unstaged,
    Staged,
    Commit(String),
    Compare(String),
}

pub struct DiffRequest {
    pub(in crate::workspace) serial: u64,
    pub(in crate::workspace) start: PathBuf,
    pub(in crate::workspace) path: Option<PathBuf>,
    pub(in crate::workspace) tree: bool,
    pub(in crate::workspace) first_changed: bool,
    pub(in crate::workspace) rename_from: Option<PathBuf>,
    pub(in crate::workspace) stage: DiffStage,
    pub(in crate::workspace) spec: ReviewSpec,
    pub(in crate::workspace) read_only: bool,
    pub(in crate::workspace) buffers: BTreeMap<PathBuf, Rope>,
}

pub struct DiffReply {
    pub(in crate::workspace) serial: u64,
    pub(in crate::workspace) result: Result<DiffData, String>,
}

pub(crate) struct DiffData {
    pub root: PathBuf,
    pub spec: ReviewSpec,
    pub changes: BTreeMap<PathBuf, Change>,
    pub renames: BTreeMap<PathBuf, PathBuf>,
    pub counts: BTreeMap<PathBuf, LineCounts>,
    pub selected: Option<Comparison>,
    pub(in crate::workspace) loaded: Option<crate::document::Document>,
}

pub(crate) struct Comparison {
    pub path: PathBuf,
    pub live: bool,
    pub tracked: bool,
    pub rename_from: Option<PathBuf>,
    pub conflict: Option<ConflictSide>,
    pub index_lines: Vec<String>,
    pub hunks: Result<Vec<Arc<DiffHunk>>, String>,
}

enum ComparisonError {
    Unviewable(&'static str),
    Failed(String),
}

impl From<String> for ComparisonError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

impl From<io::Error> for ComparisonError {
    fn from(error: io::Error) -> Self {
        Self::Failed(error.to_string())
    }
}

impl ComparisonError {
    fn into_message(self) -> String {
        match self {
            Self::Unviewable(reason) => reason.into(),
            Self::Failed(message) => message,
        }
    }
}

type PatchResult<T> = Result<T, ComparisonError>;
type Hunks = Vec<Arc<DiffHunk>>;

impl Comparison {
    fn working(path: &Path, live: bool) -> Self {
        Self {
            path: path.to_owned(),
            live,
            tracked: false,
            rename_from: None,
            conflict: None,
            index_lines: Vec::new(),
            hunks: Ok(Vec::new()),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ConflictSide {
    pub stage: DiffStage,
    pub present: bool,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct LineCounts {
    pub added: usize,
    pub removed: usize,
}

impl LineCounts {
    pub(in crate::workspace) fn from_hunks(hunks: &[Arc<DiffHunk>]) -> Self {
        hunks.iter().fold(Self::default(), |mut counts, hunk| {
            counts.added += hunk.new.len();
            counts.removed += hunk.old.len();
            counts
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Change {
    Added,
    Modified,
    Removed,
    Renamed,
    Conflict,
}

pub(crate) struct DiffHunk {
    pub header: String,
    pub old_start: usize,
    pub new_start: usize,
    pub before: Vec<ContextLine>,
    pub old: Vec<DiffLine>,
    pub new: Vec<DiffLine>,
    pub after: Vec<ContextLine>,
}

pub(crate) struct ContextLine {
    pub old_number: usize,
    pub new_number: usize,
    pub text: String,
}

pub(crate) struct DiffLine {
    pub number: usize,
    pub text: String,
    pub no_newline: bool,
}

impl DiffRequest {
    pub async fn run(self) -> DiffReply {
        self.load(None).await
    }

    pub async fn load(self, history: Option<PathBuf>) -> DiffReply {
        let result = tokio::time::timeout(DIFF_TIMEOUT, self.read(history))
            .await
            .unwrap_or_else(|_| Err("Git diff timed out".into()));
        DiffReply {
            serial: self.serial,
            result,
        }
    }

    async fn read(&self, history: Option<PathBuf>) -> Result<DiffData, String> {
        let root = repository_root(&self.start).await?;
        if self.spec != ReviewSpec::Unstaged {
            return self.revision_diff(root).await;
        }
        let (changes, renames) = if self.tree || self.first_changed {
            self.working_changes(&root, false).await?
        } else {
            (BTreeMap::new(), BTreeMap::new())
        };
        let requested = self.path.as_ref().filter(|path| path.starts_with(&root));
        let requested = requested.map(|path| {
            renames
                .iter()
                .find(|(_, old)| *old == path)
                .map_or(path, |(new, _)| new)
        });
        let path = if self.first_changed {
            requested
                .filter(|path| changes.contains_key(*path))
                .or_else(|| changes.keys().next())
        } else if self.tree && self.path.is_none() {
            // A list-only request has no file to read or compare.
            None
        } else {
            Some(requested.ok_or("Git diff needs a file inside the repository")?)
        };
        let mut loaded = None;
        let selected = if let Some(path) = path {
            if !self.read_only && !self.buffers.contains_key(path) {
                let candidate = path.clone();
                let project = root.clone();
                loaded = tokio::task::spawn_blocking(move || {
                    let bytes = read_disk(&project, &candidate).ok()??;
                    let text = String::from_utf8(bytes).ok()?;
                    Some(crate::document::Document::from_file_snapshot(
                        candidate,
                        text,
                        history.as_deref(),
                    ))
                })
                .await
                .map_err(|error| error.to_string())?;
            }
            let live = self
                .buffers
                .get(path)
                .cloned()
                .or_else(|| loaded.as_ref().map(|doc| doc.snapshot()));
            let rename_from = if self.tree || self.first_changed {
                renames.get(path)
            } else {
                self.rename_from.as_ref()
            }
            .map(PathBuf::as_path);
            let file = self.comparison(&root, path, live, rename_from).await;
            if file.conflict.is_some() {
                loaded = None;
            }
            Some(file)
        } else {
            None
        };
        let mut counts = BTreeMap::new();
        // Never delay an otherwise usable list indefinitely to annotate it.
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            for (path, change) in changes.iter().take(DETAIL_FILES) {
                if *change == Change::Conflict
                    || selected.as_ref().is_some_and(|file| file.path == *path)
                {
                    continue;
                }
                let file = self
                    .comparison(
                        &root,
                        path,
                        self.buffers.get(path).cloned(),
                        renames.get(path).map(PathBuf::as_path),
                    )
                    .await;
                if let Ok(hunks) = &file.hunks {
                    counts.insert(path.clone(), LineCounts::from_hunks(hunks));
                }
            }
        })
        .await;
        if let Some(file) = &selected
            && changes.contains_key(&file.path)
            && file.conflict.is_none()
            && let Ok(hunks) = &file.hunks
        {
            counts.insert(file.path.clone(), LineCounts::from_hunks(hunks));
        }
        Ok(DiffData {
            root,
            spec: ReviewSpec::Unstaged,
            changes,
            renames,
            counts,
            selected,
            loaded,
        })
    }

    async fn working_changes(
        &self,
        root: &Path,
        strict: bool,
    ) -> Result<(BTreeMap<PathBuf, Change>, BTreeMap<PathBuf, PathBuf>), String> {
        let mut changes = self.changed_paths(root, strict).await?;
        let renames =
            tokio::time::timeout(Duration::from_secs(1), self.exact_renames(root, &changes))
                .await
                .unwrap_or_default();
        for (new, old) in &renames {
            changes.remove(old);
            changes.insert(new.clone(), Change::Renamed);
        }
        Ok((changes, renames))
    }

    async fn changed_paths(
        &self,
        root: &Path,
        strict: bool,
    ) -> Result<BTreeMap<PathBuf, Change>, String> {
        let status = checked_git(
            root,
            &[
                "--no-optional-locks",
                "-c",
                "core.fsmonitor=false",
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
                "--no-renames",
                "--ignore-submodules=all",
            ],
            None,
            STATUS_LIMIT,
        )
        .await?;
        let mut paths = status_paths(root, &status)?;
        for (path, live) in self
            .buffers
            .iter()
            .filter(|(path, _)| path.starts_with(root))
        {
            if paths.get(path) == Some(&Change::Conflict) {
                continue;
            }
            match index_version(root, path).await {
                Ok(Some(old)) => {
                    if live.bytes().eq(old.iter().copied()) {
                        paths.remove(path);
                    } else {
                        paths.insert(path.clone(), Change::Modified);
                    }
                }
                Ok(None) if !paths.contains_key(path) && !live.is_empty() => {
                    match is_ignored(root, path).await {
                        Ok(false) => {
                            paths.insert(path.clone(), Change::Added);
                        }
                        // check-ignore refuses paths inside a submodule. Its open
                        // buffers belong to that checkout, not this review.
                        Err(error)
                            if strict
                                && !repository_root(path).await.is_ok_and(|repo| repo != root) =>
                        {
                            return Err(review::file_error(path, &error));
                        }
                        _ => {}
                    }
                }
                Err(ComparisonError::Failed(error)) if strict => {
                    return Err(review::file_error(path, &error));
                }
                // Unsupported blobs remain selectable when Git reports them changed.
                _ => {}
            }
        }
        if paths.len() > MAX_FILES {
            return Err("Too many changed files for the diff viewer".into());
        }
        Ok(paths)
    }

    async fn comparison(
        &self,
        root: &Path,
        path: &Path,
        live: Option<Rope>,
        rename_from: Option<&Path>,
    ) -> Comparison {
        let mut file = Comparison::working(path, live.is_some());
        file.hunks = self
            .working_hunks(root, &mut file, live, rename_from, None)
            .await
            .map_err(ComparisonError::into_message);
        file
    }

    async fn working_hunks(
        &self,
        root: &Path,
        file: &mut Comparison,
        live: Option<Rope>,
        rename_from: Option<&Path>,
        change: Option<Change>,
    ) -> PatchResult<Hunks> {
        let path = &file.path;
        let (name, record) = index_records(root, path).await?;
        let old = if unresolved_index(&record) {
            file.conflict = Some(ConflictSide {
                stage: self.stage,
                present: false,
            });
            let blob = conflict_version(root, name, &record, self.stage).await?;
            file.conflict = Some(ConflictSide {
                stage: self.stage,
                present: blob.is_some(),
            });
            blob
        } else if let Some(old_path) = rename_from
            && record.is_empty()
        {
            let blob = index_version(root, old_path).await?.ok_or_else(|| {
                "Rename source is no longer in the index; refresh changed files".to_owned()
            })?;
            file.rename_from = Some(old_path.to_owned());
            Some(blob)
        } else {
            stage_zero(root, name, &record).await?
        };
        file.tracked = old.is_some();
        if !file.tracked && file.conflict.is_none() && is_ignored(root, path).await? {
            return Err(ComparisonError::Unviewable("File is ignored by Git"));
        }
        let new = working_bytes(root, path, live).await?;
        if new.is_none()
            && matches!(
                change,
                Some(Change::Added | Change::Modified | Change::Renamed)
            )
        {
            return Err(
                "Working file disappeared during the scan; refresh changed files"
                    .to_owned()
                    .into(),
            );
        }
        let (hunks, lines) = file_patch(
            old.unwrap_or_default(),
            new.unwrap_or_default(),
            !self.read_only,
        )
        .await?;
        file.index_lines = lines;
        Ok(hunks)
    }

    async fn exact_renames(
        &self,
        root: &Path,
        changes: &BTreeMap<PathBuf, Change>,
    ) -> BTreeMap<PathBuf, PathBuf> {
        let candidates: Vec<_> = changes
            .iter()
            .filter(|(_, change)| matches!(change, Change::Added | Change::Removed))
            .take(DETAIL_FILES + 1)
            .collect();
        if candidates.len() > DETAIL_FILES
            || !candidates
                .iter()
                .any(|(_, change)| **change == Change::Removed)
            || !candidates
                .iter()
                .any(|(_, change)| **change == Change::Added)
        {
            return BTreeMap::new();
        }
        let mut remaining = RENAME_BYTES;
        let mut matches = BTreeMap::<Vec<u8>, [Vec<&PathBuf>; 2]>::new();
        for (path, change) in candidates {
            let (side, content) = if *change == Change::Removed {
                (0, index_version(root, path).await)
            } else {
                (
                    1,
                    working_bytes(root, path, self.buffers.get(path).cloned()).await,
                )
            };
            let Ok(Some(content)) = content else { continue };
            if !supported_text(&content) || content.is_empty() {
                continue;
            }
            let Some(budget) = remaining.checked_sub(content.len()) else {
                return BTreeMap::new();
            };
            remaining = budget;
            matches.entry(content).or_default()[side].push(path);
        }
        matches
            .into_values()
            .filter_map(|[old, new]| match (old.as_slice(), new.as_slice()) {
                ([old], [new]) => Some((new.to_path_buf(), old.to_path_buf())),
                _ => None,
            })
            .collect()
    }
}

async fn repository_root(start: &Path) -> Result<PathBuf, String> {
    let mut directory = start;
    loop {
        if tokio::fs::metadata(directory)
            .await
            .is_ok_and(|meta| meta.is_dir())
        {
            break;
        }
        directory = directory.parent().ok_or("No repository directory")?;
    }
    let root = checked_git(
        directory,
        &["rev-parse", "--show-toplevel"],
        None,
        16 * 1024,
    )
    .await?;
    let root = PathBuf::from(OsString::from_vec(
        root.strip_suffix(b"\n").ok_or("Invalid Git root")?.to_vec(),
    ));
    if !root.is_absolute() {
        return Err("Git did not return an absolute project root".into());
    }
    Ok(root)
}

async fn working_bytes(
    root: &Path,
    path: &Path,
    live: Option<Rope>,
) -> PatchResult<Option<Vec<u8>>> {
    if let Some(rope) = live {
        if rope.byte_len() > SOURCE_LIMIT {
            return Err(ComparisonError::Unviewable(
                "file exceeds the Git diff size limit",
            ));
        }
        return Ok(Some(rope.to_string().into_bytes()));
    }
    let (root, path) = (root.to_owned(), path.to_owned());
    tokio::task::spawn_blocking(move || read_disk(&root, &path))
        .await
        .map_err(|error| error.to_string())?
}

fn supported_text(bytes: &[u8]) -> bool {
    !bytes.contains(&0) && std::str::from_utf8(bytes).is_ok()
}

async fn file_patch(
    old: Vec<u8>,
    new: Vec<u8>,
    keep_index_lines: bool,
) -> PatchResult<(Hunks, Vec<String>)> {
    use ComparisonError::Unviewable;
    if old.contains(&0) || new.contains(&0) {
        return Err(Unviewable("Binary file cannot be compared as text"));
    }
    let old_text =
        std::str::from_utf8(&old).map_err(|_| Unviewable("Old version is not UTF-8 text"))?;
    let new_text =
        std::str::from_utf8(&new).map_err(|_| Unviewable("New version is not UTF-8 text"))?;
    let index_lines = if keep_index_lines {
        old_text.split_terminator('\n').map(str::to_owned).collect()
    } else {
        Vec::new()
    };
    if old == new {
        return Ok((Vec::new(), index_lines));
    }
    let compared = new.clone();
    let patch = compare(old.clone(), move |_| Ok(compared), "--unified=0").await?;
    Ok((
        parse_hunks(&patch, old_text, new_text)?
            .into_iter()
            .map(Arc::new)
            .collect(),
        index_lines,
    ))
}

fn status_path(root: &Path, name: &[u8]) -> Result<PathBuf, String> {
    let path = Path::new(OsStr::from_bytes(name));
    if name.is_empty()
        || !path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err("Git returned an invalid worktree path".into());
    }
    Ok(root.join(path))
}

pub(super) fn status_paths(
    root: &Path,
    status: &[u8],
) -> Result<BTreeMap<PathBuf, Change>, String> {
    let mut paths = BTreeMap::new();
    for row in status
        .split(|&byte| byte == 0)
        .filter(|row| !row.is_empty())
    {
        let [index, worktree, b' ', name @ ..] = row else {
            return Err("Malformed Git worktree status".into());
        };
        let path = status_path(root, name)?;
        let change = match (*index, *worktree) {
            (b'U', _) | (_, b'U') | (b'A', b'A') | (b'D', b'D') => Change::Conflict,
            (b' ', b' ') | (_, b' ') => continue,
            (b'?', b'?') => Change::Added,
            (_, b'D') => Change::Removed,
            _ => Change::Modified,
        };
        paths.insert(path, change);
        if paths.len() > MAX_FILES {
            return Err("Too many changed files for the diff viewer".into());
        }
    }
    Ok(paths)
}

async fn index_version(root: &Path, path: &Path) -> PatchResult<Option<Vec<u8>>> {
    let (name, record) = index_records(root, path).await?;
    stage_zero(root, name, &record).await
}

async fn index_records<'a>(root: &Path, path: &'a Path) -> Result<(&'a OsStr, Vec<u8>), String> {
    let name = path
        .strip_prefix(root)
        .map_err(|_| "File is outside the repository")?
        .as_os_str();
    let record = checked_git(
        root,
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
    Ok((name, record))
}

async fn stage_zero(root: &Path, name: &OsStr, record: &[u8]) -> PatchResult<Option<Vec<u8>>> {
    if record.is_empty() {
        return Ok(None);
    }
    let entry = parse_index_entry(record, name)
        .map_err(|error| index_error(record.strip_suffix(b"\0").unwrap_or(record), name, error))?;
    blob_bytes(root, &entry.oid, &[]).await.map(Some)
}

fn index_error(record: &[u8], name: &OsStr, error: String) -> ComparisonError {
    let mut fields = record.splitn(2, |&byte| byte == b'\t');
    if let (Some(header), Some(path)) = (fields.next(), fields.next())
        && path == name.as_bytes()
        && (header.starts_with(b"120000 ") || header.starts_with(b"160000 "))
    {
        return ComparisonError::Unviewable("not a regular tracked file");
    }
    ComparisonError::Failed(error)
}

async fn blob_bytes(root: &Path, oid: &str, options: &[&str]) -> PatchResult<Vec<u8>> {
    let mut args = options.to_vec();
    args.extend(["cat-file", "blob", oid]);
    let error = match checked_git(root, &args, None, SOURCE_LIMIT).await {
        Ok(bytes) => return Ok(bytes),
        Err(error) => error,
    };
    // Only skip a failed read when Git can confirm the object exceeds the bound.
    args[options.len() + 1] = "-s";
    if let Ok(size) = checked_git(root, &args, None, 128).await
        && std::str::from_utf8(&size)
            .ok()
            .and_then(|size| size.trim_end().parse::<u64>().ok())
            .is_some_and(|size| size > SOURCE_LIMIT as u64)
    {
        return Err(ComparisonError::Unviewable(
            "file exceeds the Git diff size limit",
        ));
    }
    Err(error.into())
}

fn unresolved_index(records: &[u8]) -> bool {
    records
        .split(|&byte| byte == 0)
        .filter_map(|record| record.split(|&byte| byte == b'\t').next())
        .any(|header| {
            [b" 1", b" 2", b" 3"]
                .iter()
                .any(|stage| header.ends_with(*stage))
        })
}

async fn conflict_version(
    root: &Path,
    name: &OsStr,
    records: &[u8],
    stage: DiffStage,
) -> PatchResult<Option<Vec<u8>>> {
    let stage = match stage {
        DiffStage::Base => "1",
        DiffStage::Ours => "2",
        DiffStage::Theirs => "3",
    };
    let suffix = [b' ', stage.as_bytes()[0]];
    let Some(record) = records.split(|&byte| byte == 0).find(|record| {
        record
            .split(|&byte| byte == b'\t')
            .next()
            .is_some_and(|header| header.ends_with(&suffix))
    }) else {
        return Ok(None);
    };
    let entry =
        parse_index_stage(record, name, stage).map_err(|error| index_error(record, name, error))?;
    blob_bytes(root, &entry.oid, &[]).await.map(Some)
}

async fn is_ignored(root: &Path, path: &Path) -> Result<bool, String> {
    let name = path
        .strip_prefix(root)
        .map_err(|_| "File is outside the repository")?;
    let literal = Path::new(".").join(name);
    let output = crate::workspace::subprocess::run(
        "git",
        &[
            OsStr::new("check-ignore"),
            OsStr::new("-q"),
            OsStr::new("--"),
            literal.as_os_str(),
        ],
        root,
        None,
        1024,
    )
    .await?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err("Cannot check Git ignore rules".into()),
    }
}

fn read_disk(root: &Path, path: &Path) -> PatchResult<Option<Vec<u8>>> {
    use ComparisonError::Unviewable;
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
        Ok(meta) if !meta.is_file() || meta.len() > SOURCE_LIMIT as u64 => {
            return Err(Unviewable(
                "not a regular text file within the Git diff size limit",
            ));
        }
        Ok(_) => {}
    }
    if path.canonicalize()? != path || !path.starts_with(root) {
        return Err(Unviewable("not a regular path inside the repository"));
    }
    use rustix::fs::{Mode, OFlags, open};
    let file = fs::File::from(
        open(
            path,
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .map_err(io::Error::from)?,
    );
    if !file.metadata()?.is_file() {
        return Err(Unviewable("not a regular file"));
    }
    let mut bytes = Vec::new();
    file.take(SOURCE_LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > SOURCE_LIMIT {
        return Err(Unviewable("file exceeds the Git diff size limit"));
    }
    Ok(Some(bytes))
}

fn parse_hunks(patch: &[u8], old: &str, new: &str) -> Result<Vec<DiffHunk>, String> {
    let invalid = || "Malformed Git diff hunk".to_owned();
    let mut hunks: Vec<DiffHunk> = Vec::new();
    let mut ranges = Vec::new();
    let old: Vec<_> = old.split_terminator('\n').collect();
    let new: Vec<_> = new.split_terminator('\n').collect();
    let mut number = [0; 2];
    let mut last_side = None;
    for line in patch
        .strip_suffix(b"\n")
        .unwrap_or(patch)
        .split(|&byte| byte == b'\n')
    {
        if line.starts_with(b"@@ ") {
            let mut fields = line.split(|&byte| byte == b' ').skip(1);
            let a = hunk_span(fields.next().ok_or_else(invalid)?, b"-")
                .filter(|range| range.end <= old.len())
                .ok_or_else(invalid)?;
            let b = hunk_span(fields.next().ok_or_else(invalid)?, b"+")
                .filter(|range| range.end <= new.len())
                .ok_or_else(invalid)?;
            number = [a.start + 1, b.start + 1];
            ranges.push([a, b]);
            hunks.push(DiffHunk {
                header: String::from_utf8_lossy(line).into_owned(),
                old_start: number[0] - 1,
                new_start: number[1] - 1,
                before: Vec::new(),
                old: Vec::new(),
                new: Vec::new(),
                after: Vec::new(),
            });
            last_side = None;
        } else if let Some(hunk) = hunks.last_mut() {
            let [sign, contents @ ..] = line else {
                return Err(invalid());
            };
            let side = match sign {
                b'-' => 0,
                b'+' => 1,
                b'\\' => {
                    let rows = if last_side == Some(0) {
                        &mut hunk.old
                    } else {
                        &mut hunk.new
                    };
                    rows.last_mut().ok_or_else(invalid)?.no_newline = true;
                    continue;
                }
                _ => return Err(invalid()),
            };
            let rows = if side == 0 {
                &mut hunk.old
            } else {
                &mut hunk.new
            };
            rows.push(DiffLine {
                number: number[side],
                text: String::from_utf8_lossy(contents).into_owned(),
                no_newline: false,
            });
            number[side] += 1;
            last_side = Some(side);
        }
    }
    // Add display context independently of Git's zero-context hunks. Do not
    // duplicate context between nearby hunks or change their coordinates.
    let mut previous = [0, 0];
    let context = |[a, b]: [usize; 2], count: usize| {
        (0..count)
            .filter_map(|i| {
                let text = old.get(a + i)?;
                (new.get(b + i)? == text).then(|| ContextLine {
                    old_number: a + i + 1,
                    new_number: b + i + 1,
                    text: (*text).into(),
                })
            })
            .collect()
    };
    for (i, hunk) in hunks.iter_mut().enumerate() {
        let [old_range, new_range] = &ranges[i];
        if hunk.old.len() != old_range.len() || hunk.new.len() != new_range.len() {
            return Err(invalid());
        }
        let [a, b] = [old_range.start, new_range.start];
        let before = 2
            .min(a.saturating_sub(previous[0]))
            .min(b.saturating_sub(previous[1]));
        hunk.before = context([a - before, b - before], before);
        let end = [old_range.end, new_range.end];
        let next = ranges
            .get(i + 1)
            .map_or([old.len(), new.len()], |[left, right]| {
                [left.start, right.start]
            });
        let after = 2
            .min(next[0].saturating_sub(end[0]))
            .min(next[1].saturating_sub(end[1]));
        hunk.after = context(end, after);
        previous = [end[0] + after, end[1] + after];
    }
    Ok(hunks)
}
