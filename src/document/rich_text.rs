//! Rich content uses UTF-8 byte ranges over its editable plain-text projection.
use super::Document;
use std::{fmt, ops::Range, sync::Arc};

pub(crate) const PLAIN_DESTINATION: &str = "This buffer accepts plain text only";

#[derive(Clone, PartialEq, Eq)]
pub struct ImageReference {
    pub label: Arc<str>,
    pub bytes: Arc<[u8]>,
    pub mime_type: Arc<str>,
    pub filename: Option<Arc<str>>,
    pub pixel_size: Option<(u32, u32)>,
}

impl fmt::Debug for ImageReference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImageReference")
            .field("label", &self.label)
            .field("byte_len", &self.bytes.len())
            .field("mime_type", &self.mime_type)
            .field("filename", &self.filename)
            .field("pixel_size", &self.pixel_size)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RichPart {
    /// The span's text is the editable Markdown snapshot. The label is for display.
    Annotation { label: Arc<str> },
    /// The span's text is the label. Pixels are owned separately and never projected as text.
    Image(ImageReference),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RichSpan {
    pub range: Range<usize>,
    pub part: RichPart,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RichText {
    text: Arc<str>,
    spans: Arc<[RichSpan]>,
}

impl RichText {
    pub fn plain(text: impl Into<Arc<str>>) -> Self {
        Self {
            text: text.into(),
            spans: Arc::default(),
        }
    }

    pub fn new(text: impl Into<Arc<str>>, spans: Vec<RichSpan>) -> Result<Self, &'static str> {
        let text = text.into();
        let mut end = 0;
        for span in &spans {
            let range = &span.range;
            if range.is_empty() || range.start < end || text.get(range.clone()).is_none() {
                return Err("Rich spans must be sorted, disjoint, nonempty UTF-8 ranges");
            }
            if let RichPart::Image(image) = &span.part
                && (image.label.chars().any(char::is_control)
                    || &text[range.clone()] != image.label.as_ref())
            {
                return Err("Image span must contain its single-line label");
            }
            end = range.end;
        }
        Ok(Self {
            text,
            spans: spans.into(),
        })
    }

    pub fn image(image: ImageReference) -> Result<Self, &'static str> {
        Self::new(
            image.label.clone(),
            vec![RichSpan {
                range: 0..image.label.len(),
                part: RichPart::Image(image),
            }],
        )
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn spans(&self) -> &[RichSpan] {
        &self.spans
    }

    pub(super) fn shared_spans(&self) -> Arc<[RichSpan]> {
        self.spans.clone()
    }

    pub fn is_rich(&self) -> bool {
        !self.spans.is_empty()
    }

    /// Partial annotation excerpts are plain text. Image labels can't be sliced up.
    pub fn slice(&self, range: Range<usize>) -> Result<Self, &'static str> {
        let text = self
            .text
            .get(range.clone())
            .ok_or("Rich slice is not a valid UTF-8 range")?;
        let spans = slice_spans(&self.spans, range)?;
        Ok(Self::with_spans(text, spans))
    }

    pub(crate) fn with_spans(text: impl Into<Arc<str>>, spans: Vec<RichSpan>) -> Self {
        Self {
            text: text.into(),
            spans: spans.into(),
        }
    }

    pub(crate) fn into_parts(self) -> (String, Arc<[RichSpan]>) {
        (self.text.to_string(), self.spans)
    }

    pub(crate) fn append_to(&self, text: &mut String, spans: &mut Vec<RichSpan>) {
        let at = text.len();
        text.push_str(self.text());
        spans.extend(self.spans().iter().map(|span| RichSpan {
            range: at + span.range.start..at + span.range.end,
            part: span.part.clone(),
        }));
    }

    pub(crate) fn repeated_with(&self, prefix: &str, suffix: &str, count: usize) -> Self {
        let mut text =
            String::with_capacity(prefix.len() + (self.text.len() + suffix.len()) * count);
        let mut spans = Vec::new();
        text.push_str(prefix);
        for _ in 0..count {
            self.append_to(&mut text, &mut spans);
            text.push_str(suffix);
        }
        Self::with_spans(text, spans)
    }

    /// A characterwise put can land in the middle of prose or carry repeated
    /// quotes back-to-back. Keep fences on their own Markdown lines without
    /// changing the captured text or discarding neighboring rich parts.
    pub(crate) fn separate_annotations(
        self,
        newline: &str,
        preceded_by_text: bool,
        followed_by_text: bool,
    ) -> Self {
        let mut breaks = Vec::new();
        let text = self.text.as_bytes();
        for span in self
            .spans
            .iter()
            .filter(|span| matches!(span.part, RichPart::Annotation { .. }))
        {
            let start = span.range.start;
            let end = span.range.end;
            if start
                .checked_sub(1)
                .map_or(preceded_by_text, |at| text[at] != b'\n')
            {
                breaks.push(start);
            }
            if text.get(end).map_or(followed_by_text, |byte| {
                *byte != b'\n' && !text[end..].starts_with(b"\r\n")
            }) && !text[..end].ends_with(b"\n")
            {
                breaks.push(end);
            }
        }
        breaks.dedup();
        if breaks.is_empty() {
            return self;
        }
        let mut output = String::new();
        let mut start = 0;
        for &at in &breaks {
            output.push_str(&self.text[start..at]);
            output.push_str(newline);
            start = at;
        }
        output.push_str(&self.text[start..]);
        let spans = self
            .spans
            .iter()
            .map(|span| RichSpan {
                range: span.range.start
                    + newline.len() * breaks.partition_point(|at| *at <= span.range.start)
                    ..span.range.end
                        + newline.len() * breaks.partition_point(|at| *at < span.range.end),
                part: span.part.clone(),
            })
            .collect();
        Self::with_spans(output, spans)
    }

    /// Logical register newlines are LF; remap spans when converting CRLF either way.
    pub(crate) fn with_newline(&self, from: &str, to: &str) -> Self {
        if from == to || !self.text.contains(from) {
            return self.clone();
        }
        let mut newlines = self.text.match_indices(from).map(|(at, _)| at).peekable();
        let mut consumed = 0;
        let mut map = |at: usize| {
            while newlines
                .peek()
                .is_some_and(|start| start + from.len() <= at)
            {
                newlines.next();
                consumed += 1;
            }
            at - consumed * from.len() + consumed * to.len()
        };
        let spans = self
            .spans()
            .iter()
            .filter_map(|span| {
                let range = map(span.range.start)..map(span.range.end);
                (!range.is_empty()).then(|| RichSpan {
                    range,
                    part: span.part.clone(),
                })
            })
            .collect();
        Self::with_spans(self.text.replace(from, to), spans)
    }
}

