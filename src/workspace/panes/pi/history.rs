//! A bounded, read-only snapshot of the attached session's verified native branch.
use std::{
    collections::HashMap,
    fs::{File, OpenOptions},
    hash::{DefaultHasher, Hasher},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use serde::Deserialize;
use serde_json::Value;

use super::{Document, DocumentId, Effect, PiRequest, State, Workspace};
use crate::{
    document::rendered_markdown::PiEntryKind,
    editing::panes::PiHistoryAction,
    workspace::{
        PaneId,
        pi::transcript::{MAX_BLOCKS, SavedDisplay, SavedLayout, Transcript, prompt_fingerprint},
    },
};

const MAX_SNAPSHOT_BYTES: u64 = 512 * 1024 * 1024;
const MAX_RECORD_BYTES: usize = 32 * 1024 * 1024;
const MAX_ENTRIES: usize = 250_000;
const MAX_ID_BYTES: usize = 128;
const PAGE_INPUT_BYTES: usize = 256 * 1024;
const PAGE_ENTRIES: usize = 48;

#[cfg(test)]
mod prompt_tests;
#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct History {
    serial: u64,
    pending: Option<Pending>,
    awaiting_leaf: Option<Index>,
    queued: Option<PiHistoryRequest>,
    reader: Option<Reader>,
}

struct Reader {
    document: DocumentId,
    snapshot: Arc<Snapshot>,
    page: usize,
    transcript: Box<Transcript>,
    directory: Option<PathBuf>,
    generation: u64,
    session_file: PathBuf,
}

struct Pending {
    id: u64,
    generation: u64,
    pane: PaneId,
    document: DocumentId,
    cursor: usize,
    revision: u64,
    directory: Option<PathBuf>,
    session_file: PathBuf,
    cancel: Arc<AtomicBool>,
    landing: Landing,
}

enum Landing {
    Start,
    End,
    Prompt(PromptMotion),
}

#[derive(Clone)]
enum PromptMotion {
    BeforeLive {
        anchor: PromptAnchor,
        count: usize,
    },
    BeyondPage {
        page: usize,
        backward: bool,
        count: usize,
    },
}

impl PromptMotion {
    fn backward(&self) -> bool {
        !matches!(
            self,
            Self::BeyondPage {
                backward: false,
                ..
            }
        )
    }
}

#[derive(Clone)]
enum PromptAnchor {
    Native(Arc<str>),
    Fingerprint([u8; 32]),
}

enum PromptMiss {
    Boundary,
    UnknownAnchor,
}

pub struct PiHistoryRequest {
    id: u64,
    cancel: Arc<AtomicBool>,
    work: Work,
}

pub struct PiHistoryReply {
    id: u64,
    result: io::Result<Reply>,
}

enum Work {
    Index(PathBuf),
    First(Box<Index>, String, Option<PromptMotion>),
    Page(Arc<Snapshot>, usize),
    Prompt(Arc<Snapshot>, PromptMotion),
}

enum Reply {
    Index(Index),
    Page {
        snapshot: Arc<Snapshot>,
        page: usize,
        document: Box<Document>,
        transcript: Box<Transcript>,
        prompt: Option<Arc<str>>,
    },
    PromptMiss(PromptMiss),
}

impl PiHistoryRequest {
    pub fn run(self) -> PiHistoryReply {
        let result = match self.work {
            Work::Index(path) => Index::read(path, &self.cancel).map(Reply::Index),
            Work::First(index, leaf, prompt) => {
                index.branch(&leaf, &self.cancel).and_then(|snapshot| {
                    let snapshot = Arc::new(snapshot);
                    if let Some(motion) = prompt {
                        render_prompt(snapshot, motion, &self.cancel)
                    } else {
                        render_page(snapshot, 0, None, &self.cancel)
                    }
                })
            }
            Work::Page(snapshot, page) => render_page(snapshot, page, None, &self.cancel),
            Work::Prompt(snapshot, motion) => render_prompt(snapshot, motion, &self.cancel),
        };
        PiHistoryReply {
            id: self.id,
            result,
        }
    }
}

