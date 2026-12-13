//! Pane layout and document routing for the terminal and future frontends.
mod agent_draft;
pub(super) use agent_draft::AgentChoice;
pub(super) mod buffers;
pub(super) mod explorer;
mod file_reference;
mod writes;
pub(super) use writes::SaveIntent;
pub(super) mod git_diff;
mod layout;
pub(super) mod live_markdown;
mod nest;
pub(super) use nest::Nest;
mod pi;
pub(super) use pi::Pi;
pub use pi::history::{PiHistoryReply, PiHistoryRequest};
pub(crate) use pi::{PiQuestionView, PiQueueKind, PiQueuePanel, PiQueueRowLabel};
mod open_batch;
pub(super) mod open_item;
mod quickfix;
mod tabs;
pub use tabs::ProjectWorkspace;

use super::{
    Document, DocumentView, Effect, ExternalChange, FileCheck, FileObservation, Mode, Saved,
    Workspace, display_width,
    jumps::{Jumps, Location, Movement, SavedJump, Travel},
    viewport::{self, Viewport},
};
use crate::editing::LookupKind;
use crate::editing::panes::{Axis, Direction, PaneCommand};
use crate::editing::selection::{Block, SelectionKind};
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
};

#[path = "refactor.rs"]
pub(super) mod refactor;

pub use layout::{PaneArea, PaneId};
use layout::{Tree, neighbor};
use open_item::Placement;
pub type DocumentId = usize;
const MAX_PANES: usize = 32;

#[derive(Clone, Copy)]
enum SplitSide {
    Before,
    After,
}

#[derive(Clone, Copy, Default)]
struct Position {
    cursor: usize,
    top_line: usize,
    left_column: usize,
    wrap_top: Option<super::wrap::Start>,
    pi_reading: bool,
}

impl From<&DocumentView> for Position {
    fn from(view: &DocumentView) -> Self {
        Self {
            cursor: view.cursor,
            top_line: view.top_line,
            left_column: view.left_column,
            wrap_top: view.wrap_top,
            pi_reading: view.pi_reading,
        }
    }
}

impl From<Position> for DocumentView {
    fn from(position: Position) -> Self {
        Self {
            cursor: position.cursor,
            top_line: position.top_line,
            left_column: position.left_column,
            wrap_top: position.wrap_top,
            pi_reading: position.pi_reading,
            ..Default::default()
        }
    }
}

/// A parked Markdown viewport uses a byte anchor so source splices can
/// move it with the caret, including when its first row is a continuation.
#[derive(Clone, Copy)]
struct MarkdownPosition {
    cursor: usize,
    top: usize,
    wrapped: bool,
    picture_row: u8,
    left_column: usize,
    pi_reading: bool,
}

impl MarkdownPosition {
    fn remember(position: Position, document: &Document) -> Self {
        let wrap_top = position
            .wrap_top
            .filter(|top| top.line == position.top_line);
        Self {
            cursor: position.cursor,
            top: document.line_start(position.top_line) + wrap_top.map_or(0, |top| top.byte),
            wrapped: wrap_top.is_some(),
            picture_row: wrap_top.map_or(0, |top| top.picture_row),
            left_column: position.left_column,
            pi_reading: position.pi_reading,
        }
    }

    fn restore(self, document: &Document) -> Position {
        let top = grapheme_offset(document, self.top);
        let line = document.line_of(top);
        let start = document.line_start(line);
        Position {
            cursor: self.cursor,
            top_line: line,
            left_column: self.left_column,
            pi_reading: self.pi_reading,
            wrap_top: self.wrapped.then(|| super::wrap::Start {
                line,
                byte: top - start,
                column: display_width(&document.slice(start..top), 0),
                picture_row: self.picture_row,
            }),
        }
    }

    fn translate(&mut self, start: usize, removed: usize, inserted: usize) {
        self.cursor = translate(self.cursor, start, removed, inserted);
        self.top = translate(self.top, start, removed, inserted);
    }
}

struct ParkedDocument {
    document: Document,
    saving: bool,
    position: Position,
}

/// The focused document and view are lent to Workspace's text editor. The
/// window keeps its identity and memory in the layout while they are in use.
#[derive(Default)]
struct Window {
    parked: Option<ParkedPane>,
    memory: WindowMemory,
}

struct ParkedPane {
    document: DocumentId,
    view: DocumentView,
}

impl Window {
    fn parked(document: DocumentId, view: DocumentView) -> Self {
        Self {
            parked: Some(ParkedPane { document, view }),
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy)]
struct Alternate {
    document: DocumentId,
    position: Position,
}

#[derive(Default)]
struct WindowMemory {
    half_page: Option<(usize, usize)>, // (pane height, remembered count)
    wrap: Option<bool>,
    spell: Option<bool>,
    alternate: Option<Alternate>,
    markdown: BTreeMap<DocumentId, MarkdownPosition>,
}

impl WindowMemory {
    fn alternate_position(&self, document: DocumentId) -> Option<Position> {
        self.alternate
            .filter(|alternate| alternate.document == document)
            .map(|alternate| alternate.position)
    }

    fn forget_buffer(&mut self, document: DocumentId) {
        if self
            .alternate
            .is_some_and(|alternate| alternate.document == document)
        {
            self.alternate = None;
        }
        self.markdown.remove(&document);
    }
}

#[derive(Clone, Copy)]
struct BottomTerminal {
    buffer: DocumentId,
    split: Option<BottomSplit>,
}

#[derive(Clone, Copy)]
struct BottomSplit {
    window: PaneId,
    return_to: Option<PaneId>,
}

pub struct OpenDocument {
    id: u64,
    source: OpenSource,
}

// Existing local files may resolve through symlinks on the I/O worker.
enum OpenSource {
    Local(LocalOpen),
    Batch(open_batch::OpenBatch),
    Web { url: url::Url, render: bool },
    RenderedMarkdown(PathBuf, crop::Rope),
}

enum LocalPath {
    File {
        path: PathBuf,
        fallback: Option<PathBuf>,
    },
    Pi(pi::file_reference::WorkingPath),
}

struct LocalOpen {
    target: LocalPath,
    known: Vec<(DocumentId, PathBuf, Option<crop::Rope>)>,
    existing_only: bool,
    render_markdown: bool,
}

pub struct OpenedDocument {
    id: u64,
    result: io::Result<ResolvedOpen>,
}

struct ResolvedOpen {
    primary: OpenResult,
    others: Vec<OpenResult>,
}

impl ResolvedOpen {
    fn one(primary: OpenResult) -> Self {
        Self {
            primary,
            others: Vec::new(),
        }
    }
}

impl OpenedDocument {
    pub fn is_ok(&self) -> bool {
        self.result.is_ok()
    }
}

enum OpenResult {
    Existing(DocumentId),
    Loaded(Box<Document>),
}

impl OpenDocument {
    pub fn read(self, history_dir: Option<&Path>) -> OpenedDocument {
        let result = match self.source {
            OpenSource::Local(open) => open.read(history_dir).map(ResolvedOpen::one),
            OpenSource::Batch(batch) => batch.read(history_dir),
            OpenSource::RenderedMarkdown(path, text) => {
                crate::document::rendered_markdown::render_local(text, path)
                    .map(|doc| ResolvedOpen::one(OpenResult::Loaded(Box::new(doc))))
            }
            OpenSource::Web { .. } => Err(io::Error::other(
                "Web documents require asynchronous loading",
            )),
        };
        OpenedDocument {
            id: self.id,
            result,
        }
    }

    pub async fn load(self, history_dir: Option<PathBuf>) -> OpenedDocument {
        let OpenDocument { id, source } = self;
        if let OpenSource::Web { url, render } = source {
            let result = match super::web::fetch(url.clone()).await {
                Ok(document) if render => tokio::task::spawn_blocking(move || {
                    crate::document::rendered_markdown::render_web(&document, url)
                })
                .await
                .map_err(io::Error::other)
                .and_then(|result| result),
                result => result,
            }
            .map(|document| ResolvedOpen::one(OpenResult::Loaded(Box::new(document))));
            return OpenedDocument { id, result };
        }
        // A blocked read cannot be canceled, but must not keep the terminal
        // alive after quit. Workspace bounds the number of detached opens.
        let (send, receive) = tokio::sync::oneshot::channel();
        let result = match std::thread::Builder::new()
            .name("den-file-open".into())
            .spawn(move || {
                let _ = send.send(OpenDocument { id, source }.read(history_dir.as_deref()));
            }) {
            Ok(_) => match receive.await {
                Ok(reply) => return reply,
                Err(error) => Err(io::Error::other(error)),
            },
            Err(error) => Err(error),
        };
        OpenedDocument { id, result }
    }
}

impl LocalOpen {
    fn read(self, history_dir: Option<&Path>) -> io::Result<OpenResult> {
        let (path, fallback) = match self.target {
            LocalPath::File { path, fallback } => (path, fallback),
            LocalPath::Pi(target) => (target.resolve()?, None),
        };
        let path = if self.existing_only {
            path.canonicalize().or_else(|error| match fallback {
                Some(path) if error.kind() == io::ErrorKind::NotFound => path.canonicalize(),
                _ => Err(error),
            })?
        } else {
            Document::resolve_path(&path)?
        };
        let known = self.known.into_iter().find(|(_, known, _)| *known == path);
        let result = if self.render_markdown && crate::document::rendered_markdown::supported(&path)
        {
            let doc = match known {
                Some((_, _, Some(text))) => {
                    crate::document::rendered_markdown::render_local(text, path)?
                }
                _ => crate::document::rendered_markdown::read(path)?,
            };
            OpenResult::Loaded(Box::new(doc))
        } else if let Some((id, _, _)) = known {
            OpenResult::Existing(id)
        } else {
            let document = Document::open_resolved(path, history_dir)?;
            if self.existing_only && !document.has_saved_content() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "File no longer exists",
                ));
            }
            OpenResult::Loaded(Box::new(document))
        };
        Ok(result)
    }
}

pub(super) enum OpenIntent {
    Edit,
    RenderedMarkdown,
    RenderedSource,
    Tab,
    ComparisonFile,
    ExplorerFile(PaneId),
    Existing,
    RefreshWeb(super::lookups::Origin),
    FileReference {
        position: Option<(usize, usize)>,
        render: bool,
        pi_generation: Option<u64>,
        origin: super::lookups::Origin,
    },
    At((usize, usize)),
    Grep(super::picker::grep::Hit),
    AtOffset(usize),
    Travel(Travel),
    Quickfix {
        position: (usize, usize),
        generation: u64,
        index: usize,
        destination: Option<PaneId>,
    },
    Lookup {
        position: (usize, usize),
        origin: super::lookups::Origin,
        revision: Option<u64>,
        kind: LookupKind,
    },
}

impl OpenIntent {
    fn offset(&self, document: &Document) -> Option<usize> {
        let (line, column) = match *self {
            Self::Edit
            | Self::Existing
            | Self::Tab
            | Self::ComparisonFile
            | Self::ExplorerFile(_)
            | Self::RenderedMarkdown
            | Self::RenderedSource
            | Self::RefreshWeb(_) => return None,
            Self::FileReference { position, .. } => {
                let (line, column) = position?;
                return Some(file_reference::reference_offset(document, line, column));
            }
            Self::AtOffset(offset) => return Some(offset),
            Self::Travel(ref travel) => match travel.target {
                Location::Loaded { offset, .. } => return Some(offset),
                Location::Saved { line, column, .. } => (line, column),
            },
            Self::Grep(ref hit) => hit.position(),
            Self::At(position)
            | Self::Quickfix { position, .. }
            | Self::Lookup { position, .. } => position,
        };
        Some(offset_at(document, line, column))
    }
}

struct PendingOpen {
    id: u64,
    split: Option<Axis>,
    intent: OpenIntent,
    canceled: bool,
    from_picker: bool,
    from_command: bool,
    batch_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

pub(super) struct Panes {
    pub(super) tabs: tabs::Tabs,
    next_pane: PaneId,
    document: DocumentId,
    next_document: DocumentId,
    documents: BTreeMap<DocumentId, ParkedDocument>,
    bounds: PaneArea,
    pub(super) layout_known: bool,
    pub(super) picture_graphics: bool,
    opening: Option<PendingOpen>,
    next_open: u64,
    retired_open: Option<u64>,
    jumps: Jumps,
    markdown_updates: BTreeMap<DocumentId, live_markdown::UpdateState>,
    startup_scratch: Option<DocumentId>,
    closed_revisions: BTreeMap<PathBuf, u64>,
    confirm_close: Option<DocumentId>,
    writes: writes::Writes,
    close_after_save: BTreeMap<DocumentId, (PaneId, u64)>,
    rejected_navigation: bool,
    explorers: explorer::Explorers,
    diffs: git_diff::Diffs,
}

impl Panes {
    pub(super) fn new(startup_scratch: bool) -> Self {
        Self {
            tabs: tabs::Tabs::new(),
            next_pane: 1,
            document: 0,
            next_document: 1,
            documents: BTreeMap::new(),
            bounds: PaneArea {
                x: 0,
                y: 0,
                width: 80,
                height: 22,
            },
            layout_known: false,
            picture_graphics: false,
            opening: None,
            next_open: 0,
            retired_open: None,
            jumps: Jumps::default(),
            markdown_updates: BTreeMap::new(),
            startup_scratch: startup_scratch.then_some(0),
            closed_revisions: BTreeMap::new(),
            confirm_close: None,
            writes: writes::Writes::default(),
            close_after_save: BTreeMap::new(),
            rejected_navigation: false,
            explorers: explorer::Explorers::default(),
            diffs: git_diff::Diffs::default(),
        }
    }

