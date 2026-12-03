//! Opt-in source exploration for one explicitly selected file set.
use std::{
    collections::BTreeMap,
    ops::Range,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use super::{DocumentId, PaneId, Workspace};

const MAX_FILES: usize = 256;
const MAX_LINES: usize = 256 * 1024;
const NEARBY: usize = 4;
const DWELL: Duration = Duration::from_millis(350);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CoverageCommand {
    File,
    Quickfix,
    Status,
    Stop,
}

#[derive(Debug, Eq, PartialEq)]
pub enum CoverageTick {
    Idle,
    Wait(Instant),
    Changed,
}

pub(super) struct Coverage {
    files: BTreeMap<PathBuf, FileCoverage>,
    pending: Option<(Sample, Instant)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    document: DocumentId,
    revision: u64,
}

#[derive(PartialEq, Eq)]
struct Sample {
    stamp: Stamp,
    pane: PaneId,
    cursor: usize,
    lines: Range<usize>,
}

#[derive(Default)]
pub(crate) struct FileCoverage {
    stamp: Option<Stamp>,
    bits: Vec<u64>,
    visited: usize,
}

impl FileCoverage {
    pub(crate) fn seen(&self, line: usize) -> bool {
        self.bits
            .get(line / 64)
            .is_some_and(|word| word & (1 << (line % 64)) != 0)
    }

    fn mark(&mut self, stamp: Stamp, lines: Range<usize>) {
        if self.stamp != Some(stamp) {
            *self = Self {
                stamp: Some(stamp),
                ..Self::default()
            };
        }
        if let Some(last) = lines.clone().last() {
            self.bits.resize(self.bits.len().max(last / 64 + 1), 0);
        }
        for line in lines {
            let word = &mut self.bits[line / 64];
            let mask = 1 << (line % 64);
            self.visited += usize::from(*word & mask == 0);
            *word |= mask;
        }
    }
}

impl Workspace {
    pub(super) fn coverage_command(&mut self, command: CoverageCommand) {
        let paths = match command {
            CoverageCommand::Status => {
                self.message = self.coverage_totals().map_or_else(
                    || "No exploration in progress".into(),
                    |(files, total, lines)| {
                        format!("Exploration: {files}/{total} files visited · {lines} lines seen")
                    },
                );
                return;
            }
            CoverageCommand::Stop => {
                self.coverage = None;
                self.message = "Exploration ended".into();
                return;
            }
            CoverageCommand::File => {
                let Some(path) = self.source_coverage_path(self.active_pane()) else {
                    self.message = "Focus a source file to start exploration".into();
                    return;
                };
                vec![path.to_owned()]
            }
            CoverageCommand::Quickfix => self.panes.quickfix.file_paths(),
        };
        let files = paths
            .into_iter()
            .map(|path| (path, FileCoverage::default()))
            .collect::<BTreeMap<_, _>>();
        if files.is_empty() {
            self.message = "Pin files to Quickfix with Ctrl-q first".into();
        } else if files.len() > MAX_FILES {
            self.message = format!("Exploration is limited to {MAX_FILES} files");
        } else {
            self.message = format!("Exploration started: {} file(s)", files.len());
            self.coverage = Some(Coverage {
                files,
                pending: None,
            });
        }
    }

    fn source_coverage_path(&self, pane: PaneId) -> Option<&Path> {
        if self.diff_viewer(pane).is_some() || self.is_quickfix_window(pane) {
            return None;
        }
        let document = self.document_by_id(self.pane_document_id(pane)?)?;
        document
            .path()
            .filter(|_| document.line_count() <= MAX_LINES)
    }

    fn coverage_sample(&self) -> Option<Sample> {
        if !self.modal.is_idle_normal() || !self.editor_navigation_focused() {
            return None;
        }
        let pane = self.active_pane();
        self.source_coverage_path(pane)?;
        let (document, view, viewport) = self.pane_document_viewport(pane)?;
        viewport.caret?;
        let cursor = document.line_of(view.cursor);
        let visible = if let Some(wrapped) = &viewport.wrapped {
            wrapped.rows.first()?.start.line..wrapped.rows.last()?.start.line + 1
        } else {
            let height = usize::from(self.active_pane_area().height);
            view.top_line..view.top_line.saturating_add(height)
        };
        let lines = cursor.saturating_sub(NEARBY).max(visible.start)
            ..(cursor + NEARBY + 1)
                .min(visible.end)
                .min(document.line_count());
        (!lines.is_empty()).then_some(Sample {
            stamp: Stamp {
                document: self.active_document_id(),
                revision: document.revision(),
            },
            pane,
            cursor: view.cursor,
            lines,
        })
    }

    /// Sample only after the frontend has prepared and drawn the focused viewport.
    pub fn tick_coverage(&mut self, now: Instant) -> CoverageTick {
        if self.coverage.is_none() {
            return CoverageTick::Idle;
        }
        let sample = self.coverage_sample();
        let coverage = self.coverage.as_mut().expect("coverage is enabled");
        let Some((sample, file)) = sample.and_then(|sample| {
            let file = coverage.files.get_mut(self.document.path()?)?;
            Some((sample, file))
        }) else {
            coverage.pending = None;
            return CoverageTick::Idle;
        };
        if file.stamp == Some(sample.stamp) && sample.lines.clone().all(|line| file.seen(line)) {
            coverage.pending = None;
            return CoverageTick::Idle;
        }
        if let Some((previous, deadline)) = &coverage.pending
            && *previous == sample
        {
            if now < *deadline {
                return CoverageTick::Wait(*deadline);
            }
            file.mark(sample.stamp, sample.lines);
            coverage.pending = None;
            return CoverageTick::Changed;
        }
        let deadline = now + DWELL;
        coverage.pending = Some((sample, deadline));
        CoverageTick::Wait(deadline)
    }

    /// Outer input is a fence even if a burst leaves the caret where it started.
    pub(super) fn fence_coverage(&mut self) {
        if let Some(coverage) = &mut self.coverage {
            coverage.pending = None;
        }
    }

    pub(crate) fn coverage_file(&self, pane: PaneId) -> Option<&FileCoverage> {
        let file = self
            .coverage
            .as_ref()?
            .files
            .get(self.source_coverage_path(pane)?)?;
        let id = self.pane_document_id(pane)?;
        let stamp = Stamp {
            document: id,
            revision: self.document_by_id(id)?.revision(),
        };
        // A revised source is wholly unseen until it is visited again.
        static UNSEEN: FileCoverage = FileCoverage {
            stamp: None,
            bits: Vec::new(),
            visited: 0,
        };
        Some(if file.stamp == Some(stamp) {
            file
        } else {
            &UNSEEN
        })
    }

    fn coverage_totals(&self) -> Option<(usize, usize, usize)> {
        let coverage = self.coverage.as_ref()?;
        let mut files_seen = 0;
        let mut lines_seen = 0;
        for file in coverage.files.values() {
            if let Some(stamp) = file.stamp
                && self
                    .document_by_id(stamp.document)
                    .is_some_and(|doc| doc.revision() == stamp.revision)
            {
                files_seen += 1;
                lines_seen += file.visited;
            }
        }
        Some((files_seen, coverage.files.len(), lines_seen))
    }

    pub(crate) fn coverage_status(&self) -> Option<String> {
        let (files_seen, total, lines_seen) = self.coverage_totals()?;
        self.source_coverage_path(self.active_pane())?;
        Some(if let Some(file) = self.coverage_file(self.active_pane()) {
            if total == 1 {
                format!("Seen {}/{} lines", file.visited, self.document.line_count())
            } else {
                format!(
                    "Seen {}/{} lines · {files_seen}/{total} files visited",
                    file.visited,
                    self.document.line_count()
                )
            }
        } else {
            format!("Seen {lines_seen} lines · {files_seen}/{total} files visited")
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::Input;

    #[test]
    fn exploration_requires_opt_in_and_dwell_without_counting_a_jump() {
        let temp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(temp.path(), "line text\n".repeat(80)).unwrap();
        let mut workspace = Workspace::open(temp.path()).unwrap();
        let start = Instant::now();
        workspace.layout_panes(80, 14);
        assert_eq!(workspace.tick_coverage(start), CoverageTick::Idle);
        assert!(workspace.coverage_file(workspace.active_pane()).is_none());

        workspace.coverage_command(CoverageCommand::File);
        assert_eq!(
            workspace.tick_coverage(start),
            CoverageTick::Wait(start + DWELL)
        );
        assert_eq!(
            workspace.tick_coverage(start + DWELL),
            CoverageTick::Changed
        );
        let file = workspace.coverage_file(workspace.active_pane()).unwrap();
        assert_eq!(file.visited, 5);
        assert!(!file.seen(10)); // Visible but outside the local radius.

        workspace.handle(Input::Char('G'));
        workspace.layout_panes(80, 14);
        let end = start + Duration::from_secs(1);
        assert_eq!(
            workspace.tick_coverage(end),
            CoverageTick::Wait(end + DWELL)
        );
        assert_eq!(workspace.tick_coverage(end + DWELL), CoverageTick::Changed);
        let file = workspace.coverage_file(workspace.active_pane()).unwrap();
        assert_eq!(file.visited, 10);
        assert!(file.seen(80));
        assert!(!file.seen(40));

        workspace.handle(Input::Char('g'));
        workspace.handle(Input::Char('g'));
        workspace.handle(Input::Char('x'));
        workspace.layout_panes(80, 14);
        assert_eq!(
            workspace
                .coverage_file(workspace.active_pane())
                .unwrap()
                .visited,
            0
        );
        workspace.coverage_command(CoverageCommand::File);
        assert_eq!(
            workspace.coverage_status().as_deref(),
            Some("Seen 0/81 lines")
        );
        workspace.coverage_command(CoverageCommand::Stop);
        assert_eq!(workspace.tick_coverage(end + DWELL), CoverageTick::Idle);
    }

    #[test]
    fn prompt_cancels_pending_dwell_and_narrow_viewport_limits_the_radius() {
        let temp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(temp.path(), "short\n".repeat(80)).unwrap();
        let mut workspace = Workspace::open(temp.path()).unwrap();
        workspace.coverage_command(CoverageCommand::File);
        workspace.layout_panes(80, 3);
        let now = Instant::now();
        assert!(matches!(
            workspace.tick_coverage(now),
            CoverageTick::Wait(_)
        ));
        workspace.handle(Input::Char(':'));
        assert_eq!(workspace.tick_coverage(now + DWELL), CoverageTick::Idle);
        workspace.handle(Input::Escape);
        workspace.handle(Input::Escape);
        assert!(matches!(
            workspace.tick_coverage(now + DWELL),
            CoverageTick::Wait(_)
        ));
        assert_eq!(
            workspace.tick_coverage(now + DWELL * 2),
            CoverageTick::Changed
        );
        let file = workspace.coverage_file(workspace.active_pane()).unwrap();
        assert!(file.seen(0));
        assert!(!file.seen(3));
    }
}