impl History {
    fn cancel(&mut self) {
        if let Some(pending) = self.pending.take() {
            pending.cancel.store(true, Ordering::Relaxed);
        }
        self.awaiting_leaf = None;
        self.queued = None;
    }
}

impl Workspace {
    pub(in crate::workspace) fn pi_history_focused(&self) -> bool {
        self.pi
            .history
            .reader
            .as_ref()
            .is_some_and(|reader| self.active_document_id() == reader.document)
    }

    pub(in crate::workspace::panes) fn pi_history_page(
        &self,
        id: DocumentId,
    ) -> Option<(usize, usize)> {
        let reader = self.pi.history.reader.as_ref()?;
        (id == reader.document).then_some((reader.page + 1, reader.snapshot.pages.len()))
    }

    pub(super) fn pi_history_directory(&self) -> Option<&Path> {
        let reader = self.pi.history.reader.as_ref()?;
        (self.active_document_id() == reader.document)
            .then_some(reader.directory.as_deref())
            .flatten()
    }

    pub(super) fn change_pi_history_display(&mut self, change: SavedDisplay) {
        let id = self.active_document_id();
        let Some(reader) = self
            .pi
            .history
            .reader
            .as_mut()
            .filter(|reader| reader.document == id)
        else {
            return;
        };
        let result = reader
            .transcript
            .change_saved_display(&reader.snapshot.layout(reader.page), change);
        let feedback = match change {
            SavedDisplay::Tools(None) => Some(reader.transcript.tool_display_feedback()),
            SavedDisplay::Thinking => Some(reader.transcript.thinking_display_feedback()),
            SavedDisplay::Tools(Some(_)) => None,
        };
        self.pi.history.cancel();
        match result {
            Ok(document) => {
                self.dismiss_search_for_context_change();
                self.view.pi_reading = true;
                self.update_pi_buffer(id, document, false);
                self.message = feedback.map_or_else(String::new, |mode| format!("{mode} (saved)"));
            }
            Err(error) => self.message = format!("Cannot change Pi history display: {error}"),
        }
    }

    pub(super) fn retire_pi_history(&mut self) {
        self.pi.history.cancel();
        if let Some(reader) = self.pi.history.reader.take() {
            self.retire_pi_snapshot(reader.document);
        }
    }

    pub(super) fn jump_pi_prompt_boundary(
        &mut self,
        backward: bool,
        count: usize,
    ) -> Option<Effect> {
        if self.pi_history_focused() {
            let reader = self.pi.history.reader.as_ref()?;
            if reader.generation != self.pi.generation
                || self.pi.session_file.as_ref() != Some(&reader.session_file)
            {
                self.message = "Pi changed sessions; use :pihistory live to return".into();
                return None;
            }
            if (backward && reader.page + 1 == reader.snapshot.pages.len())
                || (!backward && reader.page == 0)
            {
                self.message = missing_prompt(backward).into();
                return None;
            }
            let motion = PromptMotion::BeyondPage {
                page: reader.page,
                backward,
                count,
            };
            return self.read_pi_history(
                Work::Prompt(Arc::clone(&reader.snapshot), motion.clone()),
                reader.directory.clone(),
                Landing::Prompt(motion),
            );
        }
        if !backward || Some(self.active_document_id()) != self.pi.transcript {
            self.message = missing_prompt(backward).into();
            return None;
        }
        let anchor = self
            .document
            .rendered_markdown()
            .and_then(|rendered| {
                rendered
                    .pi_entries
                    .iter()
                    .find(|entry| entry.kind == PiEntryKind::User)
            })
            .and_then(|entry| {
                if let Some(id) = &entry.native_id {
                    Some(PromptAnchor::Native(Arc::clone(id)))
                } else {
                    entry.prompt_fingerprint.map(PromptAnchor::Fingerprint)
                }
            });
        let Some(anchor) = anchor else {
            self.message = UNKNOWN_PROMPT_ANCHOR.into();
            return None;
        };
        self.open_pi_history(Landing::Prompt(PromptMotion::BeforeLive { anchor, count }))
    }