    fn ids(&self) -> Vec<PaneId> {
        self.tabs.layout.ids()
    }

    pub(super) fn spell_override(&self, id: PaneId) -> Option<bool> {
        self.tabs.window(id)?.memory.spell
    }

    pub(super) fn set_spell_override(&mut self, enabled: bool) {
        self.tabs.layout.active_memory_mut().spell = Some(enabled);
    }

    pub(super) fn areas(&self) -> Vec<(PaneId, PaneArea)> {
        let mut areas = Vec::new();
        let layout = &self.tabs.layout;
        if let Some(tree) = self.quickfix_layout(&layout.tree) {
            tree.areas(self.bounds, &mut areas);
        } else if let Some(id) = self.focused_quickfix_window() {
            // A resize must not redirect widget keys (especially dd) into text.
            areas.push((id, self.bounds));
        } else if layout.tree.fits(self.bounds) {
            layout.tree.areas(self.bounds, &mut areas);
        } else {
            // Resize can make the existing layout too small. Keep it intact and
            // render just the focused pane until there is room again.
            areas.push((layout.active, self.bounds));
        }
        areas
    }

    fn equalize(&mut self) {
        let tree = &mut self.tabs.layout.tree;
        tree.equalize(tree.fits(self.bounds).then_some(self.bounds));
    }

    fn split_tree(&self, axis: Axis) -> Option<Tree> {
        self.split_tree_ordered(axis, SplitSide::After)
    }

    fn split_tree_ordered(&self, axis: Axis, side: SplitSide) -> Option<Tree> {
        let layout = &self.tabs.layout;
        if layout.tree.count() >= MAX_PANES {
            return None;
        }
        let mut tree = layout.tree.clone();
        tree.split(layout.active, self.next_pane, axis, side);
        (tree.fits(self.bounds)
            && (self.quickfix_layout(&layout.tree).is_none()
                || self.quickfix_layout(&tree).is_some()))
        .then_some(tree)
    }

    pub(super) fn map_views(
        &mut self,
        start: usize,
        removed: usize,
        inserted: usize,
        following: Option<usize>,
    ) {
        self.jumps
            .translate(self.document, |at| translate(at, start, removed, inserted));
        self.tabs
            .map_window_positions(self.document, start, removed, inserted, following);
    }

    pub(super) fn cancel_search_refreshes(&mut self) {
        for pane in self.tabs.views_mut() {
            pane.view.search.cancel_refresh();
        }
    }

    pub(super) fn finish_search_refresh(
        &mut self,
        active: &Document,
        mut response: super::SearchResponse,
    ) -> Option<super::SearchResponse> {
        for pane in self.tabs.views_mut() {
            let document = if self.document == pane.document {
                active
            } else if let Some(slot) = self.documents.get(&pane.document) {
                &slot.document
            } else {
                continue;
            };
            response = pane
                .view
                .search
                .finish_refresh(document.revision(), response)?;
        }
        Some(response)
    }

    pub(super) fn normalize_views(&mut self, document: &Document, clear_selection: bool) {
        self.tabs
            .normalize_window_positions(self.document, document, clear_selection);
    }
}

impl Workspace {
    pub fn restore_jumps(&mut self, entries: Vec<SavedJump>) {
        self.panes
            .jumps
            .seed(self.panes.tabs.layout.active, entries);
        self.bind_current_jumps();
    }

    pub fn persisted_jumps(&self) -> Vec<SavedJump> {
        self.panes
            .jumps
            .outgoing(self.current_location(), |id, offset| {
                let document = if id == self.panes.document {
                    &self.document
                } else {
                    &self.panes.documents.get(&id)?.document
                };
                if document.is_dirty() || !document.has_saved_content() {
                    return None;
                }
                let offset = normal_offset(document, offset);
                let line = document.line_of(offset);
                let column = offset - document.line_start(line);
                Some((document.path()?.as_os_str().to_os_string(), line, column))
            })
    }

    fn bind_current_jumps(&mut self) {
        if let Some(path) = self.document.path() {
            self.panes
                .jumps
                .bind(self.panes.document, path, |line, column| {
                    offset_at(&self.document, line, column)
                });
        }
    }

    pub(super) fn current_location(&self) -> Location {
        Location::Loaded {
            document: self.panes.document,
            offset: self.view.cursor,
        }
    }

    pub(super) fn record_jump(&mut self, origin: Location) {
        // A comparison can retire its placeholder on departure. Neither a
        // retired placeholder nor one still behind a viewer is a text landing.
        if !self.is_jump_landing(&origin) {
            return;
        }
        if self.current_location() != origin {
            self.panes
                .jumps
                .record(self.panes.tabs.layout.active, origin);
        }
    }

    fn is_jump_landing(&self, location: &Location) -> bool {
        match *location {
            Location::Loaded { document, .. } => self
                .item_placement(document)
                .is_some_and(Placement::is_text_landing),
            Location::Saved { .. } => true,
        }
    }

    pub(super) fn record_movement(&mut self, movement: Movement, count: usize, origin: usize) {
        self.panes.jumps.movement(
            self.panes.tabs.layout.active,
            self.panes.document,
            movement,
            count,
            origin,
            self.view.cursor,
        );
    }

    pub(super) fn jump_to_todo(&mut self, backward: bool, count: usize) {
        let offsets = crate::syntax::todo_offsets(&self.document);
        let cursor = self.view.cursor;
        let count = count.max(1);
        let target = if backward {
            offsets
                .partition_point(|&offset| offset < cursor)
                .checked_sub(count)
        } else {
            offsets
                .partition_point(|&offset| offset <= cursor)
                .checked_add(count - 1)
        };
        if let Some(&offset) = target.and_then(|index| offsets.get(index)) {
            let origin = self.current_location();
            self.land_at(offset);
            self.record_jump(origin);
        } else {
            self.message = if backward {
                "No previous TODO comment"
            } else {
                "No next TODO comment"
            }
            .into();
        }
    }

    pub(super) fn end_nearby_run(&mut self) {
        self.panes.jumps.end_run(self.panes.tabs.layout.active);
    }

    pub(super) fn nearby_back(&mut self) {
        if let Some(offset) = self.panes.jumps.nearby_back(
            self.panes.tabs.layout.active,
            self.panes.document,
            self.view.cursor,
        ) {
            self.land_at(offset);
        } else {
            self.message = "No earlier nearby movement".into();
        }
    }

    pub(super) fn traverse_jumps(&mut self, backward: bool, count: usize) -> Option<Effect> {
        if self.modal.mode() != Mode::Normal || self.panes.opening.is_some() {
            return None;
        }
        let current = self.current_location();
        let current = self.is_jump_landing(&current).then_some(current);
        let travel = loop {
            let Some(travel) = self.panes.jumps.plan(
                self.panes.tabs.layout.active,
                current.as_ref(),
                backward,
                count,
            ) else {
                self.message = if backward {
                    "No older jump"
                } else {
                    "No newer jump"
                }
                .into();
                return None;
            };
            if self.is_jump_landing(&travel.target) {
                break travel;
            }
            self.panes
                .jumps
                .forget(self.panes.tabs.layout.active, &travel);
        };
        match travel.target {
            Location::Loaded { document, .. } => {
                self.land_document(
                    OpenResult::Existing(document),
                    None,
                    OpenIntent::Travel(travel),
                );
                None
            }
            Location::Saved { ref path, .. } => {
                self.request_open(path.clone(), None, OpenIntent::Travel(travel))
            }
        }
    }

    pub(super) fn cancel_pending_jump(&mut self) {
        if let Some(opening) = &mut self.panes.opening
            && matches!(opening.intent, OpenIntent::Travel(_))
        {
            opening.canceled = true;
        }
    }

    pub(super) fn land_at(&mut self, offset: usize) {
        self.cancel_search();
        self.cancel_clipboard_paste();
        self.view.cursor = offset;
        self.view.desired_column = None;
        self.clamp_cursor();
    }

    pub fn active_pane(&self) -> PaneId {
        self.panes.tabs.layout.active
    }
    pub fn active_document_id(&self) -> DocumentId {
        self.panes.document
    }
    pub(crate) fn open_buffers(&self) -> impl Iterator<Item = (DocumentId, &Document)> {
        self.open_documents()
            .filter(|(id, _)| self.panes.tabs.layout.recent.contains(id))
    }

    pub(super) fn workspace_body_height(&self) -> usize {
        usize::from(self.panes.bounds.height)
    }

    pub(super) fn active_pane_area(&self) -> PaneArea {
        self.panes
            .areas()
            .into_iter()
            .find(|(id, _)| *id == self.panes.tabs.layout.active)
            .map_or(self.panes.bounds, |(_, area)| area)
    }

    pub(super) fn active_edit_area(&self) -> PaneArea {
        self.document_area(self.active_pane(), self.active_pane_area())
    }

    fn document_area(&self, pane: PaneId, mut area: PaneArea) -> PaneArea {
        area.height -= self.pi_queue_panel_height(pane, area.height);
        let thumbnails = self.pi_thumbnail_rows(pane, area);
        area.y += thumbnails;
        area.height -= thumbnails;
        self.diff_viewer(pane)
            .filter(|diff| diff.editable)
            .map_or(area, |diff| diff.working_area(area))
    }

    pub(crate) fn pi_thumbnail_rows(&self, pane: PaneId, area: PaneArea) -> u16 {
        if !self.panes.picture_graphics
            || area.width < 12
            || area.height < 4
            || pane == self.active_pane() && self.history_selection.is_some()
        {
            return 0;
        }
        if self
            .pane_document_id(pane)
            .and_then(|id| self.document_by_id(id))
            .is_some_and(|doc| {
                doc.is_pi_draft()
                    && doc
                        .rich_spans()
                        .iter()
                        .any(|span| matches!(span.part, crate::document::RichPart::Image(_)))
            })
        {
            (area.height / 2).min(5)
        } else {
            0
        }
    }

    pub(super) fn pane_wraps(&self, id: PaneId) -> bool {
        let Some(document) = self.pane_document_id(id) else {
            return false;
        };
        !self.is_terminal_buffer(document)
            && self
                .panes
                .tabs
                .window(id)
                .and_then(|window| window.memory.wrap)
                .unwrap_or_else(|| {
                    self.document_by_id(document).is_some_and(|document| {
                        document.rendered_markdown().is_some()
                            || document.is_nest_draft()
                            || document.is_pi_draft()
                            || document.generated_label().is_some()
                            || super::wrap::enabled(document.source_path())
                    })
                })
    }

    pub(super) fn set_soft_wrap(&mut self, enabled: Option<bool>) {
        let pane = self.active_pane();
        let enabled = enabled.unwrap_or_else(|| !self.pane_wraps(pane));
        self.panes.tabs.layout.active_memory_mut().wrap = Some(enabled);
        self.view.wrap_top = None;
        self.message = if enabled {
            "Wrap on in this window"
        } else {
            "Wrap off in this window"
        }
        .into();
    }

    pub fn pane_count(&self) -> usize {
        self.panes.tabs.layout.tree.count()
    }

    pub(super) fn editing_area(&self) -> PaneArea {
        self.panes.bounds
    }

    /// Set the available editing area and prepare geometry for the visible windows.
    pub fn layout_panes(&mut self, width: u16, height: u16) -> Vec<(PaneId, PaneArea)> {
        self.sync_coverage();
        self.panes.layout_known = true;
        self.panes.bounds = PaneArea {
            x: 0,
            y: 0,
            width,
            height,
        };
        let areas = self.panes.areas();
        self.sync_pi_queue_layout(&areas);
        for (id, area) in &areas {
            let height = usize::from(self.document_area(*id, *area).height);
            if let Some(window) = self.panes.tabs.layout.windows.get_mut(id)
                && window
                    .memory
                    .half_page
                    .is_some_and(|(cached_height, _)| cached_height != height)
            {
                window.memory.half_page = None;
            }
            self.prepare_diff_text(*id, *area);
            self.prepare_document_viewport(*id, *area, false);
        }
        areas
    }

