//! Per-tab working list explicitly copied from picker results.
use super::{Candidate, Picker, Source, Target, grep};
use crate::{
    editing::panes::Axis,
    workspace::{Effect, PaneId, Workspace},
};
use std::{borrow::Cow, path::PathBuf, sync::Arc};

pub(super) const MAX_ENTRIES: usize = 4096;
pub(in crate::workspace) const EMPTY_MESSAGE: &str =
    "Quickfix is empty; pin picker results with Ctrl-q";

#[derive(Default)]
pub(in crate::workspace) struct Quickfix {
    entries: Vec<(String, Destination)>,
    position: Position,
    pub(in crate::workspace) generation: u64,
}

enum Destination {
    Search(grep::Hit),
    File(Arc<FileLocation>),
}

pub(in crate::workspace) struct FileLocation {
    pub(in crate::workspace) path: PathBuf,
    pub(in crate::workspace) at: (usize, usize),
    pub(super) text: String,
    pub(super) code: bool,
}

impl Destination {
    fn from_target(workspace: &Workspace, target: &Target) -> Option<Self> {
        let (path, at, text) = match target {
            Target::Grep(hit) => return Some(Self::Search(hit.clone())),
            Target::Path { root, relative } => (root.join(relative), (0, 0), String::new()),
            Target::SavedPath(path) | Target::ChangedPath { path, .. } => {
                (path.clone(), (0, 0), String::new())
            }
            Target::Document { id, .. } => (
                workspace.document_by_id(*id)?.path()?.to_owned(),
                (0, 0),
                String::new(),
            ),
            Target::Diagnostic {
                document,
                revision,
                issue,
                detail,
            } => {
                let doc = workspace.document_by_id(*document)?;
                if doc.revision() != *revision || !doc.diagnostics().contains(issue) {
                    return None;
                }
                let line = doc.line_of(issue.range.start);
                (
                    doc.path()?.to_owned(),
                    (line, issue.range.start - doc.line_start(line)),
                    detail.clone(),
                )
            }
            Target::Lookup(hit) => {
                if let Some(revision) = hit.revision
                    && workspace.open_documents().any(|(_, doc)| {
                        doc.path() == Some(hit.path.as_path()) && doc.revision() != revision
                    })
                {
                    return None;
                }
                (
                    hit.path.clone(),
                    (hit.line, hit.column),
                    hit.text().to_owned(),
                )
            }
            Target::Pinned(_)
            | Target::Keybinding(..)
            | Target::Branch { .. }
            | Target::Project(_)
            | Target::PiModel { .. }
            | Target::Nest { .. }
            | Target::PiSession { .. }
            | Target::MarkdownHeading { .. } => return None,
        };
        let code = matches!(target, Target::Lookup(hit) if hit.symbol.is_none());
        Some(Self::File(Arc::new(FileLocation {
            path,
            at,
            text,
            code,
        })))
    }

    fn text(&self) -> &str {
        match self {
            Self::Search(hit) => hit.text(),
            Self::File(location) => &location.text,
        }
    }

    fn position(&self) -> (usize, usize) {
        match self {
            Self::Search(hit) => hit.position(),
            Self::File(location) => location.at,
        }
    }

    fn path(&self) -> PathBuf {
        match self {
            Self::Search(hit) => hit.path(),
            Self::File(location) => location.path.clone(),
        }
    }
}

#[derive(Default)]
enum Position {
    #[default]
    Unvisited,
    Visited(usize),
    Gap(usize), // Index of the next surviving entry after removing the visited one.
}

impl Quickfix {
    pub(in crate::workspace) fn selection(&self) -> usize {
        match self.position {
            Position::Unvisited => 0,
            Position::Visited(index) | Position::Gap(index) => {
                index.min(self.len().saturating_sub(1))
            }
        }
    }

    pub(in crate::workspace) fn file_paths(&self) -> Vec<PathBuf> {
        self.entries
            .iter()
            .map(|(_, destination)| destination.path())
            .collect()
    }

    pub(in crate::workspace) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(in crate::workspace) fn highlighted_row(&self) -> Option<usize> {
        match self.position {
            Position::Unvisited => (!self.entries.is_empty()).then_some(0),
            Position::Visited(row) => Some(row),
            Position::Gap(_) => None,
        }
    }

    pub(in crate::workspace) fn rows(
        &self,
    ) -> impl Iterator<Item = (Cow<'_, str>, (usize, usize), &str)> {
        let cwd = std::env::current_dir().ok();
        self.entries.iter().map(move |(_, hit)| {
            let path = match hit {
                Destination::Search(hit) => Cow::Borrowed(hit.path_label()),
                Destination::File(location) => cwd
                    .as_ref()
                    .and_then(|cwd| location.path.strip_prefix(cwd).ok())
                    .unwrap_or(&location.path)
                    .to_string_lossy(),
            };
            (path, hit.position(), hit.text())
        })
    }
}