    pub(super) fn pi_history_command(&mut self, action: PiHistoryAction) -> Option<Effect> {
        let reader = self
            .pi
            .history
            .reader
            .as_ref()
            .map(|reader| reader.document);
        if action == PiHistoryAction::Live {
            self.pi.history.cancel();
            if reader.is_some_and(|id| self.focus_buffer_window(id))
                && let Some(live) = self
                    .pi
                    .transcript
                    .filter(|&id| self.document_by_id(id).is_some())
            {
                self.switch_window_buffer(live);
            } else {
                self.show_pi_transcript();
            }
            return None;
        }
        if self.pi_history_focused() {
            let reader = self.pi.history.reader.as_ref()?;
            if reader.generation != self.pi.generation
                || self.pi.session_file.as_ref() != Some(&reader.session_file)
            {
                self.message = "Pi changed sessions; use :pihistory live to return".into();
                return None;
            }
            let page = if action == PiHistoryAction::Newer {
                reader.page.checked_sub(1)
            } else {
                (reader.page + 1 < reader.snapshot.pages.len()).then_some(reader.page + 1)
            };
            let Some(page) = page else {
                self.message = if action == PiHistoryAction::Newer {
                    "Newest saved page · :pihistory live returns to the transcript"
                } else {
                    "Oldest Pi history page"
                }
                .into();
                return None;
            };
            let snapshot = Arc::clone(&reader.snapshot);
            let cwd = reader.directory.clone();
            return self.read_pi_history(
                Work::Page(snapshot, page),
                cwd,
                if action == PiHistoryAction::Newer {
                    Landing::Start
                } else {
                    Landing::End
                },
            );
        }
        if action == PiHistoryAction::Open
            && Some(self.active_document_id()) != self.pi.transcript
            && reader.is_some_and(|id| self.focus_buffer_window(id))
        {
            return None;
        }
        if action == PiHistoryAction::Newer {
            self.message = "Open :pihistory before paging forward".into();
            return None;
        }
        self.open_pi_history(Landing::Start)
    }

    fn open_pi_history(&mut self, landing: Landing) -> Option<Effect> {
        if self.attached_pi_generation().is_none() {
            self.message = "Attach a Pi session to read its saved history".into();
            return None;
        }
        let Some(path) = self.pi.session_file.clone() else {
            self.message = "No saved history yet; Pi has not saved this session".into();
            return None;
        };
        let directory = self.attached_pi_directory().map(Path::to_owned);
        if Some(self.active_document_id()) != self.pi.transcript && !self.show_pi_transcript() {
            return None;
        }
        self.read_pi_history(Work::Index(path), directory, landing)
    }

    fn read_pi_history(
        &mut self,
        work: Work,
        directory: Option<PathBuf>,
        landing: Landing,
    ) -> Option<Effect> {
        self.pi.history.cancel();
        let session_file = self.pi.session_file.clone()?;
        let id = self.pi.history.serial.wrapping_add(1);
        self.pi.history.serial = id;
        let cancel = Arc::new(AtomicBool::new(false));
        self.pi.history.pending = Some(Pending {
            id,
            generation: self.pi.generation,
            pane: self.active_pane(),
            document: self.active_document_id(),
            cursor: self.view.cursor,
            revision: self.document.revision(),
            landing,
            cancel: Arc::clone(&cancel),
            directory,
            session_file,
        });
        Some(Effect::PiHistory(PiHistoryRequest { id, cancel, work }))
    }

