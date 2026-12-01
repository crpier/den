//! Explicit project bookmarks and bounded discovery of projects to resume.
use super::Workspace;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

pub const MAX_BOOKMARKS: usize = 64;
pub const MAX_BOOKMARK_PROJECTS: usize = 1024;
const MAX_PROJECT_ENTRIES: usize = 4096;
const PROJECT_DEADLINE: Duration = Duration::from_millis(500);

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ProjectBookmarks {
    pub root: OsString,
    pub files: Vec<OsString>,
}

pub struct BookmarkChange {
    pub before: Vec<OsString>,
    pub after: ProjectBookmarks,
}

#[derive(Default)]
pub(super) struct Bookmarks {
    before: BTreeMap<PathBuf, Vec<PathBuf>>,
    lists: BTreeMap<PathBuf, Vec<PathBuf>>,
}

pub(super) enum BookmarkEdit {
    Remove,
    Move(isize),
}

fn git_marker(dir: &Path) -> bool {
    let marker = dir.join(".git");
    marker.is_dir() || marker.is_file()
}

pub(super) fn checkout(dir: &Path) -> Option<PathBuf> {
    dir.ancestors()
        .take(128)
        .find(|dir| git_marker(dir))
        .map(Path::to_owned)
}

impl Workspace {
    pub fn restore_bookmarks(&mut self, entries: Vec<ProjectBookmarks>) {
        let lists: BTreeMap<_, _> = entries
            .into_iter()
            .map(|entry| {
                (
                    PathBuf::from(entry.root),
                    entry.files.into_iter().map(PathBuf::from).collect(),
                )
            })
            .collect();
        self.bookmarks.before = lists.clone();
        self.bookmarks.lists = lists;
    }

    pub fn bookmark_changes(&self) -> Vec<BookmarkChange> {
        let previous = &self.bookmarks.before;
        let current = &self.bookmarks.lists;
        let roots: BTreeSet<_> = previous.keys().chain(current.keys()).collect();
        roots
            .into_iter()
            .filter_map(|root| {
                let before = previous.get(root).map(Vec::as_slice).unwrap_or_default();
                let after = current.get(root).map(Vec::as_slice).unwrap_or_default();
                (before != after).then(|| BookmarkChange {
                    before: before
                        .iter()
                        .map(|path| path.as_os_str().to_owned())
                        .collect(),
                    after: ProjectBookmarks {
                        root: root.as_os_str().to_owned(),
                        files: after
                            .iter()
                            .map(|path| path.as_os_str().to_owned())
                            .collect(),
                    },
                })
            })
            .collect()
    }

    pub(super) fn bookmark_scope(&self) -> Option<PathBuf> {
        self.project_root.clone().or_else(|| {
            if let Some(project) = self.terminal_project() {
                Some(project.to_owned())
            } else if let Some(path) = self.document.path() {
                checkout(path.parent()?)
            } else {
                checkout(&std::env::current_dir().ok()?)
            }
        })
    }

    pub(super) fn mark_file(&mut self) {
        let Some(root) = self.bookmark_scope() else {
            self.message = "No project for this bookmark; use :project PATH".into();
            return;
        };
        let Some(path) = self.document.path().filter(|path| path.starts_with(&root)) else {
            self.message = "Open a named buffer inside the project to bookmark it".into();
            return;
        };
        if !self.bookmarks.lists.contains_key(&root)
            && self.bookmarks.lists.len() >= MAX_BOOKMARK_PROJECTS
        {
            self.message = "Too many bookmarked projects".into();
            return;
        }
        let list = self.bookmarks.lists.entry(root).or_default();
        if let Some(slot) = list.iter().position(|file| file == path) {
            self.message = format!("Already bookmarked in slot {}", slot + 1);
        } else if list.len() >= MAX_BOOKMARKS {
            self.message = "Project bookmark list is full".into();
        } else {
            list.push(path.to_owned());
            self.message = format!("Bookmarked in slot {}", list.len());
        }
    }

    pub(super) fn bookmarks_at(&self, root: &Path) -> &[PathBuf] {
        self.bookmarks
            .lists
            .get(root)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    pub(super) fn edit_bookmark(&mut self, root: &Path, path: &Path, edit: BookmarkEdit) -> bool {
        let Some(list) = self.bookmarks.lists.get_mut(root) else {
            return false;
        };
        let Some(index) = list.iter().position(|p| p == path) else {
            return false;
        };
        match edit {
            BookmarkEdit::Remove => {
                list.remove(index);
                if list.is_empty() {
                    self.bookmarks.lists.remove(root);
                }
            }
            BookmarkEdit::Move(delta) => {
                let Some(other) = index.checked_add_signed(delta).filter(|&i| i < list.len())
                else {
                    return false;
                };
                list.swap(index, other);
            }
        }
        true
    }
}

pub(super) fn find_projects(
    recent: &[PathBuf],
    bases: &[PathBuf],
    cwd: Option<&Path>,
    canceled: &AtomicBool,
) -> io::Result<Vec<PathBuf>> {
    let until = Instant::now() + PROJECT_DEADLINE;
    let mut roots = Vec::new();
    let mut seen = BTreeSet::new();
    let mut add = |root: PathBuf| {
        if seen.insert(root.clone()) {
            roots.push(root);
        }
    };
    if let Some(root) = cwd.and_then(checkout) {
        add(root);
    }
    for file in recent.iter().take(256) {
        if canceled.load(Ordering::Relaxed) || Instant::now() >= until {
            break;
        }
        if let Some(root) = file.parent().and_then(checkout) {
            add(root);
        }
    }
    let mut discovered = BTreeSet::new();
    let mut remaining = MAX_PROJECT_ENTRIES;
    for path in bases {
        collect_projects(path, 2, &mut remaining, until, canceled, &mut discovered);
    }
    for root in discovered {
        add(root);
    }
    if canceled.load(Ordering::Relaxed) {
        return Err(io::Error::other("Picker canceled"));
    }
    Ok(roots)
}

fn collect_projects(
    path: &Path,
    depth: usize,
    remaining: &mut usize,
    until: Instant,
    canceled: &AtomicBool,
    roots: &mut BTreeSet<PathBuf>,
) {
    if *remaining == 0 || Instant::now() >= until || canceled.load(Ordering::Relaxed) {
        return;
    }
    *remaining -= 1;
    if git_marker(path) {
        if let Ok(path) = path.canonicalize() {
            roots.insert(path);
        }
    } else if depth > 0
        && let Ok(entries) = path.read_dir()
    {
        for entry in entries {
            if *remaining == 0 || Instant::now() >= until || canceled.load(Ordering::Relaxed) {
                break;
            }
            if let Ok(entry) = entry
                && !entry.file_name().as_encoded_bytes().starts_with(b".")
                && entry.file_type().is_ok_and(|kind| kind.is_dir())
            {
                collect_projects(&entry.path(), depth - 1, remaining, until, canceled, roots);
            } else {
                *remaining -= 1;
            }
        }
    }
}
