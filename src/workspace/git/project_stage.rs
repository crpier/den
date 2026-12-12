//! Review the saved worktree paths, not the live-buffer diff. A confirmation
//! applies only to the same set of literal paths in the same checkout.
use super::{
    Effect, StageScope, StageWork, Workspace, checked_git,
    viewer::{Change, status_paths},
};
use crate::editing::Input;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

pub(super) struct ProjectStage {
    directory: PathBuf,
    scoped: bool,
    focused_directory: Option<PathBuf>,
    dirty: BTreeSet<PathBuf>,
    approved: Option<Plan>,
}

#[derive(Debug, PartialEq, Eq)]
struct Plan {
    root: PathBuf,
    targets: BTreeMap<PathBuf, Change>,
}

#[derive(Debug)]
pub struct ProjectReview {
    plan: Plan,
    rows: Vec<String>,
    offset: usize,
}

#[derive(Debug)]
pub enum GitStageOutcome {
    Staged,
    Nothing,
    Review(ProjectReview),
}

impl Workspace {
    pub(in crate::workspace) fn stage_git_project(&mut self) -> Option<Effect> {
        if self.any_saving_buffers() || self.git.staging.is_some() || self.switching_branch {
            self.message = "Wait for the save or Git operation before staging".into();
            return None;
        }
        let scope = self
            .project_root
            .as_deref()
            .or_else(|| self.explorer_root());
        let comparison = self
            .diff_viewer(self.active_pane())
            .map(|viewer| viewer.data.root.as_path());
        if let (Some(root), Some(scope)) = (comparison, scope)
            && !scope.starts_with(root)
        {
            self.message =
                "Project scope differs from this comparison; check :project before staging".into();
            return None;
        }
        let Some(directory) = scope
            .or(comparison)
            .or_else(|| self.git_project_directory())
            .map(Path::to_owned)
        else {
            self.message = "No project directory for Git staging".into();
            return None;
        };
        let dirty = self
            .open_documents()
            .filter(|(_, doc)| doc.is_dirty())
            .filter_map(|(_, doc)| doc.path().map(Path::to_owned))
            .collect();
        let request = ProjectStage {
            directory,
            scoped: scope.is_some(),
            focused_directory: self
                .document
                .local_source_path()
                .and_then(Path::parent)
                .map(Path::to_owned),
            dirty,
            approved: None,
        };
        self.git.review_allowed = true;
        Some(self.start_git_stage(StageScope::Project, StageWork::Project(request)))
    }

    pub fn reviewing_git_stage(&self) -> bool {
        self.git.review.is_some()
    }

    pub(crate) fn git_stage_review(&self) -> Option<(&[String], usize)> {
        let review = self.git.review.as_ref()?;
        Some((&review.rows, review.offset))
    }

    pub(crate) fn git_stage_review_fits(&self) -> bool {
        let area = self.editing_area();
        area.width >= 30 && area.height >= 7
    }

    pub(in crate::workspace) fn git_stage_review_input(&mut self, input: Input) -> Option<Effect> {
        let choices_visible = self.git_stage_review_fits();
        let review = self.git.review.as_mut()?;
        let last = review.rows.len().saturating_sub(1);
        match input {
            Input::Char('j') | Input::Down => review.offset = (review.offset + 1).min(last),
            Input::Char('k') | Input::Up => review.offset = review.offset.saturating_sub(1),
            Input::Control('d') => review.offset = (review.offset + 8).min(last),
            Input::Control('u') => review.offset = review.offset.saturating_sub(8),
            Input::Char('G') => review.offset = last,
            Input::Home | Input::Char('g') => review.offset = 0,
            Input::Escape | Input::Control('c') | Input::Char('q') => {
                self.git.review = None;
                self.message = "Staging canceled".into();
            }
            Input::Char('s') if choices_visible => {
                let plan = self.git.review.take()?.plan;
                let request = ProjectStage {
                    directory: plan.root.clone(),
                    scoped: false,
                    focused_directory: None,
                    dirty: BTreeSet::new(),
                    approved: Some(plan),
                };
                return Some(
                    self.start_git_stage(StageScope::Project, StageWork::Project(request)),
                );
            }
            _ => {}
        }
        None
    }
}

impl ProjectStage {
    pub(super) async fn run(self) -> Result<GitStageOutcome, String> {
        let root = checked_git(
            &self.directory,
            &["rev-parse", "--show-toplevel"],
            None,
            16 * 1024,
        )
        .await?;
        let root = PathBuf::from(OsStr::from_bytes(
            root.strip_suffix(b"\n").ok_or("Invalid Git root")?,
        ));
        if !root.is_absolute() || !self.directory.starts_with(&root) {
            return Err("Git returned an unexpected worktree".into());
        }
        let status = checked_git(
            &root,
            &[
                "--no-optional-locks",
                "-c",
                "core.fsmonitor=false",
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
                "--no-renames",
                "--ignore-submodules=dirty",
            ],
            None,
            4 * 1024 * 1024,
        )
        .await?;
        let targets = status_paths(&root, &status)?;
        let plan = Plan { root, targets };
        if self
            .approved
            .as_ref()
            .is_some_and(|approved| *approved != plan)
        {
            return Err("Worktree paths changed; review Space ga again".into());
        }
        if plan.targets.is_empty() {
            return Ok(GitStageOutcome::Nothing);
        }
        let narrow = self.scoped && self.directory != plan.root;
        let foreign = self.scoped
            && self.focused_directory.as_ref().is_some_and(|focused| {
                !focused.starts_with(&plan.root)
                    || crate::project_path::checkout(focused).is_some_and(|root| root != plan.root)
            });
        let dirty: Vec<_> = self
            .dirty
            .iter()
            .filter(|path| path.starts_with(&plan.root))
            .collect();
        if narrow || foreign || !dirty.is_empty() {
            let mut rows = vec![format!("Repository: {:?}", plan.root)];
            if foreign {
                rows.push("Pinned checkout, not the focused file's checkout".into());
            }
            if narrow {
                rows.push(format!("Entire checkout, not just {:?}", self.directory));
            }
            if !dirty.is_empty() {
                rows.push("Unsaved edits NOT included:".into());
                for path in dirty {
                    rows.push(format!(
                        "  {:?}",
                        path.strip_prefix(&plan.root).unwrap_or(path)
                    ));
                }
            }
            rows.push(format!("Saved targets ({}):", plan.targets.len()));
            for (path, change) in &plan.targets {
                let outside = if narrow && !path.starts_with(&self.directory) {
                    "[outside] "
                } else {
                    ""
                };
                rows.push(format!(
                    "{outside}{change:?} {:?}",
                    path.strip_prefix(&plan.root).unwrap_or(path)
                ));
            }
            return Ok(GitStageOutcome::Review(ProjectReview {
                plan,
                rows,
                offset: 0,
            }));
        }
        // Never feed an empty pathspec to git add, which would mean everything.
        let mut paths = Vec::new();
        for path in plan.targets.keys() {
            let name = path
                .strip_prefix(&plan.root)
                .map_err(|_| "Invalid target path")?;
            paths.extend_from_slice(name.as_os_str().as_bytes());
            paths.push(0);
        }
        checked_git(
            &plan.root,
            &[
                "add",
                "--all",
                "--pathspec-from-file=-",
                "--pathspec-file-nul",
            ],
            Some(&paths),
            64 * 1024,
        )
        .await?;
        Ok(GitStageOutcome::Staged)
    }
}
