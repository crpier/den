//! Only the highlighted candidate gets a preview job. It never opens a buffer.
use super::{Picker, Source, Target, Workspace, capture};
use crate::{document::Severity, editing::LookupKind, syntax};
use crop::Rope;
use rustix::fs::OFlags;
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{self, Read},
    ops::Range,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

const MAX_BYTES: usize = 256 * 1024;
const ROW_BATCH: usize = 16;
const ROW_CACHE: usize = 256;
const ROW_BYTES: usize = 1024;

#[derive(Default)]
pub(super) struct RowSyntax {
    pub viewport: Range<usize>,
    pending: Option<Arc<AtomicBool>>,
    cache: BTreeMap<usize, Vec<syntax::Span>>,
}

impl RowSyntax {
    pub(super) fn colors(&self, index: usize) -> &[syntax::Span] {
        self.cache.get(&index).map_or(&[], Vec::as_slice)
    }
}

impl Drop for RowSyntax {
    fn drop(&mut self) {
        if let Some(token) = &self.pending {
            token.store(true, Ordering::Relaxed);
        }
    }
}

struct CodeRow {
    index: usize,
    path: PathBuf,
    text: String,
}

#[derive(Default)]
pub(super) struct Selection {
    index: Option<usize>,
    token: Option<Arc<AtomicBool>>,
    result: Option<Preview>,
}

impl Selection {
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }
}

impl Drop for Selection {
    fn drop(&mut self) {
        if let Some(token) = &self.token {
            token.store(true, Ordering::Relaxed);
        }
    }
}

