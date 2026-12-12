//! Exploration list, file picker, and revision input. The frontend only paints their state.
use std::{
    cmp::Reverse,
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use super::{Coverage, CoverageCommand, Scope, diff::Visit};
use crate::{
    editing::Input,
    workspace::{
        Effect, Workspace,
        git::viewer::ReviewSpec,
        picker::{Candidate, Picker, Target},
        prompt::{PromptEditor, PromptView},
    },
};

#[derive(Default)]
pub(in crate::workspace) struct Menu {
    dialog: Option<Dialog>,
    // None leaves confirmation to a non-rendering caller. The terminal must
    // paint the current target and choices before Enter can act on them.
    confirmation_visible: Option<bool>,
}

fn row(label: String, choice: Choice) -> Candidate {
    Candidate {
        label,
        target: Target::Exploration(choice),
    }
}

#[derive(Clone)]
pub(in crate::workspace) enum Choice {
    Resume { id: u64, target: String },
    Command(CoverageCommand),
    Start(PathBuf, Scope),
    TypeRevision(PathBuf, Revision),
    Path(PathBuf),
}

#[derive(Clone, Copy)]
pub(in crate::workspace) enum Revision {
    Commit,
    Compare,
}

impl Revision {
    fn parse(self, input: &str) -> Option<ReviewSpec> {
        let input = input.trim();
        let valid = |revision: &str| {
            !revision.is_empty()
                && !revision.starts_with('-')
                && !revision.contains(|ch: char| ch.is_whitespace() || ch.is_control())
                && !revision.contains("..")
        };
        match self {
            Self::Commit => valid(input).then(|| ReviewSpec::Commit(input.into())),
            Self::Compare => {
                let (left, right) = input.split_once("...").or_else(|| input.split_once(".."))?;
                (valid(left) && valid(right)).then(|| ReviewSpec::Compare(input.into()))
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::workspace) enum List {
    Sets,
    Files { id: u64, exclude: bool },
}

impl List {
    pub(in crate::workspace) fn title(self) -> &'static str {
        match self {
            Self::Sets => "Explorations",
            Self::Files { exclude: false, .. } => "Exploration files · Least explored first",
            Self::Files { exclude: true, .. } => "Exclude from exploration",
        }
    }

    pub(in crate::workspace) fn accept_label(self) -> &'static str {
        match self {
            Self::Sets => "Start/resume",
            Self::Files { exclude: false, .. } => "Visit",
            Self::Files { exclude: true, .. } => "Exclude",
        }
    }

    pub(in crate::workspace) fn accept_description(self) -> &'static str {
        match self {
            Self::Sets => "Start or resume the selected exploration",
            Self::Files { exclude: false, .. } => "Visit the selected exploration file",
            Self::Files { exclude: true, .. } => {
                "Exclude the selected file or directory from the exploration"
            }
        }
    }
}

struct RevisionPrompt {
    root: PathBuf,
    kind: Revision,
    input: PromptEditor,
    error: Option<&'static str>,
}

enum Dialog {
    Revision(Box<RevisionPrompt>),
    Confirm {
        id: u64,
        delete: bool,
        target: String,
    },
}

pub(crate) struct View<'a>(&'a Dialog);

impl<'a> View<'a> {
    pub(crate) fn title(&self) -> &'static str {
        match self.0 {
            Dialog::Revision(prompt) => match prompt.kind {
                Revision::Commit => "Commit reference",
                Revision::Compare => "Git comparison",
            },
            Dialog::Confirm { delete: false, .. } => "Reset exploration",
            Dialog::Confirm { delete: true, .. } => "Delete exploration",
        }
    }

    pub(crate) fn input(&self) -> Option<PromptView<'a>> {
        match self.0 {
            Dialog::Revision(prompt) => Some(prompt.input.view('>')),
            Dialog::Confirm { .. } => None,
        }
    }

    pub(crate) fn detail(&self) -> Option<&'static str> {
        let Dialog::Revision(prompt) = self.0 else {
            return None;
        };
        Some(prompt.error.unwrap_or(match prompt.kind {
            Revision::Commit => "Enter a hash or ref, e.g. HEAD (pinned when started)",
            Revision::Compare => "Enter A..B or A...B, e.g. main...HEAD (refs stay live)",
        }))
    }

    pub(crate) fn confirmation(&self) -> Option<(&'a str, &'static str)> {
        let Dialog::Confirm { target, delete, .. } = self.0 else {
            return None;
        };
        let choices = if *delete {
            "Esc Cancel · Enter Delete"
        } else {
            "Esc Cancel · Enter Reset"
        };
        Some((target, choices))
    }
}

