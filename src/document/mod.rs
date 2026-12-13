//! Text storage and reversible history. All document mutations cross this interface.
use crop::Rope;
use serde::{Deserialize, Serialize};

mod annotation_rows;
mod diagnostics;
pub(crate) mod generated_text;
mod history_preview;
mod indentation;
mod persistence;
mod rich_text;
mod virtual_text;
pub(crate) use diagnostics::DiagnosticBatch;
pub use diagnostics::{Diagnostic, Severity};
pub(crate) use rich_text::PLAIN_DESTINATION;
pub use rich_text::{ImageReference, RichPart, RichSpan, RichText};
use std::{
    collections::{HashMap, VecDeque},
    fs,
    io::{self, Write},
    ops::{Range, RangeInclusive},
    path::{Path, PathBuf},
    sync::Arc,
};
pub use virtual_text::{VirtualTextChunk, VirtualTextStyle};

#[derive(Clone, Debug)]
pub struct Edit {
    pub range: Range<usize>,
    pub text: String,
}

/// Edits use UTF-8 byte offsets into the result of the preceding edit.
#[derive(Clone, Debug, Default)]
pub struct Transaction {
    pub edits: Vec<Edit>,
}

impl Transaction {
    pub fn replace(range: Range<usize>, text: impl Into<String>) -> Self {
        Self {
            edits: vec![Edit {
                range,
                text: text.into(),
            }],
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Change {
    start: usize,
    removed: Arc<str>,
    inserted: Arc<str>,
}

/// A committed replacement in the coordinate space of the preceding edit.
#[derive(Clone, Copy)]
pub(crate) struct Splice {
    pub start: usize,
    pub removed: usize,
    pub inserted: usize,
}

/// Bounded positional metadata for consumers that render newer text before
/// their asynchronous analysis catches up. It contains no document content.
#[derive(Default)]
struct RecentEdits {
    floor: u64,
    changes: VecDeque<(u64, Splice)>,
}

impl RecentEdits {
    const LIMIT: usize = 128;

    fn push(&mut self, revision: u64, start: usize, removed: usize, inserted: usize) {
        if self.changes.len() == Self::LIMIT {
            self.floor = self.changes.pop_front().unwrap().0;
        }
        self.changes.push_back((
            revision,
            Splice {
                start,
                removed,
                inserted,
            },
        ));
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct Revision {
    parent: usize,
    preferred_child: Option<usize>,
    changes: Vec<Change>,
    cursor_before: usize,
    cursor_after: usize,
    timestamp: u64,
    // Rich buffers are in-memory only. Undo and branch navigation restore the
    // version stored on the target node without copying image payloads.
    #[serde(skip)]
    rich_spans: Arc<[RichSpan]>,
    #[serde(skip)]
    annotation_rows: Arc<[annotation_rows::Row]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryEntry {
    pub id: usize,
    pub parent: Option<usize>,
    pub preferred_child: Option<usize>,
    pub timestamp: u64,
    pub current: bool,
    pub saved: bool,
}

/// Recognize an explicit web target without treating ordinary paths as URLs.
pub fn is_web_url(target: &str) -> bool {
    target.split_once("://").is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
    })
}

pub(crate) mod rendered_markdown;

struct MarkdownOutline {
    revision: u64,
    headings: Result<Vec<rendered_markdown::MarkdownHeading>, String>,
}

pub struct Document {
    text: Rope,
    path: Option<PathBuf>,
    checkout_root: Option<PathBuf>,
    web_url: Option<url::Url>,
    web_fetched_at: Option<std::time::SystemTime>,
    generated: Option<Box<generated_text::GeneratedStyle>>,
    nest_draft: bool,
    pi_draft: bool,
    rendered_markdown: Option<rendered_markdown::RenderedMarkdown>,
    markdown_outline: Option<MarkdownOutline>,
    history: Vec<Arc<Revision>>,
    history_dir: Option<PathBuf>,
    history_warning: Option<String>,
    current: usize,
    saved: Option<usize>,
    revision: u64,
    recent_edits: RecentEdits,
    virtual_text: virtual_text::VirtualText,
    diagnostics: Arc<[Diagnostic]>,
    diagnostic_display: diagnostics::DiagnosticDisplay,
    grouping: bool,
    group_node: Option<usize>,
    newline: &'static str,
    indentation: Option<indentation::Indentation>,
    disk: Arc<Option<Vec<u8>>>,
}

/// Immutable input for blocking file I/O, kept off the editing thread.
pub struct SaveRequest {
    pub path: PathBuf,
    text: Rope,
    history_id: usize,
    expected: Arc<Option<Vec<u8>>>,
    history: Option<(PathBuf, Vec<Arc<Revision>>)>,
}

pub struct Saved {
    pub(crate) path: PathBuf,
    checkout_root: Option<PathBuf>,
    history_dir: Option<PathBuf>,
    history_id: usize,
    disk: Arc<Option<Vec<u8>>>,
    history_warning: Option<String>,
}

/// Immutable request for background disk reads. Results are rejected if editing or
/// a successful save/reload has overtaken the request.
pub struct FileCheck {
    compare: Option<Rope>,
    path: PathBuf,
    revision: u64,
    expected: Arc<Option<Vec<u8>>>,
}

pub struct FileObservation {
    pub(crate) comparison: Option<Vec<DiskChange>>,
    revision: u64,
    expected: Arc<Option<Vec<u8>>>,
    actual: Option<Vec<u8>>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ExternalChange {
    Unchanged,
    Stale,
    Reloaded,
    Conflict,
    Missing,
}

fn read_disk(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.is_file() => {
            return Err(io::Error::other("File path is no longer a regular file"));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
        _ => {}
    }
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) struct DiskChange {
    pub line: usize,
    pub disk_line: usize,
    pub rows: usize,
    pub columns: usize,
    pub range: Range<usize>,
    pub mine: String,
    pub theirs: String,
}

fn compare_disk(snapshot: Rope, disk: Option<&[u8]>) -> io::Result<Vec<DiskChange>> {
    use similar::{Algorithm, DiffTag, capture_diff_slices_deadline};
    use std::time::{Duration, Instant};
    use unicode_segmentation::UnicodeSegmentation;
    let disk = disk.ok_or_else(|| io::Error::other("File removed · :recreate or :w PATH"))?;
    if snapshot.byte_len().max(disk.len()) > 4 * 1024 * 1024 {
        return Err(io::Error::other(
            "Comparison limited to 4 MiB · :w PATH to save a copy",
        ));
    }
    let text = snapshot.to_string();
    let mine: Vec<_> = text.split_inclusive('\n').collect();
    let theirs: Vec<_> = std::str::from_utf8(disk)
        .map_err(io::Error::other)?
        .split_inclusive('\n')
        .collect();
    if mine.len().max(theirs.len()) > 100_000 {
        return Err(io::Error::other(
            "Comparison limited to 100,000 lines · :w PATH",
        ));
    }
    let deadline = Instant::now() + Duration::from_millis(300);
    let mut changes = Vec::new();
    let mut start = 0;
    for op in capture_diff_slices_deadline(Algorithm::Myers, &mine, &theirs, Some(deadline)) {
        let old = &mine[op.old_range()];
        let end = start + old.iter().map(|s| s.len()).sum::<usize>();
        if op.tag() != DiffTag::Equal {
            let new = &theirs[op.new_range()];
            let columns = old
                .iter()
                .chain(new)
                .map(|line| {
                    line.lines()
                        .next()
                        .unwrap_or_default()
                        .graphemes(true)
                        .count()
                })
                .max()
                .unwrap_or_default();
            changes.push(DiskChange {
                line: op.old_range().start + 1,
                disk_line: op.new_range().start + 1,
                rows: old.len().max(new.len()),
                columns,
                range: start..end,
                mine: old.concat(),
                theirs: new.concat(),
            });
        }
        start = end;
    }
    Ok(changes)
}

impl FileCheck {
    pub(crate) fn comparing(mut self, snapshot: Rope) -> Self {
        self.compare = Some(snapshot);
        self
    }

    pub fn read(self) -> io::Result<FileObservation> {
        let actual = read_disk(&self.path)?;
        let comparison = self
            .compare
            .map(|text| compare_disk(text, actual.as_deref()))
            .transpose()?;
        Ok(FileObservation {
            comparison,
            actual,
            revision: self.revision,
            expected: self.expected,
        })
    }
}

impl SaveRequest {
    pub fn write(self) -> io::Result<Saved> {
        self.check_disk()?;
        let parent = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        if let Ok(metadata) = fs::metadata(&self.path) {
            temp.as_file().set_permissions(metadata.permissions())?;
        }
        for chunk in self.text.chunks() {
            temp.write_all(chunk.as_bytes())?;
        }
        temp.flush()?;
        temp.as_file().sync_all()?;
        // Check again after writing the temporary file. This is not a portable
        // compare-and-swap: another writer can still race the final replacement.
        self.check_disk()?;
        if self.expected.is_none() {
            temp.persist_noclobber(&self.path).map_err(|e| e.error)?;
        } else {
            temp.persist(&self.path).map_err(|e| e.error)?;
        }
        let bytes = self.text.to_string().into_bytes();
        let history_dir = self.history.as_ref().map(|(dir, _)| dir.clone());
        let history_warning = self.history.and_then(|(dir, history)| {
            persistence::save(&dir, &self.path, &bytes, self.history_id, history)
                .err()
                .map(|error| format!("Undo history not written: {error}"))
        });
        Ok(Saved {
            checkout_root: self.path.parent().and_then(crate::project_path::checkout),
            path: self.path,
            history_dir,
            history_id: self.history_id,
            disk: Arc::new(Some(bytes)),
            history_warning,
        })
    }

    pub(crate) fn check_disk(&self) -> io::Result<()> {
        if self.expected.is_none() {
            return match fs::symlink_metadata(&self.path) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error),
                Ok(_) => Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "Destination already exists; choose another path with :w PATH",
                )),
            };
        }
        let actual = read_disk(&self.path)?;
        if actual != *self.expected {
            return Err(io::Error::other(if actual.is_none() {
                "File removed; save refused · :recreate · :w PATH (copy)"
            } else {
                "Disk changed; save refused · :compare · :w PATH (copy) · :e! (discard)"
            }));
        }
        Ok(())
    }
}

impl Document {
    pub fn from_text(text: &str) -> Self {
        let newline = if text
            .find('\n')
            .is_some_and(|i| i > 0 && text.as_bytes()[i - 1] == b'\r')
        {
            "\r\n"
        } else {
            "\n"
        };
        Self {
            text: Rope::from(text),
            path: None,
            checkout_root: None,
            web_url: None,
            web_fetched_at: None,
            generated: None,
            nest_draft: false,
            pi_draft: false,
            rendered_markdown: None,
            markdown_outline: None,
            history: vec![Arc::default()],
            history_dir: None,
            history_warning: None,
            current: 0,
            saved: Some(0),
            revision: 0,
            recent_edits: RecentEdits::default(),
            virtual_text: virtual_text::VirtualText::default(),
            diagnostics: Arc::default(),
            diagnostic_display: diagnostics::DiagnosticDisplay::default(),
            grouping: false,
            group_node: None,
            newline,
            indentation: indentation::Indentation::detect(text),
            disk: Arc::new(None),
        }
    }