    pub(super) fn prepare_active_viewport(&mut self) {
        // The fallback bounds support layout commands before a frontend has
        // supplied an extent, but must not commit a viewport at a guessed size.
        if self.panes.layout_known {
            self.prepare_document_viewport(self.active_pane(), self.active_pane_area(), false);
        }
    }

    pub(crate) fn set_picture_graphics(&mut self, enabled: bool) {
        self.panes.picture_graphics = enabled;
    }

    fn prepare_document_viewport(&mut self, pane: PaneId, area: PaneArea, keep_top: bool) -> bool {
        let area = self.document_area(pane, area);
        let Some(id) = self.pane_document_id(pane) else {
            return false;
        };
        if self.is_terminal_buffer(id) {
            return false;
        }
        let wraps = self.pane_wraps(pane)
            && (pane != self.active_pane() || self.history_selection.is_none());
        let follow = (pane != self.active_pane())
            .then(|| self.explorer_follow_caret(id))
            .flatten();
        let target = if keep_top {
            viewport::ViewportTarget::VisibleSearchHit
        } else {
            viewport::ViewportTarget::Follow(follow)
        };
        let graphics = self.panes.picture_graphics;
        self.pane_content(pane).is_some_and(|(document, view)| {
            let picture_rows = viewport::picture_rows(document, area, graphics);
            view.prepare_viewport_at(document, id, area, wraps, target, picture_rows)
        })
    }

    pub(crate) fn pane_document_viewport(
        &self,
        pane: PaneId,
    ) -> Option<(&Document, &DocumentView, &Viewport)> {
        let (id, view) = if pane == self.active_pane() {
            (self.active_document_id(), &self.view)
        } else {
            let parked = self.panes.tabs.view(pane)?;
            (parked.document, &parked.view)
        };
        Some((self.document_by_id(id)?, view, view.viewport.as_ref()?))
    }

    pub(crate) fn pane_document_id(&self, id: PaneId) -> Option<DocumentId> {
        if id == self.panes.tabs.layout.active {
            Some(self.panes.document)
        } else {
            self.panes.tabs.view(id).map(|pane| pane.document)
        }
    }

    pub fn pane_content(&mut self, id: PaneId) -> Option<(&Document, &mut DocumentView)> {
        if id == self.panes.tabs.layout.active {
            return Some((&self.document, &mut self.view));
        }
        let pane = self.panes.tabs.window_mut(id)?.parked.as_mut()?;
        let document = if pane.document == self.panes.document {
            &self.document
        } else {
            &self.panes.documents.get(&pane.document)?.document
        };
        Some((document, &mut pane.view))
    }

    fn switch_document(&mut self, to: DocumentId, position: Position) {
        self.leave_terminal_input();
        if to == self.panes.document {
            return;
        }
        let next = self
            .panes
            .documents
            .remove(&to)
            .expect("pane document exists");
        let old = std::mem::replace(&mut self.document, next.document);
        let saving = std::mem::replace(&mut self.saving, next.saving);
        self.panes.documents.insert(
            self.panes.document,
            ParkedDocument {
                document: old,
                saving,
                position,
            },
        );
        self.panes.document = to;
    }

    fn remember_open_buffer(&mut self, id: DocumentId) {
        self.panes.tabs.layout.recent.retain(|&other| other != id);
        self.panes.tabs.layout.recent.push(id);
    }

    fn focus_pane(&mut self, id: PaneId) {
        self.remember_quickfix_editor();
        if self.focus_view(id) {
            self.panes.tabs.layout.previous =
                Some(std::mem::replace(&mut self.panes.tabs.layout.active, id));
            self.remember_open_buffer(self.panes.document);
        }
    }

    fn focus_view(&mut self, id: PaneId) -> bool {
        let Some(next) = self
            .panes
            .tabs
            .layout
            .windows
            .get_mut(&id)
            .and_then(|window| window.parked.take())
        else {
            return false;
        };
        self.load_window(next);
        true
    }

    fn load_window(&mut self, next: ParkedPane) {
        self.dismiss_search_for_context_change();
        self.remember_file_position();
        self.picker = None;
        self.cancel_search();
        self.cancel_clipboard_paste();
        self.cancel_open();
        self.modal.cancel_pending();
        let position = Position::from(&self.view);
        let old = std::mem::replace(&mut self.view, next.view);
        let layout = &mut self.panes.tabs.layout;
        layout
            .windows
            .get_mut(&layout.active)
            .expect("focused window belongs to layout")
            .parked = Some(ParkedPane {
            document: self.panes.document,
            view: old,
        });
        self.switch_document(next.document, position);
    }

    fn focus_existing_pane(&mut self, id: PaneId) {
        if self.focus_quickfix_window(id) {
            return;
        }
        let before = self.panes.tabs.layout.active;
        self.focus_pane(id);
        if self.panes.tabs.layout.active != before && self.is_terminal_buffer(self.panes.document) {
            self.enter_terminal_input();
        }
    }

    fn split_pane(&mut self, tree: Tree, document: DocumentId, view: DocumentView) {
        self.panes.tabs.layout.tree = tree;
        let id = self.panes.next_pane;
        self.panes.next_pane += 1;
        let active = self.active_pane();
        self.panes.jumps.split(active, id);
        let memory = &self.panes.tabs.layout.windows[&active].memory;
        let mut window = Window::parked(document, view);
        window.memory.wrap = memory.wrap;
        window.memory.spell = memory.spell;
        window.memory.half_page = memory.half_page;
        window.memory.alternate = if document != self.panes.document {
            Some(Alternate {
                document: self.panes.document,
                position: Position::from(&self.view),
            })
        } else {
            memory.alternate
        };
        if document == self.panes.document
            && let Some(source) = self.paired_source_id()
            && let Some(position) = self
                .markdown_position(active, source)
                .or_else(|| window.memory.alternate_position(source))
            && let Some(doc) = self.document_by_id(source)
        {
            window
                .memory
                .markdown
                .insert(source, MarkdownPosition::remember(position, doc));
        }
        self.panes.tabs.layout.windows.insert(id, window);
        self.focus_pane(id);
    }

    pub fn confirming_buffer_close(&self) -> bool {
        self.agent_choice.is_some()
            || self.panes.confirm_close.is_some()
            || self.panes.tabs.closing.is_some()
    }

    pub(super) fn buffer_close_id(&self) -> Option<DocumentId> {
        self.panes.confirm_close
    }

    pub(crate) fn buffer_close_target(&self) -> Option<(DocumentId, String)> {
        let id = self.buffer_close_id()?;
        Some((id, self.open_item(id)?.label()))
    }

    pub(super) fn request_buffer_close(&mut self, force: bool) {
        if self.panes.tabs.open_elsewhere(self.panes.document) {
            self.unload_buffer();
        } else if self.active_buffer().is_busy() {
            self.message = "Cannot close buffer while a save or reload is in progress".into();
        } else if self.document.is_dirty() && !force {
            self.cancel_open();
            self.panes.confirm_close = Some(self.panes.document);
            self.renew_confirmation();
        } else {
            self.unload_buffer();
        }
    }

    pub(super) fn buffer_close_input(&mut self, input: crate::editing::Input) -> Option<Effect> {
        use crate::editing::{Command, Input};
        if self.panes.tabs.closing.is_some() {
            return self.tab_close_input(input);
        }
        let current = self.panes.confirm_close == Some(self.panes.document);
        match input {
            Input::Escape | Input::Control('c') => {
                self.panes.confirm_close = None;
            }
            Input::Char('d') if current && self.confirmation_choices_visible() => {
                self.panes.confirm_close = None;
                self.request_buffer_close(true);
            }
            Input::Char('s') if current && self.confirmation_choices_visible() => {
                let id = self.active_document_id();
                match self.open_item(id).and_then(|item| item.write_destination()) {
                    None => {
                        self.panes.confirm_close = None;
                        self.review_unsupported_close_save(id, ":bd");
                        return None;
                    }
                    Some(open_item::WriteDestination::Scratch) => {
                        self.panes.confirm_close = None;
                        self.ask_destination(SaveIntent::Unload);
                        return None;
                    }
                    Some(open_item::WriteDestination::BackingFile) => {}
                }
                let effect = self.execute(Command::Save)?;
                self.panes.confirm_close = None;
                self.panes.close_after_save.insert(
                    self.panes.document,
                    (self.panes.tabs.layout.active, self.document.revision()),
                );
                return Some(effect);
            }
            _ => {}
        }
        None
    }

    fn unload_buffer(&mut self) {
        let closed = self.panes.document;
        self.unload_buffer_in_active_tab(closed, None);
        if !self.panes.tabs.open_elsewhere(closed) {
            self.drop_parked_buffer(closed);
        }
    }

    pub(super) fn close_exited_shell(&mut self, closed: DocumentId) {
        if self.active_document_id() == closed {
            self.prompt = None;
            self.picker = None;
            self.modal.leave_insert();
        }
        self.unload_buffer_in_active_tab(closed, None);
        self.unload_buffer_in_parked_tabs(closed, None);
        self.drop_parked_buffer(closed);
    }

    fn unload_buffer_in_active_tab(
        &mut self,
        closed: DocumentId,
        replacement: Option<(PaneId, DocumentId)>,
    ) {
        self.unload_buffer_in_tab(self.active_tab_id(), closed, replacement);
    }

    fn unload_buffer_in_tab(
        &mut self,
        tab: tabs::TabId,
        closed: DocumentId,
        replacement: Option<(PaneId, DocumentId)>,
    ) {
        let Some(layout) = self
            .panes
            .tabs
            .layout(tab)
            .filter(|layout| layout.recent.contains(&closed))
        else {
            return;
        };
        let recent = layout.recent.clone();
        let mut windows = layout.ids();
        let active = self.active_pane();
        // Rebind parked windows first, while the focused view still holds its own position.
        windows.sort_by_key(|&window| window == active);
        let mut scratch = None;
        let mut added = Vec::new();
        for window in windows {
            let showing_closed = self.pane_document_id(window) == Some(closed);
            let id = showing_closed.then(|| {
                replacement
                    .filter(|&(pane, _)| pane == window)
                    .map(|(_, document)| document)
                    .or_else(|| self.window_replacement(window, &recent, closed))
                    .unwrap_or_else(|| *scratch.get_or_insert_with(|| self.insert_scratch_buffer()))
            });
            if let Some(id) = id {
                if !recent.contains(&id) && !added.contains(&id) {
                    added.push(id);
                }
                if window == active {
                    self.show_document(id, None);
                    self.panes.tabs.layout.active_memory_mut().alternate = None;
                } else {
                    let stored = self.panes.tabs.window(window).expect("tab window exists");
                    let position = self
                        .markdown_position(window, id)
                        .or_else(|| stored.memory.alternate_position(id))
                        .unwrap_or_else(|| {
                            if id == self.active_document_id() {
                                Position::from(&self.view)
                            } else {
                                self.panes.documents[&id].position
                            }
                        });
                    let mut view = DocumentView::from(position);
                    view.normalize_positions(
                        self.document_by_id(id).expect("tab buffer exists"),
                        true,
                    );
                    let window = self
                        .panes
                        .tabs
                        .window_mut(window)
                        .expect("tab window exists");
                    window.parked = Some(ParkedPane { document: id, view });
                    if window
                        .memory
                        .alternate
                        .is_some_and(|alternate| alternate.document == id)
                    {
                        window.memory.alternate = None;
                    }
                }
            }
        }
        let layout = self.panes.tabs.layout_mut(tab).expect("tab remains open");
        layout.forget_buffer(closed);
        layout.recent.extend(added);
    }

    fn retire_startup_scratch(&mut self) {
        let Some(id) = self.panes.startup_scratch else {
            return;
        };
        if self.panes.document != id && self.can_retire_startup_scratch(id) {
            self.panes.tabs.layout.recent.retain(|&other| other != id);
            self.drop_parked_buffer(id);
        }
    }

    // The focused window may still show the scratch when projecting a replacement.
    fn can_retire_startup_scratch(&self, id: DocumentId) -> bool {
        self.panes.tabs.parked_view_for(id).is_none()
            && !self.panes.tabs.open_elsewhere(id)
            && self.panes.tabs.layout.recent.contains(&id)
            && !self.diff_keeps_buffer(id)
            && self.buffer_by_id(id).is_some_and(|buffer| {
                let doc = buffer.document;
                !buffer.saving && doc.is_empty() && !doc.is_dirty() && doc.path().is_none()
            })
    }

