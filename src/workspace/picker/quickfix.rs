//! Per-tab working list explicitly copied from picker results.
use super::{Candidate, Picker, Source, Target, grep};
use crate::{
    document::Document,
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
    older: Vec<SavedList>,
    newer: Vec<SavedList>,
    relocation: Option<(usize, usize)>,
    pub(in crate::workspace) generation: u64,
}

struct SavedList {
    entries: Vec<(String, Destination)>,
    position: Position,
    caret_row: usize,
}

enum Destination {
    Search(grep::Hit),
    File(Arc<FileLocation>),
}

#[derive(Clone)]
pub(in crate::workspace) struct FileLocation {
    // Diagnostic rows display a message, not the source we compare on visit.
    source: Option<String>,
    pub(in crate::workspace) path: PathBuf,
    pub(in crate::workspace) at: (usize, usize),
    pub(super) text: String,
    pub(super) code: bool,
}

impl Destination {
    fn from_target(workspace: &Workspace, target: &Target) -> Option<Self> {
        let mut source = None;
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
                if doc.line_end(line) - doc.line_start(line) <= 4096 {
                    source = Some(doc.line(line));
                }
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
                source = hit.complete_line().map(str::to_owned);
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
            | Target::PiThinking { .. }
            | Target::Nest { .. }
            | Target::PiSession { .. }
            | Target::PiChoice(_)
            | Target::PiCommand { .. }
            | Target::PiExchange(_)
            | Target::MarkdownHeading { .. }
            | Target::Register(_)
            | Target::Exploration(_) => return None,
        };
        let code = matches!(target, Target::Lookup(hit) if hit.symbol.is_none());
        Some(Self::File(Arc::new(FileLocation {
            source,
            path,
            at,
            text,
            code,
        })))
    }

    fn resolve_line(&self, doc: &Document) -> Result<usize, &'static str> {
        let (line, _) = self.position();
        let source = match self {
            Self::Search(hit) => hit.text(),
            Self::File(location) => {
                let Some(source) = location.source.as_deref() else {
                    return Ok(line);
                };
                source
            }
        };
        let matches = |row| {
            row < doc.line_count()
                && doc.line_end(row) - doc.line_start(row) == source.len()
                && doc.line_bytes(row).eq(source.bytes())
        };
        if matches(line) {
            return Ok(line);
        }
        // Never guess between duplicates or scan a whole file on the input thread.
        if source.len() > 4096 || source.trim().is_empty() {
            return Err("Stale Quickfix entry; pin fresh results");
        }
        let mut nearby =
            (line.saturating_sub(50)..=line.saturating_add(50)).filter(|&row| matches(row));
        let Some(row) = nearby.next() else {
            return Err("Stale Quickfix entry; no nearby match");
        };
        if nearby.next().is_some() {
            return Err("Stale Quickfix entry; multiple nearby matches");
        }
        Ok(row)
    }

    fn relocate(&mut self, line: usize) {
        match self {
            Self::Search(hit) => hit.relocate(line),
            Self::File(location) => Arc::make_mut(location).at.0 = line,
        }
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
        self.panes.tabs.layout.quickfix.newer.clear();
        self.replace_quickfix(
            SavedList {
                entries,
                position: Position::Unvisited,
                caret_row: 0,
            },
            false,
        );
    }

    pub(in crate::workspace) fn swap_quickfix(&mut self) {
        let Some(previous) = self.panes.tabs.layout.quickfix.older.pop() else {
            self.message = "No previous Quickfix list in this tab".into();
            return;
        };
        self.replace_quickfix(previous, false);
    }

    pub(in crate::workspace) fn cycle_quickfix(&mut self, newer: bool) {
        let list = &mut self.panes.tabs.layout.quickfix;
        let next = if newer {
            list.newer.pop()
        } else {
            list.older.pop()
        };
        let Some(next) = next else {
            self.message = if newer {
                "Already at newest Quickfix list"
            } else {
                "Already at oldest Quickfix list"
            }
            .into();
            return;
        };
        self.replace_quickfix(next, !newer);
    }

    fn replace_quickfix(&mut self, next: SavedList, keep_as_newer: bool) {
        let caret_row = self
            .quickfix_buffer_mut()
            .map(|buffer| buffer.cursor_line());
        let list = &mut self.panes.tabs.layout.quickfix;
        let saved = SavedList {
            caret_row: caret_row.unwrap_or_else(|| list.selection()),
            entries: std::mem::replace(&mut list.entries, next.entries),
            position: std::mem::replace(&mut list.position, next.position),
        };
        if !saved.entries.is_empty() {
            if keep_as_newer {
                list.newer.push(saved);
            } else {
                list.older.push(saved);
                // Bound both the number of tasks and retained source excerpts.
                while list.older.len() > 8
                    || list.older.iter().map(|l| l.entries.len()).sum::<usize>() > 2 * MAX_ENTRIES
                {
                    list.older.remove(0);
                }
            }
        }
        list.relocation = None;
        list.generation = list.generation.wrapping_add(1);
        self.reset_quickfix_selection();
        self.show_quickfix_window();
        self.reveal_quickfix_entry(next.caret_row);
    }

    fn quickfix_candidates(&self) -> Arc<[Candidate]> {
        self.panes
            .tabs
            .layout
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
        if self.panes.tabs.layout.quickfix.entries.is_empty() {
            self.message = EMPTY_MESSAGE.into();
            return None;
        }
        let mut picker = Picker::with_candidates(Source::Quickfix, self.quickfix_candidates());
        picker.selected = self.panes.tabs.layout.quickfix.selection();
        self.picker = Some(picker);
        None
    }

    pub(super) fn remove_quickfix(&mut self) -> Option<Effect> {
        let picker = self.picker.as_mut()?;
        let index = *picker.matches.get(picker.selected)?;
        self.remove_quickfix_entry(index);
        if self.panes.tabs.layout.quickfix.entries.is_empty() {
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
        let list = &mut self.panes.tabs.layout.quickfix;
        if index >= list.entries.len() {
            return;
        }
        list.entries.remove(index);
        list.relocation = None;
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
        let list = &self.panes.tabs.layout.quickfix;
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
        let Some(end) = self.panes.tabs.layout.quickfix.entries.len().checked_sub(1) else {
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
        let list = &self.panes.tabs.layout.quickfix;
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

    pub(in crate::workspace) fn check_quickfix_line(
        &self,
        index: usize,
        doc: &Document,
    ) -> Result<usize, &'static str> {
        self.panes.tabs.layout.quickfix.entries[index]
            .1
            .resolve_line(doc)
    }

    pub(in crate::workspace) fn confirm_quickfix_line(
        &mut self,
        index: usize,
        line: &mut usize,
        result: Result<usize, &'static str>,
    ) -> bool {
        let list = &mut self.panes.tabs.layout.quickfix;
        let previous = list.relocation.take();
        match result {
            Err(error) => self.message = error.into(),
            Ok(row) if row == *line || previous == Some((index, row)) => {
                *line = row;
                return true;
            }
            Ok(row) => {
                list.relocation = Some((index, row));
                self.message = format!(
                    "Stale Quickfix entry; repeat visit to relocate to line {}",
                    row + 1
                );
            }
        }
        false
    }

    pub(in crate::workspace) fn finish_quickfix_open(
        &mut self,
        generation: u64,
        index: usize,
        line: usize,
    ) {
        let list = &mut self.panes.tabs.layout.quickfix;
        if list.generation != generation {
            return;
        }
        list.position = Position::Visited(index);
        let (label, destination) = &mut list.entries[index];
        if destination.position().0 != line {
            destination.relocate(line);
            if let Some((path, _)) = label.rsplit_once(':') {
                *label = format!("{path}:{}", line + 1);
            }
            list.generation = list.generation.wrapping_add(1);
            self.reset_quickfix_selection();
        }
        self.reveal_quickfix_entry(index);
    }
}