    pub(crate) fn pi_history_waiting_here(&self) -> bool {
        self.pi
            .history
            .pending
            .as_ref()
            .is_some_and(|pending| self.history_destination(pending.id))
    }

    fn history_destination(&self, id: u64) -> bool {
        self.pi.history.pending.as_ref().is_some_and(|pending| {
            pending.id == id
                && pending.generation == self.pi.generation
                && self.pi.session_file.as_ref() == Some(&pending.session_file)
                && pending.pane == self.active_pane()
                && pending.document == self.active_document_id()
                && pending.cursor == self.view.cursor
                && (!matches!(pending.landing, Landing::Prompt(_))
                    || pending.revision == self.document.revision())
                && matches!(
                    self.pi.state,
                    State::Idle | State::Running | State::Starting
                )
                && self.modal.is_idle_normal()
                && self.editor_navigation_focused()
        })
    }

    pub(in crate::workspace) fn cancel_pi_history_read(&mut self) -> bool {
        if self
            .pi
            .history
            .pending
            .as_ref()
            .is_some_and(|pending| pending.pane == self.active_pane())
        {
            self.pi.history.cancel();
            self.modal.cancel_pending();
            self.message = "Pi history read canceled".into();
            true
        } else {
            false
        }
    }

    pub(in crate::workspace) fn cancel_pi_prompt_read(&mut self) {
        if self
            .pi
            .history
            .pending
            .as_ref()
            .is_some_and(|pending| matches!(pending.landing, Landing::Prompt(_)))
        {
            self.pi.history.cancel();
        }
    }

    fn take_history_destination(&mut self, id: u64) -> bool {
        let current = self.history_destination(id);
        if !current
            && self
                .pi
                .history
                .pending
                .as_ref()
                .is_some_and(|pending| pending.id == id)
        {
            self.pi.history.cancel();
        }
        current
    }

    pub fn finish_pi_history(&mut self, reply: PiHistoryReply) -> Option<PiRequest> {
        if !self.take_history_destination(reply.id) {
            return None;
        }
        match reply.result {
            Ok(Reply::Index(index)) => {
                let Some(since) = index.latest.clone() else {
                    self.pi.history.cancel();
                    self.message = "No saved messages in this Pi session".into();
                    return None;
                };
                self.pi.history.awaiting_leaf = Some(index);
                Some(PiRequest::HistoryLeaf {
                    request: reply.id,
                    since,
                })
            }
            Ok(Reply::Page {
                snapshot,
                page,
                document,
                mut transcript,
                prompt,
            }) => {
                let pending = self.pi.history.pending.take()?;
                let document = if let Some(reader) = self
                    .pi
                    .history
                    .reader
                    .as_ref()
                    .filter(|reader| Arc::ptr_eq(&reader.snapshot, &snapshot))
                {
                    match transcript
                        .inherit_saved_display(&reader.transcript, &snapshot.layout(page))
                    {
                        Ok(revised) => revised.unwrap_or(*document),
                        Err(error) => {
                            self.message = format!("Cannot read Pi history: {error}");
                            return None;
                        }
                    }
                } else {
                    *document
                };
                let offset = match &pending.landing {
                    Landing::Start => 0,
                    Landing::End => document
                        .rendered_markdown()
                        .and_then(|rendered| rendered.pi_entries.last())
                        .map_or(0, |entry| entry.offset),
                    Landing::Prompt(_) => {
                        let found = prompt.as_deref().and_then(|id| {
                            document
                                .rendered_markdown()?
                                .pi_entries
                                .iter()
                                .find(|entry| {
                                    entry.kind == PiEntryKind::User
                                        && entry.native_id.as_deref() == Some(id)
                                })
                        });
                        let Some(entry) = found else {
                            self.message =
                                "Cannot display the saved Pi prompt · browse with Space pB".into();
                            return None;
                        };
                        entry.offset
                    }
                };
                let cross_buffer_origin = matches!(
                    pending.landing,
                    Landing::Prompt(PromptMotion::BeforeLive { .. })
                )
                .then(|| self.current_location());
                let reader_id = self
                    .pi
                    .history
                    .reader
                    .as_ref()
                    .map(|reader| reader.document)
                    .filter(|&id| self.document_by_id(id).is_some());
                let id = if let Some(id) = reader_id {
                    self.dismiss_search_for_context_change();
                    self.update_pi_buffer(id, document, true);
                    id
                } else {
                    self.register_open_document(document, false).0
                };
                let directory = snapshot.directory.clone().or(pending.directory);
                self.pi.history.reader = Some(Reader {
                    document: id,
                    snapshot,
                    page,
                    transcript,
                    directory,
                    generation: pending.generation,
                    session_file: pending.session_file,
                });
                self.switch_window_buffer(id);
                self.land_at(offset);
                if matches!(pending.landing, Landing::Prompt(_)) {
                    self.view.pi_reading = true;
                    self.prepare_active_viewport();
                    self.message.clear();
                }
                if let Some(origin) = cross_buffer_origin {
                    self.record_jump(origin);
                }
                None
            }
            Ok(Reply::PromptMiss(miss)) => {
                let pending = self.pi.history.pending.take()?;
                if let Landing::Prompt(motion) = pending.landing {
                    self.message = match miss {
                        PromptMiss::Boundary => missing_prompt(motion.backward()),
                        PromptMiss::UnknownAnchor => UNKNOWN_PROMPT_ANCHOR,
                    }
                    .into();
                }
                None
            }
            Err(error) => {
                self.pi.history.cancel();
                self.message = format!("Cannot read Pi history: {error}");
                None
            }
        }
    }