fn slice_spans(spans: &[RichSpan], range: Range<usize>) -> Result<Vec<RichSpan>, &'static str> {
    let mut result = Vec::new();
    if !range.is_empty() {
        for span in intersecting(spans, &range) {
            if range.start <= span.range.start && span.range.end <= range.end {
                result.push(RichSpan {
                    range: span.range.start - range.start..span.range.end - range.start,
                    part: span.part.clone(),
                });
            } else if matches!(span.part, RichPart::Image(_)) {
                return Err("Select the whole image label");
            }
        }
    }
    Ok(result)
}

fn intersecting<'a>(spans: &'a [RichSpan], range: &Range<usize>) -> &'a [RichSpan] {
    let first = spans.partition_point(|span| span.range.end <= range.start);
    let last = spans.partition_point(|span| span.range.start < range.end);
    &spans[first..last.max(first)]
}

fn check_block_row(spans: &[RichSpan], range: &Range<usize>) -> Result<(), &'static str> {
    if !range.is_empty()
        && intersecting(spans, range)
            .iter()
            .any(|span| span.range.start < range.start || range.end < span.range.end)
    {
        return Err("Block selection must include whole rich parts on each row");
    }
    Ok(())
}

fn check_splice(
    spans: &[RichSpan],
    range: &Range<usize>,
    inserting_rich: bool,
) -> Result<(), &'static str> {
    for span in intersecting(spans, range) {
        if range.start <= span.range.start && span.range.end <= range.end {
            continue;
        }
        if matches!(span.part, RichPart::Image(_)) {
            return Err("Edit the whole image label, not a fragment");
        }
        if range.start < span.range.start || range.end > span.range.end {
            return Err("Edit inside the annotation or select the whole annotation");
        }
        if inserting_rich {
            return Err("Cannot insert rich content inside an annotation");
        }
    }
    Ok(())
}