    /// Resolve existing symlinks so saves replace the target, not the link.
    pub(crate) fn resolve_path(path: &Path) -> io::Result<PathBuf> {
        match fs::canonicalize(path) {
            Ok(path) => Ok(path),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let absolute = std::path::absolute(path)?;
                Ok(match (absolute.parent(), absolute.file_name()) {
                    (Some(parent), Some(name)) => fs::canonicalize(parent)
                        .map(|parent| parent.join(name))
                        .unwrap_or(absolute),
                    _ => absolute,
                })
            }
            Err(error) => Err(error),
        }
    }

    pub fn open(path: &Path) -> io::Result<Self> {
        Self::open_resolved(Self::resolve_path(path)?, None)
    }

    pub(crate) fn open_resolved(path: PathBuf, history_dir: Option<&Path>) -> io::Result<Self> {
        let bytes = read_disk(&path)?;
        let text = bytes
            .map(String::from_utf8)
            .transpose()
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        Ok(Self::from_disk_text(path, text, history_dir))
    }

    /// Open a regular file without allowing a picker batch to retain unbounded text.
    pub(crate) fn open_bounded(
        path: PathBuf,
        history_dir: Option<&Path>,
        limit: usize,
    ) -> io::Result<Self> {
        use std::io::Read;
        if !fs::symlink_metadata(&path)?.is_file() {
            return Err(io::Error::other("File path is no longer a regular file"));
        }
        let mut bytes = Vec::new();
        fs::File::open(&path)?
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > limit {
            return Err(io::Error::other("New files exceed the 64 MiB batch limit"));
        }
        let text = String::from_utf8(bytes)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        Ok(Self::from_disk_text(path, Some(text), history_dir))
    }

