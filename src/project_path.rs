use std::path::{Path, PathBuf};

pub(crate) fn git_marker(dir: &Path) -> bool {
    dir.join(".git")
        .metadata()
        .is_ok_and(|marker| marker.is_dir() || marker.is_file())
}

/// Resolve ordinary checkouts and worktrees without spawning Git.
pub(crate) fn checkout(dir: &Path) -> Option<PathBuf> {
    dir.ancestors()
        .take(128)
        .find(|dir| git_marker(dir))
        .map(Path::to_owned)
}

pub(crate) fn display(path: &Path, root: Option<&Path>, home: Option<&Path>) -> String {
    if let Some(relative) = root.and_then(|root| path.strip_prefix(root).ok()) {
        relative.display().to_string()
    } else if let Some(relative) = home
        .filter(|home| home.is_absolute())
        .and_then(|home| path.strip_prefix(home).ok())
    {
        Path::new("~").join(relative).display().to_string()
    } else {
        path.display().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_paths_take_priority_over_home_and_use_whole_components() {
        let root = Some(Path::new("/home/me/project"));
        let home = Some(Path::new("/home/me"));
        for (path, label) in [
            ("/home/me/project/src/file.rs", "src/file.rs"),
            ("/home/me/project-old/file.rs", "~/project-old/file.rs"),
            ("/home/me-too/file.rs", "/home/me-too/file.rs"),
            ("/etc/hosts", "/etc/hosts"),
        ] {
            assert_eq!(display(Path::new(path), root, home), label);
        }
        assert_eq!(
            display(Path::new("/etc/hosts"), None, Some(Path::new(""))),
            "/etc/hosts"
        );
    }
}