impl Menu {
    pub(in crate::workspace) fn revision_target_mut(
        &mut self,
    ) -> Option<&mut crate::workspace::modal_target::ModalTarget> {
        let Dialog::Revision(prompt) = self.dialog.as_mut()? else {
            return None;
        };
        Some(&mut prompt.input.editor)
    }
}

impl Workspace {
    pub(crate) fn exploration_dialog(&self) -> Option<View<'_>> {
        self.coverage_menu.dialog.as_ref().map(View)
    }

    pub fn coverage_menu_open(&self) -> bool {
        self.coverage_menu.dialog.is_some() || self.picker().is_some_and(Picker::has_exploration)
    }

    pub(crate) fn set_exploration_confirmation_visible(&mut self, visible: bool) {
        self.coverage_menu.confirmation_visible = Some(visible);
    }

    pub(crate) fn exploration_status(&self) -> Option<[String; 3]> {
        let (seen, total, visited, files) = self.active_coverage()?.totals();
        let percent = format!("{}%", percent(seen, total));
        let summary = format!("{percent} · {visited}/{files} files");
        // Keep the existing line/changed-row wording, without duplicating files visited.
        let status = self.coverage_status()?;
        let detail = status
            .split_once(" · ")
            .map_or(status.as_str(), |(detail, _)| detail);
        Some([format!("{summary} · {detail}"), summary, percent])
    }

    fn show_coverage_list(&mut self, list: List, rows: Vec<Candidate>) {
        self.fence_coverage();
        self.modal.cancel_pending();
        self.picker = Some(Picker::exploration(list, rows));
    }

    fn show_coverage_dialog(&mut self, dialog: Dialog) {
        self.fence_coverage();
        if let Some(visible) = &mut self.coverage_menu.confirmation_visible {
            *visible = false;
        }
        self.coverage_menu.dialog = Some(dialog);
    }

    pub(in crate::workspace) fn open_exploration_menu(&mut self) -> Option<Effect> {
        let mut rows = self.exploration_sets();
        if self.source_coverage_path(self.active_pane()).is_some() {
            rows.push(row(
                "New · Current file".to_owned(),
                Choice::Command(CoverageCommand::File),
            ));
        }
        rows.push(row(
            "New · Pinned files (Tab to mark, Ctrl-q to pin in file picker)".to_owned(),
            Choice::Command(CoverageCommand::Quickfix),
        ));
        let comparison = self.tab_diff_pane().and_then(|pane| self.diff_viewer(pane));
        let comparison_root = self
            .diff_viewer(self.active_pane())
            .map(|viewer| viewer.data.root.as_path());
        let project_root = self
            .pinned_project()
            .or_else(|| self.explorer_root())
            .or(comparison_root)
            .or_else(|| self.document.checkout_root())
            .or_else(|| self.git_project_directory());
        if let Some(root) = project_root {
            rows.push(row(
                format!("New · Project · {}", root.display()),
                Choice::Start(root.to_owned(), Scope::Project),
            ));
        }
        if let Some(viewer) = comparison {
            rows.push(row(
                "New · Open Git comparison".to_owned(),
                Choice::Start(viewer.data.root.clone(), Scope::Diff(viewer.review_spec())),
            ));
        }
        if let Some(root) = comparison_root.or(project_root) {
            rows.extend([
                row(
                    "New · Unstaged changes".to_owned(),
                    Choice::Start(root.to_owned(), Scope::Diff(ReviewSpec::Unstaged)),
                ),
                row(
                    "New · Staged changes".to_owned(),
                    Choice::Start(root.to_owned(), Scope::Diff(ReviewSpec::Staged)),
                ),
                row(
                    "New · Single commit…".to_owned(),
                    Choice::TypeRevision(root.to_owned(), Revision::Commit),
                ),
                row(
                    "New · Compare Git revisions…".to_owned(),
                    Choice::TypeRevision(root.to_owned(), Revision::Compare),
                ),
            ]);
        }
        self.show_coverage_list(List::Sets, rows);
        None
    }

    fn exploration_sets(&self) -> Vec<Candidate> {
        let active = self.active_coverage().map(|set| set.id);
        let mut sets: Vec<_> = self.coverage_sets().collect();
        sets.sort_unstable_by_key(|set| (active != Some(set.id), Reverse(set.id)));
        // Put a short ID first, so even identical scopes and progress remain
        // distinguishable when the rest of the row is clipped. Widen it on a collision.
        let digits = (4..16)
            .find(|digits| {
                let mask = (1_u64 << (4 * digits)) - 1;
                sets.iter()
                    .map(|set| set.id & mask)
                    .collect::<BTreeSet<_>>()
                    .len()
                    == sets.len()
            })
            .unwrap_or(16);
        sets.into_iter()
            .map(|set| {
                let (seen, total, files_seen, files) = set.totals();
                let state = if active == Some(set.id) {
                    "Active"
                } else {
                    "Paused"
                };
                let id = format!("{:016x}", set.id);
                let identity = format!("#{} {}", &id[16 - digits..], set.label());
                let root = set.root.display();
                row(
                    format!(
                        "{identity} · {state} · {}% · {files_seen}/{files} files · {root}",
                        percent(seen, total),
                    ),
                    Choice::Resume {
                        id: set.id,
                        target: format!("{identity} · {root}"),
                    },
                )
            })
            .collect()
    }

    pub(super) fn open_exploration_files(&mut self, exclude: bool) -> Option<Effect> {
        let Some(coverage) = self.active_coverage() else {
            self.message = "No active exploration; use Space xx".into();
            return None;
        };
        self.show_coverage_list(
            List::Files {
                id: coverage.id,
                exclude,
            },
            file_rows(coverage, exclude),
        );
        None
    }

    pub(in crate::workspace) fn coverage_dialog_input(&mut self, input: Input) -> Option<Effect> {
        let mut dialog = self.coverage_menu.dialog.take()?;
        if input == Input::Control('c') {
            return None;
        }
        let effect = match &mut dialog {
            Dialog::Confirm { id, delete, .. } => match input {
                Input::Enter if self.coverage_menu.confirmation_visible != Some(false) => {
                    if *delete {
                        self.delete_coverage(*id);
                    } else {
                        self.reset_coverage(*id);
                    }
                    return self.open_exploration_menu();
                }
                Input::Escape => return self.open_exploration_menu(),
                _ => None,
            },
            Dialog::Revision(prompt) => {
                if prompt.input.editor.discard_rejected_insert_input(&input) {
                    self.message.clone_from(&prompt.input.editor.message);
                    self.coverage_menu.dialog = Some(dialog);
                    return None;
                }
                if prompt.input.dismisses(&input) {
                    return self.open_exploration_menu();
                }
                if input == Input::Enter && prompt.input.editor.prompt.is_none() {
                    if let Some(spec) = prompt.kind.parse(prompt.input.text()) {
                        self.start_coverage(prompt.root.clone(), Scope::Diff(spec), Vec::new());
                        return None;
                    }
                    prompt.error = Some(match prompt.kind {
                        Revision::Commit => "Use one commit hash or ref (e.g. HEAD)",
                        Revision::Compare => "Use A..B or A...B (e.g. main...HEAD)",
                    });
                    None
                } else {
                    let (effect, changed) = prompt.input.handle(
                        input,
                        &mut crate::workspace::modal_target::EditSession::new(
                            &mut self.registers,
                            &mut self.macro_slots,
                            &mut self.usage.delta,
                        ),
                    );
                    if changed {
                        prompt.error = None;
                    }
                    if prompt.input.editor.modal.rejecting_insert() {
                        self.message.clone_from(&prompt.input.editor.message);
                    }
                    effect
                }
            }
        };
        self.coverage_menu.dialog = Some(dialog);
        effect
    }

    pub(in crate::workspace) fn confirm_exploration(
        &mut self,
        id: u64,
        target: String,
        delete: bool,
    ) {
        self.show_coverage_dialog(Dialog::Confirm { id, target, delete });
    }

    pub(in crate::workspace) fn accept_exploration(
        &mut self,
        list: List,
        choice: Choice,
    ) -> Option<Effect> {
        match choice {
            Choice::Resume { id, .. } => self.resume_coverage(id),
            Choice::Command(command) => return self.dispatch_coverage(command),
            Choice::Start(root, scope) => self.start_coverage(root, scope, Vec::new()),
            Choice::TypeRevision(root, kind) => {
                self.show_coverage_dialog(Dialog::Revision(Box::new(RevisionPrompt {
                    root,
                    kind,
                    input: PromptEditor::new("", 1024),
                    error: None,
                })));
            }
            Choice::Path(path) => {
                let List::Files { id, exclude } = list else {
                    return None;
                };
                let Some(set) = self.active_coverage().filter(|set| set.id == id) else {
                    self.message = "The active exploration changed; reopen the list".into();
                    return None;
                };
                if exclude {
                    self.exclude_coverage(path);
                } else if let Some(file) = set.files.get(&path).filter(|_| includes(set, &path)) {
                    let first_unseen = file.unseen().next().map(|region| region.start);
                    return self.visit_exploration(path, Visit::File { first_unseen });
                } else {
                    self.message = "File no longer in the exploration".into();
                }
            }
        }
        None
    }
}