    fn drop_parked_buffer(&mut self, closed: DocumentId) {
        for (_, window) in self.panes.tabs.windows_mut() {
            window.memory.forget_buffer(closed);
        }
        if self.panes.startup_scratch == Some(closed) {
            self.panes.startup_scratch = None;
        }
        self.panes.explorers.items.remove(&closed);
        self.panes
            .diffs
            .items
            .retain(|_, view| view.document_id() != closed);
        self.panes.diffs.placeholders.remove(&closed);
        self.terminals.buffers.remove(&closed);
        self.terminals.sizes.remove(&closed);
        let Some(old) = self.panes.documents.remove(&closed) else {
            return;
        };
        if let Some(path) = old
            .document
            .path()
            .filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
        {
            self.panes
                .closed_revisions
                .insert(path.to_owned(), old.document.revision());
        }
        self.panes.markdown_updates.remove(&closed);
        self.park_coverage(closed, &old.document);
        self.panes.jumps.unload(closed, &old.document);
        if old.document.is_nest_draft() {
            self.keep_nest_draft(old.document.snapshot().to_string());
        }
        self.park_pi_document(closed, old.document);
    }

    fn close_pane(&mut self) {
        if self.quickfix_focused() {
            self.close_quickfix_window();
            return;
        }
        let old = self.panes.tabs.layout.active;
        let Some(next) = self.panes.tabs.layout.tree.close_neighbor(old) else {
            if self.tab_count() > 1 {
                self.request_tab_close(false);
                return;
            }
            self.message = "Cannot close the last pane; use :q".into();
            self.panes.rejected_navigation = true;
            return;
        };
        let preserve_layout = self.panes.tabs.layout.explorer_left == Some(old);
        self.focus_existing_pane(next);
        self.remove_pane(old);
        if !preserve_layout {
            self.panes.equalize();
        }
    }

    fn remove_pane(&mut self, id: PaneId) {
        let layout = &mut self.panes.tabs.layout;
        let Some(window) = layout.windows.remove(&id) else {
            return;
        };
        let removed = window.parked.expect("only inactive windows can be removed");
        layout.forget_window(id);
        self.retire_window(id);
        if let Some(doc) = self.panes.documents.get_mut(&removed.document) {
            doc.position = Position::from(&removed.view);
        }
        self.panes.tabs.layout.tree = self
            .panes
            .tabs
            .layout
            .tree
            .clone()
            .without(id)
            .expect("focused pane remains");
        self.retire_unplaced_item(removed.document);
        self.retire_startup_scratch();
    }

    pub(super) fn any_saving_buffers(&self) -> bool {
        self.resident_buffers().any(|(_, buffer)| buffer.saving)
    }

    pub(super) fn has_unsaved_or_saving_buffers(&self) -> bool {
        self.resident_buffers()
            .any(|(_, buffer)| buffer.document.is_dirty() || buffer.saving)
    }

    pub(super) fn quit_panes(&mut self, force: bool, all: bool) {
        if !all && self.quickfix_focused() {
            self.close_quickfix_window();
            return;
        }
        if !all && self.pane_count() > 1 {
            if self.modal.mode() == Mode::Normal {
                self.close_pane();
            }
            return;
        }
        if !all && self.tab_count() > 1 {
            self.request_tab_close(force);
            return;
        }
        if self.git_staging() {
            self.message = "Wait for Git staging to finish".into();
            return;
        }
        if self.any_saving_buffers() {
            self.message = "Wait for the save to finish".into();
            return;
        }
        if !force && self.pi_running() {
            self.message = "Pi is still working; use :piabort or :qa!".into();
            return;
        }
        if !force && self.has_unsent_pi_drafts() {
            self.message = "Unsent Pi draft; return to its session or :qa! to discard".into();
            return;
        }
        if !force && self.has_unsent_nest_drafts() {
            self.message =
                "Unsent Nest draft; return to its conversation or :qa! to discard".into();
            return;
        }
        if !force
            && self
                .open_documents()
                .any(|(_, document)| document.is_dirty())
        {
            self.message = "Unsaved changes".into();
            self.review_session_close();
            return;
        }
        if force || !self.begin_pi_quit() {
            self.should_quit = true;
        }
    }

    pub(super) fn pane_command(&mut self, command: PaneCommand) -> Option<Effect> {
        if self.history_selection.is_none()
            && matches!(self.modal.mode(), Mode::Visual(_))
            && let PaneCommand::Coverage(command @ super::CoverageCommand::Mark(_)) = command
        {
            return self.dispatch_coverage(command);
        }
        if matches!(self.modal.mode(), Mode::Visual(_))
            && let PaneCommand::Nest(action @ crate::editing::panes::NestCommand::Annotate { .. }) =
                command
        {
            return self.nest_command(action);
        }
        if self.history_selection.is_none()
            && matches!(self.modal.mode(), Mode::Visual(_))
            && matches!(
                command,
                PaneCommand::Pi(crate::editing::panes::PiCommand::Annotate)
            )
        {
            self.annotate_pi_selection();
            return None;
        }
        if self.modal.mode() != Mode::Normal || self.history_selection.is_some() {
            self.message = "Pane commands require normal mode".into();
            return None;
        }
        match command {
            PaneCommand::Write(path) => return self.write_destination(path, SaveIntent::Save),
            PaneCommand::CompareDisk => return self.start_disk_comparison(),
            PaneCommand::Recreate => {
                if let Some(path) = self.document.path() {
                    return self.write_destination(path.to_owned(), SaveIntent::Recreate);
                }
                self.message = "No file to recreate".into();
            }
            PaneCommand::RejectedCount => {
                self.message = format!("Count exceeds {}", crate::editing::MAX_COUNT);
                self.panes.rejected_navigation = true;
            }
            PaneCommand::Split(axis) => {
                if let Err(message) = self.reusable_item(self.active_document_id()) {
                    self.message = message.into();
                    self.panes.rejected_navigation = true;
                } else if let Some(tree) = self.panes.split_tree(axis) {
                    self.split_pane(tree, self.panes.document, Position::from(&self.view).into());
                    self.panes.equalize();
                } else {
                    self.message = "Not enough room for another pane".into();
                    self.panes.rejected_navigation = true;
                }
            }
            PaneCommand::Open {
                path: Some(path),
                split,
            } => return self.request_open(path, split, OpenIntent::Edit),
            PaneCommand::OpenWeb { url, split } => return self.request_web_open(&url, split),
            PaneCommand::ToggleRenderedMarkdown => return self.toggle_rendered_markdown(),
            PaneCommand::SwapQuickfix => self.swap_quickfix(),
            PaneCommand::CycleQuickfix { newer } => self.cycle_quickfix(newer),
            PaneCommand::Coverage(command) => return self.dispatch_coverage(command),
            PaneCommand::Nest(action) => return self.nest_command(action),
            PaneCommand::Pi(action) => return self.pi_command(action),
            PaneCommand::Open { path: None, split } => {
                self.land_document(
                    OpenResult::Loaded(Box::new(Document::from_text(""))),
                    split,
                    OpenIntent::Edit,
                );
                self.panes.rejected_navigation = !self.message.is_empty();
            }
            PaneCommand::Focus(dir, count) => {
                let areas = self.panes.areas();
                let mut target = self.panes.tabs.layout.active;
                // Resolve the complete motion before focusing so Ctrl-w p goes
                // back to the pane that issued the command, not an intermediate.
                self.prepare_active_viewport();
                let (column, row) = self
                    .view
                    .viewport
                    .as_ref()
                    .and_then(|viewport| {
                        if let Some(viewer) = self.diff_viewer(target).filter(|diff| diff.editable)
                        {
                            let area = self.active_pane_area();
                            let working = viewer.working_area(area);
                            let (x, y) = viewer
                                .working_layout(&self.document, &self.view, viewport, area.width)
                                .caret?;
                            Some((x + working.x - area.x, y + working.y - area.y))
                        } else {
                            viewport.caret
                        }
                    })
                    .unwrap_or((0, 0));
                let (column, row) = (usize::from(column), usize::from(row));
                for _ in 0..count.min(areas.len()) {
                    let Some(next) = neighbor(&areas, target, dir, row, column) else {
                        break;
                    };
                    target = next;
                }
                self.focus_existing_pane(target);
            }
            PaneCommand::Cycle { backward, number } => {
                let ids = self.panes.ids();
                let at = ids
                    .iter()
                    .position(|id| *id == self.panes.tabs.layout.active)
                    .unwrap();
                let next = number.map_or_else(
                    || (if backward { at + ids.len() - 1 } else { at + 1 }) % ids.len(),
                    |number| number.saturating_sub(1).min(ids.len() - 1),
                );
                self.focus_existing_pane(ids[next]);
            }
            PaneCommand::Edge { last } => {
                let ids = self.panes.ids();
                self.focus_existing_pane(if last { ids[ids.len() - 1] } else { ids[0] });
            }
            PaneCommand::MoveToEdge(dir) => {
                let leaf = Tree::Leaf(self.panes.tabs.layout.active);
                if let Some(others) = self
                    .panes
                    .tabs
                    .layout
                    .tree
                    .clone()
                    .without(self.panes.tabs.layout.active)
                {
                    let tree = match dir {
                        Direction::Left => Tree::join(Axis::Columns, leaf, others),
                        Direction::Right => Tree::join(Axis::Columns, others, leaf),
                        Direction::Up => Tree::join(Axis::Rows, leaf, others),
                        Direction::Down => Tree::join(Axis::Rows, others, leaf),
                    };
                    if tree.fits(self.panes.bounds) {
                        self.panes.tabs.layout.tree = tree;
                        self.panes.equalize();
                    } else {
                        self.message = "Not enough room to move pane".into();
                    }
                }
            }
            PaneCommand::SwitchDocument { backward, count } => {
                let active = self.active_document_id();
                let ids: Vec<_> = self
                    .open_buffers()
                    .map(|(id, _)| id)
                    .filter(|&id| id == active || self.reusable_item(id).is_ok())
                    .collect();
                let at = ids.partition_point(|&id| id < active);
                let steps = count % ids.len();
                let next = (if backward {
                    at + ids.len() - steps
                } else {
                    at + steps
                }) % ids.len();
                self.switch_window_buffer(ids[next]);
            }
            PaneCommand::AlternateDocument => {
                if let Some(id) = self.window_alternate(
                    self.active_pane(),
                    &self.panes.tabs.layout.recent,
                    self.active_document_id(),
                ) {
                    self.switch_window_buffer(id);
                } else {
                    self.message = "No alternate buffer".into();
                    self.panes.rejected_navigation = true;
                }
            }
            PaneCommand::Explorer { left } => return self.open_explorer(left),
            PaneCommand::ContextExplorer { left } => return self.open_explorer(left),
            PaneCommand::FollowFile { with_line, count } => {
                if self.is_explorer(self.active_document_id()) {
                    if !with_line {
                        self.jump_to_followed_file();
                    }
                } else {
                    return self.follow_file_reference(with_line, count);
                }
            }
            PaneCommand::GitDiff(options) => return self.start_git_diff(options),
            PaneCommand::RefreshDiffList => {
                self.message = "Open a Git diff to refresh changes".into()
            }
            PaneCommand::DiffStage(_) => {
                self.message = "Open an unresolved file in the Git diff viewer".into();
            }
            PaneCommand::NewTab(path) => return self.new_tab(path),
            PaneCommand::SwitchTab { backward, count } => self.switch_tab(backward, count),
            PaneCommand::CloseTab => self.request_tab_close(false),
            PaneCommand::Previous => {
                if let Some(id) = self.panes.tabs.layout.previous {
                    self.focus_existing_pane(id);
                }
            }
            PaneCommand::Close => self.close_pane(),
            PaneCommand::Only => {
                self.close_quickfix_window();
                for id in self
                    .panes
                    .ids()
                    .into_iter()
                    .filter(|id| *id != self.panes.tabs.layout.active)
                    .collect::<Vec<_>>()
                {
                    self.remove_pane(id);
                }
            }
            PaneCommand::Equalize => self.panes.equalize(),
            PaneCommand::Resize { axis, grow, count } => {
                let delta = count.min(usize::from(u16::MAX)) as i32;
                self.resize_pane(axis, |size| size + if grow { delta } else { -delta });
            }
            PaneCommand::SetSize { axis, size } => {
                let wanted = size
                    .unwrap_or(usize::from(u16::MAX))
                    .min(usize::from(u16::MAX)) as i32;
                self.resize_pane(axis, |_| wanted);
            }
        }
        None
    }

    pub(super) fn request_open(
        &mut self,
        path: PathBuf,
        split: Option<Axis>,
        intent: OpenIntent,
    ) -> Option<Effect> {
        self.request_local_open(path, None, split, intent)
    }

    fn request_local_open(
        &mut self,
        path: PathBuf,
        fallback: Option<PathBuf>,
        split: Option<Axis>,
        intent: OpenIntent,
    ) -> Option<Effect> {
        self.request_local_target(LocalPath::File { path, fallback }, split, intent)
    }

