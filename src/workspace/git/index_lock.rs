//! Privately prepare a Git index update while excluding other Git writers.
use super::{checked_git, subprocess};
use std::{
    ffi::{OsStr, OsString},
    fs, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

struct IndexLock(PathBuf);

impl Drop for IndexLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub(super) struct LockedIndex {
    _lock: IndexLock,
    index: PathBuf,
    private_index: PathBuf,
    _dir: tempfile::TempDir,
}

impl LockedIndex {
    pub(super) async fn acquire(root: &Path) -> Result<Self, String> {
        let index = checked_git(
            root,
            &["rev-parse", "--path-format=absolute", "--git-path", "index"],
            None,
            16 * 1024,
        )
        .await?;
        let index = PathBuf::from(OsStr::from_bytes(
            index.strip_suffix(b"\n").ok_or("invalid Git index path")?,
        ));
        tokio::task::spawn_blocking(move || Self::open(index))
            .await
            .map_err(|error| error.to_string())?
            .map_err(|error| format!("cannot lock or copy Git index: {error}"))
    }

    fn open(index: PathBuf) -> io::Result<Self> {
        let mut lock = index.as_os_str().to_os_string();
        lock.push(".lock");
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock)?;
        let lock = IndexLock(lock.into());
        let metadata = fs::symlink_metadata(&index)?;
        if !metadata.is_file() || metadata.len() > 64 * 1024 * 1024 {
            return Err(io::Error::other("unsupported index file"));
        }
        let parent = index
            .parent()
            .ok_or_else(|| io::Error::other("invalid index path"))?;
        let dir = tempfile::tempdir_in(parent)?;
        let private_index = dir.path().join("index");
        fs::copy(&index, &private_index)?;
        // Git uses the index mtime to detect racily clean worktree entries.
        fs::File::open(&private_index)?
            .set_times(fs::FileTimes::new().set_modified(metadata.modified()?))?;
        Ok(Self {
            _lock: lock,
            index,
            private_index,
            _dir: dir,
        })
    }

    pub(super) async fn git(
        &self,
        directory: &Path,
        args: &[&OsStr],
        input: Option<&[u8]>,
    ) -> Result<Vec<u8>, String> {
        let mut alternate = OsString::from("GIT_INDEX_FILE=");
        alternate.push(&self.private_index);
        let command: Vec<_> = [
            alternate.as_os_str(),
            OsStr::new("git"),
            OsStr::new("--literal-pathspecs"),
            OsStr::new("-c"),
            OsStr::new("core.splitIndex=false"),
        ]
        .into_iter()
        .chain(args.iter().copied())
        .collect();
        let output = subprocess::run("env", &command, directory, input, 16 * 1024).await?;
        if output.status.success() {
            Ok(output.stdout)
        } else {
            let error = String::from_utf8_lossy(&output.stderr);
            Err(error
                .lines()
                .next()
                .unwrap_or("Git command failed")
                .chars()
                .take(160)
                .collect())
        }
    }

    pub(super) fn publish(self) -> io::Result<()> {
        // git apply rewrites the alternate index with its default permissions.
        fs::set_permissions(
            &self.private_index,
            fs::metadata(&self.index)?.permissions(),
        )?;
        fs::rename(&self.private_index, &self.index)
    }
}