    pub(super) fn finish_pi_history_leaf(
        &mut self,
        id: u64,
        result: Result<Option<String>, String>,
    ) {
        if !self.take_history_destination(id) {
            return;
        }
        let Some(index) = self.pi.history.awaiting_leaf.take() else {
            return;
        };
        let leaf = match result {
            Ok(Some(leaf)) => leaf,
            Ok(None) => {
                self.pi.history.cancel();
                self.message = "The active Pi branch has no saved entries".into();
                return;
            }
            Err(error) => {
                self.pi.history.cancel();
                self.message = format!("Cannot verify the active Pi branch: {error}");
                return;
            }
        };
        if let Some(pending) = self.pi.history.pending.as_ref() {
            self.pi.history.queued = Some(PiHistoryRequest {
                id,
                cancel: Arc::clone(&pending.cancel),
                work: Work::First(
                    Box::new(index),
                    leaf,
                    match &pending.landing {
                        Landing::Prompt(motion) => Some(motion.clone()),
                        _ => None,
                    },
                ),
            });
        }
    }

    pub fn next_pi_history_page(&mut self) -> Option<PiHistoryRequest> {
        self.pi.history.queued.take()
    }
}

const UNKNOWN_PROMPT_ANCHOR: &str =
    "Cannot match the live prompt to saved history · browse with Space pB";

fn missing_prompt(backward: bool) -> &'static str {
    if backward {
        "No previous Pi prompt"
    } else {
        "No next Pi prompt"
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    id: &'a str,
    #[serde(default, borrow, deserialize_with = "parent_id")]
    parent_id: Option<Option<&'a str>>,
    version: Option<u64>,
    cwd: Option<PathBuf>,
    #[serde(borrow)]
    message: Option<Message<'a>>,
    first_kept_entry_id: Option<&'a str>,
}

fn parent_id<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<Option<Option<&'de str>>, D::Error> {
    Option::<&str>::deserialize(input).map(Some)
}

#[derive(Deserialize)]
struct Message<'a> {
    role: Option<&'a str>,
}

struct Index {
    path: PathBuf,
    directory: Option<PathBuf>,
    latest: Option<String>,
    entries: HashMap<String, Indexed>,
}

