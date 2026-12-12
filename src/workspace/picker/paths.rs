use super::{Candidate, MAX_CANDIDATES, MAX_GIT_OUTPUT, Target, capture, git_root};
use std::{
    ffi::OsStr,
    io,
    os::unix::ffi::OsStrExt,
    path::Path,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

pub(super) fn git_files(
    scope: &super::ProjectScope,
    canceled: &AtomicBool,
) -> io::Result<super::Output> {
    let root = match scope {
        super::ProjectScope::Automatic(_) => scope.directory(canceled),
        super::ProjectScope::Explicit(path) => {
            git_root(Some(path), canceled).map(|_| Arc::from(path.as_path()))
        }
    };
    match root {
        Ok(root) => super::discover_git(root, canceled).map(super::Output::Candidates),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(super::Output::OutsideGit),
        Err(error) => Err(error),
    }
}

pub(super) fn filesystem(root: Arc<Path>, canceled: &AtomicBool) -> io::Result<Arc<[Candidate]>> {
    let (status, paths) = capture(
        Command::new("rg").current_dir(&*root).args([
            "--files",
            "--null",
            "--hidden",
            "--no-require-git",
            "--no-config",
            "--sort=path",
            "--glob=!.git",
            "--",
            ".",
        ]),
        "ripgrep",
        MAX_GIT_OUTPUT,
        canceled,
    )?;
    match status.code() {
        Some(0) | Some(1) => {}
        _ => return Err(io::Error::other("ripgrep could not list files")),
    }
    let mut candidates = Vec::new();
    for path in paths.split(|&b| b == 0).filter(|path| !path.is_empty()) {
        check_room(&candidates, canceled)?;
        let path = Path::new(OsStr::from_bytes(path));
        let relative = path.strip_prefix(".").unwrap_or(path).to_owned();
        candidates.push(Candidate {
            label: relative.display().to_string(),
            target: Target::Path {
                root: root.clone(),
                relative,
            },
        });
    }
    Ok(candidates.into())
}

pub(super) fn changed(
    scope: &super::ProjectScope,
    canceled: &AtomicBool,
) -> io::Result<Arc<[Candidate]>> {
    let dir = scope.directory(canceled)?;
    let root = match scope {
        super::ProjectScope::Automatic(_) => dir.clone(),
        super::ProjectScope::Explicit(_) => git_root(Some(&dir), canceled)?,
    };
    let (status, output) = capture(
        Command::new("git").current_dir(&*dir).args([
            "--no-optional-locks",
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--find-renames",
            "--",
            ".",
        ]),
        "Git",
        MAX_GIT_OUTPUT,
        canceled,
    )?;
    if !status.success() {
        return Err(io::Error::other("Git could not list changed files"));
    }
    parse_status(root, &dir, &output, canceled)
}

fn parse_status(
    root: Arc<Path>,
    scope: &Path,
    output: &[u8],
    canceled: &AtomicBool,
) -> io::Result<Arc<[Candidate]>> {
    let mut candidates = Vec::new();
    if output.is_empty() {
        return Ok(candidates.into());
    }
    let malformed = || io::Error::other("Unexpected Git status output");
    let mut records = output
        .strip_suffix(b"\0")
        .ok_or_else(malformed)?
        .split(|&b| b == 0);
    while let Some(record) = records.next() {
        check_room(&candidates, canceled)?;
        let [index, worktree, b' ', path @ ..] = record else {
            return Err(malformed());
        };
        if path.is_empty()
            || !index.is_ascii_graphic() && *index != b' '
            || !worktree.is_ascii_graphic() && *worktree != b' '
        {
            return Err(malformed());
        }
        // In porcelain v1 with -z, rename/copy destinations precede the old path.
        if [index, worktree].iter().any(|&&b| matches!(b, b'R' | b'C')) {
            records
                .next()
                .filter(|path| !path.is_empty())
                .ok_or_else(malformed)?;
        }
        let path = root.join(OsStr::from_bytes(path));
        let label = path
            .strip_prefix(scope)
            .unwrap_or(&path)
            .display()
            .to_string();
        candidates.push(Candidate {
            label,
            target: Target::ChangedPath {
                path,
                status: format!("{}{}", char::from(*index), char::from(*worktree)),
            },
        });
    }
    candidates.sort_unstable_by(|a, b| a.label.cmp(&b.label));
    Ok(candidates.into())
}

fn check_room(candidates: &[Candidate], canceled: &AtomicBool) -> io::Result<()> {
    if canceled.load(Ordering::Relaxed) {
        Err(io::Error::other("Picker canceled"))
    } else if candidates.len() >= MAX_CANDIDATES {
        Err(io::Error::other("File list exceeds 250,000 paths"))
    } else {
        Ok(())
    }
}
