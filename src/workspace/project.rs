//! Project choices use a fresh view of the workspace, not a shared effective root.
use super::Workspace;
use crate::project_path::{checkout, display};
use std::path::{Path, PathBuf};

pub(super) struct ProjectFacts<'a> {
    pin: Option<&'a Path>,
    explorer: Option<&'a Path>,
    // A rendered local document has a source even without a backing file.
    file: Option<&'a Path>,
    source: Option<&'a Path>,
    // The document's checkout hint is not authoritative for Git operations.
    source_checkout: Option<&'a Path>,
    comparison: Option<&'a Path>,
    terminal: Option<&'a Path>,
    launch: Option<&'a Path>,
    pi_cwd: Option<&'a Path>,
}

/// Roots for worker requests. An explicit scope stays directory-local even
/// when Git discovery on the worker finds a larger checkout.
#[derive(Clone)]
pub(super) enum ProjectScope {
    Automatic(Option<PathBuf>),
    Explicit(PathBuf),
}

pub(super) struct ExplorationRoots<'a> {
    pub(super) project: Option<&'a Path>,
    pub(super) review: Option<&'a Path>,
}

pub(super) struct StageDirectories<'a> {
    pub(super) directory: &'a Path,
    pub(super) scoped: bool,
    pub(super) focused: Option<&'a Path>,
}

#[derive(Debug)]
pub(super) enum StageScopeError {
    ForeignComparison,
    NoDirectory,
}

impl<'a> ProjectFacts<'a> {
    fn explicit_scope(&self) -> Option<&'a Path> {
        self.pin.or(self.explorer)
    }

    fn source_directory(&self) -> Option<&'a Path> {
        self.source.and_then(Path::parent)
    }

    fn source_or_launch(&self) -> Option<&'a Path> {
        self.source_directory().or(self.launch)
    }

    pub(super) fn launch_directory(&self) -> Option<&'a Path> {
        self.launch
    }

    pub(super) fn picker_scope(&self) -> ProjectScope {
        match self.explicit_scope() {
            Some(root) => ProjectScope::Explicit(root.to_owned()),
            None => ProjectScope::Automatic(self.source_or_launch().map(Path::to_owned)),
        }
    }

    pub(super) fn exploration_file_directory(&self) -> Option<&'a Path> {
        self.explicit_scope().or_else(|| self.source_or_launch())
    }

    pub(super) fn exploration_roots(&self) -> ExplorationRoots<'a> {
        let project = self
            .explicit_scope()
            .or(self.comparison)
            .or(self.source_checkout)
            .or_else(|| self.source_or_launch());
        ExplorationRoots {
            project,
            review: self.comparison.or(project),
        }
    }

    pub(super) fn project_stage(&self) -> Result<StageDirectories<'a>, StageScopeError> {
        let scope = self.explicit_scope();
        if let (Some(root), Some(scope)) = (self.comparison, scope)
            && !scope.starts_with(root)
        {
            return Err(StageScopeError::ForeignComparison);
        }
        let focused = self.source_directory();
        let directory = scope
            .or(self.comparison)
            .or(focused)
            .or(self.launch)
            .ok_or(StageScopeError::NoDirectory)?;
        Ok(StageDirectories {
            directory,
            scoped: scope.is_some(),
            focused,
        })
    }

    pub(super) fn git_comparison_start(&self, all: bool) -> Option<&'a Path> {
        self.comparison
            .or(self.explicit_scope().filter(|_| all))
            .or_else(|| self.file.and_then(Path::parent))
            .or(self.launch)
    }

    pub(super) fn explorer_override(&self) -> Option<&'a Path> {
        self.pin.or(self.comparison)
    }

    pub(super) fn explorer_start(&self) -> Option<&'a Path> {
        self.source_or_launch()
    }

    // Unlike pickers, bookmarks and project terminals use the focused
    // terminal's checkout, not the Explorer root or a rendered file's source.
    pub(super) fn bookmark_scope(&self) -> Option<PathBuf> {
        self.pin.or(self.terminal).map(Path::to_owned).or_else(|| {
            let directory = match self.file {
                Some(file) => file.parent()?,
                None => self.launch?,
            };
            checkout(directory)
        })
    }

    // Listing and process launch follow Den's current project; resuming an
    // explicit session restores its own working directory instead.
    pub(super) fn pi_project_directory(&self) -> Option<PathBuf> {
        let directory = self.explicit_scope().or_else(|| self.source_or_launch())?;
        Some(checkout(directory).unwrap_or_else(|| directory.to_owned()))
    }

    fn editor_path_base(&self, pi_draft: bool) -> Option<&'a Path> {
        if pi_draft {
            self.pi_cwd
        } else {
            self.file.and_then(Path::parent).or(self.launch)
        }
    }

    fn status_path_root(&self) -> Option<&'a Path> {
        self.explicit_scope()
            .or(self.source_checkout)
            .or(self.launch)
    }
}

impl Workspace {
    pub(super) fn project_facts(&self) -> ProjectFacts<'_> {
        ProjectFacts {
            pin: self.pinned_project(),
            explorer: self.explorer_root(),
            file: self.document.path(),
            source: self.document.local_source_path(),
            source_checkout: self.document.checkout_root(),
            comparison: self.comparison_root(),
            terminal: self.terminal_project(),
            launch: self.launch_directory.as_deref(),
            pi_cwd: self.attached_pi_directory(),
        }
    }

    pub(crate) fn pinned_project(&self) -> Option<&Path> {
        self.project_root.as_deref()
    }

    pub(crate) fn status_file_path(&self) -> Option<String> {
        let facts = self.project_facts();
        let home = std::env::var_os("HOME");
        Some(display(
            facts.source?,
            facts.status_path_root(),
            home.as_deref().map(Path::new),
        ))
    }

    pub(super) fn editor_path_base(&self) -> Option<&Path> {
        self.project_facts()
            .editor_path_base(self.document.is_pi_draft())
    }
}

#[cfg(test)]
mod tests;
