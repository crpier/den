use super::{
    Action, Applied, Change, Entry, Explorer, Identity, Kind, MAX_DEPTH, MAX_ROWS, git::GitSnapshot,
};
use rustix::fs::{AtFlags, Mode, OFlags, RenameFlags, open, renameat_with, statat};
use std::{
    collections::BTreeSet,
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

pub(super) async fn scan(
    start: PathBuf,
    find_root: bool,
    expanded: BTreeSet<PathBuf>,
) -> io::Result<Explorer> {
    let root = tokio::task::spawn_blocking(move || resolve_root(start, find_root))
        .await
        .map_err(io::Error::other)??;
    let git = GitSnapshot::read(&root).await?;
    tokio::task::spawn_blocking(move || {
        let mut rows = Vec::new();
        read_folder(&root, 0, &expanded, &git, &mut rows)?;
        Ok(Explorer {
            root,
            expanded,
            rows,
            git,
            followed: None,
        })
    })
    .await
    .map_err(io::Error::other)?
}

fn resolve_root(start: PathBuf, find_root: bool) -> io::Result<PathBuf> {
    let start = start.canonicalize()?;
    Ok(if find_root {
        start
            .ancestors()
            .find(|dir| dir.join(".git").exists())
            .unwrap_or(&start)
            .to_path_buf()
    } else {
        start
    })
}

fn read_folder(
    path: &Path,
    depth: usize,
    expanded: &BTreeSet<PathBuf>,
    git: &GitSnapshot,
    rows: &mut Vec<Entry>,
) -> io::Result<()> {
    if depth > MAX_DEPTH || path.canonicalize()? != path {
        return Err(io::Error::other(
            "Cannot descend into a symlink or past the explorer depth limit",
        ));
    }
    let mut entries = Vec::new();
    for item in fs::read_dir(path)? {
        let item = item?;
        let Some(name) = item.file_name().into_string().ok().filter(|name| {
            !name.eq_ignore_ascii_case(".git") && !name.chars().any(super::forbidden)
        }) else {
            continue;
        };
        let path = item.path();
        if git.ignores(&path) {
            continue;
        }
        let metadata = fs::symlink_metadata(&path)?;
        let kind = if metadata.is_dir() {
            Kind::Directory {
                expanded: expanded.contains(&path),
            }
        } else if metadata.is_file() {
            Kind::File(Identity::from(&metadata))
        } else {
            continue;
        };
        if entries.len() + rows.len() >= MAX_ROWS {
            return Err(io::Error::other("Explorer row limit reached"));
        }
        entries.push(Entry {
            name,
            path,
            depth,
            kind,
        });
    }
    entries.sort_by(|a, b| {
        crate::workspace::tree_listing::compare_names(
            (a.name.as_ref(), matches!(a.kind, Kind::Directory { .. })),
            (b.name.as_ref(), matches!(b.kind, Kind::Directory { .. })),
        )
    });
    for entry in entries {
        if rows.len() == MAX_ROWS {
            return Err(io::Error::other("Explorer row limit reached"));
        }
        let descend = matches!(entry.kind, Kind::Directory { expanded: true });
        let child = descend.then(|| entry.path.clone());
        rows.push(entry);
        if let Some(child) = child {
            read_folder(&child, depth + 1, expanded, git, rows)?;
        }
    }
    Ok(())
}

fn check_source(root: &Path, change: &Change) -> io::Result<()> {
    let parent = change
        .source
        .parent()
        .ok_or_else(|| io::Error::other("No source parent"))?;
    if !parent.starts_with(root) || parent.canonicalize()? != parent {
        return Err(io::Error::other(
            "Source parent moved or changed to a symlink",
        ));
    }
    let metadata = fs::symlink_metadata(&change.source)?;
    if !metadata.is_file() || Identity::from(&metadata) != change.identity {
        return Err(io::Error::other("Source changed since the tree was read"));
    }
    Ok(())
}

fn preflight(root: &Path, changes: &[Change]) -> Result<(), String> {
    let mut destinations = BTreeSet::new();
    for change in changes {
        check_source(root, change).map_err(|error| context(change, error))?;
        if let Action::Rename(target) = &change.action {
            if !destinations.insert(target) {
                return Err(context(change, "Duplicate destination"));
            }
            match fs::symlink_metadata(target) {
                Ok(_) => {
                    return Err(context(
                        change,
                        format!("Destination exists: {}", target.display()),
                    ));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(context(change, error)),
            }
        }
    }
    Ok(())
}

fn rename(root: &Path, change: &Change, destination: &Path) -> io::Result<Entry> {
    let parent = change
        .source
        .parent()
        .ok_or_else(|| io::Error::other("No source parent"))?;
    let source = change
        .source
        .file_name()
        .ok_or_else(|| io::Error::other("No source name"))?;
    let target = destination
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| io::Error::other("Invalid target name"))?;
    if destination.parent() != Some(parent) {
        return Err(io::Error::other("Renames must stay in the same directory"));
    }
    let directory = open(
        parent,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    check_source(root, change)?;
    let disk = statat(&directory, source, AtFlags::SYMLINK_NOFOLLOW)?;
    if disk.st_dev as u64 != change.identity.dev || disk.st_ino as u64 != change.identity.ino {
        return Err(io::Error::other("Source identity changed"));
    }
    let depth = parent
        .strip_prefix(root)
        .map_err(io::Error::other)?
        .components()
        .count();
    renameat_with(
        &directory,
        source,
        &directory,
        target,
        RenameFlags::NOREPLACE,
    )?;
    // A rename already performed is never reported as unapplied, even if a
    // concurrent process now removes the target before we can refresh it.
    let identity = fs::symlink_metadata(destination)
        .ok()
        .filter(|meta| meta.dev() == change.identity.dev && meta.ino() == change.identity.ino)
        .map_or_else(|| change.identity.clone(), |meta| Identity::from(&meta));
    Ok(Entry {
        path: destination.to_path_buf(),
        name: target.into(),
        depth,
        kind: Kind::File(identity),
    })
}

fn context(change: &Change, error: impl std::fmt::Display) -> String {
    format!("{}: {error}", change.source.display())
}

pub(super) async fn apply(root: PathBuf, changes: Vec<Change>) -> Applied {
    let mut result = Applied {
        updates: Vec::new(),
        total: changes.len(),
        failure: None,
    };
    let (root, changes, checked) = match tokio::task::spawn_blocking(move || {
        let check = preflight(&root, &changes);
        (root, changes, check)
    })
    .await
    {
        Ok(checked) => checked,
        Err(error) => {
            result.failure = Some(error.to_string());
            return result;
        }
    };
    if let Err(error) = checked {
        result.failure = Some(error);
        return result;
    }
    #[cfg(target_os = "linux")]
    if changes
        .iter()
        .any(|change| matches!(change.action, Action::Trash))
    {
        let check = gio(&root, &["help".as_ref(), "trash".as_ref()]).await;
        if let Err(error) = check {
            result.failure = Some(error);
            return result;
        }
    }
    for change in changes {
        let root = root.clone();
        let row = change.row;
        let applied = match change.action {
            Action::Rename(ref target) => {
                let target = target.clone();
                tokio::task::spawn_blocking(move || {
                    rename(&root, &change, &target)
                        .map(Some)
                        .map_err(|error| context(&change, error))
                })
                .await
                .unwrap_or_else(|error| Err(error.to_string()))
            }
            Action::Trash => trash(&root, change).await.map(|()| None),
        };
        match applied {
            Ok(update) => result.updates.push((row, update)),
            Err(error) => {
                result.failure = Some(error);
                break;
            }
        }
    }
    result
}

#[cfg(target_os = "linux")]
async fn gio(dir: &Path, args: &[&std::ffi::OsStr]) -> Result<(), String> {
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        crate::workspace::subprocess::run("gio", args, dir, None, 8192),
    )
    .await
    .map_err(|_| "Trash request timed out; check the path before retrying".to_owned())??;
    if output.status.success() {
        return Ok(());
    }
    Err(format!(
        "Trash unavailable: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    ))
}

#[cfg(target_os = "linux")]
async fn trash(root: &Path, change: Change) -> Result<(), String> {
    let root_for_check = root.to_path_buf();
    let source = tokio::task::spawn_blocking(move || {
        check_source(&root_for_check, &change).map_err(|error| context(&change, error))?;
        Ok::<_, String>(change.source)
    })
    .await
    .map_err(|error| error.to_string())??;
    gio(root, &["trash".as_ref(), "--".as_ref(), source.as_os_str()])
        .await
        .map_err(|error| format!("{}: {error}", source.display()))
}

#[cfg(target_os = "macos")]
async fn trash(root: &Path, change: Change) -> Result<(), String> {
    let root = root.to_path_buf();
    tokio::task::spawn_blocking(move || {
        check_source(&root, &change).map_err(|error| context(&change, error))?;
        trash::delete(&change.source).map_err(|error| context(&change, error))
    })
    .await
    .map_err(|error| error.to_string())?
}
