//! CommonMark projection for a read-only document. Byte ranges address the
//! projected UTF-8 text, never the source file.
use std::{
    borrow::Cow,
    collections::HashMap,
    fs::File,
    io::{self, Read},
    ops::Range,
    path::{Path, PathBuf},
};

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use std::sync::Arc;

use crate::syntax::FenceLanguage;

const MAX_HIGHLIGHTED_FENCES: usize = 128;
use rustix::fs::{Mode, OFlags};

use super::Document;

pub(crate) mod motion;
mod pandoc;
mod picture;
mod table;
pub(crate) use picture::Picture;

const MAX_SOURCE_BYTES: usize = 512 * 1024;
const MAX_RENDERED_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Mark {
    Heading = 1,
    Strong = 2,
    Emphasis = 4,
    Code = 8,
    Link = 16,
    Quote = 32,
    PiUser = 64,
    PiAssistant = 128,
}

pub(crate) const PI_USER_HEADING: &str = "## ━━ You";
pub(crate) const PI_ASSISTANT_HEADING: &str = "## ━━ Pi";

#[derive(Debug, Default)]
struct Projection {
    text: String,
    spans: Vec<(Range<usize>, u8)>,
    style: u8,
    images: Vec<(Range<usize>, String, MediaKind)>,
    paragraph_separators: Vec<usize>,
    last_break: Range<usize>,
    verbatim: Vec<Range<usize>>,
    fences: Vec<CodeFence>,
    pi_blocks: Vec<(Range<usize>, PiBlock)>,
    pi_hidden_messages: HashMap<u64, usize>,
    pi_entries: Vec<PiEntry>,
    pi_details: HashMap<u64, PiToolDetail>,
    pi_tones: Vec<(Range<usize>, PiTone)>,
    pi_tool_layout: u64,
    links: Vec<(Range<usize>, String)>,
    tables: Vec<MarkdownTable>,
    anchors: HashMap<String, usize>,
    headings: Vec<(Range<usize>, MarkdownHeading)>,
    // (source bytes, projected byte on the contributed row).
    origins: Vec<(Range<usize>, usize)>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Source {
    Local(PathBuf),
    Web(url::Url),
    Nest,
    Pi,
}

impl Source {
    pub(crate) fn matches(&self, document: &Document) -> bool {
        match self {
            Self::Local(path) => document.path() == Some(path),
            Self::Web(url) => document.web_url() == Some(url),
            Self::Nest | Self::Pi => false,
        }
    }
}

#[derive(Debug, PartialEq)]
pub(crate) struct RenderedMarkdown {
    pub(crate) source: Source,
    pub(crate) snapshot: Option<Arc<MarkdownSnapshot>>,
    pub(crate) fences: Arc<[CodeFence]>,
    pub(crate) pi_folds: Vec<(usize, u64)>,
    pub(crate) pi_blocks: Vec<(usize, PiBlock)>,
    // Ends align with the block starts, but exclude generated separators.
    pi_block_ends: Vec<usize>,
    pi_hidden_messages: HashMap<u64, usize>,
    pub(crate) pi_entries: Vec<PiEntry>,
    pub(crate) pi_details: HashMap<u64, PiToolDetail>,
    pub(crate) pi_tool_layout: u64,
    pi_tones: Vec<(Range<usize>, PiTone)>,
    spans: Vec<(Range<usize>, u8)>,
    verbatim: Vec<Range<usize>>,
    links: Vec<(Range<usize>, String)>,
    tables: Vec<MarkdownTable>,
    anchors: HashMap<String, usize>,
    pub(crate) headings: Vec<MarkdownHeading>,
    pub(crate) images: Vec<MarkdownImage>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PiBlock {
    Message(u64),
    Body(u64, usize),
    Metrics(u64),
    Thinking(u64),
    Compaction(u64),
    Error(u64),
    Tool { key: u64, turn: u64, foldable: bool },
    Summary(u64),
    HistoryHeading,
    HistoryBoundary,
    HistoryFooter,
}

impl PiBlock {
    fn fold(self) -> Option<u64> {
        match self {
            Self::Tool {
                key,
                foldable: true,
                ..
            }
            | Self::Summary(key)
            | Self::Thinking(key)
            | Self::Compaction(key) => Some(key),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PiEntryKind {
    User,
    Assistant,
    Tool,
    Error,
    Compaction,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PiEntry {
    pub(crate) offset: usize,
    pub(crate) key: u64,
    pub(crate) kind: PiEntryKind,
    pub(crate) native_id: Option<Arc<str>>,
    pub(crate) prompt_fingerprint: Option<[u8; 32]>,
    // Visible body runs in this projection, excluding synthetic rows.
    body: Vec<Range<usize>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PiToolDetail {
    pub(crate) path: Option<Arc<str>>,
    pub(crate) result: Option<PiToolResult>,
    pub(crate) diff: Option<PiToolDiff>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PiToolDiff {
    pub(crate) text: Arc<str>,
    pub(crate) partial: bool,
    pub(crate) clipped: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PiToolResult {
    pub(crate) text: Arc<str>,
    pub(crate) partial: bool,
    pub(crate) error: bool,
    pub(crate) den_clipped: bool,
    pub(crate) pi_clipped: bool,
    pub(crate) non_text: bool,
}

impl PiToolResult {
    pub(crate) fn notices(&self) -> impl Iterator<Item = &'static str> {
        [
            self.partial.then_some("Partial output from Pi."),
            self.pi_clipped
                .then_some("Pi clipped this result before sending it to Den."),
            self.den_clipped
                .then_some("Result clipped by Den's size limit."),
            self.non_text.then_some("Non-text result content omitted."),
        ]
        .into_iter()
        .flatten()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PiTone {
    #[default]
    Plain,
    Tool,
    Path,
    Field,
    Live,
    Notice,
    Success,
    Trouble,
    Muted,
    Thinking,
    Compaction,
    Addition,
    Deletion,
}

impl PiTone {
    pub(super) fn at(spans: &[(Range<usize>, Self)], offset: usize) -> Self {
        spans
            .get(spans.partition_point(|(range, _)| range.end <= offset))
            .filter(|(range, _)| range.contains(&offset))
            .map_or(Self::Plain, |(_, tone)| *tone)
    }
}

pub(crate) enum PiFragment<'a> {
    Markdown(&'a str),
    MessageBody {
        key: u64,
        text: &'a str,
        literal: bool,
    },
    Line(Vec<(Cow<'a, str>, PiTone)>),
    Literal(Cow<'a, str>, Option<FenceLanguage>, PiTone),
}

#[derive(Default)]
pub(crate) struct PiSection<'a> {
    pub(crate) block: Option<PiBlock>,
    pub(crate) entries: Vec<(u64, PiEntryKind, Option<Arc<str>>)>,
    pub(crate) fragments: Vec<PiFragment<'a>>,
    pub(crate) detail: Option<PiToolDetail>,
    // Assistant headings elided by this summary, for caret remapping.
    pub(crate) hidden_messages: Vec<u64>,
}

impl<'a> PiSection<'a> {
    pub(crate) fn message_body(&mut self, key: u64, text: &'a str) {
        self.fragments.push(PiFragment::MessageBody {
            key,
            text,
            literal: false,
        });
    }

    pub(crate) fn line(&mut self, text: impl Into<Cow<'a, str>>, tone: PiTone) {
        self.fragments
            .push(PiFragment::Line(vec![(text.into(), tone)]));
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct MarkdownSnapshot {
    pub(crate) text: crop::Rope,
    // Sorted unique (source line, rendered logical line) pairs. Several
    // source lines can contribute to one row, e.g. a soft-broken paragraph.
    pub(crate) rows: Vec<(usize, usize)>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct CodeFence {
    pub(crate) range: Range<usize>,
    pub(crate) language: FenceLanguage,
}

#[derive(Debug, PartialEq)]
pub(crate) struct MarkdownTable {
    pub(crate) range: Range<usize>,
    pub(crate) widths: Vec<usize>,
    pub(crate) alignments: Vec<pulldown_cmark::Alignment>,
    pub(crate) lines: Vec<MarkdownTableLine>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct MarkdownTableLine {
    pub(crate) start: usize,
    // None is the decorative rule immediately below the header.
    pub(crate) cells: Option<Vec<MarkdownTableCell>>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct MarkdownTableCell {
    pub(crate) area_start: usize,
    pub(crate) text: Range<usize>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct MarkdownHeading {
    pub(crate) range: Range<usize>,
    pub(crate) level: u8,
    pub(crate) title: String,
    parent: Option<usize>,
}

fn link_headings(mut headings: Vec<MarkdownHeading>) -> Vec<MarkdownHeading> {
    headings.sort_by_key(|heading| heading.range.start);
    let mut ancestors: Vec<(u8, usize)> = Vec::new();
    for (index, heading) in headings.iter_mut().enumerate() {
        while ancestors
            .last()
            .is_some_and(|&(level, _)| level >= heading.level)
        {
            ancestors.pop();
        }
        heading.parent = ancestors.last().map(|&(_, parent)| parent);
        ancestors.push((heading.level, index));
    }
    headings
}

pub(crate) fn heading_trail(headings: &[MarkdownHeading], cursor: usize) -> Vec<&MarkdownHeading> {
    let last = headings.partition_point(|heading| heading.range.start <= cursor);
    let mut next = last.checked_sub(1);
    let mut trail = Vec::new();
    while let Some(index) = next {
        let heading = &headings[index];
        trail.push(heading);
        next = heading.parent;
    }
    trail.reverse();
    trail
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct MarkdownImage {
    pub(crate) range: Range<usize>,
    pub(crate) kind: MediaKind,
    pub(crate) paused: bool,
    pub(crate) standalone: bool,
    pub(crate) picture: Option<Picture>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MediaKind {
    Image,
    Video,
}

impl RenderedMarkdown {
    pub(crate) fn toggle_video(&mut self, line_start: usize) -> Option<&'static str> {
        let index = self
            .images
            .partition_point(|image| image.range.start < line_start);
        let video = self.images.get_mut(index)?;
        if video.range.start != line_start || video.kind != MediaKind::Video {
            return None;
        }
        if video.picture.is_none() {
            return Some("Video unavailable (requires a short local clip and compatible ffmpeg)");
        }
        video.paused = !video.paused;
        Some(if video.paused {
            "Video paused"
        } else {
            "Video playing (muted)"
        })
    }

    pub(crate) fn link_at(&self, offset: usize) -> Option<&str> {
        let (range, target) = self
            .links
            .get(self.links.partition_point(|(range, _)| range.end <= offset))?;
        range.contains(&offset).then_some(target)
    }

    pub(crate) fn image_at_row(&self, offset: usize) -> Option<&MarkdownImage> {
        let image = self.images.get(
            self.images
                .partition_point(|image| image.range.start < offset),
        )?;
        (image.standalone && image.range.start == offset).then_some(image)
    }

    pub(crate) fn anchor(&self, id: &str) -> Option<usize> {
        self.anchors.get(id).copied()
    }

    pub(crate) fn table_at(&self, offset: usize) -> Option<&MarkdownTable> {
        self.tables
            .get(
                self.tables
                    .partition_point(|table| table.range.end <= offset),
            )
            .filter(|table| table.range.contains(&offset))
    }

    pub(crate) fn verbatim_at(&self, offset: usize) -> bool {
        self.verbatim
            .get(self.verbatim.partition_point(|range| range.end <= offset))
            .is_some_and(|range| range.contains(&offset))
    }

    pub(crate) fn pi_block_at(&self, offset: usize) -> Option<PiBlock> {
        let index = self
            .pi_blocks
            .partition_point(|&(start, _)| start <= offset)
            .checked_sub(1)?;
        (offset < self.pi_block_ends[index]).then_some(self.pi_blocks[index].1)
    }

    pub(crate) fn pi_passages(&self) -> impl Iterator<Item = (&PiEntry, &[Range<usize>])> {
        self.pi_entries.iter().filter_map(|entry| {
            match entry.kind {
                PiEntryKind::User => {}
                PiEntryKind::Assistant if !entry.body.is_empty() => {}
                _ => return None,
            }
            Some((entry, entry.body.as_slice()))
        })
    }

    pub(crate) fn pi_summary_for_hidden_message(&self, key: u64) -> Option<usize> {
        self.pi_hidden_messages.get(&key).copied()
    }

    pub(crate) fn pi_tone_at(&self, offset: usize) -> PiTone {
        PiTone::at(&self.pi_tones, offset)
    }

    pub(crate) fn marks_at(&self, offset: usize) -> u8 {
        self.spans
            .get(self.spans.partition_point(|(span, _)| span.end <= offset))
            .filter(|(span, _)| span.contains(&offset))
            .map_or(0, |(_, style)| *style)
    }
}

pub(crate) fn supported(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| matches!(ext, "md" | "markdown"))
}

pub(crate) fn read(path: PathBuf) -> io::Result<Document> {
    // An external replacement with a FIFO must not block the reader.
    let fd = rustix::fs::open(
        &path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOFOLLOW,
        Mode::empty(),
    )?;
    let file = File::from(fd);
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("Markdown source is not a regular file"));
    }
    let mut saved = String::new();
    file.take(MAX_SOURCE_BYTES as u64 + 1)
        .read_to_string(&mut saved)?;
    if saved.len() > MAX_SOURCE_BYTES {
        return Err(io::Error::other("Markdown source exceeds 512 KiB"));
    }
    render(&saved, Source::Local(path))
}

pub(crate) fn render_local(text: crop::Rope, path: PathBuf) -> io::Result<Document> {
    if text.byte_len() > MAX_SOURCE_BYTES {
        return Err(io::Error::other("Markdown source exceeds 512 KiB"));
    }
    render(&text.to_string(), Source::Local(path))
}

fn render(text: &str, source: Source) -> io::Result<Document> {
    let checkout_root = match &source {
        Source::Local(path) => path.parent().and_then(crate::project_path::checkout),
        _ => None,
    };
    let projection = project_with_origins(text, true)?;
    let snapshot = Arc::new(projection.source_snapshot(text));
    let mut document = render_projection(projection, source, Some(snapshot));
    document.checkout_root = checkout_root;
    Ok(document)
}

pub(crate) fn render_web(document: &Document, url: url::Url) -> io::Result<Document> {
    let source = document.snapshot();
    if source.byte_len() > MAX_SOURCE_BYTES {
        return Err(io::Error::other("Markdown source exceeds 512 KiB"));
    }
    let mut rendered = render(&source.to_string(), Source::Web(url))?;
    rendered.web_fetched_at = document.web_fetched_at;
    Ok(rendered)
}

/// Use the same headings and labels as the reader, but keep the parser's
/// source offsets. Projection alone never opens media or reads from disk.
pub(super) fn source_headings(document: &Document) -> io::Result<Vec<MarkdownHeading>> {
    let source = document.snapshot();
    if source.byte_len() > MAX_SOURCE_BYTES {
        return Err(io::Error::other("Markdown source exceeds 512 KiB"));
    }
    source_headings_in(&source.to_string())
}

pub(crate) fn source_headings_in(source: &str) -> io::Result<Vec<MarkdownHeading>> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err(io::Error::other("Markdown source exceeds 512 KiB"));
    }
    Ok(link_headings(
        project(source)?
            .headings
            .into_iter()
            .map(|(range, heading)| MarkdownHeading { range, ..heading })
            .collect(),
    ))
}

pub(crate) fn render_conversation<'a>(
    sections: impl IntoIterator<Item = &'a str>,
) -> io::Result<Document> {
    render_pi_sections(sections.into_iter().map(|text| (None, text)), 0)
}

pub(crate) fn render_pi_sections<'a>(
    sections: impl IntoIterator<Item = (Option<PiBlock>, &'a str)>,
    tool_layout: u64,
) -> io::Result<Document> {
    render_pi_transcript(
        sections.into_iter().map(|(block, text)| PiSection {
            block,
            fragments: vec![PiFragment::Markdown(text)],
            ..PiSection::default()
        }),
        tool_layout,
    )
}

pub(crate) fn render_nest<'a>(sections: impl IntoIterator<Item = &'a str>) -> io::Result<Document> {
    let mut output = Projection::default();
    let mut heading_counts = HashMap::new();
    for section in sections {
        output.break_at(true);
        output.agent_markdown(section, &mut heading_counts)?;
    }
    Ok(render_projection(output.finish(), Source::Nest, None))
}

pub(crate) fn render_pi_transcript<'a>(
    sections: impl IntoIterator<Item = PiSection<'a>>,
    pi_tool_layout: u64,
) -> io::Result<Document> {
    let mut output = Projection {
        pi_tool_layout,
        ..Projection::default()
    };
    let mut heading_counts = HashMap::new();
    let mut previous_compact = false;
    let mut bodies: HashMap<u64, Vec<Range<usize>>> = HashMap::new();
    for PiSection {
        block,
        entries,
        fragments,
        detail,
        hidden_messages,
    } in sections
    {
        let compact = fragments.len() == 1
            && matches!(block, Some(PiBlock::Tool { .. } | PiBlock::Summary(_)));
        output.break_at(!(previous_compact && compact));
        previous_compact = compact;
        let start = output.text.len();
        let mut previous_body = None;
        for fragment in fragments {
            output.break_at(matches!(
                fragment,
                PiFragment::Markdown(_) | PiFragment::MessageBody { literal: false, .. }
            ));
            let start = output.text.len();
            let body = match fragment {
                PiFragment::Markdown(text) => {
                    output.agent_markdown(text, &mut heading_counts)?;
                    None
                }
                PiFragment::MessageBody { key, text, literal } => {
                    if literal {
                        output.pi_literal(text, None, PiTone::Plain);
                    } else {
                        output.agent_markdown(text, &mut heading_counts)?;
                    }
                    Some(key)
                }
                PiFragment::Line(parts) => {
                    for (text, tone) in parts {
                        output.pi_text(&text, tone);
                    }
                    None
                }
                PiFragment::Literal(text, language, tone) => {
                    output.pi_literal(&text, language, tone);
                    None
                }
            };
            if output.text.len() > MAX_RENDERED_BYTES {
                return Err(io::Error::other(
                    "Pi transcript exceeds the rendering limit",
                ));
            }
            let end = output.content_end();
            if previous_body != body {
                previous_body = None;
            }
            if let Some(key) = body
                && start < end
                && !output.text[start..end].trim().is_empty()
            {
                let ranges = bodies.entry(key).or_default();
                if previous_body == body
                    && let Some(last) = ranges.last_mut()
                {
                    last.end = end;
                } else {
                    ranges.push(start..end);
                }
                previous_body = body;
            }
        }
        let end = output.content_end();
        if start < end {
            if let Some(block) = block {
                output.pi_blocks.push((start..end, block));
                output
                    .pi_hidden_messages
                    .extend(hidden_messages.into_iter().map(|key| (key, start)));
                if let (PiBlock::Tool { key, .. }, Some(detail)) = (block, detail) {
                    output.pi_details.insert(key, detail);
                }
            }
            output
                .pi_entries
                .extend(entries.into_iter().map(|(key, kind, native_id)| PiEntry {
                    offset: start,
                    key,
                    kind,
                    native_id,
                    prompt_fingerprint: None,
                    body: Vec::new(),
                }));
        }
    }
    for entry in &mut output.pi_entries {
        entry.body = bodies.remove(&entry.key).unwrap_or_default();
    }
    Ok(render_projection(output.finish(), Source::Pi, None))
}

fn render_projection(
    projection: Projection,
    source: Source,
    snapshot: Option<Arc<MarkdownSnapshot>>,
) -> Document {
    let Projection {
        text,
        spans,
        images,
        verbatim,
        fences,
        pi_blocks,
        pi_hidden_messages,
        pi_entries,
        pi_details,
        pi_tones,
        pi_tool_layout,
        links,
        tables,
        anchors,
        headings,
        ..
    } = projection;
    let mut remaining = picture::TOTAL_PNG_BYTES;
    let mut attempts = 0;
    let mut videos = 0;
    let images = images
        .into_iter()
        .map(|(range, reference, kind)| {
            let standalone = (range.start == 0 || text.as_bytes()[range.start - 1] == b'\n')
                && (range.end == text.len() || text.as_bytes().get(range.end) == Some(&b'\n'));
            let video = kind == MediaKind::Video;
            let picture = if attempts < picture::MAX_IMAGES
                && (!video || (standalone && videos < 2))
                && let Source::Local(path) = &source
            {
                picture::local_media(path, &reference, video).and_then(|name| {
                    attempts += 1;
                    let pic = if video {
                        videos += 1;
                        picture::load_video(&name, remaining)
                    } else {
                        picture::load(&name, remaining, standalone)
                    }?;
                    remaining -= pic.bytes();
                    Some(pic)
                })
            } else {
                None
            };
            MarkdownImage {
                range,
                kind,
                paused: false,
                standalone,
                picture,
            }
        })
        .collect();
    let (pi_blocks, pi_block_ends): (Vec<_>, Vec<_>) = pi_blocks
        .into_iter()
        .map(|(range, block)| ((range.start, block), range.end.min(text.len())))
        .unzip();
    let mut document = Document::from_text(&text);
    document.rendered_markdown = Some(RenderedMarkdown {
        source,
        snapshot,
        fences: fences.into(),
        pi_folds: pi_blocks
            .iter()
            .filter_map(|&(at, block)| Some((at, block.fold()?)))
            .collect(),
        pi_blocks,
        pi_block_ends,
        pi_hidden_messages,
        pi_entries,
        pi_details,
        pi_tones,
        pi_tool_layout,
        spans,
        verbatim,
        links,
        tables,
        anchors,
        headings: link_headings(headings.into_iter().map(|(_, heading)| heading).collect()),
        images,
    });
    document
}

impl Projection {
    fn agent_markdown(
        &mut self,
        section: &str,
        heading_counts: &mut HashMap<String, usize>,
    ) -> io::Result<()> {
        // An unfinished fence or HTML block cannot affect another message.
        let first_heading = self.headings.len();
        let first_span = self.spans.len();
        project_section(section, self, heading_counts, false)?;
        let mark = match section.lines().next() {
            Some(PI_USER_HEADING) => Some(Mark::PiUser),
            Some(PI_ASSISTANT_HEADING) => Some(Mark::PiAssistant),
            _ => None,
        };
        if let Some(mark) = mark
            && let Some((_, heading)) = self.headings.get(first_heading)
        {
            for (range, style) in &mut self.spans[first_span..] {
                if range.start >= heading.range.end {
                    break;
                }
                if heading.range.contains(&range.start) {
                    *style |= mark as u8;
                }
            }
        }
        Ok(())
    }

    fn content_end(&self) -> usize {
        if self.last_break.end == self.text.len() {
            self.last_break.start
        } else {
            self.text.len()
        }
    }

    fn pi_literal(&mut self, text: &str, language: Option<FenceLanguage>, tone: PiTone) {
        let start = self.text.len();
        self.pi_text(text, tone);
        let range = start..self.text.len();
        if !range.is_empty() {
            self.verbatim.push(range.clone());
            if let Some(language) = language
                && self.fences.len() < MAX_HIGHLIGHTED_FENCES
            {
                self.fences.push(CodeFence { range, language });
            }
        }
    }

    fn pi_text(&mut self, text: &str, tone: PiTone) {
        let start = self.text.len();
        self.write(text);
        if start < self.text.len() && tone != PiTone::Plain {
            self.pi_tones.push((start..self.text.len(), tone));
        }
    }

    fn source_snapshot(&self, source: &str) -> MarkdownSnapshot {
        fn newlines(text: &str) -> Vec<usize> {
            text.match_indices('\n').map(|(at, _)| at).collect()
        }
        let source_lines = newlines(source);
        let rendered_lines = newlines(&self.text);
        let mut rows = Vec::new();
        for (range, at) in &self.origins {
            if *at >= self.text.len() || range.is_empty() {
                continue;
            }
            let start = source_lines.partition_point(|&nl| nl < range.start);
            let end = source_lines.partition_point(|&nl| nl < range.end - 1);
            let row = rendered_lines.partition_point(|&nl| nl < *at);
            rows.extend((start..=end).map(|src| (src, row)));
        }
        rows.sort_unstable();
        rows.dedup();
        MarkdownSnapshot {
            text: crop::Rope::from(source),
            rows,
        }
    }

    fn mark_prefix_origin(&mut self, origin: Option<Range<usize>>) {
        if let Some(range) = origin.filter(|range| !range.is_empty()) {
            self.origins
                .push((range.start..range.start + 1, self.text.len()));
        }
    }

    fn write_from(&mut self, value: &str, source: &str, origin: Option<Range<usize>>) {
        let at = self.text.len();
        self.write(value);
        let Some(origin) = origin.filter(|_| at < self.text.len()) else {
            return;
        };
        let text = &self.text[at..];
        if !text.contains('\n') {
            // A normalized multiline inline (e.g. backtick code) still has
            // only one destination row.
            self.origins.push((origin, at));
        } else {
            let raw = &source[origin.clone()];
            // Literal multiline events preserve line boundaries. Don't guess
            // when entities or other normalization introduced line breaks.
            if raw.matches('\n').count() != text.matches('\n').count() {
                return;
            }
            let mut from = origin.start;
            let mut to = at;
            for (raw, rendered) in raw.split_inclusive('\n').zip(text.split_inclusive('\n')) {
                self.origins.push((from..from + raw.len(), to));
                from += raw.len();
                to += rendered.len();
            }
        }
    }

    fn finish(mut self) -> Self {
        self.text.truncate(self.text.trim_end_matches('\n').len());
        self.fences.retain_mut(|fence| {
            fence.range.end = fence.range.end.min(self.text.len());
            !fence.range.is_empty()
        });
        for entry in &mut self.pi_entries {
            // Literal fallback may end in newlines, which finish strips.
            for range in &mut entry.body {
                range.end = range.end.min(self.text.len());
            }
        }
        self.tighten_image_rows();
        self
    }

    fn tighten_image_rows(&mut self) {
        // The picture already separates its neighbors visually. Don't turn
        // Markdown's paragraph separators into extra caret stops around it.
        let mut remove = Vec::new();
        for (range, _, _) in &self.images {
            let bytes = self.text.as_bytes();
            if (range.start != 0 && bytes[range.start - 1] != b'\n')
                || (range.end != bytes.len() && bytes[range.end] != b'\n')
            {
                continue;
            }
            if let Some(before) = range.start.checked_sub(1)
                && self.paragraph_separators.binary_search(&before).is_ok()
            {
                remove.push(before);
            }
            let after = range.end + 1;
            if after < bytes.len() && self.paragraph_separators.binary_search(&after).is_ok() {
                remove.push(after);
            }
        }
        if remove.is_empty() {
            return;
        }
        remove.sort_unstable();
        remove.dedup();
        let mut source = std::mem::take(&mut self.text).into_bytes();
        let mut removed = remove.iter().copied().peekable();
        let mut offset = 0;
        source.retain(|_| {
            let keep = removed.next_if_eq(&offset).is_none();
            offset += 1;
            keep
        });
        // Only ASCII newline bytes were dropped; all UTF-8 boundaries survive.
        self.text = String::from_utf8(source).expect("removing newlines preserves UTF-8");
        let map = |offset| offset - remove.partition_point(|&removed| removed < offset);
        for (_, at) in &mut self.origins {
            *at = map(*at);
        }
        for (range, _) in &mut self.pi_blocks {
            *range = map(range.start)..map(range.end);
        }
        for at in self.pi_hidden_messages.values_mut() {
            *at = map(*at);
        }
        for entry in &mut self.pi_entries {
            entry.offset = map(entry.offset);
            for range in &mut entry.body {
                *range = map(range.start)..map(range.end);
            }
        }
        for (range, _) in &mut self.pi_tones {
            *range = map(range.start)..map(range.end);
        }
        for (range, _) in &mut self.spans {
            *range = map(range.start)..map(range.end);
        }
        for (range, _, _) in &mut self.images {
            *range = map(range.start)..map(range.end);
        }
        for range in &mut self.verbatim {
            *range = map(range.start)..map(range.end);
        }
        for fence in &mut self.fences {
            fence.range = map(fence.range.start)..map(fence.range.end);
        }
        for (range, _) in &mut self.links {
            *range = map(range.start)..map(range.end);
        }
        for table in &mut self.tables {
            table.range = map(table.range.start)..map(table.range.end);
            for line in &mut table.lines {
                line.start = map(line.start);
                for cell in line.cells.iter_mut().flatten() {
                    cell.area_start = map(cell.area_start);
                    cell.text = map(cell.text.start)..map(cell.text.end);
                }
            }
        }
        for (_, heading) in &mut self.headings {
            heading.range = map(heading.range.start)..map(heading.range.end);
        }
        for offset in self.anchors.values_mut() {
            *offset = map(*offset);
        }
    }

    fn write(&mut self, value: &str) {
        let start = self.text.len();
        let mut chars = value.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\r' && chars.peek() == Some(&'\n') {
                continue;
            }
            self.text
                .push(if ch.is_control() && !matches!(ch, '\n' | '\t') {
                    '�'
                } else {
                    ch
                });
        }
        let end = self.text.len();
        if start < end && self.style != 0 {
            if let Some((prev, style)) = self.spans.last_mut()
                && *style == self.style
                && prev.end == start
            {
                prev.end = end;
            } else {
                self.spans.push((start..end, self.style));
            }
        }
    }

    fn break_at(&mut self, blank: bool) {
        let before = self.text.len();
        if !self.text.is_empty() && !self.text.ends_with('\n') {
            self.text.push('\n');
        }
        if blank && !self.text.is_empty() && !self.text.ends_with("\n\n") {
            self.paragraph_separators.push(self.text.len());
            self.text.push('\n');
        }
        if before < self.text.len() {
            if self.last_break.end != before {
                self.last_break.start = before;
            }
            self.last_break.end = self.text.len();
        }
    }
}

fn image_owns_source_line(source: &str, range: &Range<usize>) -> bool {
    let is_padding = |byte: &u8| matches!(byte, b' ' | b'\t' | b'\r');
    let bytes = source.as_bytes();
    bytes[..range.start]
        .iter()
        .rev()
        .find(|byte| !is_padding(byte) && **byte != b'>')
        .is_none_or(|byte| *byte == b'\n')
        && bytes[range.end..]
            .iter()
            .find(|byte| !is_padding(byte))
            .is_none_or(|byte| *byte == b'\n')
}

fn video_source(block: &str) -> Option<&str> {
    let reference = block
        .trim()
        .strip_prefix("<video src=")?
        .strip_suffix("></video>")?;
    let quote = reference
        .chars()
        .next()
        .filter(|c| matches!(c, '\'' | '"'))?;
    let reference = reference.strip_prefix(quote)?.strip_suffix(quote)?;
    (!reference.is_empty()
        && !reference.contains([quote, '<', '>'])
        && !reference.chars().any(char::is_control))
    .then_some(reference)
}

fn heading_id(text: &str) -> String {
    let id: String = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("-")
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
        .flat_map(char::to_lowercase)
        .collect();
    let id = id.trim_start_matches(|c: char| !c.is_alphabetic());
    if id.is_empty() {
        "section".into()
    } else {
        id.to_owned()
    }
}

fn project(source: &str) -> io::Result<Projection> {
    project_with_origins(source, false)
}

fn project_with_origins(source: &str, track_source: bool) -> io::Result<Projection> {
    let mut output = Projection::default();
    project_section(source, &mut output, &mut HashMap::new(), track_source)?;
    Ok(output.finish())
}

fn project_section(
    source: &str,
    output: &mut Projection,
    heading_counts: &mut HashMap<String, usize>,
    track_source: bool,
) -> io::Result<()> {
    let mut styles = Vec::new();
    let mut lists = Vec::new();
    let mut item_prefixes = Vec::new();
    let mut image: Option<(usize, String, usize)> = None;
    let mut verbatim_start = None;
    let mut fence_language = None;
    let mut link = None;
    let mut table = None;
    let mut heading = None;
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_DEFINITION_LIST
        | Options::ENABLE_SMART_PUNCTUATION
        | Options::ENABLE_MATH;
    let mut events = Parser::new_ext(source, options)
        .into_offset_iter()
        .peekable();
    let mut after_standalone_image = false;
    let mut video_block = false;
    while let Some((event, raw_range)) = events.next() {
        if styles.is_empty()
            && matches!(
                event,
                Event::Start(Tag::Paragraph | Tag::DefinitionList) | Event::Rule
            )
            && (raw_range.start == 0 || source.as_bytes()[raw_range.start - 1] == b'\n')
            && let Some((block, bytes)) = pandoc::Block::read(&source[raw_range.start..])
        {
            let end = raw_range.start + bytes;
            while events.next_if(|(_, range)| range.start < end).is_some() {}
            block.write(
                output,
                &source[raw_range.start..end],
                track_source.then_some(raw_range.start),
            )?;
            continue;
        }
        let previous_image = std::mem::take(&mut after_standalone_image);
        // Table rows are emitted together at TableEnd. Attribute the real
        // rows there, not the temporary cells or the decorative header rule.
        let track_event = track_source && table.is_none();
        let origin = || track_event.then(|| raw_range.clone());
        match event {
            Event::Start(tag) => {
                styles.push(output.style);
                // A tight list emits its initial prose without a Paragraph
                // end tag. Start nested block content on another logical row
                // unless we've only emitted the item's marker so far.
                if matches!(
                    tag,
                    Tag::Heading { .. } | Tag::CodeBlock(_) | Tag::BlockQuote(_) | Tag::HtmlBlock
                ) && item_prefixes.last().copied() != Some(output.text.len())
                {
                    output.break_at(false);
                }
                let mark = match tag {
                    Tag::Heading { .. } => {
                        heading = Some((raw_range, output.text.len()));
                        Some(Mark::Heading)
                    }
                    Tag::FootnoteDefinition(label) => {
                        output.break_at(true);
                        output
                            .anchors
                            .insert(format!("^{label}"), output.text.len());
                        output.mark_prefix_origin(origin());
                        output.write(&format!("[{label}] "));
                        None
                    }
                    Tag::DefinitionListTitle => {
                        output.break_at(false);
                        Some(Mark::Strong)
                    }
                    Tag::DefinitionListDefinition => {
                        output.write("  ");
                        None
                    }
                    Tag::Strong => Some(Mark::Strong),
                    Tag::Emphasis => Some(Mark::Emphasis),
                    Tag::Paragraph | Tag::HtmlBlock
                        if source
                            .get(raw_range.clone())
                            .and_then(video_source)
                            .is_some() =>
                    {
                        let reference = video_source(&source[raw_range.clone()])
                            .expect("matched an explicit video block");
                        output.break_at(false);
                        let start = output.text.len();
                        let style = output.style;
                        output.style |= Mark::Link as u8;
                        output.write_from("[Video]", source, origin());
                        output.style = style;
                        output.images.push((
                            start..output.text.len(),
                            reference.to_owned(),
                            MediaKind::Video,
                        ));
                        video_block = true;
                        None
                    }
                    Tag::CodeBlock(CodeBlockKind::Fenced(info)) => {
                        verbatim_start = Some(output.text.len());
                        fence_language = info
                            .split_whitespace()
                            .next()
                            .and_then(FenceLanguage::parse);
                        Some(Mark::Code)
                    }
                    Tag::CodeBlock(CodeBlockKind::Indented) | Tag::HtmlBlock => {
                        verbatim_start = Some(output.text.len());
                        Some(Mark::Code)
                    }
                    Tag::Link { dest_url, .. } => {
                        if image.is_none() {
                            link = Some((output.text.len(), dest_url.into_string()));
                        }
                        Some(Mark::Link)
                    }
                    Tag::Image { dest_url, .. } => {
                        if let Some((_, _, depth)) = &mut image {
                            *depth += 1;
                        } else {
                            let start = output.text.len();
                            // Even an empty alt label has a source row.
                            output.mark_prefix_origin(origin());
                            output.write("[");
                            image = Some((start, dest_url.into_string(), 1));
                        }
                        Some(Mark::Link)
                    }
                    Tag::BlockQuote(_) => Some(Mark::Quote),
                    Tag::Table(alignments) => {
                        output.break_at(true);
                        table = Some(table::Table::new(alignments));
                        None
                    }
                    Tag::TableHead | Tag::TableRow => {
                        table
                            .as_mut()
                            .expect("row inside table")
                            .start_row(track_source.then_some(raw_range));
                        None
                    }
                    Tag::TableCell => {
                        table
                            .as_mut()
                            .expect("cell inside table")
                            .start_cell(output);
                        None
                    }
                    Tag::List(first) => {
                        lists.push(first);
                        None
                    }
                    Tag::Item => {
                        output.break_at(false);
                        output.mark_prefix_origin(origin());
                        for _ in 1..lists.len().min(16) {
                            output.write("  ");
                        }
                        match lists.last_mut() {
                            Some(Some(number)) => {
                                output.write(&format!("{number}. "));
                                *number = number.saturating_add(1);
                            }
                            _ => output.write("• "),
                        }
                        item_prefixes.push(output.text.len());
                        None
                    }
                    _ => None,
                };
                if let Some(mark) = mark {
                    output.style |= mark as u8;
                }
            }
            Event::End(tag) => {
                output.style = styles.pop().unwrap_or_default();
                match tag {
                    TagEnd::Paragraph | TagEnd::HtmlBlock if std::mem::take(&mut video_block) => {
                        output.break_at(true)
                    }
                    TagEnd::Heading(level) => {
                        if let Some((source, start)) = heading.take() {
                            let end = output.text.len();
                            let text = &output.text[start..end];
                            if !text.is_empty() {
                                output.headings.push((
                                    source,
                                    MarkdownHeading {
                                        range: start..end,
                                        level: level as u8,
                                        parent: None,
                                        title: text
                                            .split_whitespace()
                                            .collect::<Vec<_>>()
                                            .join(" "),
                                    },
                                ));
                            }
                            let id = heading_id(text);
                            let next = heading_counts.entry(id.clone()).or_default();
                            loop {
                                let key = if *next == 0 {
                                    id.clone()
                                } else {
                                    format!("{id}-{next}")
                                };
                                *next += 1;
                                if let std::collections::hash_map::Entry::Vacant(slot) =
                                    output.anchors.entry(key)
                                {
                                    slot.insert(start);
                                    break;
                                }
                            }
                        }
                        output.break_at(true);
                    }
                    TagEnd::Paragraph
                    | TagEnd::BlockQuote(_)
                    | TagEnd::FootnoteDefinition
                    | TagEnd::DefinitionList => output.break_at(true),
                    TagEnd::DefinitionListTitle | TagEnd::DefinitionListDefinition => {
                        output.break_at(false)
                    }
                    TagEnd::CodeBlock | TagEnd::HtmlBlock => {
                        if let Some(start) = verbatim_start.take()
                            && start < output.text.len()
                        {
                            let range = start..output.text.len();
                            output.verbatim.push(range.clone());
                            if let Some(language) = fence_language.take()
                                && output.fences.len() < MAX_HIGHLIGHTED_FENCES
                            {
                                output.fences.push(CodeFence { range, language });
                            }
                        }
                        fence_language = None;
                        output.break_at(true);
                    }
                    TagEnd::Item => {
                        item_prefixes.pop();
                        output.break_at(false);
                    }
                    TagEnd::List(_) => {
                        lists.pop();
                        output.break_at(lists.is_empty());
                    }
                    TagEnd::TableCell => {
                        table.as_mut().expect("cell inside table").end_cell(output)
                    }
                    TagEnd::Table => table
                        .take()
                        .expect("table already started")
                        .finish(output)?,
                    TagEnd::Link if image.is_none() => {
                        if let Some((start, target)) = link.take()
                            && start < output.text.len()
                        {
                            output.links.push((start..output.text.len(), target));
                        }
                    }
                    TagEnd::Image => {
                        if let Some((start, reference, depth)) = image.take() {
                            if depth == 1 {
                                if output.text.len() == start + 1 {
                                    output.write("Image");
                                }
                                output.write("]");
                                output.images.push((
                                    start..output.text.len(),
                                    reference,
                                    MediaKind::Image,
                                ));
                                after_standalone_image = image_owns_source_line(source, &raw_range);
                            } else {
                                image = Some((start, reference, depth - 1));
                            }
                        }
                    }
                    _ => {}
                }
            }
            // Keep unsupported block HTML visible as literal text. Inline
            // tags carry no markup in the projection; their text is separate.
            Event::Html(_) if video_block => {}
            Event::Text(value) | Event::Html(value) => {
                output.write_from(&value, source, origin());
            }
            Event::Code(value) => {
                let style = output.style;
                output.style |= Mark::Code as u8;
                output.write_from(&value, source, origin());
                output.style = style;
            }
            Event::SoftBreak => {
                let next_image = events.peek().is_some_and(|(event, range)| {
                    matches!(event, Event::Start(Tag::Image { .. }))
                        && image_owns_source_line(source, range)
                });
                output.write(if image.is_none() && (previous_image || next_image) {
                    "\n"
                } else {
                    " "
                });
            }
            Event::HardBreak => output.write(if image.is_some() { " " } else { "\n" }),
            Event::FootnoteReference(label) => {
                let start = output.text.len();
                let style = output.style;
                output.style |= Mark::Link as u8;
                output.write_from(&format!("[{label}]"), source, origin());
                output.style = style;
                if link.is_none() && image.is_none() {
                    output
                        .links
                        .push((start..output.text.len(), format!("#^{label}")));
                }
            }
            Event::InlineMath(math) => {
                output.write("$");
                output.write_from(&math, source, origin());
                output.write("$");
            }
            Event::DisplayMath(math) => {
                output.break_at(true);
                let start = output.text.len();
                output.write("$$");
                output.write_from(&math, source, origin());
                output.write("$$");
                output.verbatim.push(start..output.text.len());
                output.break_at(true);
            }
            Event::Rule => {
                output.break_at(false);
                output.write_from("───", source, origin());
                output.break_at(true);
            }
            _ => {}
        }
        if output.text.len() > MAX_RENDERED_BYTES {
            return Err(io::Error::other("Rendered Markdown exceeds 2 MiB"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_standalone_explicit_video_block_creates_a_video_label() {
        let source = "[Watch](clip.mp4)\n\n<video src=\"./clip.mp4\"></video>\n\nText <video src=\"./inline.mp4\"></video>\n\n```html\n<video src=\"./literal.mp4\"></video>\n```";
        let projection = project(source).unwrap();
        assert_eq!(
            projection.text,
            "Watch\n[Video]\nText \n\n<video src=\"./literal.mp4\"></video>"
        );
        assert_eq!(
            projection.images,
            [(6..13, "./clip.mp4".into(), MediaKind::Video)]
        );
        assert_eq!(projection.links, [(0..5, "clip.mp4".into())]);
    }

    #[test]
    fn saved_row_origins_skip_hidden_markup_and_follow_tightened_image_rows() {
        let source = "Title\r\n=====\r\n\r\nFirst\r\nsecond\r\n\r\n![Photo](missing.png)\r\n\r\n| Key | Value |\r\n| --- | ----- |\r\n| Tag | Code  |\r\n\r\n```text\r\nline one\r\n\r\nline three\r\n```\r\n";
        let projection = project_with_origins(source, true).unwrap();
        let saved = projection.source_snapshot(source);
        let mapped: Vec<_> = saved
            .rows
            .iter()
            .map(|&(source, row)| {
                (
                    source,
                    projection.text.split('\n').nth(row).unwrap().trim_end(),
                )
            })
            .collect();
        assert_eq!(saved.text, crop::Rope::from(source));
        assert_eq!(
            mapped,
            [
                (0, "Title"),
                (3, "First second"),
                (4, "First second"),
                (6, "[Photo]"),
                (8, "Key │ Value"),
                (10, "Tag │ Code"),
                (13, "line one"),
                (14, ""),
                (15, "line three"),
            ]
        );
    }

    #[test]
    fn pandoc_sample_structures_survive_the_projection() {
        let source = r#"An h2 header
------------

It's --- a range 1--3 ... [section](#an-h2-header) and note[^1].

[^1]: Footnote text goes here.

size  material   color
----  ---------  -----------
9     leather    brown
10    茶         natural

Table: Shoes

--------  -----------------------
keyword   text
--------  -----------------------
red       Sunsets, apples, and
          other red things.

green     Leaves, grass, frogs.
--------  -----------------------

apples
  : Good for making applesauce.
oranges
  : Citrus!

| Line one
|   Line two
| Line three

Inline $\omega = d\phi / dt$.

$$I = \int \rho R^{2} dV$$

A rule follows.

---

And ordinary prose survives."#;
        let projection = project_with_origins(source, true).unwrap();
        let text = &projection.text;
        let saved = projection.source_snapshot(source);
        let source_lines: Vec<_> = source.lines().collect();
        let rendered_lines: Vec<_> = text.lines().collect();
        let row_for = |prefix| {
            let line = source_lines
                .iter()
                .position(|line| line.starts_with(prefix))
                .unwrap();
            saved
                .rows
                .iter()
                .find(|&&(src, _)| src == line)
                .map(|&(_, row)| rendered_lines[row])
        };
        assert_eq!(row_for("red "), row_for("          other red"));
        assert!(row_for("red ").unwrap().contains("Sunsets"));
        assert_eq!(row_for("--------  --------"), None);
        assert_eq!(row_for("  : Citrus"), Some("  Citrus!"));
        assert_eq!(row_for("|   Line two"), Some("  Line two"));
        assert_eq!(projection.tables.len(), 2, "{text}");
        for expected in [
            "It’s — a range 1–3 …",
            "[1] Footnote text goes here.",
            "material │ color",
            "Sunsets, apples, and other red things.",
            "Table: Shoes",
            "apples\n  Good for making applesauce.\noranges\n  Citrus!",
            "Line one\n  Line two\nLine three",
            r"$\omega = d\phi / dt$",
            r"$$I = \int \rho R^{2} dV$$",
            "───\n\nAnd ordinary prose survives.",
        ] {
            assert!(text.contains(expected), "missing {expected:?} in {text:?}");
        }
        assert_eq!(
            &text[projection.anchors["an-h2-header"]..][..12],
            "An h2 header"
        );
        assert_eq!(&text[projection.anchors["^1"]..][..3], "[1]");
    }

    #[test]
    fn pipe_tables_use_display_cells_preserve_links_and_respect_alignment() {
        let source = "Before\n\n| Name | Qty | Note |\n| :--- | ---: | :---: |\n| 茶 | `1200` | [ref](other.md) |\n| Pear | 2 | a\\|bcd |\n\nAfter";
        let projection = project(source).unwrap();
        assert_eq!(
            projection.text,
            "Before\n\nName │  Qty │ Note\n─────┼──────┼──────\n茶   │ 1200 │  ref\nPear │    2 │ a|bcd\n\nAfter"
        );
        let (range, target) = &projection.links[0];
        assert_eq!(
            (&projection.text[range.clone()], target.as_str()),
            ("ref", "other.md")
        );
        assert_eq!(&projection.text[projection.spans[0].0.clone()], "Name");
        assert_eq!(projection.spans[0].1, Mark::Strong as u8);
        assert!(
            projection.tables[0]
                .range
                .contains(&projection.text.find("Pear").unwrap())
        );
        assert!(
            !projection.tables[0]
                .range
                .contains(&projection.text.find("After").unwrap())
        );
    }

    #[test]
    fn table_padding_is_bounded_before_projection() {
        let mut source = format!(
            "| first | next |\n| --- | --- |\n| {} | x |\n",
            "a".repeat(16_384)
        );
        source.push_str(&"| b | y |\n".repeat(150));
        assert_eq!(
            project(&source).unwrap_err().to_string(),
            "Rendered Markdown exceeds 2 MiB"
        );
    }

    #[test]
    fn an_image_on_its_own_source_line_keeps_both_breaks() {
        let projection = project("Above\n![Test](p.png)\nBelow ![inline](p.png) tail").unwrap();
        assert_eq!(projection.text, "Above\n[Test]\nBelow [inline] tail");
        assert_eq!(projection.images[0].0, 6..12);
        let quoted = project("> Above\n> ![Test](p.png)\n> Below").unwrap();
        assert_eq!(quoted.text, "Above\n[Test]\nBelow");
        assert_eq!(quoted.images[0].0, 6..12);
        let fenced = project("```\nbefore\n\n```\n\n![Test](p.png)\n\n```\n\nafter\n```").unwrap();
        assert_eq!(fenced.text, "before\n\n[Test]\n\nafter");
    }

    #[test]
    fn tight_lists_keep_prose_separate_from_nested_blocks() {
        let source = "- Intro\n  > quote\n- Two\n  ```\n  code\n  ```\n- Three\n  # Heading\n- # Starts with heading\n";
        assert_eq!(
            project(source).unwrap().text,
            "• Intro\nquote\n\n• Two\ncode\n\n• Three\nHeading\n\n• Starts with heading"
        );
    }

    #[test]
    fn block_html_is_literal_and_inline_tag_text_survives() {
        let source = "# Start\r\n\r\n<div>BLOCKVANISH</div>\r\n\r\nBefore <span>INLINEKEEP</span> after.\r\n";
        assert_eq!(
            project(source).unwrap().text,
            "Start\n\n<div>BLOCKVANISH</div>\n\nBefore INLINEKEEP after."
        );
    }

    #[test]
    fn projection_removes_markup_and_retains_overlapping_styles() {
        let Projection { text, spans, .. } = project("# **A _heading_**\r\n\r\nA [link](https://example.invalid)\r\nwrapped `code`.\r\n\r\n9. One\r\n10. Two\r\n").unwrap();
        let rendered = RenderedMarkdown {
            snapshot: None,
            source: Source::Local(PathBuf::new()),
            fences: Arc::default(),
            pi_folds: Vec::new(),
            pi_blocks: Vec::new(),
            pi_block_ends: Vec::new(),
            pi_hidden_messages: HashMap::new(),
            pi_entries: Vec::new(),
            pi_details: HashMap::new(),
            pi_tones: Vec::new(),
            pi_tool_layout: 0,
            spans,
            verbatim: Vec::new(),
            links: Vec::new(),
            tables: Vec::new(),
            anchors: HashMap::new(),
            headings: Vec::new(),
            images: Vec::new(),
        };
        assert_eq!(text, "A heading\n\nA link wrapped code.\n\n9. One\n10. Two");
        assert_eq!(
            rendered.marks_at(2),
            Mark::Heading as u8 | Mark::Strong as u8 | Mark::Emphasis as u8
        );
        assert_eq!(
            rendered.marks_at(text.find("link").unwrap()),
            Mark::Link as u8
        );
    }
}
