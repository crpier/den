//! Versioned, private project bookmark lists persisted on orderly exit.
use den::{
    state_file::PrivateFile,
    workspace::{BookmarkChange, MAX_BOOKMARK_PROJECTS, MAX_BOOKMARKS, ProjectBookmarks},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::Path,
};

const STATE_FILE: PrivateFile = PrivateFile::new(
    "projects.json",
    "projects.lock",
    4 * 1024 * 1024,
    io::ErrorKind::Other,
    "bookmark state exceeded its size limit",
);

#[derive(Deserialize, Serialize)]
struct State {
    version: u32,
    projects: Vec<ProjectBookmarks>,
}

fn path_ok(path: &Path) -> bool {
    let bytes = path.as_os_str().as_encoded_bytes();
    path.is_absolute() && bytes.len() <= 4096 && !bytes.contains(&0)
}

fn valid(projects: &[ProjectBookmarks]) -> bool {
    let mut roots = BTreeSet::new();
    projects.len() <= MAX_BOOKMARK_PROJECTS
        && projects.iter().all(|entry| {
            let root = Path::new(&entry.root);
            let mut files = BTreeSet::new();
            path_ok(root)
                && roots.insert(root)
                && entry.files.len() <= MAX_BOOKMARKS
                && entry
                    .files
                    .iter()
                    .map(Path::new)
                    .all(|path| path_ok(path) && path.starts_with(root) && files.insert(path))
        })
}

pub fn load(dir: &Path) -> io::Result<Vec<ProjectBookmarks>> {
    let Some(bytes) = STATE_FILE.read(dir)? else {
        return Ok(Vec::new());
    };
    let state: State = serde_json::from_slice(&bytes)?;
    if state.version != 1 || !valid(&state.projects) {
        return Err(io::Error::other("invalid or unsupported bookmark state"));
    }
    Ok(state.projects)
}

pub fn merge(dir: &Path, changes: Vec<BookmarkChange>) -> io::Result<()> {
    if changes.is_empty() {
        return Ok(());
    }
    let file = STATE_FILE.lock(dir)?;
    let mut by_root: BTreeMap<_, _> = load(dir)?
        .into_iter()
        .map(|entry| (entry.root.clone(), entry))
        .collect();
    // Don't silently undo another instance's reorder or removal. Changes in
    // different projects are independent and can be merged safely.
    let mut conflicts = 0;
    let mut applied = 0;
    for change in changes {
        let root = &change.after.root;
        let stored = by_root
            .get(root)
            .map(|entry| entry.files.as_slice())
            .unwrap_or_default();
        if stored == change.after.files {
            continue;
        }
        if stored != change.before {
            conflicts += 1;
            continue;
        }
        applied += 1;
        if change.after.files.is_empty() {
            by_root.remove(root);
        } else {
            by_root.insert(root.clone(), change.after);
        }
    }
    if applied != 0 {
        let projects: Vec<_> = by_root.into_values().collect();
        if !valid(&projects) {
            return Err(io::Error::other("invalid bookmark update"));
        }
        file.replace(|output| {
            serde_json::to_writer(
                output,
                &State {
                    version: 1,
                    projects,
                },
            )?;
            Ok(())
        })?;
    }
    if conflicts > 0 {
        return Err(io::Error::other(format!(
            "{conflicts} project bookmark list(s) changed in another Den instance; kept the saved lists"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add(root: &str, file: &str) -> BookmarkChange {
        BookmarkChange {
            before: vec![],
            after: ProjectBookmarks {
                root: root.into(),
                files: vec![format!("{root}/{file}").into()],
            },
        }
    }

    #[test]
    fn stale_same_project_update_does_not_clobber_other_instances_or_other_projects() {
        let dir = tempfile::tempdir().unwrap();
        merge(dir.path(), vec![add("/a", "one")]).unwrap();
        assert!(merge(dir.path(), vec![add("/a", "two"), add("/b", "three")]).is_err());
        let entries = load(dir.path()).unwrap();
        assert_eq!(entries[0].files, ["/a/one"]);
        assert_eq!(entries[1].files, ["/b/three"]);
        merge(
            dir.path(),
            vec![BookmarkChange {
                before: entries[0].files.clone(),
                after: ProjectBookmarks {
                    root: "/a".into(),
                    files: vec![],
                },
            }],
        )
        .unwrap();
        assert_eq!(load(dir.path()).unwrap().len(), 1);
    }
}