    fn request_local_target(
        &mut self,
        target: LocalPath,
        split: Option<Axis>,
        intent: OpenIntent,
    ) -> Option<Effect> {
        let existing_only = !matches!(intent, OpenIntent::Edit | OpenIntent::Tab);
        let render_markdown = matches!(intent, OpenIntent::FileReference { render: true, .. });
        let id = self.begin_open(split, intent)?;
        let known = self
            .panes
            .documents
            .iter()
            .map(|(&id, slot)| (id, &slot.document))
            .chain(std::iter::once((self.panes.document, &self.document)))
            .filter_map(|(id, doc)| {
                let path = doc.path()?;
                let text = (render_markdown && crate::document::rendered_markdown::supported(path))
                    .then(|| doc.snapshot());
                Some((id, path.to_path_buf(), text))
            })
            .collect();
        Some(Effect::Open(OpenDocument {
            id,
            source: OpenSource::Local(LocalOpen {
                target,
                known,
                existing_only,
                render_markdown,
            }),
        }))
    }

    fn paired_source_id(&self) -> Option<DocumentId> {
        let source = &self.document.rendered_markdown()?.source;
        self.panes
            .documents
            .iter()
            .find_map(|(&id, slot)| source.matches(&slot.document).then_some(id))
    }

    fn toggle_rendered_markdown(&mut self) -> Option<Effect> {
        if let Some(rendered) = self.document.rendered_markdown() {
            use crate::document::rendered_markdown::Source;
            if let Some(id) = self.paired_source_id() {
                self.switch_window_buffer(id);
                return None;
            }
            return match &rendered.source {
                Source::Local(path) => {
                    self.request_open(path.clone(), None, OpenIntent::RenderedSource)
                }
                Source::Web(url) => {
                    self.request_web_target(url.clone(), None, OpenIntent::RenderedSource)
                }
                Source::Nest | Source::Pi => None,
            };
        }
        if let Some(url) = self.document.web_url()
            && crate::document::rendered_markdown::supported(Path::new(url.path()))
        {
            return self.request_web_target(url.clone(), None, OpenIntent::RenderedMarkdown);
        }
        let Some(path) = self
            .document
            .path()
            .filter(|path| crate::document::rendered_markdown::supported(path))
            .map(Path::to_owned)
        else {
            self.message = "Focus a Markdown file to render it".into();
            self.panes.rejected_navigation = true;
            return None;
        };
        let id = self.begin_open(None, OpenIntent::RenderedMarkdown)?;
        Some(Effect::Open(OpenDocument {
            id,
            source: OpenSource::RenderedMarkdown(path, self.document.snapshot()),
        }))
    }

    fn request_web_open(&mut self, url: &str, split: Option<Axis>) -> Option<Effect> {
        let url = match super::web::parse(url) {
            Ok(url) => url,
            Err(error) => {
                self.message = format!("Cannot open document: {error}");
                self.panes.rejected_navigation = true;
                return None;
            }
        };
        self.request_web_target(url, split, OpenIntent::Edit)
    }

    fn request_web_target(
        &mut self,
        url: url::Url,
        split: Option<Axis>,
        intent: OpenIntent,
    ) -> Option<Effect> {
        let render = matches!(
            intent,
            OpenIntent::RenderedMarkdown | OpenIntent::FileReference { render: true, .. }
        ) && crate::document::rendered_markdown::supported(Path::new(url.path()));
        let request_id = self.begin_open(split, intent)?;
        let loaded = if render {
            None
        } else if self.document.web_url() == Some(&url) {
            Some(self.active_document_id())
        } else {
            self.panes
                .documents
                .iter()
                .find_map(|(&id, slot)| (slot.document.web_url() == Some(&url)).then_some(id))
        };
        if let Some(id) = loaded {
            self.finish_open(OpenedDocument {
                id: request_id,
                result: Ok(ResolvedOpen::one(OpenResult::Existing(id))),
            });
            None
        } else {
            Some(Effect::Open(OpenDocument {
                id: request_id,
                source: OpenSource::Web { url, render },
            }))
        }
    }

    fn begin_open(&mut self, split: Option<Axis>, intent: OpenIntent) -> Option<u64> {
        self.cancel_explorer_scan();
        let command = matches!(
            intent,
            OpenIntent::Edit
                | OpenIntent::Tab
                | OpenIntent::ComparisonFile
                | OpenIntent::RenderedMarkdown
                | OpenIntent::RenderedSource
                | OpenIntent::RefreshWeb(_)
                | OpenIntent::FileReference { .. }
        );
        if self.panes.opening.is_some() {
            self.message = "A document is already opening".into();
            self.panes.rejected_navigation = command;
            return None;
        }
        if split.is_some_and(|axis| self.panes.split_tree(axis).is_none()) {
            self.message = "Not enough room for another pane".into();
            self.panes.rejected_navigation = command;
            return None;
        }
        self.cancel_diff_request();
        let id = self.panes.next_open;
        self.panes.next_open = id.wrapping_add(1);
        self.panes.opening = Some(PendingOpen {
            id,
            split,
            from_command: matches!(
                intent,
                OpenIntent::FileReference { .. }
                    | OpenIntent::RefreshWeb(_)
                    | OpenIntent::ComparisonFile
            ),
            intent,
            canceled: false,
            from_picker: false,
            batch_cancel: None,
        });
        Some(id)
    }

    pub(super) fn guard_picker_open(&mut self) {
        self.panes
            .opening
            .as_mut()
            .expect("picker open was requested")
            .from_picker = true;
    }

    pub fn take_rejected_input(&mut self) -> bool {
        std::mem::take(&mut self.panes.rejected_navigation)
    }

    pub fn guard_command_open(&mut self) {
        if let Some(open) = &mut self.panes.opening {
            open.from_command = !open.from_picker
                && matches!(
                    open.intent,
                    OpenIntent::Edit
                        | OpenIntent::Tab
                        | OpenIntent::ComparisonFile
                        | OpenIntent::RenderedMarkdown
                        | OpenIntent::RenderedSource
                        | OpenIntent::RefreshWeb(_)
                        | OpenIntent::FileReference { .. }
                        | OpenIntent::Quickfix {
                            destination: Some(_),
                            ..
                        }
                );
        }
    }

    pub fn command_opening(&self) -> bool {
        self.panes
            .opening
            .as_ref()
            .is_some_and(|open| open.from_command && !open.canceled)
    }

    pub fn picker_opening(&self) -> bool {
        self.panes
            .opening
            .as_ref()
            .is_some_and(|open| open.from_picker && !open.canceled)
    }

    pub(super) fn other_lsp_sources(&self) -> Vec<crate::lsp::Source> {
        let mut sources: Vec<_> = self
            .panes
            .documents
            .values()
            .filter_map(|slot| crate::lsp::Source::from_document(&slot.document))
            .collect();
        sources.sort_by_key(|source| !source.dirty);
        sources
    }

    pub fn lsp_sources(&self) -> Vec<crate::lsp::Source> {
        let mut sources: Vec<_> = crate::lsp::Source::from_document(&self.document)
            .into_iter()
            .collect();
        sources.extend(self.other_lsp_sources());
        sources
    }

    pub(super) fn parked_documents_mut(&mut self) -> impl Iterator<Item = &mut Document> {
        self.panes
            .documents
            .values_mut()
            .map(|slot| &mut slot.document)
    }

    pub(super) fn open_lookup(
        &mut self,
        target: &crate::lsp::LookupTarget,
        split: Option<Axis>,
        kind: LookupKind,
    ) -> Option<Effect> {
        let origin = self.lookup_origin();
        self.request_open(
            target.path.clone(),
            split,
            OpenIntent::Lookup {
                position: (target.line, target.column),
                origin,
                revision: target.revision,
                kind,
            },
        )
    }

    pub(super) fn cancel_pending_lookup_open(&mut self) {
        if let Some(open) = &mut self.panes.opening
            && matches!(open.intent, OpenIntent::Lookup { .. })
        {
            open.canceled = true;
        }
    }

    pub(super) fn return_from_definition(&mut self) {
        let Some(Location::Loaded { document, offset }) = self
            .panes
            .jumps
            .pop_definition(self.panes.tabs.layout.active)
        else {
            self.message = "No earlier definition jump".into();
            return;
        };
        self.land_document(
            OpenResult::Existing(document),
            None,
            OpenIntent::AtOffset(offset),
        );
    }

    pub(super) fn picker_buffer_line(&self, id: DocumentId) -> Option<usize> {
        if id == self.panes.document {
            Some(self.cursor_line())
        } else {
            let parked = self.panes.documents.get(&id)?;
            Some(parked.document.line_of(parked.position.cursor))
        }
    }

    pub(super) fn document_candidates(&self) -> std::sync::Arc<[super::picker::Candidate]> {
        use super::picker::{Candidate, Target};
        self.buffer_memberships()
            .into_iter()
            .filter_map(|(id, tabs)| {
                let item = self.open_item(id)?;
                let visible = tabs.iter().any(|&(_, shown)| shown);
                Some(Candidate {
                    label: self
                        .terminal_picker_label(id, visible)
                        .unwrap_or_else(|| item.label()),
                    target: Target::Document {
                        id,
                        status: if id == self.panes.document {
                            "%a"
                        } else {
                            let alternate = self.panes.tabs.layout.windows[&self.active_pane()]
                                .memory
                                .alternate
                                .is_some_and(|alternate| alternate.document == id);
                            match (alternate, visible) {
                                (true, true) => "#a",
                                (true, false) => "#h",
                                (false, true) => " a",
                                (false, false) => " h",
                            }
                        },
                        dirty: item.document.is_dirty(),
                        tabs: if self.tab_count() > 1 {
                            tabs
                        } else {
                            Vec::new()
                        },
                    },
                })
            })
            .collect()
    }

    pub(super) fn accept_candidate(
        &mut self,
        target: &super::picker::Target,
        split: Option<Axis>,
    ) -> Option<Effect> {
        use super::picker::Target;
        match target {
            Target::Path { root, relative } => {
                self.request_open(root.join(relative), split, OpenIntent::Existing)
            }
            Target::SavedPath(path) | Target::ChangedPath { path, .. } => {
                self.request_open(path.clone(), split, OpenIntent::Existing)
            }
            Target::Diagnostic {
                document,
                revision,
                issue,
                ..
            } => {
                let Some(doc) = self
                    .document_by_id(*document)
                    .filter(|doc| doc.revision() == *revision && doc.diagnostics().contains(issue))
                else {
                    self.message = "Diagnostic is no longer current".into();
                    return None;
                };
                let offset = issue.range.start;
                let line = doc.line_of(offset);
                let column = offset - doc.line_start(line);
                self.land_document(
                    OpenResult::Existing(*document),
                    split,
                    OpenIntent::At((line, column)),
                );
                None
            }
            // Pinned locations open through Quickfix so successful landing advances its list.
            Target::Pinned(_)
            | Target::Keybinding(..)
            | Target::Register(_)
            | Target::Exploration(_) => None,
            Target::Project(root) => self.select_project(root),
            Target::Nest { source, choice } => self.accept_nest_choice(*source, choice.value),
            Target::PiSession { path, .. } => self.resume_pi_session(path),
            Target::PiModel { model, epoch, .. } => self.select_pi_model(*epoch, model),
            Target::PiThinking {
                level,
                model,
                epoch,
                ..
            } => self.select_pi_thinking(*epoch, model, level),
            Target::PiChoice(index) => self.accept_pi_choice(*index),
            Target::PiCommand { epoch, label, .. } => self.select_pi_command(*epoch, label),
            Target::PiExchange(passage) => {
                self.accept_pi_exchange(passage);
                None
            }
            Target::Branch {
                root,
                name,
                current,
            } => {
                if *current {
                    self.message = format!("Already on {name}");
                    None
                } else {
                    self.switch_branch(root, name)
                }
            }
            Target::Grep(hit) => {
                self.request_open(hit.path(), split, OpenIntent::Grep(hit.clone()))
            }
            Target::Lookup(target) => self.accept_lookup(target, split),
            Target::MarkdownHeading { origin, offset } => {
                if *origin == self.lookup_origin() {
                    self.message.clear();
                    self.land_on_heading(*offset);
                } else {
                    self.message = "Markdown outline is no longer current".into();
                }
                None
            }
            Target::Document { id, .. } => {
                self.place_selected_buffer(*id, split);
                None
            }
        }
    }

    fn place_selected_buffer(&mut self, id: DocumentId, split: Option<Axis>) {
        match self.item_placement(id) {
            Some(Placement::Reusable | Placement::Pi(_)) => {
                self.land_document(OpenResult::Existing(id), split, OpenIntent::Existing);
            }
            Some(Placement::ExistingWindowOnly) if split.is_some() => {
                self.message = "Cannot split a Git comparison; press Enter to focus it".into();
            }
            Some(Placement::ExistingWindowOnly) => {
                self.message = self
                    .focus_open_item_window(id)
                    .err()
                    .unwrap_or_default()
                    .into();
            }
            None => self.message = "This buffer is no longer open".into(),
        }
    }

