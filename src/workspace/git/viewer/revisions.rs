//! Compare Git object snapshots without consulting or editing working files.
use super::{
    Change, Comparison, ComparisonError, DiffData, DiffRequest, Hunks, LineCounts, MAX_FILES,
    PatchResult, ReviewSpec, STATUS_LIMIT, blob_bytes, checked_git, file_patch, status_path,
};
use crate::workspace::git::SOURCE_LIMIT;
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    path::{Path, PathBuf},
};

pub(super) struct Entry {
    change: Change,
    old: String,
    new: String,
    gitlink: bool,
}

impl DiffRequest {
    pub(super) async fn revision_diff(&self, root: PathBuf) -> Result<DiffData, String> {
        let only = self
            .path
            .as_deref()
            .filter(|_| !self.tree && !self.first_changed);
        let (spec, entries) = entries(&root, &self.spec, only).await?;
        let path = if self.first_changed {
            self.path
                .as_ref()
                .filter(|path| entries.contains_key(*path))
                .or_else(|| entries.keys().next())
        } else {
            self.path.as_ref()
        };
        let mut counts = BTreeMap::new();
        let selected = if let Some(path) = path {
            let hunks = match entries.get(path) {
                Some(entry) => entry
                    .hunks(&root)
                    .await
                    .map_err(ComparisonError::into_message),
                None => Ok(Vec::new()),
            };
            if let Ok(hunks) = &hunks
                && entries.contains_key(path)
            {
                counts.insert(path.clone(), LineCounts::from_hunks(hunks));
            }
            Some(Comparison {
                path: path.clone(),
                live: false,
                tracked: true,
                rename_from: None,
                conflict: None,
                index_lines: Vec::new(),
                hunks,
            })
        } else {
            None
        };
        Ok(DiffData {
            root,
            spec,
            changes: entries
                .into_iter()
                .map(|(path, entry)| (path, entry.change))
                .collect(),
            renames: BTreeMap::new(),
            counts,
            selected,
            loaded: None,
        })
    }
}

pub(super) async fn entries(
    root: &Path,
    spec: &ReviewSpec,
    only: Option<&Path>,
) -> Result<(ReviewSpec, BTreeMap<PathBuf, Entry>), String> {
    let mut args = vec![
        "--no-optional-locks",
        "--no-replace-objects",
        "-c",
        "core.fsmonitor=false",
    ];
    let (spec, endpoints) = match spec {
        ReviewSpec::Unstaged => return Err("Expected a Git revision comparison".into()),
        ReviewSpec::Staged => {
            // Omitting HEAD also works with an unborn branch (empty baseline).
            args.extend(["diff", "--cached"]);
            (ReviewSpec::Staged, Vec::new())
        }
        ReviewSpec::Commit(revision) => {
            let commit = resolve(root, revision).await?;
            let parent = first_parent(root, &commit).await?;
            let endpoints = if let Some(parent) = parent {
                args.push("diff");
                vec![parent, commit.clone()]
            } else {
                args.extend(["diff-tree", "--root", "--no-commit-id", "-r"]);
                vec![commit.clone()]
            };
            (ReviewSpec::Commit(commit), endpoints)
        }
        ReviewSpec::Compare(range) => {
            let (left, right, symmetric) = parse_range(range)?;
            let left = resolve(root, left).await?;
            let right = resolve(root, right).await?;
            args.push("diff");
            let endpoints = if symmetric {
                // Let Git select the same merge base as a command-line diff.
                vec![format!("{left}...{right}")]
            } else {
                vec![left, right]
            };
            (spec.clone(), endpoints)
        }
    };
    args.extend([
        "--raw",
        "--no-abbrev",
        "--no-renames",
        "--no-relative",
        "--no-ext-diff",
        "--no-textconv",
        "-z",
    ]);
    let mut args: Vec<_> = args
        .into_iter()
        .chain(endpoints.iter().map(String::as_str))
        .chain(["--"])
        .map(OsStr::new)
        .collect();
    if let Some(path) = only {
        args.push(
            path.strip_prefix(root)
                .map_err(|_| "File is outside the repository")?
                .as_os_str(),
        );
    }
    let raw = checked_git(root, &args, None, STATUS_LIMIT).await?;
    Ok((spec, parse_entries(root, &raw)?))
}

