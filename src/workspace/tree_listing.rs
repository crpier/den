//! Ordering and expansion shared by the filesystem explorer and changed-file tree.
use std::{
    cmp::Ordering,
    collections::BTreeSet,
    ffi::OsStr,
    path::{Path, PathBuf},
};

pub(super) fn compare_names(a: (&OsStr, bool), b: (&OsStr, bool)) -> Ordering {
    (!a.1, a.0).cmp(&(!b.1, b.0))
}

pub(super) fn compare_paths(a: &Path, b: &Path) -> Ordering {
    let mut a = a.components().peekable();
    let mut b = b.components().peekable();
    loop {
        match (a.next(), b.next()) {
            (Some(x), Some(y)) if x == y => {}
            (Some(x), Some(y)) => {
                return compare_names(
                    (x.as_os_str(), a.peek().is_some()),
                    (y.as_os_str(), b.peek().is_some()),
                );
            }
            (a, b) => return a.is_some().cmp(&b.is_some()),
        }
    }
}

pub(super) fn toggle(expanded: &mut BTreeSet<PathBuf>, path: &Path) {
    if expanded.contains(path) {
        expanded.retain(|child| !child.starts_with(path));
    } else {
        expanded.insert(path.to_owned());
    }
}