    fn resize_pane(&mut self, axis: Axis, target: impl FnOnce(i32) -> i32) {
        let active = self.panes.tabs.layout.active;
        if self.pane_count() < 2 || !self.panes.tabs.layout.tree.fits(self.panes.bounds) {
            return;
        }
        let area = |panes: &Panes| {
            panes
                .areas()
                .into_iter()
                .find(|(id, _)| *id == active)
                .unwrap()
                .1
        };
        let span = |a: PaneArea| {
            i32::from(if axis == Axis::Rows {
                a.height
            } else {
                a.width
            })
        };
        let mut point = area(&self.panes);
        let wanted = target(span(point));
        for _ in 0..MAX_PANES {
            let delta = wanted - span(point);
            if delta == 0
                || !self
                    .panes
                    .tabs
                    .layout
                    .tree
                    .resize(self.panes.bounds, point, axis, delta)
            {
                break;
            }
            let next = area(&self.panes);
            if span(next) == span(point) {
                break;
            }
            point = next;
        }
    }

    pub(super) fn cancel_open(&mut self) {
        self.cancel_diff_request();
        self.cancel_explorer_scan();
        if let Some(opening) = &mut self.panes.opening {
            opening.canceled = true;
            if let Some(cancel) = &opening.batch_cancel {
                cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            // A blocking read cannot be interrupted. Permit one replacement
            // while it drains, but do not accumulate unbounded retired reads.
            if (opening.from_picker || opening.from_command) && self.panes.retired_open.is_none() {
                self.panes.retired_open = Some(opening.id);
                self.panes.opening = None;
            }
        }
    }

    pub fn guarded_open_reply(&self, reply: &OpenedDocument) -> bool {
        self.panes.opening.as_ref().is_some_and(|open| {
            open.id == reply.id && (open.from_picker || open.from_command) && !open.canceled
        })
    }

    pub fn finish_open(&mut self, OpenedDocument { id, result }: OpenedDocument) {
        if self.panes.retired_open == Some(id) {
            self.panes.retired_open = None;
            if self
                .panes
                .opening
                .as_ref()
                .is_some_and(|open| (open.from_picker || open.from_command) && open.canceled)
            {
                self.panes.retired_open = self.panes.opening.take().map(|open| open.id);
            }
            return;
        }
        if self.panes.opening.as_ref().is_none_or(|open| open.id != id) {
            return;
        }
        let owner = self.input_owner();
        let Some(PendingOpen {
            split,
            mut intent,
            canceled,
            from_picker,
            from_command,
            ..
        }) = self.panes.opening.take()
        else {
            return;
        };
        if canceled && (from_picker || from_command) {
            return;
        }
        use super::InputOwner;
        let owns_open = if from_picker {
            owner == InputOwner::PickerOpen
        } else if from_command {
            owner == InputOwner::CommandOpen
        } else {
            owner.uses_window_modal() || owner == InputOwner::Quickfix
        };
        if canceled || self.modal.mode() != Mode::Normal || !owns_open {
            self.message = "Open canceled (pane or mode changed)".into();
            return;
        }
        if let OpenIntent::RefreshWeb(origin) = intent {
            if origin != self.lookup_origin() {
                self.message = "Web refresh canceled (source changed)".into();
                return;
            }
            match result {
                Ok(ResolvedOpen {
                    primary: OpenResult::Loaded(fresh),
                    ..
                }) => {
                    self.replace_reader(self.active_document_id(), *fresh);
                    self.message = "Web snapshot refreshed".into();
                }
                Ok(_) => self.message = "Web refresh did not return a snapshot".into(),
                Err(error) => self.message = format!("Refresh failed: {error} (snapshot kept)"),
            }
            return;
        }
        if let OpenIntent::FileReference {
            origin,
            pi_generation,
            ..
        } = intent
        {
            let current = self.lookup_origin();
            let valid = if let Some(generation) = pi_generation {
                origin.same_view(current) && self.attached_pi_generation() == Some(generation)
            } else {
                origin == current
            };
            if !valid {
                self.message = "File jump canceled (source changed)".into();
                return;
            }
        }
        if let OpenIntent::Lookup {
            origin,
            revision,
            kind,
            ..
        } = intent
        {
            let changed = match (&result, revision) {
                (
                    Ok(ResolvedOpen {
                        primary: OpenResult::Existing(id),
                        ..
                    }),
                    Some(rev),
                ) => self
                    .document_by_id(*id)
                    .is_none_or(|document| document.revision() != rev),
                _ => false,
            };
            if origin != self.lookup_origin() || changed {
                self.message = if kind == LookupKind::Definition {
                    "Definition jump canceled (document changed)".into()
                } else {
                    "Navigation canceled (document changed)".into()
                };
                return;
            }
        }
        match result {
            Ok(ResolvedOpen {
                primary: mut document,
                mut others,
            }) => {
                // A first save can finish after the open worker captured known paths.
                for target in std::iter::once(&mut document).chain(&mut others) {
                    if let OpenResult::Loaded(loaded) = target
                        && let Some(path) = loaded.path()
                        && let Some((id, _)) = self
                            .open_documents()
                            .find(|(_, doc)| doc.path() == Some(path))
                    {
                        *target = OpenResult::Existing(id);
                    }
                }
                // A buffered result can outlive an item. Validate the whole
                // group before changing focus, closing the picker or registering a buffer.
                if let Err(message) = std::iter::once(&document)
                    .chain(&others)
                    .try_for_each(|target| self.check_open_landing(target))
                {
                    self.message = message.into();
                    return;
                }
                if let OpenIntent::Quickfix {
                    generation,
                    index,
                    position,
                    ..
                } = &mut intent
                {
                    if *generation != self.panes.tabs.layout.quickfix.generation {
                        self.message = "Quickfix changed; pick the entries again".into();
                        return;
                    }
                    let source = match &document {
                        OpenResult::Existing(id) => self.document_by_id(*id),
                        OpenResult::Loaded(doc) => Some(doc.as_ref()),
                    };
                    let result = source
                        .ok_or("Quickfix buffer is no longer open")
                        .and_then(|doc| self.check_quickfix_line(*index, doc));
                    if !self.confirm_quickfix_line(*index, &mut position.0, result) {
                        return;
                    }
                }
                if from_picker {
                    if let OpenIntent::Grep(hit) = &intent {
                        let target = match &document {
                            OpenResult::Existing(id) => self.document_by_id(*id),
                            OpenResult::Loaded(doc) => Some(doc.as_ref()),
                        };
                        if !target.is_some_and(|doc| hit.still_matches(doc)) {
                            self.message =
                                "Stale search result; search again before jumping".into();
                            return;
                        }
                    }
                    if !self.picker_open_fits(split, &document, &others) {
                        self.message = "Not enough room for another pane".into();
                        return;
                    }
                    self.picker = None;
                }
                self.land_document(document, split, intent);
                if !others.is_empty() {
                    for item in others {
                        let id = match item {
                            OpenResult::Existing(id) => id,
                            OpenResult::Loaded(document) => {
                                let (id, warning) = self.register_open_document(*document, true);
                                if self.message.is_empty() {
                                    self.message = warning.unwrap_or_default();
                                }
                                id
                            }
                        };
                        self.remember_open_buffer(id);
                    }
                    self.remember_open_buffer(self.active_document_id());
                }
            }
            Err(error) => {
                if let OpenIntent::Travel(travel) = intent {
                    if error.kind() == io::ErrorKind::NotFound
                        || error.kind() == io::ErrorKind::InvalidData
                    {
                        self.panes
                            .jumps
                            .forget(self.panes.tabs.layout.active, &travel);
                    }
                    self.message = format!("Cannot visit jump: {error}");
                } else {
                    self.message = format!("Cannot open document: {error}");
                }
            }
        }
    }

    pub(super) fn open_terminal_buffer(&mut self, program: super::TerminalProgram) {
        let existing = if matches!(program, super::TerminalProgram::Project(_)) {
            self.terminals
                .buffers
                .iter()
                .find(|(_, term)| term.program == program && term.running())
                .map(|(&id, _)| id)
        } else {
            None
        };
        let Some(id) = existing.or_else(|| self.create_terminal_buffer(program)) else {
            return;
        };
        if id != self.active_document_id() {
            self.land_document(OpenResult::Existing(id), None, OpenIntent::Existing);
        }
        self.enter_terminal_input();
    }

    fn create_terminal_buffer(&mut self, program: super::TerminalProgram) -> Option<DocumentId> {
        use super::terminals::{MAX_TERMINALS, TerminalBuffer};
        if self.terminals.buffers.len() >= MAX_TERMINALS {
            self.message =
                format!("Terminal buffer limit reached ({MAX_TERMINALS}); close one with :bd");
            return None;
        }
        if matches!(program, super::TerminalProgram::Shell)
            && let Some(directory) = &self.launch_directory
        {
            self.message = format!("Shell starts in {}", directory.display());
        }
        let id = self.panes.next_document;
        self.panes.next_document += 1;
        self.panes.documents.insert(
            id,
            ParkedDocument {
                document: Document::from_text(""),
                saving: false,
                position: Position::default(),
            },
        );
        self.terminals.buffers.insert(
            id,
            TerminalBuffer {
                program,
                output: None,
                screen: None,
                history: Default::default(),
            },
        );
        Some(id)
    }

    pub(super) fn focused_bottom_terminal(&self) -> bool {
        self.panes.tabs.layout.bottom_terminal.is_some_and(|slot| {
            slot.buffer == self.active_document_id()
                && slot
                    .split
                    .is_some_and(|split| split.window == self.active_pane())
        })
    }

    pub(super) fn hide_terminal(&mut self) {
        if self.focused_bottom_terminal() {
            self.toggle_bottom_terminal();
        } else {
            self.hide_terminal_buffer();
        }
    }

    fn hide_terminal_buffer(&mut self) {
        let alternate = self
            .window_replacement(
                self.active_pane(),
                &self.panes.tabs.layout.recent,
                self.active_document_id(),
            )
            .unwrap_or_else(|| self.insert_scratch_buffer());
        self.show_document(alternate, None);
    }

    pub(super) fn toggle_bottom_terminal(&mut self) {
        let existing = self
            .panes
            .tabs
            .layout
            .bottom_terminal
            .filter(|slot| self.is_terminal_buffer(slot.buffer));
        if let Some(slot) = existing
            && let Some(split) = slot.split
            && self.pane_document_id(split.window) == Some(slot.buffer)
        {
            if split.window == self.active_pane() {
                let next = split
                    .return_to
                    .or_else(|| self.panes.tabs.layout.tree.close_neighbor(split.window));
                if let Some(next) = next {
                    self.focus_existing_pane(next);
                } else {
                    // A window is required even if :only left just the bottom
                    // window. Hide the buffer instead of closing the window.
                    self.hide_terminal_buffer();
                    return;
                }
            }
            self.remove_pane(split.window);
            return;
        }
        let window = self.panes.next_pane;
        let Some(tree) =
            self.panes
                .tabs
                .layout
                .tree
                .append_bottom(self.panes.bounds, window, u16::MAX)
        else {
            self.message = "Not enough room for the bottom terminal".into();
            return;
        };
        if self.pane_count() >= MAX_PANES {
            self.message = "Pane limit reached".into();
            return;
        }
        let Some(buffer) = existing
            .map(|slot| slot.buffer)
            .or_else(|| self.create_terminal_buffer(super::TerminalProgram::Shell))
        else {
            return;
        };
        let return_to = self.panes.tabs.layout.active;
        self.show_document(buffer, Some(tree));
        self.panes.tabs.layout.bottom_terminal = Some(BottomTerminal {
            buffer,
            split: Some(BottomSplit {
                window,
                return_to: Some(return_to),
            }),
        });
        self.enter_terminal_input();
    }

    pub fn set_terminal_output(
        &mut self,
        id: DocumentId,
        output: std::sync::Arc<super::ShellOutput>,
    ) {
        let Some(terminal) = self.terminals.buffers.get_mut(&id) else {
            return;
        };
        if terminal
            .output
            .as_ref()
            .is_some_and(|old| std::sync::Arc::ptr_eq(old, &output))
        {
            return;
        }
        let old = terminal.output.replace(output.clone());
        let changed_screen = old.as_ref().is_none_or(|old| old.epoch != output.epoch);
        let row_delta = old
            .as_ref()
            .map_or(0, |old| old.first_row - output.first_row);
        let remap = |old: &Document, new: &Document, view: &mut DocumentView| {
            let last = new.line_count() - 1;
            let line = |row: usize| ((row as i64 + row_delta).max(0) as usize).min(last);
            let offset = |at: usize| {
                let row = old.line_of(at.min(old.len()));
                offset_at(new, line(row), at.saturating_sub(old.line_start(row)))
            };
            let old_last = old.line_count() - 1;
            let following = view.selection.is_none()
                && old.line_of(view.cursor) == old_last
                && last > line(old_last);
            if changed_screen {
                view.cursor = offset_at(new, last, 0);
                view.top_line = 0;
                view.selection = None;
                view.previous_selection = None;
                view.left_column = 0;
            } else {
                view.cursor = if following {
                    offset_at(new, last, 0)
                } else {
                    offset(view.cursor)
                };
                view.top_line = line(view.top_line);
                if let Some(selection) = &mut view.selection {
                    selection.anchor = offset(selection.anchor);
                }
                if let Some((selection, caret, _)) = &mut view.previous_selection {
                    selection.anchor = offset(selection.anchor);
                    *caret = offset(*caret);
                }
            }
            view.forget_search_hit();
        };
        let mut new = Document::from_text(&output.text);
        let active = id == self.active_document_id();
        new.resume_after_revision(self.document_by_id(id).unwrap().revision());
        if active {
            remap(&self.document, &new, &mut self.view);
            if changed_screen && matches!(self.modal.mode(), Mode::Visual(_)) {
                self.modal.leave_insert();
            }
        } else if let Some(slot) = self.panes.documents.get_mut(&id) {
            let mut view = slot.position.into();
            remap(&slot.document, &new, &mut view);
            slot.position = Position::from(&view);
        }
        let old = if active {
            &mut self.document
        } else {
            &mut self.panes.documents.get_mut(&id).unwrap().document
        };
        for pane in self
            .panes
            .tabs
            .views_mut()
            .filter(|pane| pane.document == id)
        {
            remap(old, &new, &mut pane.view);
        }
        *old = new;
    }

    fn picker_open_fits(
        &self,
        split: Option<Axis>,
        primary: &OpenResult,
        others: &[OpenResult],
    ) -> bool {
        let replaces_sole_scratch = split.is_none()
            && others.is_empty()
            && self.panes.startup_scratch == Some(self.active_document_id())
            && self.can_retire_startup_scratch(self.active_document_id());
        let body = if replaces_sole_scratch {
            self.panes.bounds
        } else {
            self.projected_open_body(std::iter::once(primary).chain(others))
        };
        if let Some(axis) = split {
            self.panes
                .split_tree(axis)
                .is_some_and(|tree| self.fits_open_layout(&tree, body))
        } else {
            body == self.panes.bounds || self.fits_open_layout(&self.panes.tabs.layout.tree, body)
        }
    }

    fn projected_open_body<'a>(&self, documents: impl Iterator<Item = &'a OpenResult>) -> PaneArea {
        let adds_row = self.tab_count() == 1
            && self.panes.tabs.layout.recent.len() == 1
            && documents.into_iter().any(|document| {
                !matches!(document, OpenResult::Existing(id) if self.panes.tabs.layout.recent.contains(id))
            });
        let mut body = self.panes.bounds;
        body.height = body.height.saturating_sub(u16::from(adds_row));
        body
    }