fn includes(set: &Coverage, path: &Path) -> bool {
    !path.ancestors().any(|parent| set.excluded.contains(parent))
}

fn percent(seen: usize, total: usize) -> usize {
    seen.saturating_mul(100)
        .checked_div(total)
        .unwrap_or_default()
}

fn file_rows(set: &Coverage, exclude: bool) -> Vec<Candidate> {
    let mut files: Vec<_> = set
        .files
        .iter()
        .filter(|(path, _)| includes(set, path))
        .map(|(path, file)| (path, file.counts()))
        .collect();
    if !exclude {
        files.sort_unstable_by(|(a, (seen_a, total_a)), (b, (seen_b, total_b))| {
            (*seen_a as u128 * (*total_b).max(1) as u128)
                .cmp(&(*seen_b as u128 * (*total_a).max(1) as u128))
                .then_with(|| a.cmp(b))
        });
    }
    let display = |path: &Path| {
        path.strip_prefix(&set.root)
            .unwrap_or(path)
            .display()
            .to_string()
    };
    let mut rows = Vec::new();
    if exclude {
        let mut dirs = BTreeSet::new();
        for (file, _) in &files {
            if let Some(parent) = file
                .parent()
                .filter(|path| *path != set.root && path.parent().is_some())
            {
                dirs.insert(parent);
                dirs.extend(
                    parent
                        .ancestors()
                        .skip(1)
                        .take_while(|path| path.starts_with(&set.root) && *path != set.root),
                );
            }
        }
        rows.extend(dirs.into_iter().map(|path| {
            row(
                format!("Directory · {}/", display(path)),
                Choice::Path(path.to_owned()),
            )
        }));
    }
    rows.extend(files.into_iter().map(|(path, (seen, total))| {
        row(
            if exclude {
                format!("File · {}", display(path))
            } else {
                format!(
                    "{:>3}% · {seen}/{total} · {}",
                    percent(seen, total),
                    display(path)
                )
            },
            Choice::Path(path.clone()),
        )
    }));
    rows
}

#[cfg(test)]
mod tests;