pub(crate) enum Preview {
    Text {
        text: Rope,
        syntax: Vec<syntax::Span>,
        line: Option<usize>,
    },
    Directory(Vec<(String, bool)>),
    Diff(String),
    Message(&'static str),
}

enum Input {
    File(PathBuf, Option<usize>),
    Grep(super::grep::Hit),
    GrepBuffer(super::grep::Hit, Rope),
    Buffer(Rope, Option<PathBuf>, Option<usize>),
    Message(&'static str),
    Directory(PathBuf),
    Register(crate::editing::registers::RegisterValue),
    Diff(PathBuf, String),
    Rows(Vec<CodeRow>),
}

pub struct PickerPreviewRequest {
    input: Input,
    token: Arc<AtomicBool>,
}

pub struct PickerPreviewResponse {
    preview: Option<Preview>,
    rows: Option<Vec<(usize, Vec<syntax::Span>)>>,
    token: Arc<AtomicBool>,
}

pub(crate) enum RowKind<'a> {
    File,
    Buffer {
        id: usize,
        status: &'static str,
        dirty: bool,
        tabs: &'a [(usize, bool)],
    },
    Project,
    CurrentChoice(bool),
    PiThinking(bool),
    PiSession {
        title: &'a str,
        directory: &'a str,
        named: bool,
        attached: bool,
        outside_scope: bool,
        last_message_age: Option<&'a str>,
    },
    Nest(bool),
    PiExchange {
        reply: bool,
    },
    Register(char),
    Bookmark(&'a str),
    Changed(&'a str),
    Diagnostic(Severity, Option<&'a str>),
    Keymap,
    PiCommand(super::super::pi::PiCommandKind, &'a str),
    Symbol {
        kind: u8,
        depth: usize,
    },
}

impl Picker {
    pub(crate) fn row_kind(&self, row: usize) -> Option<RowKind<'_>> {
        Some(match self.target(row)? {
            Target::Document {
                id,
                status,
                dirty,
                tabs,
            } => RowKind::Buffer {
                tabs,
                id: *id,
                status,
                dirty: *dirty,
            },
            Target::Project(_) => RowKind::Project,
            Target::PiSession {
                title_bytes,
                named,
                attached,
                outside_scope,
                last_message_age,
                ..
            } => {
                let (title, suffix) = self.label(row)?.split_at(*title_bytes);
                RowKind::PiSession {
                    title,
                    directory: suffix.strip_prefix(super::pi_sessions::SEPARATOR)?,
                    named: *named,
                    attached: *attached,
                    outside_scope: *outside_scope,
                    last_message_age: last_message_age.as_deref(),
                }
            }
            Target::Nest { choice, .. } => RowKind::Nest(choice.current),
            Target::Register(entry) => RowKind::Register(entry.letter),
            Target::PiChoice(_) => RowKind::CurrentChoice(false),
            Target::PiCommand { kind, detail, .. } => RowKind::PiCommand(*kind, detail),
            Target::PiExchange(passage) => RowKind::PiExchange {
                reply: passage.reply,
            },
            Target::PiThinking { current, .. } => RowKind::PiThinking(*current),
            Target::Branch { current, .. } | Target::PiModel { current, .. } => {
                RowKind::CurrentChoice(*current)
            }
            Target::SavedPath(_) if self.source == Source::Bookmarks => {
                RowKind::Bookmark(self.label(row)?.split_once("  ")?.0)
            }
            Target::ChangedPath { status, .. } => RowKind::Changed(status),
            Target::Diagnostic { issue, .. } => {
                RowKind::Diagnostic(issue.severity, issue.source.as_deref())
            }
            Target::Keybinding(..) => RowKind::Keymap,
            Target::Lookup(hit) if self.source == Source::Lookup(LookupKind::Symbols) => {
                let (kind, depth) = hit.symbol.unwrap_or_default();
                RowKind::Symbol { kind, depth }
            }
            _ => RowKind::File,
        })
    }

    pub(crate) fn preview_heading(&self) -> String {
        let path = match self.target(self.selected) {
            Some(Target::Path { relative, .. }) => Some(relative.clone()),
            Some(Target::SavedPath(path) | Target::Project(path)) => Some(path.clone()),
            Some(Target::Grep(hit)) => Some(hit.path()),
            Some(Target::Pinned(location)) => Some(location.path.clone()),
            Some(Target::Lookup(hit)) => Some(hit.path.clone()),
            Some(Target::MarkdownHeading { .. }) => return "Markdown".into(),
            Some(Target::PiExchange(_)) => return "Exchange".into(),
            Some(Target::Register(entry)) => {
                let rich = if entry.value.content().is_rich() {
                    " · Rich"
                } else {
                    ""
                };
                return format!("Register [{}]{rich}", entry.letter);
            }
            Some(Target::ChangedPath { status, .. }) if status != "??" => return String::new(),
            Some(Target::ChangedPath { path, .. }) => Some(path.clone()),
            _ => None,
        };
        if let Some(path) = path {
            return path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy()
                .into_owned();
        }
        self.label(self.selected).map_or_else(String::new, |label| {
            let label = label.rsplit('/').next().unwrap_or(label);
            label
                .split_once(':')
                .map_or(label, |(name, _)| name)
                .to_owned()
        })
    }

    pub(crate) fn prepared_preview(&self) -> Option<&Preview> {
        if self.preview.index != self.matches.get(self.selected).copied() {
            return None;
        }
        self.preview.result.as_ref()
    }
}

impl Workspace {
    /// Synchronize the preview job with the selected candidate, not the label
    /// or row number (which can change while the filter is running).
    pub fn next_picker_preview(&mut self) -> Option<PickerPreviewRequest> {
        let picker = self.picker.as_ref()?;
        if !picker.shows_preview() {
            return None;
        }
        let index = picker.matches.get(picker.selected).copied();
        if index == picker.preview.index {
            return None;
        }
        let input = picker.target(picker.selected).and_then(|target| {
            let buffer = |id, line| {
                let doc = self.document_by_id(id)?;
                Some(Input::Buffer(
                    doc.snapshot(),
                    doc.path().map(Path::to_path_buf),
                    line,
                ))
            };
            Some(match target {
                Target::Path { root, relative } => Input::File(root.join(relative), None),
                Target::Document { id, .. } => match self.open_item_preview(*id) {
                    Ok((doc, line)) => {
                        Input::Buffer(doc.snapshot(), doc.path().map(Path::to_path_buf), line)
                    }
                    Err(message) => Input::Message(message),
                },
                Target::Diagnostic {
                    document, issue, ..
                } => return buffer(*document, Some(issue.line)),
                Target::SavedPath(path) => Input::File(path.clone(), None),
                Target::ChangedPath { path, status } if status == "??" => {
                    Input::File(path.clone(), None)
                }
                Target::ChangedPath { path, status } => Input::Diff(path.clone(), status.clone()),
                Target::Project(path) => Input::Directory(path.clone()),
                Target::Register(entry) => Input::Register(entry.value.clone()),
                Target::PiExchange(passage) => {
                    Input::Buffer(Rope::from(passage.preview()), None, None)
                }
                Target::Grep(hit) if hit.modified() => {
                    let path = hit.path();
                    let (_, doc) = self.open_documents().find(|(_, doc)| {
                        doc.path() == Some(path.as_path()) && doc.len() <= MAX_BYTES
                    })?;
                    Input::GrepBuffer(hit.clone(), doc.snapshot())
                }
                Target::Grep(hit) => Input::Grep(hit.clone()),
                Target::Pinned(location) => {
                    if let Some((_, doc)) = self
                        .open_documents()
                        .find(|(_, doc)| doc.path() == Some(location.path.as_path()))
                    {
                        Input::Buffer(
                            doc.snapshot(),
                            Some(location.path.clone()),
                            Some(location.at.0),
                        )
                    } else {
                        Input::File(location.path.clone(), Some(location.at.0))
                    }
                }
                Target::Lookup(hit) => {
                    if let Some((_, doc)) = self.open_documents().find(|(_, doc)| {
                        doc.path() == Some(hit.path.as_path())
                            && hit.revision == Some(doc.revision())
                    }) {
                        Input::Buffer(doc.snapshot(), Some(hit.path.clone()), Some(hit.line))
                    } else if hit.revision.is_none() {
                        Input::File(hit.path.clone(), Some(hit.line))
                    } else {
                        return None;
                    }
                }
                Target::MarkdownHeading { origin, offset } => {
                    if *origin != self.lookup_origin() {
                        return None;
                    }
                    return buffer(
                        self.active_document_id(),
                        Some(self.document.line_of(*offset)),
                    );
                }
                Target::Nest { choice, .. } => {
                    return choice
                        .preview
                        .as_ref()
                        .map(|text| Input::Buffer(Rope::from(text.as_str()), None, None));
                }
                Target::Keybinding(..)
                | Target::Branch { .. }
                | Target::PiModel { .. }
                | Target::PiThinking { .. }
                | Target::PiSession { .. }
                | Target::PiChoice(_)
                | Target::PiCommand { .. }
                | Target::Exploration(_) => {
                    return None;
                }
            })
        });
        let picker = self.picker.as_mut().unwrap();
        let token = Arc::new(AtomicBool::new(false));
        picker.preview = Selection {
            index,
            token: Some(token.clone()),
            result: None,
        };
        Some(PickerPreviewRequest {
            input: input?,
            token,
        })
    }

    pub fn next_picker_rows(&mut self) -> Option<PickerPreviewRequest> {
        let picker = self.picker.as_mut()?;
        if !picker.shows_preview()
            || picker.row_syntax.pending.is_some()
            || picker.pending.is_some()
        {
            return None;
        }
        let rows: Vec<_> = picker
            .row_syntax
            .viewport
            .clone()
            .filter_map(|row| {
                let index = *picker.matches.get(row)?;
                if picker.row_syntax.cache.contains_key(&index) {
                    return None;
                }
                let (path, text) = match picker.target(row)? {
                    Target::Grep(hit) => (hit.path(), hit.text()),
                    Target::Lookup(hit) if hit.symbol.is_none() => (hit.path.clone(), hit.text()),
                    Target::Pinned(location) if location.code => {
                        (location.path.clone(), location.text.as_str())
                    }
                    _ => return None,
                };
                if text.is_empty() || text.len() > ROW_BYTES || text.chars().any(char::is_control) {
                    return None;
                }
                Some(CodeRow {
                    index,
                    path,
                    text: text.to_owned(),
                })
            })
            .take(ROW_BATCH)
            .collect();
        if rows.is_empty() {
            return None;
        }
        let token = Arc::new(AtomicBool::new(false));
        picker.row_syntax.pending = Some(token.clone());
        Some(PickerPreviewRequest {
            input: Input::Rows(rows),
            token,
        })
    }

    pub fn finish_picker_preview(&mut self, response: PickerPreviewResponse) {
        let mut picker = self.picker.as_mut();
        if let Some(rows) = response.rows {
            while let Some(active) = picker {
                if active
                    .row_syntax
                    .pending
                    .as_ref()
                    .is_some_and(|token| Arc::ptr_eq(token, &response.token))
                {
                    active.row_syntax.pending = None;
                    if active.row_syntax.cache.len() + rows.len() > ROW_CACHE {
                        active.row_syntax.cache.clear();
                    }
                    active.row_syntax.cache.extend(rows);
                    return;
                }
                picker = active.previous_picker_mut();
            }
            return;
        }
        let matches = |picker: &Picker| {
            picker
                .preview
                .token
                .as_ref()
                .is_some_and(|token| Arc::ptr_eq(token, &response.token))
        };
        while picker.as_ref().is_some_and(|picker| !matches(picker)) {
            picker = picker.and_then(Picker::previous_picker_mut);
        }
        if let Some(picker) = picker
            && picker.preview.index == picker.matches.get(picker.selected).copied()
        {
            picker.preview.result = response.preview;
        }
    }
}

impl PickerPreviewRequest {
    pub fn canceled(&self) -> bool {
        self.token.load(Ordering::Relaxed)
    }

    pub fn run(self) -> PickerPreviewResponse {
        if self.canceled() {
            return PickerPreviewResponse {
                preview: None,
                rows: None,
                token: self.token,
            };
        }
        let preview = match self.input {
            Input::File(path, line) => {
                read_text(&path).map(|text| text_preview(text.into(), Some(&path), line))
            }
            Input::GrepBuffer(hit, text) => {
                let line = hit.position().0;
                if line < text.line_len() && text.line(line) == hit.text() {
                    Ok(text_preview(text, Some(&hit.path()), Some(line)))
                } else {
                    Err(io::Error::other("use captured grep context"))
                }
            }
            Input::Grep(hit) => {
                let path = hit.path();
                let line = hit.position().0;
                read_text(&path).and_then(|text| {
                    if text.len() > MAX_BYTES || text.lines().nth(line) != Some(hit.text()) {
                        return Err(io::Error::other("use saved grep context"));
                    }
                    Ok(text_preview(text.into(), Some(&path), Some(line)))
                })
            }
            Input::Buffer(text, path, line) => Ok(text_preview(text, path.as_deref(), line)),
            Input::Message(message) => Ok(Preview::Message(message)),
            Input::Directory(path) => directory(&path, &self.token).map(Preview::Directory),
            Input::Register(value) => Ok(register_preview(value.text())),
            Input::Diff(path, status) => diff(&path, &status, &self.token).map(Preview::Diff),
            Input::Rows(rows) => {
                return PickerPreviewResponse {
                    preview: None,
                    rows: Some(
                        rows.into_iter()
                            .map(|row| {
                                (row.index, syntax::snippet_highlights(&row.path, &row.text))
                            })
                            .collect(),
                    ),
                    token: self.token,
                };
            }
        };
        PickerPreviewResponse {
            preview: preview.ok(),
            rows: None,
            token: self.token,
        }
    }
}

fn register_preview(text: &str) -> Preview {
    let text = if text.len() <= MAX_BYTES {
        Rope::from(text)
    } else {
        let prefix = String::from_utf8_lossy(&text.as_bytes()[..MAX_BYTES - 32]);
        Rope::from(format!("{prefix}\n… Preview truncated"))
    };
    text_preview(text, None, None)
}

fn text_preview(text: Rope, path: Option<&Path>, line: Option<usize>) -> Preview {
    if text.byte_len() > MAX_BYTES {
        return Preview::Message("File too large to preview");
    }
    let syntax = path.map_or_else(Vec::new, |path| syntax::preview_highlights(path, &text));
    Preview::Text { text, syntax, line }
}

fn read_text(path: &Path) -> io::Result<String> {
    // Nonblocking open also prevents a replaced path (e.g. a FIFO) from
    // stalling the sole picker preview worker.
    let file = OpenOptions::new()
        .read(true)
        .custom_flags((OFlags::NONBLOCK | OFlags::NOFOLLOW).bits() as i32)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    let mut text = String::new();
    file.take(MAX_BYTES as u64 + 1).read_to_string(&mut text)?;
    if text.contains('\0') {
        return Err(io::Error::other("binary file"));
    }
    Ok(text)
}

fn directory(path: &Path, canceled: &AtomicBool) -> io::Result<Vec<(String, bool)>> {
    let mut entries: Vec<_> = fs::read_dir(path)?
        .take(1024)
        .take_while(|_| !canceled.load(Ordering::Relaxed))
        .filter_map(Result::ok)
        .map(|entry| {
            (
                entry.file_name().to_string_lossy().into_owned(),
                entry.file_type().is_ok_and(|kind| kind.is_dir()),
            )
        })
        .collect();
    entries.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    Ok(entries)
}

fn diff(path: &Path, status: &str, canceled: &AtomicBool) -> io::Result<String> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("missing Git path"))?;
    let mut command = Command::new("git");
    command.current_dir(parent).args([
        "--no-optional-locks",
        "--literal-pathspecs",
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
    ]);
    match status.as_bytes() {
        [b' ', _] => {}
        [_, b' '] => {
            command.arg("--cached");
        }
        _ => {
            command.arg("HEAD");
        }
    }
    let (status, output) = capture(
        command.arg("--").arg(path),
        "Git preview",
        MAX_BYTES,
        canceled,
    )?;
    if !status.success() {
        return Err(io::Error::other("Git diff is unavailable"));
    }
    Ok(String::from_utf8_lossy(&output).into_owned())
}

pub(super) fn short_pattern(text: &str) -> String {
    let mut chars = text.chars();
    let mut short: String = chars.by_ref().take(20).collect();
    if chars.next().is_some() {
        short.push('…');
    }
    short
}