struct Indexed {
    parent: Option<String>,
    visible: Option<Span>,
    first_kept: Option<String>,
    prompt_fingerprint: Option<[u8; 32]>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SpanKind {
    Assistant,
    Result,
    User,
    Other,
}

struct Span {
    start: u64,
    len: usize,
    fingerprint: u64,
    kind: SpanKind,
}

struct Snapshot {
    path: PathBuf,
    directory: Option<PathBuf>,
    /// Visible entries in root-to-leaf order. Page 0 is newest.
    branch: Vec<Span>,
    pages: Vec<Range<usize>>,
    prompts: Vec<SavedPrompt>,
    pre_compaction: usize,
}

struct SavedPrompt {
    position: usize,
    id: Arc<str>,
    fingerprint: Option<[u8; 32]>,
}

pub(super) fn history_file(path: &Path) -> io::Result<File> {
    crate::state_file::open_regular(OpenOptions::new().read(true), path)
}

fn interrupted(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err(io::Error::other("History read canceled"));
    }
    Ok(())
}

fn fingerprint(bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    hasher.write(bytes);
    hasher.finish()
}

impl Index {
    fn read(path: PathBuf, cancel: &AtomicBool) -> io::Result<Self> {
        let path = path.canonicalize().map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                io::Error::other("Pi has not saved this session yet")
            } else {
                error
            }
        })?;
        let file = history_file(&path)?;
        let bytes = file.metadata()?.len();
        if bytes > MAX_SNAPSHOT_BYTES {
            return Err(io::Error::other(
                "session exceeds Den's 512 MiB history scan limit",
            ));
        }
        let mut reader = BufReader::new(file.take(bytes));
        let mut row = Vec::new();
        let mut offset = 0;
        let mut index = Self {
            path,
            directory: None,
            latest: None,
            entries: HashMap::new(),
        };
        // A concurrently appended, incomplete trailing line is not a record.
        // Pi's RPC must still confirm a leaf present in the scanned prefix.
        while offset < bytes {
            interrupted(cancel)?;
            row.clear();
            reader
                .by_ref()
                .take(MAX_RECORD_BYTES as u64 + 1)
                .read_until(b'\n', &mut row)?;
            if row.len() > MAX_RECORD_BYTES {
                return Err(io::Error::other(
                    "a Pi history record exceeds Den's 32 MiB record limit",
                ));
            }
            if !row.ends_with(b"\n") {
                break;
            }
            let start = offset;
            offset += row.len() as u64;
            if start != 0 && row.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let record: Record<'_> = serde_json::from_slice(&row).map_err(|_| {
                io::Error::other(format!("malformed Pi session record at byte {start}"))
            })?;
            if start == 0 {
                if record.kind != "session" || !matches!(record.version, Some(2 | 3)) {
                    return Err(io::Error::other("unsupported Pi session header"));
                }
                index.directory = record.cwd.filter(|path| path.is_absolute());
                continue;
            }
            index.push(record, start, &row)?;
        }
        Ok(index)
    }

    fn push(&mut self, record: Record<'_>, start: u64, row: &[u8]) -> io::Result<()> {
        if self.entries.len() >= MAX_ENTRIES {
            return Err(io::Error::other(
                "session exceeds Den's 250,000-entry history scan limit",
            ));
        }
        let valid_id = |id: &str| {
            !id.is_empty() && id.len() <= MAX_ID_BYTES && !id.chars().any(char::is_control)
        };
        if !valid_id(record.id)
            || record.parent_id.is_none()
            || record
                .parent_id
                .flatten()
                .is_some_and(|parent| !valid_id(parent) || !self.entries.contains_key(parent))
            || record.first_kept_entry_id.is_some_and(|id| !valid_id(id))
            || self.entries.contains_key(record.id)
            || record.kind == "session"
        {
            return Err(io::Error::other(format!(
                "invalid Pi history tree at byte {start}"
            )));
        }
        let latest_compaction = record.kind == "compaction";
        let visible = match (record.kind, record.message.and_then(|message| message.role)) {
            ("message", Some("assistant")) => Some(SpanKind::Assistant),
            ("message", Some("toolResult")) => Some(SpanKind::Result),
            ("message", Some("user")) => Some(SpanKind::User),
            ("compaction", _) => Some(SpanKind::Other),
            _ => None,
        };
        let prompt_fingerprint = if visible == Some(SpanKind::User) {
            serde_json::from_slice::<Value>(row)
                .ok()
                .and_then(|value| prompt_fingerprint(&value["message"]))
        } else {
            None
        };
        self.latest = Some(record.id.to_owned());
        self.entries.insert(
            record.id.to_owned(),
            Indexed {
                parent: record.parent_id.flatten().map(str::to_owned),
                visible: visible.map(|kind| Span {
                    start,
                    len: row.len(),
                    fingerprint: fingerprint(row),
                    kind,
                }),
                first_kept: record
                    .first_kept_entry_id
                    .filter(|_| latest_compaction)
                    .map(str::to_owned),
                prompt_fingerprint,
            },
        );
        Ok(())
    }

    fn branch(mut self, leaf: &str, cancel: &AtomicBool) -> io::Result<Snapshot> {
        let mut next = Some(leaf.to_owned());
        let mut branch = Vec::new();
        let mut prompts = Vec::new();
        let mut compaction = None;
        let mut retained_visible = None;
        while let Some(id) = next {
            interrupted(cancel)?;
            let Some(entry) = self.entries.remove(&id) else {
                return Err(io::Error::other(
                    "active branch changed or is not saved yet; retry :pihistory",
                ));
            };
            if compaction.is_none() {
                compaction = entry.first_kept;
            }
            if let Some(span) = entry.visible {
                if span.kind == SpanKind::User {
                    prompts.push(SavedPrompt {
                        position: branch.len(),
                        id: Arc::from(id.as_str()),
                        fingerprint: entry.prompt_fingerprint,
                    });
                }
                branch.push(span);
            }
            if compaction.as_deref() == Some(&id) {
                retained_visible = Some(branch.len());
            }
            next = entry.parent;
        }
        if branch.is_empty() {
            return Err(io::Error::other(
                "the active branch has no saved conversation messages",
            ));
        }
        let pre_compaction = retained_visible.map_or(0, |retained| branch.len() - retained);
        branch.reverse();
        prompts.reverse();
        for prompt in &mut prompts {
            prompt.position = branch.len() - 1 - prompt.position;
        }
        let mut pages = Vec::new();
        let mut end = branch.len();
        while end > 0 {
            interrupted(cancel)?;
            let mut start = end - 1;
            let mut bytes = branch[start].len;
            while start > 0
                && end - start < PAGE_ENTRIES
                && bytes + branch[start - 1].len <= PAGE_INPUT_BYTES
            {
                start -= 1;
                bytes += branch[start].len;
            }
            pages.push(start..end);
            end = start;
        }
        Ok(Snapshot {
            path: self.path,
            directory: self.directory,
            branch,
            pages,
            prompts,
            pre_compaction,
        })
    }
}

