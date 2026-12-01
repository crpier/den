//! Read the worktree's ignore and status information without writing its index.
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum GitMark {
    Untracked,
    Deleted,
    Modified,
    Staged,
    Conflict,
}

#[derive(Default)]
pub(super) struct GitSnapshot {
    ignored: BTreeSet<PathBuf>,
    marks: BTreeMap<PathBuf, GitMark>,
}

impl GitSnapshot {
    pub(super) fn ignores(&self, path: &Path) -> bool {
        self.ignored.contains(path)
    }

    pub(super) fn mark(&self, path: &Path) -> Option<GitMark> {
        self.marks.get(path).copied()
    }

    pub(super) async fn read(directory: &Path) -> io::Result<Self> {
        let Some(root) = directory.ancestors().find(|dir| dir.join(".git").exists()) else {
            return Ok(Self::default());
        };
        let output = tokio::time::timeout(
            Duration::from_secs(5),
            crate::workspace::subprocess::run(
                "git",
                &[
                    "--no-optional-locks",
                    "-c",
                    "core.fsmonitor=false",
                    "status",
                    "--porcelain=v1",
                    "-z",
                    "--ignored=matching",
                    "--untracked-files=all",
                    "--no-renames",
                    "--ignore-submodules=dirty",
                ],
                root,
                None,
                32 * 1024 * 1024,
            ),
        )
        .await
        .map_err(|_| io::Error::other("Git explorer status timed out"))?
        .map_err(io::Error::other)?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "Git explorer status: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Self::parse(root, &output.stdout)
    }

    fn parse(root: &Path, input: &[u8]) -> io::Result<Self> {
        let mut result = Self::default();
        for record in input
            .split(|&byte| byte == 0)
            .filter(|record| !record.is_empty())
        {
            let [index, worktree, b' ', name @ ..] = record else {
                return Err(io::Error::other("Malformed Git explorer status"));
            };
            if name.is_empty() {
                return Err(io::Error::other("Empty Git status path"));
            }
            let path = root.join(OsStr::from_bytes(name));
            let mark = match (*index, *worktree) {
                (b'!', b'!') => {
                    result.ignored.insert(path);
                    continue;
                }
                (b'?', b'?') => GitMark::Untracked,
                (b'U', _) | (_, b'U') | (b'A', b'A') | (b'D', b'D') => GitMark::Conflict,
                (_, b'D') | (b'D', b' ') => GitMark::Deleted,
                (b'M' | b'A' | b'T', _) => GitMark::Staged,
                _ => GitMark::Modified,
            };
            for member in path.ancestors().take_while(|path| *path != root) {
                let slot = result.marks.entry(member.to_path_buf()).or_insert(mark);
                *slot = (*slot).max(mark);
            }
        }
        Ok(result)
    }
}
