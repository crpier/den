//! Remember where the user last left each named file, independently of jumps and undo.
use super::{Document, Workspace, panes::offset_at};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct SavedFilePosition {
    pub path: OsString,
    pub line: usize,
    pub column: usize,
    pub timestamp: u64,
}

#[derive(Default)]
pub(super) struct FilePositions {
    restored: BTreeMap<OsString, SavedFilePosition>,
    visited: BTreeMap<OsString, SavedFilePosition>,
}

impl FilePositions {
    pub(super) fn cursor_for(&self, document: &Document) -> usize {
        if !document.has_saved_content() {
            return 0;
        }
        document
            .path()
            .and_then(|path| self.restored.get(path.as_os_str()))
            .map_or(0, |saved| offset_at(document, saved.line, saved.column))
    }
}

impl Workspace {
    pub fn restore_file_positions(&mut self, positions: Vec<SavedFilePosition>) {
        self.file_positions.restored = positions
            .into_iter()
            .map(|pos| (pos.path.clone(), pos))
            .collect();
        self.view.cursor = self.file_positions.cursor_for(&self.document);
    }

    pub fn take_file_positions(&mut self) -> Vec<SavedFilePosition> {
        self.remember_file_position();
        std::mem::take(&mut self.file_positions.visited)
            .into_values()
            .collect()
    }

    pub(super) fn recent_paths(&mut self) -> Vec<PathBuf> {
        self.remember_file_position();
        let recent = &self.file_positions;
        let mut entries: Vec<_> = recent
            .visited
            .values()
            .chain(
                recent
                    .restored
                    .values()
                    .filter(|entry| !recent.visited.contains_key(&entry.path)),
            )
            .collect();
        entries.sort_unstable_by(|a, b| b.timestamp.cmp(&a.timestamp).then(a.path.cmp(&b.path)));
        entries
            .into_iter()
            .take(1000)
            .map(|entry| PathBuf::from(&entry.path))
            .collect()
    }

    pub(super) fn remember_file_position(&mut self) {
        if !self.document.has_saved_content() {
            return;
        }
        let Some(path) = self.document.path() else {
            return;
        };
        let path = path.as_os_str().to_owned();
        let cursor = self.view.cursor.min(self.document.len());
        let line = self.document.line_of(cursor);
        let column = cursor.min(self.document.line_end(line)) - self.document.line_start(line);
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        self.file_positions.visited.insert(
            path.clone(),
            SavedFilePosition {
                path,
                line,
                column,
                timestamp,
            },
        );
    }
}