    fn fits_open_layout(&self, editors: &Tree, body: PaneArea) -> bool {
        editors.fits(body)
            && (self
                .panes
                .quickfix_layout(&self.panes.tabs.layout.tree)
                .is_none()
                || self.panes.quickfix_layout_in(editors, body).is_some())
    }

    fn split_for_document(&self, axis: Axis, document: &OpenResult) -> Option<Tree> {
        self.split_for_document_ordered(axis, SplitSide::After, document)
    }

    fn split_for_document_ordered(
        &self,
        axis: Axis,
        side: SplitSide,
        document: &OpenResult,
    ) -> Option<Tree> {
        let tree = self.panes.split_tree_ordered(axis, side)?;
        let body = self.projected_open_body(std::iter::once(document));
        self.fits_open_layout(&tree, body).then_some(tree)
    }

    fn land_document(&mut self, document: OpenResult, split: Option<Axis>, intent: OpenIntent) {
        if split.is_none()
            && let OpenResult::Existing(id) = document
            && let Some(Placement::Pi(window)) = self.item_placement(id)
        {
            let pane = self.active_pane();
            let origin = self.current_location();
            self.message.clear();
            if self.open_pi_window(window) {
                if let Some(offset) = intent.offset(&self.document) {
                    self.land_at(offset);
                }
                if let OpenIntent::Travel(travel) = intent {
                    self.panes.jumps.finish(pane, travel);
                } else if pane == self.active_pane() {
                    self.record_jump(origin);
                }
                self.bind_current_jumps();
                self.prepare_active_viewport();
            }
            return;
        }
        if let Err(message) = self.check_open_landing(&document) {
            self.message = message.into();
            return;
        }
        if let OpenIntent::Quickfix {
            generation,
            destination,
            ..
        } = intent
        {
            if generation != self.panes.tabs.layout.quickfix.generation {
                return;
            }
            if let Some(pane) = destination {
                if !self.quickfix_focused() || !self.is_quickfix_editor(pane) {
                    self.message = "Quickfix destination window is unavailable".into();
                    return;
                }
                self.leave_quickfix_window();
                self.focus_pane(pane);
                if let Some(diff) = self.panes.diffs.items.get_mut(&pane) {
                    diff.tree_focus = false;
                }
            }
        }
        if let OpenIntent::ExplorerFile(pane) = intent {
            if !self.panes.ids().contains(&pane) {
                self.message = "Explorer file open canceled: destination window closed".into();
                return;
            }
            self.focus_pane(pane);
        }
        let origin = self.current_location();
        let new_tab = matches!(intent, OpenIntent::Tab | OpenIntent::ComparisonFile);
        let preserve_pi_reader = matches!(
            intent,
            OpenIntent::FileReference {
                pi_generation: Some(_),
                ..
            }
        );
        if preserve_pi_reader
            && let OpenResult::Existing(id) = &document
            && self.focus_buffer_window(*id)
        {
            if let Some(offset) = intent.offset(&self.document) {
                self.land_at(offset);
            }
            self.message.clear();
            return;
        }
        if (new_tab || preserve_pi_reader) && !self.can_add_tab() {
            return;
        }
        let tree = if let Some(axis) = split {
            let Some(tree) = self.split_for_document(axis, &document) else {
                self.message = "Not enough room for another pane".into();
                return;
            };
            Some(tree)
        } else {
            None
        };
        let id = match document {
            OpenResult::Existing(id) => {
                self.message.clear();
                id
            }
            OpenResult::Loaded(document) if document.rendered_markdown().is_some() => {
                self.message.clear();
                self.register_rendered_markdown(*document)
            }
            OpenResult::Loaded(document) => {
                let restore_position = matches!(
                    intent,
                    OpenIntent::Edit
                        | OpenIntent::Existing
                        | OpenIntent::RenderedSource
                        | OpenIntent::Tab
                        | OpenIntent::ComparisonFile
                        | OpenIntent::ExplorerFile(_)
                        | OpenIntent::FileReference { position: None, .. }
                );
                let (id, warning) = self.register_open_document(*document, restore_position);
                self.message = warning.unwrap_or_default();
                id
            }
        };
        if new_tab {
            self.open_tab_for(id);
            return;
        }
        let split = tree.is_some();
        if preserve_pi_reader {
            self.open_tab_for(id);
        } else {
            self.show_document(id, tree);
        }
        if split {
            self.panes.equalize();
        }
        if let Some(offset) = intent.offset(&self.document) {
            self.land_at(offset);
            if let OpenIntent::FileReference {
                position: Some(requested),
                ..
            } = intent
            {
                let actual = (self.cursor_line(), self.cursor_column());
                if actual != requested {
                    self.message = format!(
                        "File reference clamped to {}:{}",
                        actual.0 + 1,
                        actual.1 + 1
                    );
                }
            }
        }
        if preserve_pi_reader {
            return;
        }
        // A resolved target is not a visit until its window and caret are in place.
        if let OpenIntent::Travel(travel) = intent {
            self.panes
                .jumps
                .finish(self.panes.tabs.layout.active, travel);
        } else {
            if matches!(
                intent,
                OpenIntent::Lookup {
                    kind: LookupKind::Definition,
                    ..
                }
            ) && self.current_location() != origin
            {
                self.panes
                    .jumps
                    .push_definition(self.panes.tabs.layout.active, origin.clone());
            }
            self.record_jump(origin);
            if let OpenIntent::Quickfix {
                generation,
                index,
                position,
                ..
            } = intent
            {
                self.finish_quickfix_open(generation, index, position.0);
            }
        }
        self.bind_current_jumps();
        self.prepare_active_viewport();
    }

    fn register_rendered_markdown(&mut self, document: Document) -> DocumentId {
        let source = document.rendered_markdown().map(|reader| &reader.source);
        let existing = self.panes.documents.iter().find_map(|(&id, slot)| {
            slot.document
                .rendered_markdown()
                .filter(|reader| Some(&reader.source) == source)
                .map(|_| id)
        });
        if let Some(id) = existing {
            self.replace_reader(id, document);
            id
        } else {
            self.register_open_document(document, false).0
        }
    }

    fn register_open_document(
        &mut self,
        mut document: Document,
        restore_position: bool,
    ) -> (DocumentId, Option<String>) {
        // LSP versions are derived from revisions. A coalesced close and reopen
        // must not reuse the preceding buffer's version.
        if let Some(prior) = document
            .path()
            .and_then(|path| self.panes.closed_revisions.remove(path))
        {
            document.resume_after_revision(prior);
        }
        let id = self.panes.next_document;
        self.panes.next_document += 1;
        let warning = document.take_history_warning();
        let position = Position {
            cursor: if restore_position {
                self.file_positions.cursor_for(&document)
            } else {
                0
            },
            ..Position::default()
        };
        self.panes.documents.insert(
            id,
            ParkedDocument {
                document,
                saving: false,
                position,
            },
        );
        (id, warning)
    }

    fn switch_window_buffer(&mut self, id: DocumentId) {
        if id == self.active_document_id() {
            return;
        }
        if matches!(self.item_placement(id), Some(Placement::Pi(_))) {
            self.land_document(OpenResult::Existing(id), None, OpenIntent::Existing);
            self.panes.rejected_navigation = !self.message.is_empty();
            return;
        }
        if let Err(message) = self.reusable_item(id) {
            self.message = message.into();
            self.panes.rejected_navigation = true;
            return;
        }
        let origin = self.current_location();
        self.show_document(id, None);
        self.record_jump(origin);
    }

    fn show_document(&mut self, id: DocumentId, tree: Option<Tree>) {
        let pane = self.active_pane();
        let prior = self.active_document_id();
        let changing_window = tree.is_none() && id != prior;
        if changing_window {
            self.panes.diffs.items.remove(&pane);
        }
        self.install_window_buffer(id, tree);
        if changing_window {
            self.retire_unplaced_item(prior);
        }
    }

    fn show_document_for_diff(&mut self, id: DocumentId) {
        let prior = self.active_document_id();
        self.install_window_buffer(id, None);
        self.retire_unplaced_item(prior);
    }

    fn markdown_position(&self, pane: PaneId, id: DocumentId) -> Option<Position> {
        let document = self.document_by_id(id)?;
        if let Some(bookmark) = self.panes.tabs.window(pane)?.memory.markdown.get(&id) {
            return Some(bookmark.restore(document));
        }
        // Only the first visit follows the source. Never scroll a reader
        // just because another window moved through the source.
        let reader = document.rendered_markdown()?;
        let mut position = Position::default();
        if reader.source.matches(&self.document)
            && let Some(snapshot) = &reader.snapshot
        {
            let line = self.cursor_line();
            let index = snapshot.rows.partition_point(|&(src, _)| src < line);
            let row = snapshot
                .rows
                .get(index)
                .filter(|&&(src, _)| src == line)
                .or_else(|| snapshot.rows.get(index.saturating_sub(1)));
            if let Some(&(_, row)) = row {
                position.cursor = document.line_start(row);
            }
        }
        Some(position)
    }

    fn remember_markdown_position(&mut self, destination: DocumentId, previous: Position) {
        let current = self.panes.document;
        // Keep both halves of a source/reader pair independently. Visiting a
        // third buffer can replace the normal alternate slot, but not this pair.
        let opening_reader = self
            .document_by_id(destination)
            .and_then(Document::rendered_markdown)
            .is_some_and(|rendered| rendered.source.matches(&self.document));
        let memory = self.panes.tabs.layout.active_memory_mut();
        if opening_reader
            || self.document.rendered_markdown().is_some()
            || memory.markdown.contains_key(&current)
        {
            let bookmark = MarkdownPosition::remember(previous, &self.document);
            memory.markdown.insert(current, bookmark);
        }
    }