    pub(crate) fn from_file_snapshot(
        path: PathBuf,
        text: String,
        history_dir: Option<&Path>,
    ) -> Self {
        Self::from_disk_text(path, Some(text), history_dir)
    }

    pub(crate) fn saved_disk(&self) -> Arc<Option<Vec<u8>>> {
        self.disk.clone()
    }

    fn from_disk_text(path: PathBuf, text: Option<String>, history_dir: Option<&Path>) -> Self {
        let mut doc = Self::from_text(text.as_deref().unwrap_or_default());
        let bytes = text.map(String::into_bytes);
        doc.checkout_root = path.parent().and_then(crate::project_path::checkout);
        doc.path = Some(path);
        if bytes.is_none() {
            doc.saved = None;
        }
        doc.disk = Arc::new(bytes);
        doc.history_dir = history_dir.map(Path::to_path_buf);
        if let (Some(dir), Some(bytes)) = (history_dir, doc.disk.as_ref()) {
            match persistence::load(dir, doc.path.as_ref().unwrap(), bytes, &doc.text) {
                Ok(Some((history, current))) => {
                    doc.history = history;
                    doc.current = current;
                    doc.saved = Some(current);
                }
                Ok(None) => {}
                Err(error) => doc.history_warning = Some(format!("Undo history ignored: {error}")),
            }
        }
        doc
    }

    pub fn open_with_history(path: &Path, dir: &Path) -> io::Result<Self> {
        Self::open_resolved(Self::resolve_path(path)?, Some(dir))
    }

    pub fn take_history_warning(&mut self) -> Option<String> {
        self.history_warning.take()
    }

    /// Whether this buffer has a saved disk snapshot, even if it has unsaved edits now.
    pub fn has_saved_content(&self) -> bool {
        self.disk.is_some()
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }
    pub(crate) fn from_web(text: &str, url: url::Url) -> Self {
        let mut document = Self::from_text(text);
        document.web_url = Some(url);
        document.web_fetched_at = Some(std::time::SystemTime::now());
        document
    }

    pub(crate) fn web_snapshot_url(&self) -> Option<&url::Url> {
        match self.rendered_markdown().map(|reader| &reader.source) {
            Some(rendered_markdown::Source::Web(url)) => Some(url),
            _ => self.web_url(),
        }
    }

    pub(crate) fn web_fetched_at(&self) -> Option<std::time::SystemTime> {
        self.web_fetched_at
    }

    pub(crate) fn web_url(&self) -> Option<&url::Url> {
        self.web_url.as_ref()
    }