impl Workspace {
    pub(super) fn pin_quickfix(&mut self) {
        let Some(picker) = self.picker.as_ref() else {
            return;
        };
        let entries = if picker.pending.is_some() {
            Err("Wait for the current picker results".into())
        } else {
            let mut entries = Vec::new();
            if let Some(candidates) = &picker.candidates {
                let indices = if picker.marked.is_empty() {
                    &picker.matches
                } else {
                    &picker.marked.order
                };
                entries.extend(
                    indices
                        .iter()
                        .filter_map(|&index| {
                            let candidate = candidates.get(index)?;
                            let location = Destination::from_target(self, &candidate.target)?;
                            Some((candidate.label.clone(), location))
                        })
                        .take(MAX_ENTRIES + 1),
                );
            }
            match entries.len() {
                0 => Err("No file locations to pin".into()),
                count if count > MAX_ENTRIES => Err(format!(
                    "Quickfix is limited to {MAX_ENTRIES} results; narrow the filter"
                )),
                _ => Ok(entries),
            }
        };
        let entries = match entries {
            Ok(entries) => entries,
            Err(error) => {
                if let Some(picker) = &mut self.picker {
                    picker.error = Some(error);
                }
                return;
            }
        };
        self.message = if entries.len() == 1 {
            "Pinned 1 quickfix entry".into()
        } else {
            format!("Pinned {} quickfix entries", entries.len())
        };
        self.picker = None;
        let list = &mut self.panes.quickfix;
        list.entries = entries;
        list.position = Position::Unvisited;
        list.generation = list.generation.wrapping_add(1);
        self.reset_quickfix_selection();
        self.show_quickfix_window();
    }

    fn quickfix_candidates(&self) -> Arc<[Candidate]> {
        self.panes
            .quickfix
            .entries
            .iter()
            .map(|(label, destination)| Candidate {
                label: label.clone(),
                target: match destination {
                    Destination::Search(hit) => Target::Grep(hit.clone()),
                    Destination::File(location) => Target::Pinned(location.clone()),
                },
            })
            .collect()
    }

    pub(in crate::workspace) fn start_quickfix_picker(&mut self) -> Option<Effect> {
        if self.panes.quickfix.entries.is_empty() {
            self.message = EMPTY_MESSAGE.into();
            return None;
        }
        let mut picker = Picker::with_candidates(Source::Quickfix, self.quickfix_candidates());
        picker.selected = self.panes.quickfix.selection();
        self.picker = Some(picker);
        None
    }

    pub(super) fn remove_quickfix(&mut self) -> Option<Effect> {
        let picker = self.picker.as_mut()?;
        let index = *picker.matches.get(picker.selected)?;
        self.remove_quickfix_entry(index);
        if self.panes.quickfix.entries.is_empty() {
            self.picker = None;
            self.message = "Quickfix is empty".into();
            return None;
        }
        let candidates = self.quickfix_candidates();
        let picker = self.picker.as_mut().unwrap();
        picker.candidates = Some(candidates);
        picker.marked.remove_candidate(index);
        picker.matches.retain_mut(|candidate| {
            if *candidate == index {
                return false;
            }
            *candidate -= usize::from(*candidate > index);
            true
        });
        picker.selected = picker.selected.min(picker.len().saturating_sub(1));
        // A pending filter's snapshot still includes the removed entry.
        if picker.pending.is_some() {
            picker.refresh()
        } else {
            None
        }
    }

    pub(in crate::workspace) fn remove_quickfix_entry(&mut self, index: usize) {
        let list = &mut self.panes.quickfix;
        if index >= list.entries.len() {
            return;
        }
        list.entries.remove(index);
        list.generation = list.generation.wrapping_add(1);
        list.position = match list.position {
            Position::Visited(at) if at == index => Position::Gap(at),
            Position::Visited(at) => Position::Visited(at - usize::from(index < at)),
            Position::Gap(at) => Position::Gap(at - usize::from(index < at)),
            Position::Unvisited => Position::Unvisited,
        };
        self.quickfix_entry_removed(index);
    }

    pub(in crate::workspace) fn jump_quickfix(
        &mut self,
        backward: bool,
        count: usize,
    ) -> Option<Effect> {
        let list = &self.panes.quickfix;
        let len = list.entries.len();
        if len == 0 {
            self.message = EMPTY_MESSAGE.into();
            return None;
        }
        let count = count.max(1);
        let index = match (backward, &list.position) {
            (true, Position::Unvisited) => len.checked_sub(count),
            (true, Position::Visited(at) | Position::Gap(at)) => at.checked_sub(count),
            (false, Position::Unvisited) => Some(count - 1),
            (false, Position::Visited(at)) => at.checked_add(count),
            (false, Position::Gap(at)) => at.checked_add(count - 1),
        };
        if let Some(index) = index.filter(|&i| i < len) {
            self.open_quickfix(index, None)
        } else {
            self.message = "No further quickfix entry".into();
            None
        }
    }

    pub(in crate::workspace) fn jump_quickfix_edge(&mut self, last: bool) -> Option<Effect> {
        let Some(end) = self.panes.quickfix.entries.len().checked_sub(1) else {
            self.message = EMPTY_MESSAGE.into();
            return None;
        };
        self.open_quickfix(if last { end } else { 0 }, None)
    }

    pub(super) fn open_quickfix(&mut self, index: usize, split: Option<Axis>) -> Option<Effect> {
        self.request_quickfix_open(index, split, None)
    }

    pub(in crate::workspace) fn request_quickfix_open(
        &mut self,
        index: usize,
        split: Option<Axis>,
        destination: Option<PaneId>,
    ) -> Option<Effect> {
        let list = &self.panes.quickfix;
        let (_, hit) = list.entries.get(index)?;
        self.request_open(
            hit.path(),
            split,
            super::super::panes::OpenIntent::Quickfix {
                position: hit.position(),
                generation: list.generation,
                index,
                destination,
            },
        )
    }

    pub(in crate::workspace) fn finish_quickfix_open(&mut self, generation: u64, index: usize) {
        if self.panes.quickfix.generation == generation {
            self.panes.quickfix.position = Position::Visited(index);
            self.reveal_quickfix_entry(index);
        }
    }
}
