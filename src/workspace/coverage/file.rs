use std::ops::Range;

use crop::Rope;
use serde::{Deserialize, Serialize};

use super::{Document, DocumentId, ScannedFile, diff};

const MAX_RUNS: usize = 4096;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) struct Stamp {
    pub document: DocumentId,
    pub revision: u64,
}

impl Stamp {
    pub fn new(document: DocumentId, doc: &Document) -> Self {
        Self {
            document,
            revision: doc.revision(),
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct FileCoverage {
    lines: usize,
    visits: Vec<Range<usize>>,
    digest: Option<[u8; 32]>,
    rows: Option<diff::Rows>,
    #[serde(default)]
    hunk_ends: Vec<usize>,
    #[serde(skip)]
    pub(super) stamp: Option<Stamp>,
    #[serde(skip)]
    text: Option<Rope>,
}

impl FileCoverage {
    pub(super) const UNSEEN: Self = Self {
        lines: 0,
        visits: Vec::new(),
        digest: None,
        rows: None,
        hunk_ends: Vec::new(),
        stamp: None,
        text: None,
    };

    pub(super) fn source(snapshot: ScannedFile) -> Self {
        Self {
            lines: snapshot.lines,
            digest: Some(snapshot.digest),
            ..Self::UNSEEN
        }
    }

    pub(super) fn diff(rows: diff::Rows, hunk_ends: Vec<usize>) -> Self {
        Self {
            lines: rows.len(),
            rows: Some(rows),
            hunk_ends,
            ..Self::UNSEEN
        }
    }

    pub(super) fn rows(&self) -> Option<&diff::Rows> {
        self.rows.as_ref()
    }

    pub(crate) fn seen(&self, line: usize) -> bool {
        let index = self.visits.partition_point(|visit| visit.end <= line);
        self.visits
            .get(index)
            .is_some_and(|visit| visit.contains(&line))
    }

    pub(crate) fn counts(&self) -> (usize, usize) {
        (self.visits.iter().map(Range::len).sum(), self.lines)
    }

    pub(super) fn has_visits(&self) -> bool {
        !self.visits.is_empty()
    }

    pub(super) fn complete(&self) -> bool {
        self.lines != 0 && matches!(self.visits.as_slice(), [visit] if *visit == (0..self.lines))
    }

    pub(super) fn unseen(&self) -> impl Iterator<Item = Range<usize>> + '_ {
        let boundaries = self.visits.iter().map(|visit| (visit.start, visit.end));
        boundaries
            .chain(std::iter::once((self.lines, self.lines)))
            .scan(0, |start, (end, next)| {
                Some(std::mem::replace(start, next)..end)
            })
            .filter(|range| !range.is_empty())
            .flat_map(|range| {
                // Adjacent patch ordinals from different hunks aren't one
                // continuous region: there may be pages of context between.
                let mut start = range.start;
                let end = range.end;
                let first = self
                    .hunk_ends
                    .partition_point(|&boundary| boundary <= start);
                self.hunk_ends[first..]
                    .iter()
                    .copied()
                    .take_while(move |&boundary| boundary < end)
                    .chain(std::iter::once(end))
                    .map(move |end| std::mem::replace(&mut start, end)..end)
            })
    }

    pub(super) fn clear(&mut self) {
        self.visits.clear();
    }

    pub(super) fn set_seen(&mut self, lines: Range<usize>, seen: bool) -> bool {
        let mut lines = lines.start..lines.end.min(self.lines);
        if lines.is_empty() {
            return false;
        }
        if seen {
            let start = self.visits.partition_point(|visit| visit.end < lines.start);
            let end = self
                .visits
                .partition_point(|visit| visit.start <= lines.end);
            if end == start + 1 {
                let visit = &self.visits[start];
                if visit.start <= lines.start && visit.end >= lines.end {
                    return false;
                }
            }
            for visit in &self.visits[start..end] {
                lines.start = lines.start.min(visit.start);
                lines.end = lines.end.max(visit.end);
            }
            self.visits.splice(start..end, [lines]);
        } else {
            let start = self
                .visits
                .partition_point(|visit| visit.end <= lines.start);
            let end = self.visits.partition_point(|visit| visit.start < lines.end);
            if start == end {
                return false;
            }
            let first = self.visits[start].start..lines.start;
            let last = lines.end..self.visits[end - 1].end;
            self.visits.splice(
                start..end,
                [first, last].into_iter().filter(|part| !part.is_empty()),
            );
        }
        // If a pathological edit fragments coverage, forget rather than credit.
        self.visits.truncate(MAX_RUNS);
        true
    }

    pub(super) fn carry_diff(&mut self, old: &Self) {
        if old.has_visits()
            && let Some((before, after)) = old.rows().zip(self.rows())
        {
            self.mark_rows(
                diff::remap(before, after)
                    .into_iter()
                    .filter_map(|(from, to)| old.seen(from).then_some(to)),
            );
        }
    }

    pub(super) fn mark_rows(&mut self, rows: impl IntoIterator<Item = usize>) -> bool {
        let mut rows: Vec<_> = rows.into_iter().collect();
        rows.sort_unstable();
        let mut changed = false;
        let mut rows = rows.into_iter().peekable();
        while let Some(first) = rows.next() {
            let mut last = first;
            while let Some(next) = rows.next_if(|next| *next <= last + 1) {
                last = next;
            }
            changed |= self.set_seen(first..last + 1, true);
        }
        changed
    }

    pub(super) fn reconcile_source(&mut self, snapshot: ScannedFile) -> bool {
        if self.digest == Some(snapshot.digest) && self.lines == snapshot.lines {
            return false;
        }
        *self = Self::source(snapshot);
        true
    }

    pub(super) fn park(&mut self) {
        self.stamp = None;
        self.text = None;
    }

    pub(super) fn sync(
        &mut self,
        stamp: Stamp,
        document: &Document,
        digest: impl FnOnce() -> [u8; 32],
    ) -> bool {
        if self.stamp == Some(stamp) {
            return false;
        }
        let previous = self.stamp.replace(stamp);
        let previous_digest = self.digest.replace(digest());
        let old_lines = std::mem::replace(&mut self.lines, document.line_count());
        let old_text = self.text.replace(document.snapshot());
        let same_bytes = previous_digest == self.digest && old_lines == self.lines;
        let same_document = previous.is_some_and(|old| old.document == stamp.document);
        if same_bytes && (!same_document || !self.has_visits()) {
            return false;
        }
        let visits = std::mem::take(&mut self.visits);
        if visits.is_empty() {
            return true;
        }
        // A parked or restored file can resume only on an exact digest match.
        // A loaded file can also keep visits to complete, untouched lines.
        let Some((text, edits)) = old_text.zip(
            previous
                .filter(|old| old.document == stamp.document)
                .and_then(|old| document.edits_since(old.revision)),
        ) else {
            return true;
        };
        let mut spans: Vec<_> = visits
            .into_iter()
            .map(|visit| {
                let start = text.byte_of_line(visit.start);
                // A virtual EOF byte anchors the empty editable final line.
                let end = if visit.end == old_lines {
                    text.byte_len() + 1
                } else {
                    text.byte_of_line(visit.end)
                };
                (start, start..end)
            })
            .collect();
        for edit in edits {
            let after = edit.start + edit.removed;
            let mut next = Vec::with_capacity(spans.len() + 1);
            for (origin, span) in spans {
                if span.start < edit.start {
                    next.push((origin, span.start..span.end.min(edit.start)));
                }
                if span.end > after {
                    let shift = |at: usize| at - edit.removed + edit.inserted;
                    let first = span.start.max(after);
                    next.push((origin + (first - span.start), shift(first)..shift(span.end)));
                }
            }
            spans = next;
        }
        for (origin, span) in spans {
            let mut start = document.line_of(span.start);
            // Deleting a prefix may make a suffix look like a complete line.
            // Require a line boundary in both snapshots.
            if document.line_start(start) != span.start
                || (origin != 0 && text.byte(origin - 1) != b'\n')
            {
                start += 1;
            }
            let end = if span.end > document.len() {
                document.line_count()
            } else {
                document.line_of(span.end)
            };
            self.set_seen(start..end, true);
        }
        true
    }

    pub(super) fn valid(&self) -> bool {
        self.visits.len() <= MAX_RUNS
            && self
                .visits
                .iter()
                .all(|r| r.start < r.end && r.end <= self.lines)
            && self
                .visits
                .windows(2)
                .all(|pair| pair[0].end < pair[1].start)
            && match &self.rows {
                Some(rows) => {
                    self.digest.is_none()
                        && rows.len() == self.lines
                        && self.hunk_ends.last().is_none_or(|&end| end == self.lines)
                        && self.hunk_ends.first().is_none_or(|&end| end > 0)
                        && self.hunk_ends.windows(2).all(|pair| pair[0] < pair[1])
                }
                None => {
                    self.hunk_ends.is_empty()
                        && self.digest.is_some()
                        && self.lines > 0
                        && self.lines <= super::MAX_LINES
                }
            }
    }
}