/// Move untouched spans and resize edited annotations. Leave insertions at a
/// span edge outside the span. An explicit replacement inside an annotation
/// cannot nest another rich part (the snapshot remains editable Markdown).
pub(super) fn splice_spans(
    spans: &Arc<[RichSpan]>,
    range: Range<usize>,
    inserted_len: usize,
    inserted: &[RichSpan],
) -> Result<Arc<[RichSpan]>, &'static str> {
    if inserted.is_empty()
        && (spans
            .last()
            .is_none_or(|span| span.range.end <= range.start)
            || (inserted_len == range.len() && intersecting(spans, &range).is_empty()))
    {
        return Ok(spans.clone());
    }
    check_splice(spans, &range, !inserted.is_empty())?;
    let mut next = Vec::with_capacity(spans.len() + inserted.len());
    let first = spans.partition_point(|span| span.range.end <= range.start);
    next.extend_from_slice(&spans[..first]);
    let rest = &spans[first..];
    let shift = |at| at - range.len() + inserted_len;
    next.extend(
        rest.iter()
            .take_while(|span| span.range.start < range.end)
            .filter(|span| span.range.start < range.start || range.end < span.range.end)
            .map(|span| RichSpan {
                range: span.range.start..shift(span.range.end),
                part: span.part.clone(),
            }),
    );
    next.extend(inserted.iter().map(|span| RichSpan {
        range: range.start + span.range.start..range.start + span.range.end,
        part: span.part.clone(),
    }));
    next.extend(
        rest.iter()
            .skip_while(|span| span.range.start < range.end)
            .map(|span| RichSpan {
                range: shift(span.range.start)..shift(span.range.end),
                part: span.part.clone(),
            }),
    );
    Ok(next.into())
}

impl Document {
    pub fn accepts_rich_text(&self) -> bool {
        self.is_pi_draft()
    }

    pub fn rich_spans(&self) -> &[RichSpan] {
        &self.history[self.current].rich_spans
    }

    pub fn rich_span_at(&self, byte: usize) -> Option<&RichSpan> {
        let spans = self.rich_spans();
        spans
            .get(spans.partition_point(|span| span.range.end <= byte))
            .filter(|span| span.range.contains(&byte))
    }

    pub fn rich_content(&self) -> RichText {
        RichText {
            text: self.text.to_string().into(),
            spans: self.history[self.current].rich_spans.clone(),
        }
    }

    pub fn rich_slice(&self, range: Range<usize>) -> Result<RichText, &'static str> {
        if range.start > range.end
            || range.end > self.len()
            || !self.text.is_char_boundary(range.start)
            || !self.text.is_char_boundary(range.end)
        {
            return Err("Rich slice is not a valid UTF-8 range");
        }
        let spans = slice_spans(self.rich_spans(), range.clone())?;
        Ok(RichText::with_spans(self.slice(range), spans))
    }

    /// Contiguous editor selections touching a closed rich part include it whole.
    pub(crate) fn include_rich_atoms(&self, mut range: Range<usize>) -> Range<usize> {
        if !range.is_empty() {
            for span in intersecting(self.rich_spans(), &range) {
                range.start = range.start.min(span.range.start);
                range.end = range.end.max(span.range.end);
            }
        }
        range
    }

    pub(crate) fn image_edge(&self, at: usize, before: bool) -> usize {
        self.rich_span_at(at)
            .filter(|span| span.range.start < at && matches!(span.part, RichPart::Image(_)))
            .map_or(at, |span| {
                if before {
                    span.range.start
                } else {
                    span.range.end
                }
            })
    }

    pub(crate) fn check_rich_splice(
        &self,
        range: &Range<usize>,
        inserting_rich: bool,
    ) -> Result<(), &'static str> {
        check_splice(self.rich_spans(), range, inserting_rich)
    }

    pub(crate) fn block_row_rich_slice(
        &self,
        range: Range<usize>,
    ) -> Result<RichText, &'static str> {
        check_block_row(self.rich_spans(), &range)?;
        let content = self.rich_slice(range)?;
        if content.is_rich() && content.text().contains('\n') {
            return Err("Cannot copy a multiline annotation as a block row");
        }
        Ok(content)
    }
}
