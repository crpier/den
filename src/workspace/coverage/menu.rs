//! Exploration list, file picker, and revision input. The frontend only paints their state.
use std::{
    cmp::Reverse,
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use super::{Coverage, CoverageCommand, Scope};
use crate::{
    editing::Input,
    workspace::{
        Effect, Workspace,
        git::viewer::ReviewSpec,
        prompt::{PromptEditor, PromptView},
    },
};

#[derive(Default)]
pub(in crate::workspace) struct Menu {
    picker: Option<Picker>,
    // None leaves confirmation to a non-rendering caller. The terminal must
    // paint the current target and choices before Enter can act on them.
    confirmation_visible: Option<bool>,
}

struct Picker {
    page: Page,
    input: PromptEditor,
    rows: Vec<Row>,
    matches: Vec<usize>,
    selected: usize,
    error: Option<&'static str>,
}

struct Row {
    label: String,
    action: Action,
}

#[derive(Clone)]
enum Action {
    Resume { id: u64, target: String },
    Command(CoverageCommand),
    Start(PathBuf, Scope),
    TypeRevision(PathBuf, Revision),
    Path(PathBuf),
}

#[derive(Clone, Copy)]
enum Revision {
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

enum Page {
    Sets,
    Files {
        id: u64,
        exclude: bool,
    },
    Revision {
        root: PathBuf,
        kind: Revision,
    },
    Confirm {
        id: u64,
        delete: bool,
        target: String,
    },
}

pub(crate) struct View<'a>(&'a Picker);

impl<'a> View<'a> {
    pub(crate) fn title(&self) -> &'static str {
        match self.0.page {
            Page::Sets => "Explorations",
            Page::Files { exclude: false, .. } => "Exploration files · Least explored first",
            Page::Files { exclude: true, .. } => "Exclude from exploration",
            Page::Revision {
                kind: Revision::Commit,
                ..
            } => "Commit reference",
            Page::Revision {
                kind: Revision::Compare,
                ..
            } => "Git comparison",
            Page::Confirm { delete: false, .. } => "Reset exploration",
            Page::Confirm { delete: true, .. } => "Delete exploration",
        }
    }

    pub(crate) fn input(&self) -> Option<PromptView<'a>> {
        (!matches!(self.0.page, Page::Confirm { .. })).then(|| self.0.input.view('>'))
    }

    pub(crate) fn row(&self, index: usize) -> Option<&'a str> {
        Some(self.0.rows.get(*self.0.matches.get(index)?)?.label.as_str())
    }

    pub(crate) fn count(&self) -> usize {
        self.0.matches.len()
    }

    pub(crate) fn selected(&self) -> usize {
        self.0.selected
    }

    pub(crate) fn detail(&self) -> Option<&'a str> {
        self.0.error.or_else(|| match &self.0.page {
            Page::Revision {
                kind: Revision::Commit,
                ..
            } => Some("Enter a hash or ref, e.g. HEAD (pinned when started)"),
            Page::Revision {
                kind: Revision::Compare,
                ..
            } => Some("Enter A..B or A...B, e.g. main...HEAD (refs stay live)"),
            Page::Confirm { .. } => None,
            _ if self.0.rows.is_empty() => Some("No files available yet; try Space xr to refresh"),
            _ if self.count() == 0 => Some("No matches"),
            _ => None,
        })
    }

    pub(crate) fn confirmation(&self) -> Option<(&'a str, &'static str)> {
        let Page::Confirm { target, delete, .. } = &self.0.page else {
            return None;
        };
        let choices = if *delete {
            "Esc Cancel · Enter Delete"
        } else {
            "Esc Cancel · Enter Reset"
        };
        Some((target, choices))
    }

    pub(crate) fn hints(&self, width: u16) -> (&'static str, Option<&'static str>) {
        match self.0.page {
            Page::Sets if width >= 50 => (
                "↑↓ Select   Enter Start/resume   Ctrl-c Close",
                Some("Ctrl-p Pause/resume   Ctrl-r Reset   Ctrl-d Delete"),
            ),
            Page::Sets if width >= 40 => (
                "↑↓  Enter Start/resume  Ctrl-c Close",
                Some("Ctrl-p Pause Ctrl-r Reset Ctrl-d Delete"),
            ),
            Page::Sets => ("↑↓ Enter ^C Close", Some("^P Pause ^R Reset ^D Del")),
            Page::Files { exclude: false, .. } if width >= 55 => (
                "Type to filter   ↑↓ Select   Enter Visit   Ctrl-c Close",
                None,
            ),
            Page::Files { exclude: false, .. } => ("↑↓  Enter Visit  Ctrl-c Close", None),
            Page::Files { exclude: true, .. } if width >= 57 => (
                "Type to filter   ↑↓ Select   Enter Exclude   Ctrl-c Close",
                None,
            ),
            Page::Files { exclude: true, .. } => ("↑↓  Enter Exclude  Ctrl-c Close", None),
            Page::Revision { .. } => ("Enter Start   Ctrl-c Close", None),
            Page::Confirm { .. } => ("Esc Cancel", None),
        }
    }
}

