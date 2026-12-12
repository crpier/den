//! Logical rows over rich source annotations. The document's byte space stays
//! unchanged: a collapsed row covers the actual Markdown span, not its label.
use std::ops::Range;

use super::{Document, RichPart, RichSpan};

#[derive(Clone, Debug)]
pub(super) struct Row {
    pub(super) range: Range<usize>,
    annotation: Option<usize>,
}

pub(super) fn project(text: &crop::Rope, spans: &[RichSpan]) -> Vec<Row> {
    let mut annotations = spans
        .iter()
        .enumerate()
        .filter(|(_, span)| matches!(span.part, RichPart::Annotation { .. }))
        .peekable();
    if annotations.peek().is_none() {
        return Vec::new();
    }
    let mut rows = Vec::new();
    let mut from = 0;
    while let Some((index, span)) = annotations.next() {
        plain_rows(text, from..span.range.start, &mut rows);
        rows.push(Row {
            range: span.range.clone(),
            annotation: Some(index),
        });
        from = span.range.end;
        // A real newline immediately after the fold already separates the rows.
        let next = annotations
            .peek()
            .map_or(text.byte_len(), |(_, span)| span.range.start);
        if from < next && text.byte(from) == b'\n' {
            from += 1;
        } else if from + 1 < next && text.byte(from) == b'\r' && text.byte(from + 1) == b'\n' {
            from += 2;
        }
    }
    plain_rows(text, from..text.byte_len(), &mut rows);
    if text.byte(text.byte_len() - 1) == b'\n' {
        rows.push(Row {
            range: text.byte_len()..text.byte_len(),
            annotation: None,
        });
    }
    rows
}

fn plain_rows(text: &crop::Rope, range: Range<usize>, rows: &mut Vec<Row>) {
    let mut start = range.start;
    for (offset, byte) in text.byte_slice(range.clone()).bytes().enumerate() {
        if byte == b'\n' {
            let end = range.start + offset;
            let cr = end > start && text.byte(end - 1) == b'\r';
            rows.push(Row {
                range: start..end - usize::from(cr),
                annotation: None,
            });
            start = end + 1;
        }
    }
    if start < range.end {
        rows.push(Row {
            range: start..range.end,
            annotation: None,
        });
    }
}

impl Document {
    pub(super) fn annotation_rows(&self) -> &[Row] {
        &self.history[self.current].annotation_rows
    }

    pub(crate) fn annotation_on_line(&self, line: usize) -> Option<&RichSpan> {
        let index = self.annotation_rows().get(line)?.annotation?;
        self.rich_spans().get(index)
    }

    pub(crate) fn annotation_at(&self, offset: usize) -> Option<&RichSpan> {
        let spans = self.rich_spans();
        let span = spans.get(spans.partition_point(|span| span.range.end <= offset))?;
        (matches!(span.part, RichPart::Annotation { .. }) && span.range.contains(&offset))
            .then_some(span)
    }
}