impl Snapshot {
    fn prompt_target(&self, motion: PromptMotion) -> Result<&SavedPrompt, PromptMiss> {
        let index = match motion {
            PromptMotion::BeforeLive { anchor, count } => {
                let mut matches =
                    self.prompts
                        .iter()
                        .enumerate()
                        .filter(|(_, prompt)| match &anchor {
                            PromptAnchor::Native(id) => prompt.id == *id,
                            PromptAnchor::Fingerprint(fingerprint) => {
                                prompt.fingerprint == Some(*fingerprint)
                            }
                        });
                let (index, _) = matches.next().ok_or(PromptMiss::UnknownAnchor)?;
                // Identical messages can have the same timestamp. Refuse rather than
                // guessing where the visible suffix starts.
                if matches.next().is_some() {
                    return Err(PromptMiss::UnknownAnchor);
                }
                index.checked_sub(count)
            }
            PromptMotion::BeyondPage {
                page,
                backward,
                count,
            } => {
                let edge = if backward {
                    self.pages[page].start
                } else {
                    self.pages[page].end
                };
                let index = self
                    .prompts
                    .partition_point(|prompt| prompt.position < edge);
                if backward {
                    index.checked_sub(count)
                } else {
                    index.checked_add(count - 1)
                }
            }
        };
        index
            .and_then(|index| self.prompts.get(index))
            .ok_or(PromptMiss::Boundary)
    }

