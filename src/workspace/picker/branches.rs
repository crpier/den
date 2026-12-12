//! Local refs and an explicitly requested, non-forced worktree switch.
use super::{Candidate, Target, capture, git, git_root};
use crate::workspace::{Effect, Workspace};
use std::{
    io,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, atomic::AtomicBool},
};

pub(super) fn list(dir: &Path, canceled: &AtomicBool) -> io::Result<Arc<[Candidate]>> {
    let root = git_root(Some(dir), canceled)?;
    let refs = git(
        &root,
        &[
            "for-each-ref",
            "--sort=refname",
            "--count=4097",
            "--format=%(HEAD)%00%(refname:lstrip=2)",
            "refs/heads/",
        ],
        1024 * 1024,
        canceled,
    )?;
    let mut items = Vec::new();
    for line in refs
        .split(|&byte| byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        if items.len() == 4096 {
            return Err(io::Error::other("More than 4096 local branches"));
        }
        let Some((head, name)) = std::str::from_utf8(line)
            .ok()
            .and_then(|line| line.split_once('\0'))
        else {
            continue;
        };
        items.push(Candidate {
            label: name.into(),
            target: Target::Branch {
                root: root.clone(),
                name: name.into(),
                current: head == "*",
            },
        });
    }
    Ok(items.into())
}

pub struct BranchSwitch {
    root: PathBuf,
    name: String,
}

impl BranchSwitch {
    pub fn run(self) -> Result<String, String> {
        self.switch()
            .map(|()| self.name)
            .map_err(|error| error.to_string())
    }

    fn switch(&self) -> io::Result<()> {
        let canceled = AtomicBool::new(false);
        let root = &self.root;
        let status = git(
            root,
            &[
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=normal",
                "--ignore-submodules=none",
            ],
            1024 * 1024,
            &canceled,
        )?;
        if !status.is_empty() {
            return Err(io::Error::other(
                "Worktree has staged, unstaged, or untracked changes",
            ));
        }
        git(
            root,
            &[
                "show-ref",
                "--verify",
                "--quiet",
                &format!("refs/heads/{}", self.name),
            ],
            4096,
            &canceled,
        )?;
        let (status, _) = capture(
            Command::new("git").current_dir(root).args([
                "-c",
                "core.hooksPath=/dev/null",
                "switch",
                "--no-guess",
                "--no-recurse-submodules",
                "--no-overwrite-ignore",
                "--no-merge",
                "--",
                &self.name,
            ]),
            "Git",
            16 * 1024,
            &canceled,
        )?;
        if !status.success() {
            return Err(io::Error::other(
                "Git refused the switch (branch unavailable, worktree in use, or files would be overwritten)",
            ));
        }
        Ok(())
    }
}

impl Workspace {
    pub(in crate::workspace) fn switch_branch(
        &mut self,
        root: &Path,
        name: &str,
    ) -> Option<Effect> {
        if self.has_unsaved_or_saving_buffers() || self.git_staging() {
            self.message =
                "Save or discard unsaved edits and let Git staging finish before switching".into();
            return None;
        }
        self.cancel_open();
        self.switching_branch = true;
        self.message = format!("Switching to {name}…");
        Some(Effect::SwitchBranch(BranchSwitch {
            root: root.to_owned(),
            name: name.into(),
        }))
    }

    pub fn finish_branch_switch(&mut self, result: Result<String, String>) {
        self.switching_branch = false;
        self.invalidate_git();
        self.refresh_git_diffs();
        self.message = match result {
            Ok(name) => format!("On branch {name}"),
            Err(error) => format!("Cannot switch branch: {error}"),
        };
    }
}