fn parse_entries(root: &Path, raw: &[u8]) -> Result<BTreeMap<PathBuf, Entry>, String> {
    let mut records = raw.split(|&byte| byte == 0);
    let mut entries = BTreeMap::new();
    while let Some(header) = records.next().filter(|header| !header.is_empty()) {
        let name = records.next().ok_or("Missing path in Git diff")?;
        let header = std::str::from_utf8(header).map_err(|_| "Invalid Git diff entry")?;
        let fields: Vec<_> = header.split_ascii_whitespace().collect();
        let [old_mode, new_mode, old, new, status] = fields.as_slice() else {
            return Err("Malformed Git diff entry".into());
        };
        let change = match *status {
            "A" => Change::Added,
            "D" => Change::Removed,
            "M" | "T" => Change::Modified,
            "U" => continue,
            _ => return Err("Unsupported Git diff entry".into()),
        };
        if !valid_oid(old) || !valid_oid(new) {
            return Err("Invalid object ID in Git diff".into());
        }
        let gitlink = *old_mode == ":160000" || *new_mode == "160000";
        entries.insert(
            status_path(root, name)?,
            Entry {
                change,
                old: (*old).into(),
                new: (*new).into(),
                gitlink,
            },
        );
        if entries.len() > MAX_FILES {
            return Err("Too many changed files for the diff viewer".into());
        }
    }
    Ok(entries)
}

impl Entry {
    pub(super) async fn hunks(&self, root: &Path) -> PatchResult<Hunks> {
        if self.gitlink {
            return Err(ComparisonError::Unviewable(
                "Submodule updates cannot be compared as text",
            ));
        }
        if self.old == self.new {
            return Ok(Vec::new());
        }
        let (old, new) = tokio::try_join!(blob(root, &self.old), blob(root, &self.new))?;
        file_patch(old, new, false).await.map(|(hunks, _)| hunks)
    }
}

fn parse_range(range: &str) -> Result<(&str, &str, bool), String> {
    let (left, right) = range
        .split_once("..")
        .ok_or("Use A..B or A...B to compare revisions")?;
    let (right, symmetric) = right
        .strip_prefix('.')
        .map_or((right, false), |right| (right, true));
    if !valid_revision(left) || !valid_revision(right) {
        return Err("A comparison needs two valid Git revisions: A..B or A...B".into());
    }
    Ok((left, right, symmetric))
}

fn valid_revision(revision: &str) -> bool {
    !revision.is_empty()
        && revision.len() <= 1024
        && !revision.starts_with(['-', '.'])
        && !revision.contains("..")
        && !revision
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || ch == ':')
}

fn valid_oid(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64) && oid.bytes().all(|byte| byte.is_ascii_hexdigit())
}

async fn resolve(root: &Path, revision: &str) -> Result<String, String> {
    if !valid_revision(revision) {
        return Err("Expected a Git commit hash or reference".into());
    }
    let commit = format!("{revision}^{{commit}}");
    let oid = checked_git(
        root,
        &[
            "--no-replace-objects",
            "rev-parse",
            "--verify",
            "--end-of-options",
            &commit,
        ],
        None,
        1024,
    )
    .await?;
    let oid = std::str::from_utf8(&oid)
        .ok()
        .and_then(|text| text.strip_suffix('\n'))
        .filter(|oid| valid_oid(oid))
        .ok_or("Git did not resolve exactly one commit")?;
    Ok(oid.into())
}

async fn first_parent(root: &Path, commit: &str) -> Result<Option<String>, String> {
    // Read the stored parent rather than assuming a failed `commit^` means
    // a root commit: a shallow checkout can lack the real parent object.
    let object = checked_git(
        root,
        &["--no-replace-objects", "cat-file", "commit", commit],
        None,
        SOURCE_LIMIT,
    )
    .await?;
    object
        .split(|&byte| byte == b'\n')
        .take_while(|line| !line.is_empty())
        .find_map(|line| line.strip_prefix(b"parent "))
        .map(|parent| {
            std::str::from_utf8(parent)
                .ok()
                .filter(|oid| valid_oid(oid))
                .map(str::to_owned)
                .ok_or_else(|| "Invalid Git commit parent".into())
        })
        .transpose()
}

async fn blob(root: &Path, oid: &str) -> PatchResult<Vec<u8>> {
    if oid.bytes().all(|byte| byte == b'0') {
        return Ok(Vec::new());
    }
    blob_bytes(root, oid, &["--no-replace-objects"]).await
}