    fn install_window_buffer(&mut self, id: DocumentId, tree: Option<Tree>) {
        self.remember_open_buffer(id);
        let position = if id == self.panes.document {
            Position::from(&self.view)
        } else if matches!(self.item_placement(id), Some(Placement::Pi(_))) {
            // A live Pi buffer has one view. When it is hidden the parked
            // document holds its position, not the new pane's alternate.
            self.panes.documents[&id].position
        } else if tree.is_none()
            && let Some(position) = self.markdown_position(self.panes.tabs.layout.active, id)
        {
            position
        } else if let Some(position) = self.panes.tabs.layout.windows[&self.active_pane()]
            .memory
            .alternate_position(id)
        {
            position
        } else {
            self.panes
                .tabs
                .parked_view_for(id)
                .map(Position::from)
                .unwrap_or(self.panes.documents[&id].position)
        };
        if let Some(tree) = tree {
            self.split_pane(tree, id, position.into());
        } else if id != self.panes.document {
            self.dismiss_search_for_context_change();
            self.remember_file_position();
            self.cancel_search();
            self.cancel_clipboard_paste();
            self.cancel_open();
            self.modal.cancel_pending();
            let previous = Position::from(&self.view);
            self.remember_markdown_position(id, previous);
            self.panes.tabs.layout.active_memory_mut().alternate = Some(Alternate {
                document: self.panes.document,
                position: previous,
            });
            self.switch_document(id, previous);
            self.view = position.into();
            self.view.normalize_positions(&self.document, true);
        }
        self.retire_startup_scratch();
    }

    pub(super) fn start_reload(&mut self, discard_edits: bool) -> Option<Effect> {
        if let Some(url) = self.document.web_snapshot_url().cloned() {
            let render = self.document.rendered_markdown().is_some();
            let id = self.begin_open(None, OpenIntent::RefreshWeb(self.lookup_origin()))?;
            self.message = "Refreshing web snapshot…".into();
            return Some(Effect::Open(OpenDocument {
                id,
                source: OpenSource::Web { url, render },
            }));
        }
        if self.active_buffer().saving || self.reloading.is_some() {
            self.message = "A save or reload is already in progress".into();
            return None;
        }
        if self.document.is_dirty() && !discard_edits {
            self.message = "Unsaved edits; use :e! to discard them".into();
            return None;
        }
        let Some(check) = self.document.prepare_file_check() else {
            self.message = "No file name".into();
            return None;
        };
        self.reloading = Some((self.active_document_id(), discard_edits));
        self.message = "Reloading…".into();
        Some(Effect::Reload(check))
    }

    pub fn finish_reload(&mut self, result: io::Result<FileObservation>) {
        let Some((id, discard_edits)) = self.reloading.take() else {
            return;
        };
        if self.comparison_pending() {
            self.finish_disk_comparison(id, result);
            return;
        }
        let Some(document) = self.document_by_id_mut(id) else {
            return;
        };
        let change =
            result.and_then(|observation| document.reload_file(observation, true, discard_edits));
        if id == self.active_document_id() {
            self.finish_active_file_change(change, true);
        } else {
            if matches!(change, Ok(ExternalChange::Reloaded)) {
                self.normalize_parked_views(id);
            }
            self.message = super::explicit_reload_message(change);
        }
    }

    pub fn next_file_check(&self, after: Option<DocumentId>) -> Option<(DocumentId, FileCheck)> {
        if self.switching_branch {
            return None;
        }
        // At most one check per document per round; hidden dirty documents are
        // still protected and receive the same comparison when saved later.
        let mut ids: Vec<_> = self.resident_buffers().map(|(id, _)| id).collect();
        ids.sort_unstable_by_key(|id| (after.is_some_and(|after| *id <= after), *id));
        ids.into_iter()
            .find_map(|id| Some((id, self.prepare_buffer_file_check(id)?)))
    }

    pub(super) fn prepare_buffer_file_check(&self, id: DocumentId) -> Option<FileCheck> {
        let buffer = self.buffer_by_id(id)?;
        if buffer.is_busy() || (id == self.active_document_id() && self.disk_comparison().is_some())
        {
            return None;
        }
        buffer.document.prepare_file_check()
    }

    pub fn finish_pane_file_check(&mut self, id: DocumentId, result: io::Result<FileObservation>) {
        if self.switching_branch {
            return;
        }
        if id == self.active_document_id() {
            self.finish_file_check(result);
            return;
        }
        if !self
            .buffer_by_id(id)
            .is_some_and(|buffer| !buffer.is_busy())
        {
            return;
        }
        if let Some(document) = self.document_by_id_mut(id)
            && matches!(
                result.and_then(|observation| document.observe_file(observation)),
                Ok(ExternalChange::Reloaded)
            )
        {
            self.normalize_parked_views(id);
        }
    }

    fn normalize_parked_views(&mut self, id: DocumentId) {
        let slot = self.panes.documents.get_mut(&id).unwrap();
        self.panes
            .tabs
            .normalize_window_positions(id, &slot.document, true);
        let mut view = DocumentView::from(slot.position);
        view.normalize_positions(&slot.document, true);
        slot.position = Position::from(&view);
    }

    pub fn finish_pane_save(
        &mut self,
        document: DocumentId,
        pane: PaneId,
        result: io::Result<Saved>,
        quit_after: bool,
    ) {
        // Conversely a file can be opened while the scratch write is in flight.
        // Leave the scratch intact rather than creating two editable copies.
        let result = result.and_then(|saved| {
            if self
                .document_by_id(document)
                .is_some_and(|doc| doc.path().is_none())
                && self
                    .open_documents()
                    .any(|(_, doc)| doc.path() == Some(&saved.path))
            {
                return Err(io::Error::other(
                    "Copy written, but destination opened elsewhere; scratch kept",
                ));
            }
            Ok(saved)
        });
        if let Some(close) = self.take_tab_close_save(document) {
            let succeeded = result.is_ok();
            self.finish_pane_save(document, pane, result, false);
            if succeeded {
                self.after_tab_close_save(document, close);
            } else {
                // Recovery commands act on the focused buffer. Do not send
                // someone to :compare while a different file is still focused.
                let message = std::mem::take(&mut self.message);
                self.visit_close_target(document);
                self.message = message;
            }
            return;
        }
        let succeeded = result.is_ok();
        if let Some((origin, revision)) = self.panes.close_after_save.remove(&document) {
            self.finish_pane_save(document, pane, result, false);
            if succeeded {
                if self.panes.tabs.layout.active == origin
                    && self.panes.document == document
                    && self.document.revision() == revision
                    && !self.document.is_dirty()
                    && self.modal.mode() == Mode::Normal
                    && self.prompt.is_none()
                    && self.picker.is_none()
                    && self.panes.opening.is_none()
                    && !self.diff_tree_loading()
                    && self.history_selection.is_none()
                    && !self.confirming_buffer_close()
                    && self.usage_report().is_none()
                {
                    self.unload_buffer();
                } else {
                    self.message = "Written; buffer kept open (editing context changed)".into();
                }
            }
            return;
        }
        let clean = if document == self.panes.document {
            if pane == self.active_pane() {
                self.finish_save(result, quit_after);
                return;
            }
            self.finish_save(result, false);
            !self.document.is_dirty()
        } else if let Some(result) = self.complete_buffer_save(document, result) {
            match result {
                Ok(saved) => {
                    let clean = !saved.document.is_dirty();
                    self.message = saved
                        .document
                        .take_history_warning()
                        .unwrap_or_else(|| "Saved another document".into());
                    clean
                }
                Err(error) => {
                    self.message = format!("Save failed: {error}");
                    false
                }
            }
        } else {
            return;
        };
        if quit_after && succeeded {
            if !clean {
                self.message.push_str("; newer edits remain unsaved");
            } else if self
                .panes
                .tabs
                .view(pane)
                .is_some_and(|view| view.document == document)
            {
                if self.panes.ids().contains(&pane) {
                    self.remove_pane(pane);
                    self.panes.equalize();
                } else {
                    self.message = "Written; pane kept open (tab changed)".into();
                }
            }
        }
    }
}

impl DocumentView {
    pub fn visual_block(&self, document: &Document) -> Option<Block> {
        let selection = self
            .selection
            .filter(|selection| selection.kind == SelectionKind::Blockwise)?;
        Some(selection.block(document, self.cursor, self.desired_column))
    }

    pub fn cursor_column(&self, document: &Document) -> usize {
        self.block_cursor_column()
            .unwrap_or_else(|| self.text_cursor_column(document, document.line_of(self.cursor)))
    }

    pub(super) fn block_cursor_column(&self) -> Option<usize> {
        self.selection
            .filter(|selection| selection.kind == SelectionKind::Blockwise)
            .and(self.desired_column)
    }

    pub(super) fn text_cursor_column(&self, document: &Document, line: usize) -> usize {
        if document.annotation_on_line(line).is_some() {
            return 0;
        }
        display_width(&document.slice(document.line_start(line)..self.cursor), 0)
    }

    pub(super) fn map_positions(
        &mut self,
        start: usize,
        removed: usize,
        inserted: usize,
        following: Option<usize>,
    ) {
        self.cursor = translate(self.cursor, start, removed, inserted);
        self.map_previous_selection(start, removed, inserted, following);
        self.desired_column = None;
    }

    pub(super) fn map_previous_selection(
        &mut self,
        start: usize,
        removed: usize,
        inserted: usize,
        following: Option<usize>,
    ) {
        if self
            .previous_selection
            .is_some_and(|(selection, end, goal)| {
                selection.kind == SelectionKind::Blockwise
                    && (goal.is_some() || selection.block_anchor_column.is_some())
                    && start <= selection.anchor.max(end)
                    && following.is_none_or(|row| row > selection.anchor.min(end))
            })
        {
            // A splice can change an endpoint's display column without
            // changing its line. Do not restore a guessed rectangle.
            self.previous_selection = None;
        }
        if let Some((selection, end, _)) = &mut self.previous_selection {
            selection.anchor = translate(selection.anchor, start, removed, inserted);
            *end = translate(*end, start, removed, inserted);
        }
    }

    pub(super) fn normalize_previous_selection(&mut self, document: &Document) {
        if let Some((selection, end, desired)) = &mut self.previous_selection {
            let anchor = grapheme_offset(document, selection.anchor);
            let cursor = grapheme_offset(document, *end);
            if selection.kind == SelectionKind::Blockwise
                && (anchor != selection.anchor || cursor != *end)
            {
                self.previous_selection = None;
                return;
            }
            selection.anchor = anchor;
            *end = cursor;
            if selection.kind != SelectionKind::Blockwise {
                *desired = None;
            }
        }
    }

    pub(super) fn normalize_positions(&mut self, document: &Document, clear_selection: bool) {
        self.cursor = normal_offset(document, self.cursor);
        self.top_line = self.top_line.min(document.line_count() - 1);
        if clear_selection {
            self.selection = None;
            self.previous_selection = None;
            self.desired_column = None;
        } else {
            self.normalize_previous_selection(document);
        }
    }
}

fn position_after_render(mut position: Position, old: &Document, new: &Document) -> Position {
    let line = old.line_of(position.cursor);
    let column = position.cursor - old.line_start(line);
    position.cursor = offset_at(new, line, column);
    position.top_line = position.top_line.min(new.line_count() - 1);
    position.wrap_top = None;
    position
}

pub(super) fn offset_at(document: &Document, line: usize, column: usize) -> usize {
    let line = line.min(document.line_count() - 1);
    normal_offset(
        document,
        document
            .line_start(line)
            .saturating_add(column)
            .min(document.line_end(line)),
    )
}

pub(super) fn normal_offset(document: &Document, offset: usize) -> usize {
    let offset = grapheme_offset(document, offset);
    let line = document.line_of(offset);
    let end = document.line_end(line);
    let start = document.line_start(line);
    if offset >= end && end > start {
        return document.previous_grapheme(end);
    }
    offset.min(end)
}

pub(super) fn translate(at: usize, start: usize, removed: usize, inserted: usize) -> usize {
    if at < start {
        at
    } else if at >= start + removed {
        at - removed + inserted
    } else {
        start
    }
}

fn grapheme_offset(document: &Document, offset: usize) -> usize {
    if let Some(span) = document.annotation_at(offset) {
        return span.range.start;
    }
    let text = document.snapshot();
    let mut offset = offset.min(document.len());
    while !text.is_char_boundary(offset) || !text.is_grapheme_boundary(offset) {
        offset -= 1;
    }
    offset
}

impl Panes {
    pub(super) fn half_page_distance(&mut self, height: usize, count: Option<usize>) -> usize {
        let memory = self.tabs.layout.active_memory_mut();
        if let Some(count) = count {
            let distance = count.clamp(1, height);
            memory.half_page = Some((height, distance));
            distance
        } else {
            memory
                .half_page
                .filter(|(old_height, _)| *old_height == height)
                .map_or((height / 2).max(1), |(_, distance)| distance)
        }
    }
}
