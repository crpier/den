use super::{Document, Splice, VirtualTextChunk as Chunk, VirtualTextStyle};
use std::{collections::VecDeque, ops::Range, sync::Arc};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Error,
    Warning,
    Information,
    Hint,
}

impl Severity {
    pub fn label(self) -> &'static str {
        match self {
            Self::Error => "Error",
            Self::Warning => "Warning",
            Self::Information => "Info",
            Self::Hint => "Hint",
        }
    }

    pub fn style(self) -> VirtualTextStyle {
        match self {
            Self::Error => VirtualTextStyle::Error,
            Self::Warning => VirtualTextStyle::Warn,
            Self::Information => VirtualTextStyle::Info,
            Self::Hint => VirtualTextStyle::Hint,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub range: Range<usize>,
    pub line: usize,
    pub severity: Severity,
    pub message: String,
    pub source: Option<String>,
}

pub(crate) struct DiagnosticBatch {
    pub revision: u64,
    pub issues: Arc<[Diagnostic]>,
}

#[derive(Default)]
pub(super) struct DiagnosticDisplay {
    batch: Option<Arc<DiagnosticBatch>>,
    lsp: Option<Arc<DiagnosticBatch>>,
    ruff: Option<Arc<DiagnosticBatch>>,
    deferred: bool,
    rows: Vec<(usize, Vec<Chunk>)>,
    collapses: VecDeque<CollapsedAnchors>,
}

struct CollapsedAnchors {
    change: (usize, usize), // undo node and index within its edit transaction
    undoing: bool,
    previous: Vec<(usize, usize)>, // row index and its original byte offset
}

impl DiagnosticDisplay {
    pub(super) fn splice(&mut self, change: (usize, usize), undoing: bool, splice: Splice) {
        let restored = self
            .collapses
            .iter()
            .rposition(|entry| entry.change == change && entry.undoing != undoing)
            .and_then(|index| self.collapses.remove(index));
        let mut previous = Vec::new();
        let end = splice.start + splice.removed;
        for (index, (at, _)) in self.rows.iter_mut().enumerate() {
            if *at >= end {
                *at = *at - splice.removed + splice.inserted;
            } else if *at >= splice.start {
                previous.push((index, *at));
                *at = splice.start + splice.inserted;
            }
        }
        if let Some(restored) = restored {
            for (index, offset) in restored.previous {
                self.rows[index].0 = offset;
            }
        }
        if !previous.is_empty() {
            if self.collapses.len() == 128 {
                self.collapses.pop_front();
            }
            self.collapses.push_back(CollapsedAnchors {
                change,
                undoing,
                previous,
            });
        }
    }
}

impl Document {
    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.diagnostics
    }

    pub(crate) fn publish_lsp_diagnostics(
        &mut self,
        batch: Option<Arc<DiagnosticBatch>>,
        defer: bool,
    ) {
        if batch
            .as_ref()
            .is_some_and(|batch| batch.revision != self.revision())
        {
            return;
        }
        let lsp = &mut self.diagnostic_display.lsp;
        if match (&*lsp, &batch) {
            (Some(old), Some(new)) => Arc::ptr_eq(old, new),
            (None, None) => true,
            _ => false,
        } {
            return;
        }
        *lsp = batch;
        self.refresh_diagnostic_sources(defer);
    }

    pub(crate) fn publish_ruff_diagnostics(&mut self, batch: Arc<DiagnosticBatch>, defer: bool) {
        if batch.revision != self.revision() {
            return;
        }
        self.diagnostic_display.ruff = Some(batch);
        self.refresh_diagnostic_sources(defer);
    }

    fn refresh_diagnostic_sources(&mut self, defer: bool) {
        let current = |batch: &Option<Arc<DiagnosticBatch>>| {
            batch
                .as_ref()
                .filter(|batch| batch.revision == self.revision())
                .cloned()
        };
        let batch = match (
            current(&self.diagnostic_display.lsp),
            current(&self.diagnostic_display.ruff),
        ) {
            (Some(lsp), Some(ruff)) if !lsp.issues.is_empty() && !ruff.issues.is_empty() => {
                let mut issues: Vec<_> = lsp
                    .issues
                    .iter()
                    .chain(ruff.issues.iter())
                    .cloned()
                    .collect();
                issues.sort_by_key(|issue| (issue.line, issue.range.start, issue.severity));
                Some(Arc::new(DiagnosticBatch {
                    revision: lsp.revision,
                    issues: issues.into(),
                }))
            }
            (Some(lsp), ruff) if !lsp.issues.is_empty() || ruff.is_none() => Some(lsp),
            (_, ruff) => ruff,
        };
        self.update_diagnostic_display(batch.as_ref(), defer);
    }

    fn update_diagnostic_display(&mut self, batch: Option<&Arc<DiagnosticBatch>>, defer: bool) {
        let Some(batch) = batch else {
            self.diagnostic_display.batch = None;
            self.diagnostic_display.rows.clear();
            self.diagnostic_display.collapses.clear();
            self.diagnostic_display.deferred = false;
            self.diagnostics = Arc::default();
            return;
        };
        if batch.revision != self.revision()
            || self
                .diagnostic_display
                .batch
                .as_ref()
                .is_some_and(|old| Arc::ptr_eq(old, batch))
        {
            return;
        }
        let diagnostics = &batch.issues;
        let mut sources = diagnostics
            .iter()
            .filter_map(|issue| issue.source.as_deref());
        let many_sources = sources
            .next()
            .is_some_and(|first| sources.any(|source| source != first));
        let rows = diagnostics
            .chunk_by(|left, right| left.line == right.line)
            .map(|line| {
                // Neovim's severity sort puts the most severe diagnostic last in virtual text.
                let mut ordered: Vec<_> = line.iter().collect();
                ordered.sort_by_key(|issue| std::cmp::Reverse(issue.severity));
                let issue = ordered.pop().unwrap();
                let mut chunks = vec![Chunk::new("  ", VirtualTextStyle::Plain)];
                let skipped = ordered.len().saturating_sub(62);
                chunks.extend(
                    ordered
                        .into_iter()
                        .skip(skipped)
                        .map(|issue| Chunk::new("■", issue.severity.style())),
                );
                let message = issue.message.replace('\r', "").replace('\n', "  ");
                let source = issue
                    .source
                    .as_deref()
                    .filter(|_| many_sources)
                    .map_or_else(String::new, |name| format!("{name}: "));
                chunks.push(Chunk::new(
                    format!("■ {source}{message}"),
                    issue.severity.style(),
                ));
                (self.line_start(issue.line), chunks)
            })
            .collect();
        self.diagnostic_display.batch = Some(batch.clone());
        self.diagnostic_display.deferred = defer;
        self.diagnostic_display.rows = rows;
        self.diagnostic_display.collapses.clear();
        self.diagnostics = if defer {
            Arc::default()
        } else {
            diagnostics.clone()
        };
    }

    pub(crate) fn resume_diagnostic_display(&mut self) {
        if std::mem::take(&mut self.diagnostic_display.deferred)
            && let Some(batch) = &self.diagnostic_display.batch
            && batch.revision == self.revision()
        {
            self.diagnostics = batch.issues.clone();
        }
    }

    pub(crate) fn diagnostic_virtual_text(&self, line: usize) -> impl Iterator<Item = &Chunk> {
        self.diagnostic_rows(line)
            .iter()
            .flat_map(|(_, chunks)| chunks)
    }

    fn diagnostic_rows(&self, line: usize) -> &[(usize, Vec<Chunk>)] {
        let rows = &self.diagnostic_display.rows;
        if self.diagnostic_display.deferred || rows.is_empty() {
            return &[];
        }
        let start = self.line_start(line);
        let end = if line + 1 < self.line_count() {
            self.line_start(line + 1)
        } else {
            self.len() + 1
        };
        let first = rows.partition_point(|(at, _)| *at < start);
        let count = rows[first..].partition_point(|(at, _)| *at < end);
        &rows[first..first + count]
    }

    #[cfg(test)]
    pub(crate) fn set_diagnostics(&mut self, issues: Arc<[Diagnostic]>) {
        self.update_diagnostic_display(
            Some(&Arc::new(DiagnosticBatch {
                revision: self.revision(),
                issues,
            })),
            false,
        );
    }

    pub(super) fn clear_revision_decorations(&mut self) {
        self.virtual_text.clear();
        if !self.diagnostics.is_empty() {
            self.diagnostics = Arc::default();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::Transaction;

    fn batch(doc: &Document, rows: &[(usize, &str)]) -> Arc<DiagnosticBatch> {
        Arc::new(DiagnosticBatch {
            revision: doc.revision(),
            issues: rows
                .iter()
                .map(|&(line, message)| {
                    let start = doc.line_start(line);
                    Diagnostic {
                        range: start..start,
                        line,
                        severity: Severity::Error,
                        message: message.into(),
                        source: None,
                    }
                })
                .collect(),
        })
    }

    fn inline(doc: &Document, line: usize) -> String {
        doc.diagnostic_virtual_text(line)
            .map(|chunk| chunk.text.as_str())
            .collect()
    }

    #[test]
    fn publishing_or_clearing_a_source_preserves_current_findings_from_the_other() {
        let mut doc = Document::from_text("first\nsecond");
        let ruff = batch(&doc, &[(1, "Ruff issue")]);
        let ty = batch(&doc, &[(0, "ty issue")]);
        doc.publish_ruff_diagnostics(ruff.clone(), false);
        doc.publish_lsp_diagnostics(Some(ty.clone()), false);
        assert_eq!(doc.diagnostics()[0].message, "ty issue");
        assert_eq!(doc.diagnostics()[1].message, "Ruff issue");
        doc.publish_ruff_diagnostics(batch(&doc, &[]), false);
        assert_eq!(doc.diagnostics().len(), 1);
        assert_eq!(doc.diagnostics()[0].message, "ty issue");
        doc.publish_ruff_diagnostics(ruff.clone(), false);
        doc.publish_lsp_diagnostics(None, false);
        assert_eq!(doc.diagnostics().len(), 1);
        assert_eq!(doc.diagnostics()[0].message, "Ruff issue");

        doc.apply(Transaction::replace(0..0, "new\n"), 0, 0)
            .unwrap();
        doc.publish_lsp_diagnostics(Some(ty), false);
        doc.publish_ruff_diagnostics(ruff, false);
        assert!(doc.diagnostics().is_empty());
        doc.publish_ruff_diagnostics(batch(&doc, &[(2, "Current issue")]), false);
        assert_eq!(doc.diagnostics().len(), 1);
        assert_eq!(doc.diagnostics()[0].message, "Current issue");
    }

    #[test]
    fn diagnostic_text_follows_right_gravity_line_anchors_and_undo() {
        let mut doc = Document::from_text("lead\r\nfirst\r\nsecond\r\n");
        let initial = batch(&doc, &[(1, "old one"), (2, "old two")]);
        doc.update_diagnostic_display(Some(&initial), false);
        let row_start = doc.line_start(1);
        doc.apply(Transaction::replace(row_start..row_start, "new\r\n"), 0, 0)
            .unwrap();
        assert_eq!(inline(&doc, 1), "");
        assert_eq!(inline(&doc, 2), "  ■ old one");
        assert_eq!(inline(&doc, 3), "  ■ old two");
        assert!(doc.diagnostics().is_empty());
        let removed = doc.line_start(2)..doc.line_start(3);
        doc.apply(Transaction::replace(removed, ""), 0, 0).unwrap();
        assert_eq!(inline(&doc, 2), "  ■ old one  ■ old two");
        doc.undo();
        assert_eq!(inline(&doc, 2), "  ■ old one");
        assert_eq!(inline(&doc, 3), "  ■ old two");
        doc.undo();
        assert_eq!(inline(&doc, 1), "  ■ old one");
        doc.redo();
        doc.redo();
        assert_eq!(inline(&doc, 2), "  ■ old one  ■ old two");
        doc.undo();
        assert_eq!(inline(&doc, 3), "  ■ old two");
    }

    #[test]
    fn fresh_diagnostic_text_waits_for_insert_exit_and_empty_replaces_pending() {
        let mut doc = Document::from_text("hello\nworld");
        let old = batch(&doc, &[(0, "old")]);
        doc.update_diagnostic_display(Some(&old), false);
        doc.apply(Transaction::replace(1..1, "x"), 0, 0).unwrap();
        let pending = batch(&doc, &[(0, "pending")]);
        doc.update_diagnostic_display(Some(&pending), true);
        assert_eq!(inline(&doc, 0), "");
        doc.update_diagnostic_display(Some(&old), true);
        doc.apply(Transaction::replace(0..0, "above\n"), 0, 0)
            .unwrap();
        doc.resume_diagnostic_display();
        assert_eq!(inline(&doc, 0), "");
        assert_eq!(inline(&doc, 1), "  ■ pending");
        assert!(doc.diagnostics().is_empty());
        let latest = batch(&doc, &[(1, "latest")]);
        doc.update_diagnostic_display(Some(&latest), true);
        let cleared = batch(&doc, &[]);
        doc.update_diagnostic_display(Some(&cleared), true);
        doc.resume_diagnostic_display();
        assert_eq!(inline(&doc, 1), "");
    }
}