impl Picker {
    fn new(page: Page, rows: Vec<Row>) -> Self {
        Self {
            page,
            input: PromptEditor::new("", 1024),
            matches: (0..rows.len()).collect(),
            rows,
            selected: 0,
            error: None,
        }
    }

    fn refilter(&mut self) {
        let query = self.input.text().to_lowercase();
        self.matches.clear();
        self.matches
            .extend(self.rows.iter().enumerate().filter_map(|(i, row)| {
                (query.is_empty() || row.label.to_lowercase().contains(&query)).then_some(i)
            }));
        self.selected = 0;
    }

    fn selection(&self) -> Option<&Row> {
        self.rows.get(*self.matches.get(self.selected)?)
    }
}

impl Workspace {
    pub(crate) fn exploration_menu(&self) -> Option<View<'_>> {
        Some(View(self.coverage_menu.picker.as_ref()?))
    }

    pub fn coverage_menu_open(&self) -> bool {
        self.coverage_menu.picker.is_some()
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

    fn show_coverage_menu(&mut self, picker: Picker) {
        self.fence_coverage();
        self.modal.cancel_pending();
        if let Some(visible) = &mut self.coverage_menu.confirmation_visible {
            *visible = false;
        }
        self.coverage_menu.picker = Some(picker);
    }

    pub(super) fn open_exploration_menu(&mut self) -> Option<Effect> {
        let mut rows = self.exploration_sets();
        if self.source_coverage_path(self.active_pane()).is_some() {
            rows.push(Row {
                label: "New · Current file".into(),
                action: Action::Command(CoverageCommand::File),
            });
        }
        rows.push(Row {
            label: "New · Pinned files (Tab to mark, Ctrl-q to pin in file picker)".into(),
            action: Action::Command(CoverageCommand::Quickfix),
        });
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
            rows.push(Row {
                label: format!("New · Project · {}", root.display()),
                action: Action::Start(root.to_owned(), Scope::Project),
            });
        }
        if let Some(viewer) = comparison {
            rows.push(Row {
                label: "New · Open Git comparison".into(),
                action: Action::Start(viewer.data.root.clone(), Scope::Diff(viewer.review_spec())),
            });
        }
        if let Some(root) = comparison_root.or(project_root) {
            rows.extend([
                Row {
                    label: "New · Unstaged changes".into(),
                    action: Action::Start(root.to_owned(), Scope::Diff(ReviewSpec::Unstaged)),
                },
                Row {
                    label: "New · Staged changes".into(),
                    action: Action::Start(root.to_owned(), Scope::Diff(ReviewSpec::Staged)),
                },
                Row {
                    label: "New · Single commit…".into(),
                    action: Action::TypeRevision(root.to_owned(), Revision::Commit),
                },
                Row {
                    label: "New · Compare Git revisions…".into(),
                    action: Action::TypeRevision(root.to_owned(), Revision::Compare),
                },
            ]);
        }
        self.show_coverage_menu(Picker::new(Page::Sets, rows));
        None
    }

    fn exploration_sets(&self) -> Vec<Row> {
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
                Row {
                    label: format!(
                        "{identity} · {state} · {}% · {files_seen}/{files} files · {root}",
                        percent(seen, total),
                    ),
                    action: Action::Resume {
                        id: set.id,
                        target: format!("{identity} · {root}"),
                    },
                }
            })
            .collect()
    }

    pub(super) fn open_exploration_files(&mut self, exclude: bool) -> Option<Effect> {
        let Some(coverage) = self.active_coverage() else {
            self.message = "No active exploration; use Space xx".into();
            return None;
        };
        let picker = Picker::new(
            Page::Files {
                id: coverage.id,
                exclude,
            },
            file_rows(coverage, exclude),
        );
        self.show_coverage_menu(picker);
        None
    }

    pub(in crate::workspace) fn coverage_menu_input(&mut self, input: Input) -> Option<Effect> {
        let mut picker = self.coverage_menu.picker.take()?;
        if input == Input::Control('c') {
            return None;
        }
        if let Page::Confirm { id, delete, .. } = picker.page {
            match input {
                Input::Enter if self.coverage_menu.confirmation_visible != Some(false) => {
                    if delete {
                        self.delete_coverage(id);
                    } else {
                        self.reset_coverage(id);
                    }
                    return self.open_exploration_menu();
                }
                Input::Escape => return self.open_exploration_menu(),
                _ => {}
            }
        } else if picker.input.dismisses(&input) {
            return match picker.page {
                Page::Revision { .. } => self.open_exploration_menu(),
                _ => None,
            };
        } else if input == Input::Enter {
            if let Page::Revision { root, kind } = &picker.page {
                if let Some(spec) = kind.parse(picker.input.text()) {
                    self.start_coverage(root.clone(), Scope::Diff(spec), Vec::new());
                    return None;
                }
                picker.error = Some(match kind {
                    Revision::Commit => "Use one commit hash or ref (e.g. HEAD)",
                    Revision::Compare => "Use A..B or A...B (e.g. main...HEAD)",
                });
            } else if let Some(row) = picker.selection() {
                return self.accept_exploration(&picker.page, row.action.clone());
            }
        } else if matches!(picker.page, Page::Sets) && input == Input::Control('p') {
            self.coverage_command(CoverageCommand::Pause);
            return self.open_exploration_menu();
        } else if matches!(picker.page, Page::Sets) && matches!(input, Input::Control('r' | 'd')) {
            if let Some(Row {
                action: Action::Resume { id, target },
                ..
            }) = picker.selection()
            {
                self.show_coverage_menu(Picker::new(
                    Page::Confirm {
                        id: *id,
                        delete: input == Input::Control('d'),
                        target: target.clone(),
                    },
                    Vec::new(),
                ));
                return None;
            }
            picker.error = Some("Select a saved exploration first");
        } else if matches!(input, Input::Down | Input::Up)
            && !matches!(picker.page, Page::Revision { .. })
        {
            picker.selected = if input == Input::Up {
                picker.selected.saturating_sub(1)
            } else {
                (picker.selected + 1).min(picker.matches.len().saturating_sub(1))
            };
            picker.error = None;
        } else {
            let (effect, changed) =
                picker
                    .input
                    .handle(input, &mut self.registers, &mut self.macros);
            if changed {
                picker.error = None;
                picker.refilter();
            }
            self.coverage_menu.picker = Some(picker);
            return effect;
        }
        self.coverage_menu.picker = Some(picker);
        None
    }

    fn accept_exploration(&mut self, page: &Page, action: Action) -> Option<Effect> {
        match action {
            Action::Resume { id, .. } => self.resume_coverage(id),
            Action::Command(command) => return self.dispatch_coverage(command),
            Action::Start(root, scope) => self.start_coverage(root, scope, Vec::new()),
            Action::TypeRevision(root, kind) => {
                self.show_coverage_menu(Picker::new(Page::Revision { root, kind }, Vec::new()))
            }
            Action::Path(path) => {
                let &Page::Files { id, exclude } = page else {
                    return None;
                };
                let Some(set) = self.active_coverage().filter(|set| set.id == id) else {
                    self.message = "The active exploration changed; reopen the list".into();
                    return None;
                };
                if exclude {
                    self.exclude_coverage(path);
                } else if let Some(file) = set.files.get(&path).filter(|_| includes(set, &path)) {
                    let line = file.unseen().next().map_or(0, |region| region.start);
                    return self.visit_exploration(path, line);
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

fn file_rows(set: &Coverage, exclude: bool) -> Vec<Row> {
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
        rows.extend(dirs.into_iter().map(|path| Row {
            label: format!("Directory · {}/", display(path)),
            action: Action::Path(path.to_owned()),
        }));
    }
    rows.extend(files.into_iter().map(|(path, (seen, total))| Row {
        label: if exclude {
            format!("File · {}", display(path))
        } else {
            format!(
                "{:>3}% · {seen}/{total} · {}",
                percent(seen, total),
                display(path)
            )
        },
        action: Action::Path(path.clone()),
    }));
    rows
}

#[cfg(test)]
mod tests;