    fn layout(&self, page: usize) -> SavedLayout {
        SavedLayout {
            page,
            total: self.pages.len(),
            entries: self.pages[page].clone(),
            pre_compaction: self.pre_compaction,
        }
    }

    fn page_context(&self, range: &Range<usize>) -> (Option<usize>, Range<usize>) {
        // Pi saves an assistant message followed by its tool results. The extra
        // records supply fold details only; they don't change page membership.
        let prior_call = if self.branch[range.start].kind == SpanKind::Result {
            self.branch[..range.start]
                .iter()
                .rposition(|span| span.kind != SpanKind::Result)
                .filter(|&index| self.branch[index].kind == SpanKind::Assistant)
        } else {
            None
        };
        let has_call_at_end = self.branch[range.clone()]
            .iter()
            .rev()
            .find(|span| span.kind != SpanKind::Result)
            .is_some_and(|span| span.kind == SpanKind::Assistant);
        let trailing_results = if has_call_at_end {
            self.branch[range.end..]
                .iter()
                .take(MAX_BLOCKS)
                .take_while(|span| span.kind == SpanKind::Result)
                .count()
        } else {
            0
        };
        (prior_call, range.start..range.end + trailing_results)
    }
}

fn render_prompt(
    snapshot: Arc<Snapshot>,
    motion: PromptMotion,
    cancel: &AtomicBool,
) -> io::Result<Reply> {
    interrupted(cancel)?;
    let target = match snapshot.prompt_target(motion) {
        Ok(target) => target,
        Err(miss) => return Ok(Reply::PromptMiss(miss)),
    };
    // Index searches skip every intervening page, including tool-only pages.
    // Only the destination and its fold context are actually read and rendered.
    let page = snapshot
        .pages
        .partition_point(|range| range.start > target.position);
    let id = Arc::clone(&target.id);
    render_page(snapshot, page, Some(id), cancel)
}

fn render_page(
    snapshot: Arc<Snapshot>,
    page: usize,
    prompt: Option<Arc<str>>,
    cancel: &AtomicBool,
) -> io::Result<Reply> {
    interrupted(cancel)?;
    let mut file = history_file(&snapshot.path)?;
    let layout = snapshot.layout(page);
    let (prior_call, records) = snapshot.page_context(&layout.entries);
    let mut row = Vec::new();
    let mut transcript = Box::<Transcript>::default();
    transcript.load_entries(prior_call.into_iter().chain(records).map(|index| {
        interrupted(cancel)?;
        let span = &snapshot.branch[index];
        file.seek(SeekFrom::Start(span.start))?;
        row.resize(span.len, 0);
        file.read_exact(&mut row)?;
        if fingerprint(&row) != span.fingerprint {
            return Err(io::Error::other(
                "the session file changed; reopen history from the live transcript",
            ));
        }
        let entry = serde_json::from_slice::<Value>(&row)
            .map_err(|_| io::Error::other("invalid saved Pi message"))?;
        Ok((index, entry))
    }))?;
    interrupted(cancel)?;
    let document = transcript.render_saved(&layout)?;
    interrupted(cancel)?;
    Ok(Reply::Page {
        snapshot,
        page,
        document: Box::new(document),
        transcript,
        prompt,
    })
}