    pub(crate) fn toggle_markdown_video(&mut self, cursor: usize) -> Option<&'static str> {
        let line = self.line_start(self.line_of(cursor));
        self.rendered_markdown.as_mut()?.toggle_video(line)
    }

    pub(crate) fn has_markdown_outline(&self) -> bool {
        self.is_pi_draft()
            || self.rendered_markdown.is_some()
            || self.path().is_some_and(rendered_markdown::supported)
    }

    pub(crate) fn markdown_headings(
        &mut self,
    ) -> Result<Option<&[rendered_markdown::MarkdownHeading]>, &str> {
        if let Some(rendered) = &self.rendered_markdown {
            return Ok(Some(&rendered.headings));
        }
        if !self.has_markdown_outline() {
            return Ok(None);
        }
        let revision = self.revision();
        if self
            .markdown_outline
            .as_ref()
            .is_none_or(|outline| outline.revision != revision)
        {
            self.markdown_outline = Some(MarkdownOutline {
                revision,
                headings: rendered_markdown::source_headings(self)
                    .map_err(|error| error.to_string()),
            });
        }
        self.markdown_outline
            .as_ref()
            .expect("outline cached for the current revision")
            .headings
            .as_deref()
            .map(Some)
            .map_err(String::as_str)
    }

    pub(crate) fn rendered_markdown(&self) -> Option<&rendered_markdown::RenderedMarkdown> {
        self.rendered_markdown.as_ref()
    }

    pub(crate) fn set_pi_prompt_fingerprints(&mut self, fingerprints: &HashMap<u64, [u8; 32]>) {
        if let Some(rendered) = &mut self.rendered_markdown {
            for entry in &mut rendered.pi_entries {
                entry.prompt_fingerprint = fingerprints.get(&entry.key).copied();
            }
        }
    }

    pub(crate) fn from_generated_text(
        label: &'static str,
        generated_text::GeneratedText { text, tones }: generated_text::GeneratedText,
    ) -> Self {
        let mut document = Self::from_text(&text);
        document.generated = Some(Box::new(generated_text::GeneratedStyle { label, tones }));
        document
    }

    pub(crate) fn generated_label(&self) -> Option<&'static str> {
        self.generated.as_ref().map(|generated| generated.label)
    }

    pub(crate) fn same_generated_style(&self, other: &Self) -> bool {
        self.generated == other.generated
    }

    pub(crate) fn pi_tone_at(&self, offset: usize) -> rendered_markdown::PiTone {
        if let Some(rendered) = &self.rendered_markdown {
            rendered.pi_tone_at(offset)
        } else if let Some(generated) = &self.generated {
            rendered_markdown::PiTone::at(&generated.tones, offset)
        } else {
            rendered_markdown::PiTone::Plain
        }
    }

    pub(crate) fn read_only_reason(&self) -> Option<&'static str> {
        if self.generated.is_some() {
            Some("Generated buffer is read-only")
        } else if self.is_nest() {
            Some("Nest transcript is read-only")
        } else if self.is_pi() {
            Some("Pi transcript is read-only")
        } else if self.rendered_markdown.is_some() {
            Some("Rendered Markdown is read-only")
        } else {
            self.web_url.as_ref().map(|_| "Web documents are read-only")
        }
    }

    pub(crate) fn from_nest_draft(text: &str) -> Self {
        let mut document = Self::from_text(text);
        document.nest_draft = true;
        document
    }

    pub(crate) fn is_nest_draft(&self) -> bool {
        self.nest_draft
    }

    pub(crate) fn is_nest(&self) -> bool {
        self.rendered_markdown
            .as_ref()
            .is_some_and(|rendered| rendered.source == rendered_markdown::Source::Nest)
    }

    #[cfg(test)]
    pub(crate) fn from_pi_draft(text: &str) -> Self {
        Self::from_pi_draft_snapshot(&RichText::plain(text))
    }

    pub(crate) fn from_pi_draft_snapshot(content: &RichText) -> Self {
        let mut document = Self::from_rich_snapshot(content);
        document.pi_draft = true;
        document
    }

    /// Load validated content as the history root, not as an edit.
    pub(crate) fn from_rich_snapshot(content: &RichText) -> Self {
        let mut document = Self::from_text(content.text());
        if content.is_rich() {
            document.history[0] = Arc::new(Revision {
                rich_spans: content.shared_spans(),
                annotation_rows: annotation_rows::project(&document.text, content.spans()).into(),
                ..Revision::default()
            });
        }
        document
    }

    pub(crate) fn is_pi_draft(&self) -> bool {
        self.pi_draft
    }

    pub(crate) fn is_pi(&self) -> bool {
        self.rendered_markdown
            .as_ref()
            .is_some_and(|rendered| rendered.source == rendered_markdown::Source::Pi)
    }

    pub(crate) fn local_source_path(&self) -> Option<&Path> {
        self.path()
            .or_else(|| match &self.rendered_markdown()?.source {
                rendered_markdown::Source::Local(path) => Some(path.as_path()),
                _ => None,
            })
    }

    pub(crate) fn checkout_root(&self) -> Option<&Path> {
        self.checkout_root.as_deref()
    }

    pub(crate) fn rendered_label(&self) -> Option<String> {
        let label = match &self.rendered_markdown()?.source {
            rendered_markdown::Source::Local(path) => path.to_string_lossy(),
            rendered_markdown::Source::Web(url) => (&url[..url::Position::AfterPath]).into(),
            rendered_markdown::Source::Nest => return Some("Nest".into()),
            rendered_markdown::Source::Pi => return Some("Pi".into()),
        };
        Some(format!("{label} [Rendered]"))
    }

    pub(crate) fn web_label(&self) -> Option<&str> {
        self.web_url().map(|url| &url[..url::Position::AfterPath])
    }

    /// A name for file-type detection, not necessarily a local file path.
    pub(crate) fn source_path(&self) -> Option<&Path> {
        self.path()
            .or_else(|| self.web_url().map(|url| Path::new(url.path())))
    }

    pub fn snapshot(&self) -> Rope {
        self.text.clone()
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub(crate) fn resume_after_revision(&mut self, prior: u64) {
        self.revision = prior + 1;
        self.recent_edits.floor = self.revision;
    }
    /// Replace end-of-line decorations for this revision; late results cannot paint newer text.
    pub fn set_virtual_text(
        &mut self,
        revision: u64,
        rows: impl IntoIterator<Item = (usize, Vec<VirtualTextChunk>)>,
    ) -> bool {
        if self.revision != revision {
            return false;
        }
        self.virtual_text.replace(self.line_count(), rows);
        true
    }

    /// Display-only chunks on the zero-based line, in drawing order.
    pub fn virtual_text(&self, line: usize) -> &[VirtualTextChunk] {
        self.virtual_text.line(line)
    }

    pub(crate) fn edits_since(
        &self,
        revision: u64,
    ) -> Option<impl DoubleEndedIterator<Item = Splice> + Clone + '_> {
        if revision < self.recent_edits.floor || revision > self.revision {
            return None;
        }
        let changes = &self.recent_edits.changes;
        let index = changes.partition_point(|(at, _)| *at <= revision);
        Some(changes.range(index..).map(|(_, splice)| *splice))
    }
    pub fn is_dirty(&self) -> bool {
        !self.nest_draft && !self.pi_draft && self.saved != Some(self.current)
    }
    pub fn len(&self) -> usize {
        self.text.byte_len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn indent_unit(&self) -> &'static str {
        self.indentation.map_or_else(
            || {
                if self
                    .path()
                    .and_then(|path| path.extension())
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| matches!(ext, "py" | "pyi"))
                {
                    "    "
                } else {
                    "  "
                }
            },
            indentation::Indentation::unit,
        )
    }
    pub fn newline(&self) -> &'static str {
        self.newline
    }

    /// An empty document has one editable line. EOF after a newline is also editable.
    pub fn line_count(&self) -> usize {
        let rows = self.annotation_rows();
        if rows.is_empty() {
            self.text.line_len()
                + usize::from(self.is_empty() || self.text.byte(self.len() - 1) == b'\n')
        } else {
            rows.len()
        }
    }
    pub fn line_start(&self, line: usize) -> usize {
        if !self.annotation_rows().is_empty() {
            self.annotation_rows()
                .get(line)
                .map_or(self.len(), |row| row.range.start)
        } else if line >= self.text.line_len() {
            self.len()
        } else {
            self.text.byte_of_line(line)
        }
    }
    pub fn line(&self, line: usize) -> String {
        self.line_slice(line).to_string()
    }
    pub(crate) fn line_bytes(&self, line: usize) -> impl Iterator<Item = u8> + '_ {
        self.line_slice(line).bytes()
    }
    fn line_slice(&self, line: usize) -> crop::RopeSlice<'_> {
        if !self.annotation_rows().is_empty() {
            self.text
                .byte_slice(self.line_start(line)..self.line_end(line))
        } else if line < self.text.line_len() {
            self.text.line(line)
        } else {
            self.text.byte_slice(self.len()..)
        }
    }
    pub fn line_end(&self, line: usize) -> usize {
        if !self.annotation_rows().is_empty() {
            self.annotation_rows()
                .get(line)
                .map_or(self.len(), |row| row.range.end)
        } else if line < self.text.line_len() {
            self.text.byte_of_line(line) + self.text.line(line).byte_len()
        } else {
            self.len()
        }
    }
    /// Logical line containing the given UTF-8 character boundary.
    pub fn line_of(&self, offset: usize) -> usize {
        let rows = self.annotation_rows();
        if rows.is_empty() {
            self.text
                .line_of_byte(offset.min(self.len()))
                .min(self.line_count() - 1)
        } else {
            rows.partition_point(|row| row.range.start <= offset)
                .saturating_sub(1)
        }
    }
    /// Inclusive logical lines touched by a half-open byte range whose endpoints
    /// are UTF-8 character boundaries. A nonempty range ending at a line start
    /// excludes that line. An empty range (e.g. a deletion) belongs to its offset's line.
    pub fn lines_touched(&self, range: Range<usize>) -> RangeInclusive<usize> {
        debug_assert!(range.start <= range.end && range.end <= self.len());
        let first = self.line_of(range.start);
        if range.is_empty() {
            return first..=first;
        }
        let last = self.line_of(range.end);
        // Use the exclusive boundary rather than a byte inside the last scalar.
        first..=last - usize::from(range.end == self.line_start(last))
    }

    pub fn slice(&self, range: Range<usize>) -> String {
        self.text.byte_slice(range).to_string()
    }

    pub fn previous_grapheme(&self, offset: usize) -> usize {
        if offset == 0 {
            return 0;
        }
        if let Some(span) = self.annotation_at(offset - 1) {
            return span.range.start;
        }
        let line = self.line_of(offset);
        let start = if offset == self.line_start(line) && line > 0 {
            self.line_start(line - 1)
        } else {
            self.line_start(line)
        };
        let slice = self.text.byte_slice(start..offset);
        // Crop 0.4.3's reverse grapheme iterator can underflow on ZWJ emoji
        // inside a nonempty prefix. Boundary queries avoid that iterator and
        // do not allocate or flatten the line.
        let mut boundary = slice.byte_len().saturating_sub(1);
        while boundary > 0 && !slice.is_grapheme_boundary(boundary) {
            boundary -= 1;
        }
        start + boundary
    }
    pub fn next_grapheme(&self, offset: usize) -> usize {
        if offset >= self.len() {
            return self.len();
        }
        if let Some(span) = self.annotation_at(offset) {
            return span.range.end;
        }
        let line = self.line_of(offset);
        let end = if line + 1 < self.line_count() {
            self.line_start(line + 1)
        } else {
            self.len()
        };
        let slice = self.text.byte_slice(offset..end);
        offset + slice.graphemes().next().map_or(0, |g| g.len())
    }
    pub fn begin_group(&mut self) {
        self.grouping = true;
        self.group_node = None;
    }
    pub fn end_group(&mut self, cursor: usize) {
        if let Some(id) = self.group_node
            && cursor <= self.len()
            && self.text.is_char_boundary(cursor)
        {
            Arc::make_mut(&mut self.history[id]).cursor_after = cursor;
        }
        self.grouping = false;
        self.group_node = None;
    }

    pub fn apply(
        &mut self,
        transaction: Transaction,
        before: usize,
        after: usize,
    ) -> Result<(), &'static str> {
        self.apply_observing(transaction, before, after, |_, _, _, _| {})
    }

    /// Replace a byte range with a rich snapshot in one undoable edit.
    pub fn replace_rich(
        &mut self,
        range: Range<usize>,
        content: RichText,
        before: usize,
        after: usize,
    ) -> Result<(), &'static str> {
        let (text, spans) = content.into_parts();
        self.apply_with_rich_spans(
            Transaction::replace(range, text),
            &[spans],
            before,
            after,
            |_, _, _, _| {},
        )
    }

    /// Report each committed text splice in the coordinate space where it was applied.
    pub(crate) fn apply_observing(
        &mut self,
        transaction: Transaction,
        before: usize,
        after: usize,
        changed: impl FnMut(usize, usize, usize, Option<usize>),
    ) -> Result<(), &'static str> {
        self.apply_with_rich_spans(transaction, &[], before, after, changed)
    }

    pub(crate) fn apply_with_rich_spans(
        &mut self,
        transaction: Transaction,
        inserted_spans: &[Arc<[RichSpan]>],
        before: usize,
        after: usize,
        mut changed: impl FnMut(usize, usize, usize, Option<usize>),
    ) -> Result<(), &'static str> {
        if let Some(reason) = self.read_only_reason() {
            return Err(reason);
        }
        if before > self.len() || !self.text.is_char_boundary(before) {
            return Err("invalid original cursor");
        }
        if !self.accepts_rich_text() && inserted_spans.iter().any(|spans| !spans.is_empty()) {
            return Err(rich_text::PLAIN_DESTINATION);
        }
        let mut next = self.text.clone();
        let mut spans = self.history[self.current].rich_spans.clone();
        let mut changes = Vec::new();
        for (index, edit) in transaction.edits.into_iter().enumerate() {
            let r = edit.range;
            if r.start > r.end
                || r.end > next.byte_len()
                || !next.is_char_boundary(r.start)
                || !next.is_char_boundary(r.end)
            {
                return Err("edit range is not a valid UTF-8 boundary");
            }
            let removed = next.byte_slice(r.clone()).to_string();
            let same_text = removed == edit.text;
            let inserted = inserted_spans.get(index);
            if same_text && inserted.is_none() {
                continue;
            }
            if !spans.is_empty() || inserted.is_some_and(|spans| !spans.is_empty()) {
                let remapped = rich_text::splice_spans(
                    &spans,
                    r.clone(),
                    edit.text.len(),
                    inserted.map_or(&[], AsRef::as_ref),
                )?;
                if same_text && remapped == spans {
                    continue;
                }
                spans = remapped;
            } else if same_text {
                continue;
            }
            let following = if same_text {
                None
            } else {
                // In pre-splice coordinates: ending right at a line start
                // can still join that row to the preceding one.
                let following = next.line_of_byte(r.end) + 1;
                let following = (following < next.line_len()).then(|| next.byte_of_line(following));
                next.replace(r.clone(), &edit.text);
                following
            };
            changes.push((
                Change {
                    start: r.start,
                    removed: removed.into(),
                    inserted: edit.text.into(),
                },
                following,
            ));
        }
        if changes.is_empty() {
            return Ok(());
        }
        if after > next.byte_len() || !next.is_char_boundary(after) {
            return Err("invalid resulting cursor");
        }
        let id = if self.grouping && self.group_node == Some(self.current) {
            self.current
        } else {
            let id = self.history.len();
            Arc::make_mut(&mut self.history[self.current]).preferred_child = Some(id);
            self.history.push(Arc::new(Revision {
                parent: self.current,
                cursor_before: before,
                timestamp: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs(),
                ..Revision::default()
            }));
            self.current = id;
            if self.grouping {
                self.group_node = Some(id);
            }
            id
        };
        let first_change = self.history[id].changes.len();
        for (index, (change, following)) in changes.iter().enumerate() {
            if change.removed == change.inserted {
                continue;
            }
            let (removed, inserted) = (change.removed.len(), change.inserted.len());
            self.diagnostic_display.splice(
                (id, first_change + index),
                false,
                Splice {
                    start: change.start,
                    removed,
                    inserted,
                },
            );
            self.recent_edits
                .push(self.revision + 1, change.start, removed, inserted);
            changed(change.start, removed, inserted, *following);
        }
        let node = Arc::make_mut(&mut self.history[id]);
        node.changes
            .extend(changes.into_iter().map(|(change, _)| change));
        node.cursor_after = after;
        node.annotation_rows = annotation_rows::project(&next, &spans).into();
        node.rich_spans = spans;
        self.text = next;
        self.revision += 1;
        self.clear_revision_decorations();
        Ok(())
    }

    /// Indentation target of the current undo transaction, in current coordinates.
    pub(crate) fn last_changed_lines_for_indent(&self) -> Option<RangeInclusive<usize>> {
        let mut changes = self.history[self.current].changes.iter();
        let first = changes.next()?;
        let begins_with_inserted_break = |change: &Change| {
            change.removed.is_empty() && change.inserted.starts_with(['\n', '\r'])
        };
        let mut leading_break = begins_with_inserted_break(first);
        let mut start = first.start;
        let mut end = first.start + first.inserted.len();
        for change in changes {
            let removed_end = change.start + change.removed.len();
            let inserted_end = change.start + change.inserted.len();
            if end >= removed_end {
                end = end - change.removed.len() + change.inserted.len();
            } else if end > change.start {
                end = inserted_end;
            }
            if change.start <= start {
                start = change.start;
                leading_break = begins_with_inserted_break(change);
            }
            end = end.max(inserted_end);
        }
        let lines = self.lines_touched(start..end);
        let first_line = *lines.start();
        let next_line = first_line + 1;
        // An opening break can attach a paste or `o` to an existing line
        // without changing that line's body. Shift the new lines, not it.
        if leading_break
            && next_line < self.line_count()
            && self.line_start(first_line) < start
            && start == self.line_end(first_line)
            && self.line_start(next_line) <= end
        {
            return Some(next_line..=(*lines.end()).max(next_line));
        }
        Some(lines)
    }

    pub fn undo(&mut self) -> Option<usize> {
        self.undo_observing(|_, _, _| {})
    }
    pub(crate) fn undo_observing(
        &mut self,
        mut changed: impl FnMut(usize, usize, usize),
    ) -> Option<usize> {
        self.end_group(self.history[self.current].cursor_after);
        if self.current == 0 {
            return None;
        }
        let node = &self.history[self.current];
        for (index, change) in node.changes.iter().enumerate().rev() {
            if change.removed == change.inserted {
                continue;
            }
            let (removed, inserted) = (change.inserted.len(), change.removed.len());
            self.diagnostic_display.splice(
                (self.current, index),
                true,
                Splice {
                    start: change.start,
                    removed,
                    inserted,
                },
            );
            self.recent_edits
                .push(self.revision + 1, change.start, removed, inserted);
            changed(change.start, removed, inserted);
            self.text.replace(
                change.start..change.start + change.inserted.len(),
                &change.removed,
            );
        }
        let cursor = node.cursor_before;
        self.current = node.parent;
        self.revision += 1;
        self.clear_revision_decorations();
        Some(cursor)
    }
    pub fn redo(&mut self) -> Option<usize> {
        self.redo_observing(|_, _, _| {})
    }
    pub(crate) fn redo_observing(
        &mut self,
        mut changed: impl FnMut(usize, usize, usize),
    ) -> Option<usize> {
        self.end_group(self.history[self.current].cursor_after);
        let id = self.history[self.current].preferred_child?;
        for (index, change) in self.history[id].changes.iter().enumerate() {
            if change.removed == change.inserted {
                continue;
            }
            let (removed, inserted) = (change.removed.len(), change.inserted.len());
            self.diagnostic_display.splice(
                (id, index),
                false,
                Splice {
                    start: change.start,
                    removed,
                    inserted,
                },
            );
            self.recent_edits
                .push(self.revision + 1, change.start, removed, inserted);
            changed(change.start, removed, inserted);
            self.text.replace(
                change.start..change.start + change.removed.len(),
                &change.inserted,
            );
        }
        self.current = id;
        self.revision += 1;
        self.clear_revision_decorations();
        Some(self.history[id].cursor_after)
    }
    /// Select an existing direct child for redo without discarding sibling branches.
    pub fn choose_redo_branch(&mut self, id: usize) -> bool {
        if id > 0
            && self
                .history
                .get(id)
                .is_some_and(|n| n.parent == self.current)
        {
            Arc::make_mut(&mut self.history[self.current]).preferred_child = Some(id);
            true
        } else {
            false
        }
    }
    pub fn history_len(&self) -> usize {
        self.history.len()
    }
    pub fn history_entry(&self, id: usize) -> Option<HistoryEntry> {
        let node = self.history.get(id)?;
        Some(HistoryEntry {
            id,
            parent: (id != 0).then_some(node.parent),
            preferred_child: node.preferred_child,
            timestamp: node.timestamp,
            current: self.current == id,
            saved: self.saved == Some(id),
        })
    }
    pub fn current_history_id(&self) -> usize {
        self.current
    }

    pub fn visit_history(&mut self, target: usize) -> Option<usize> {
        self.visit_history_observing(target, |_, _, _| {})
    }
    pub(crate) fn visit_history_observing(
        &mut self,
        target: usize,
        mut changed: impl FnMut(usize, usize, usize),
    ) -> Option<usize> {
        if target >= self.history.len() {
            return None;
        }
        let (mut from, mut to) = (self.current, target);
        let mut down = Vec::new();
        while from != to {
            if from > to {
                from = self.history[from].parent;
            } else {
                down.push(to);
                to = self.history[to].parent;
            }
        }
        let mut cursor = self.history[self.current].cursor_after;
        while self.current != from {
            cursor = self.undo_observing(&mut changed)?;
        }
        for id in down.into_iter().rev() {
            self.choose_redo_branch(id);
            cursor = self.redo_observing(&mut changed)?;
        }
        Some(cursor)
    }

    pub fn redo_branches(&self) -> Vec<usize> {
        self.history
            .iter()
            .enumerate()
            .skip(1)
            .filter(|(_, n)| n.parent == self.current)
            .map(|(i, _)| i)
            .collect()
    }
    pub fn prepare_save(&mut self, cursor: usize) -> io::Result<SaveRequest> {
        let path = self
            .path
            .clone()
            .ok_or_else(|| io::Error::other("No file name"))?;
        Ok(self.prepare_write(cursor, path, self.disk.clone(), self.history_dir.clone()))
    }

    /// Save a scratch document or export a copy without replacing an existing file.
    pub(crate) fn prepare_create(
        &mut self,
        cursor: usize,
        path: PathBuf,
        scratch_history: Option<PathBuf>,
    ) -> SaveRequest {
        let history = if self.path.is_none() {
            scratch_history
        } else if self.path.as_ref() == Some(&path) {
            self.history_dir.clone()
        } else {
            None
        };
        self.prepare_write(cursor, path, Arc::new(None), history)
    }

    fn prepare_write(
        &mut self,
        cursor: usize,
        path: PathBuf,
        expected: Arc<Option<Vec<u8>>>,
        history_dir: Option<PathBuf>,
    ) -> SaveRequest {
        self.end_group(cursor);
        SaveRequest {
            path,
            text: self.snapshot(),
            history_id: self.current,
            expected,
            history: history_dir.map(|dir| (dir, self.history.clone())),
        }
    }

    pub fn finish_save(&mut self, saved: Saved) {
        if self.path.as_ref().is_some_and(|path| *path != saved.path) {
            // :w PATH on an already named document exports a copy.
            return;
        }
        self.path = Some(saved.path);
        self.checkout_root = saved.checkout_root;
        self.history_dir = saved.history_dir;
        self.saved = Some(saved.history_id);
        self.disk = saved.disk;
        self.history_warning = saved.history_warning;
    }

    pub fn prepare_file_check(&self) -> Option<FileCheck> {
        Some(FileCheck {
            compare: None,
            path: self.path.clone()?,
            revision: self.revision,
            expected: self.disk.clone(),
        })
    }

    pub(crate) fn comparison_is_current(&self, observation: &FileObservation) -> bool {
        observation.revision == self.revision && Arc::ptr_eq(&observation.expected, &self.disk)
    }

    /// Acknowledge only the reviewed bytes. Saving must still check them again.
    pub(crate) fn accept_comparison(&mut self, observation: FileObservation, matches_disk: bool) {
        if matches_disk {
            self.saved = Some(self.current);
        } else if observation.actual != *self.disk {
            self.saved = None;
        }
        self.disk = Arc::new(observation.actual);
    }

    pub fn observe_file(&mut self, observation: FileObservation) -> io::Result<ExternalChange> {
        match self.reload_file(observation, false, false)? {
            ExternalChange::Stale => Ok(ExternalChange::Unchanged),
            change => Ok(change),
        }
    }

    pub(crate) fn reload_file(
        &mut self,
        observation: FileObservation,
        explicit: bool,
        discard_edits: bool,
    ) -> io::Result<ExternalChange> {
        if observation.revision != self.revision || !Arc::ptr_eq(&observation.expected, &self.disk)
        {
            return Ok(ExternalChange::Stale);
        }
        if !explicit && observation.actual == *self.disk {
            return Ok(ExternalChange::Unchanged);
        }
        let Some(bytes) = observation.actual else {
            return Ok(ExternalChange::Missing);
        };
        if self.is_dirty() && !discard_edits {
            return Ok(ExternalChange::Conflict);
        }
        let text = std::str::from_utf8(&bytes).map_err(io::Error::other)?;
        let mut reloaded = Self::from_text(text);
        reloaded.path = self.path.clone();
        reloaded.checkout_root = self.checkout_root.clone();
        reloaded.history_dir = self.history_dir.clone();
        reloaded.revision = self.revision + 1;
        reloaded.recent_edits.floor = reloaded.revision;
        reloaded.disk = Arc::new(Some(bytes));
        // Old undo transactions refer to the previous text, so reload starts a
        // fresh history rather than applying those transactions to new contents.
        *self = reloaded;
        Ok(ExternalChange::Reloaded)
    }
}
