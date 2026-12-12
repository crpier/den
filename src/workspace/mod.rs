//! Workspace state, document views, and command routing.
use crate::{
    document::{
        Document, ExternalChange, FileCheck, FileObservation, SaveRequest, Saved, Transaction,
    },
    editing::{
        Command, Input, LineStep, MAX_COUNT, Modal, Mode, Motion, Operator, Placement,
        ScrollPosition, Target,
        motions::{
            find_target, first_nonblank, last_nonblank, matching_bracket, paragraph_target,
            previous_word_end, word_backward, word_target,
        },
        panes::PaneCommand,
        registers::{RegisterKind, RegisterName, RegisterValue, Registers},
        selection::{Block, Selection, SelectionKind, SelectionShape},
    },
};
use std::{io, ops::Range, path::Path};

mod auto_indent;
mod block;
mod breadcrumbs;
mod call;
mod coaching;
pub(crate) mod coverage;
pub use coverage::{
    CoverageChanges, CoverageCommand, CoverageScan, CoverageScanReply, CoverageState, CoverageTick,
};
pub(crate) mod completion;
mod diagnostics;
mod extras;
mod file_positions;
mod format;
mod git;
mod jumps;
mod keybindings;
mod lookups;
mod macros;
mod markdown;
mod nest;
mod numbers;
mod panes;
pub use nest::{NestReply, NestRequest};
mod pi;
pub use pi::{PiAction, PiEvent, PiModel, PiRequest, PiResume, PiSessionStats, PiUpdate, run_pi};
mod picker;
mod preview;
mod prompt;
mod resume;
mod ruff;
mod scroll;
mod search;
mod spell;
mod subprocess;
mod terminals;
mod tool_rows;
mod tree_listing;
mod usage;
mod viewport;
mod web;
mod wrap;
mod yank;
pub(crate) use yank::YankShape;

fn percent_line(lines: usize, percent: usize) -> usize {
    ((lines as u128 * percent.clamp(1, 100) as u128).div_ceil(100) as usize) - 1
}
pub use crate::editing::columns::{TAB_WIDTH, display_width};
use block::BlockInput;
pub use completion::PathCompletionRequest;
pub use file_positions::SavedFilePosition;
pub use format::{FormatRequest, FormatResponse};
pub(crate) use git::BlameTable;
pub(crate) use git::viewer::{
    Change as DiffChange, ContextLine as DiffContextLine, DiffHunk, DiffLine,
};
pub use git::viewer::{DiffReply, DiffRequest};
pub use git::{
    GitChanges, GitRead, GitReadResult, GitRefresh, GitRefreshResult, GitSign, GitSnapshot,
    GitStage, GitStageOutcome,
};
pub use jumps::{MAX_SHARED_JUMPS, SavedJump};
pub use panes::explorer::{ExplorerReply, ExplorerRequest};
pub(crate) use panes::explorer::{GitMark, RowKind};
pub(crate) use panes::git_diff::{DiffViewer, visible_lines as diff_visible_lines};
pub use panes::live_markdown::{MarkdownUpdate, MarkdownUpdateResult};
pub use panes::refactor::RefactorCheck;
pub use panes::{DocumentId, OpenDocument, OpenedDocument, PaneArea, PaneId, ProjectWorkspace};
pub use picker::{
    BranchSwitch, Picker, PickerPreviewRequest, PickerPreviewResponse, PickerRequest,
    PickerResponse,
};
pub(crate) use picker::{PickerPreview, PickerRowKind};
pub(crate) use preview::{GitPreviewLine, PreviewContent, PreviewCursor};
pub use prompt::{MAX_COMMAND_BYTES, PROMPT_HISTORY_LIMIT, PromptSuggestions, PromptView};
pub use resume::{BookmarkChange, MAX_BOOKMARK_PROJECTS, MAX_BOOKMARKS, ProjectBookmarks};
pub use ruff::{RuffCheck, RuffResult, RuffTarget};
pub use search::{SearchRequest, SearchResponse, SearchWorker};
pub(crate) use spell::SpellMenu;
pub use spell::{SpellRequest, SpellResponse};
pub use subprocess::tool_start_error;
pub use terminals::{
    ShellCell, ShellCursorShape, ShellCursorStyle, ShellOutput, ShellScreen, ShellSize, ShellState,
    ShellViewport, TerminalProgram,
};
use unicode_segmentation::UnicodeSegmentation;
pub use usage::UsageCounts;
pub(crate) use viewport::Viewport;
pub(crate) use wrap::table::WrappedLine as WrappedTableLine;

#[derive(Default)]
pub struct DocumentView {
    pub cursor: usize,
    pub top_line: usize,
    pub left_column: usize,
    wrap_top: Option<wrap::Start>,
    viewport: Option<Viewport>,
    pub selection: Option<Selection>,
    desired_column: Option<usize>,
    wrap_goal: Option<wrap::Goal>,
    previous_selection: Option<(Selection, usize, Option<usize>)>,
    search: search::Search,
}

fn explicit_reload_message(result: io::Result<ExternalChange>) -> String {
    match result {
        Ok(ExternalChange::Reloaded) => "Reloaded from disk (undo history reset)".into(),
        Ok(ExternalChange::Unchanged) => "File unchanged".into(),
        Ok(ExternalChange::Stale) => "Reload canceled (document changed)".into(),
        Ok(ExternalChange::Conflict) => "Unsaved edits; use :e! to discard them".into(),
        Ok(ExternalChange::Missing) => {
            "Reload failed: file no longer exists (document preserved)".into()
        }
        Err(error) => format!("Reload failed: {error} (document preserved)"),
    }
}

pub enum Effect {
    Save {
        request: SaveRequest,
        quit_after: bool,
    },
    SaveTabBuffer {
        document: DocumentId,
        request: SaveRequest,
    },
    Clipboard {
        copy: Option<String>,
    },
    ExportCopy {
        path: std::path::PathBuf,
        text: std::sync::Arc<str>,
    },
    SaveRename(panes::refactor::RenameSave),
    ImageClipboard(std::sync::Arc<[u8]>),
    ToolHealth {
        id: u64,
        tool: Option<String>,
    },
    Search(SearchRequest),
    Open(OpenDocument),
    Explorer(ExplorerRequest),
    Reload(FileCheck),
    Picker(PickerRequest),
    Lookup(crate::lsp::LookupRequest),
    Format(FormatRequest),
    Refactor(crate::lsp::RefactorRequest),
    CheckRefactor(RefactorCheck),
    Spell(SpellRequest),
    GitStage(GitStage),
    SwitchBranch(BranchSwitch),
    GitRead(GitRead),
    GitDiff(DiffRequest),
    Nest(NestRequest),
    Pi(PiRequest),
    Terminal {
        document: DocumentId,
        keys: Vec<Input>,
    },
    Completion(crate::lsp::CompletionRequest),
    PathCompletion(PathCompletionRequest),
}

pub(crate) const CLIPBOARD_COPY_LIMIT: usize = 64 * 1024;
pub(crate) const CLIPBOARD_COPY_TOO_LARGE: &str = "Clipboard copy exceeds 64 KiB";

enum ClipboardRequest {
    Copy,
    Cut,
    Yank(yank::PendingYank),
    QuickfixYank(yank::PendingYank),
    Export,
    Paste { revision: u64, cursor: usize },
    CanceledPaste,
}

#[derive(Clone)]
pub(crate) struct OperatorRange {
    pub(crate) bytes: Range<usize>,
    pub(crate) linewise: bool,
}

struct SurroundPreview {
    pane: PaneId,
    document: DocumentId,
    revision: u64,
    cursor: usize,
    target: (Target, usize),
    range: Result<Option<OperatorRange>, &'static str>,
}

pub struct Workspace {
    pub document: Document,
    pub view: DocumentView,
    pub modal: Modal,
    pub registers: Registers,
    pub message: String,
    coaching: coaching::Coaching,
    explorations: coverage::Explorations,
    completion: Option<completion::Completion>,
    completion_id: u64,
    usage: usage::Usage,
    yank_pulse: Option<yank::YankPulse>,
    surround_preview: Option<SurroundPreview>,
    pub should_quit: bool,
    pub history_selection: Option<usize>,
    pub(crate) preview: Option<preview::Preview>,
    picker: Option<Picker>,
    coverage_menu: coverage::menu::Menu,
    last_picker: Option<picker::LastPicker>,
    lookups: lookups::LookupState,
    symbol_outline: Option<crate::lsp::SymbolOutline>,
    formatting: Option<format::FormatOrigin>,
    refactor: panes::refactor::RefactorState,
    spell: spell::Spell,
    git: git::GitState,
    switching_branch: bool,
    prompt: Option<prompt::PromptEditor>,
    prompt_histories: prompt::PromptHistories,
    search_drafts: Option<prompt::SearchDrafts>,
    accepted_search: search::AcceptedSearch,
    prompt_limit: Option<usize>,
    prompt_depth: u8,
    saving: bool,
    reloading: Option<(DocumentId, bool)>,
    clipboard_request: Option<ClipboardRequest>,
    last_cut: Option<RegisterValue>,
    oversized_copy: Option<std::sync::Arc<str>>,
    insert_origin: usize,
    pending_recipe: Option<(u64, Vec<Command>)>,
    last_recipe: Vec<Command>,
    repeating: bool,
    macros: macros::Macros,
    block_insert: Option<block::BlockInsert>,
    visual_change: Option<(SelectionKind, Range<usize>)>,
    call: Option<call::CallSession>,
    panes: panes::Panes,
    file_positions: file_positions::FilePositions,
    bookmarks: resume::Bookmarks,
    terminals: terminals::TerminalBuffers,
    agent_choice: Option<panes::AgentChoice>,
    nest: panes::Nest,
    pi: panes::Pi,
    project_root: Option<std::path::PathBuf>,
    launch_directory: Option<std::path::PathBuf>,
}

impl Workspace {
    pub fn new(mut document: Document) -> Self {
        let message = document.take_history_warning().unwrap_or_default();
        let startup_scratch = document.is_empty()
            && !document.is_dirty()
            && document.path().is_none()
            && document.web_url().is_none();
        Self {
            document,
            view: DocumentView::default(),
            modal: Modal::default(),
            registers: Registers::default(),
            message,
            coaching: coaching::Coaching::default(),
            explorations: coverage::Explorations::default(),
            completion: None,
            completion_id: 0,
            usage: usage::Usage::default(),
            yank_pulse: None,
            surround_preview: None,
            should_quit: false,
            history_selection: None,
            preview: None,
            picker: None,
            coverage_menu: coverage::menu::Menu::default(),
            last_picker: None,
            lookups: lookups::LookupState::default(),
            symbol_outline: None,
            formatting: None,
            refactor: Default::default(),
            spell: Default::default(),
            git: git::GitState::default(),
            switching_branch: false,
            prompt: None,
            prompt_histories: prompt::PromptHistories::default(),
            search_drafts: None,
            accepted_search: search::AcceptedSearch::default(),
            prompt_limit: None,
            prompt_depth: 0,
            saving: false,
            reloading: None,
            clipboard_request: None,
            last_cut: None,
            oversized_copy: None,
            insert_origin: 0,
            pending_recipe: None,
            last_recipe: Vec::new(),
            repeating: false,
            macros: macros::Macros::default(),
            block_insert: None,
            visual_change: None,
            call: None,
            panes: panes::Panes::new(startup_scratch),
            file_positions: file_positions::FilePositions::default(),
            bookmarks: resume::Bookmarks::default(),
            terminals: terminals::TerminalBuffers::default(),
            agent_choice: None,
            nest: panes::Nest::default(),
            pi: panes::Pi::default(),
            project_root: None,
            launch_directory: std::env::current_dir().ok(),
        }
    }
    pub fn open(path: &Path) -> io::Result<Self> {
        Ok(Self::new(Document::open(path)?))
    }
    /// Start with a read-only web document, using the same fetch as `:edit`.
    pub async fn open_web(url: &str) -> io::Result<Self> {
        Ok(Self::new(web::fetch(web::parse(url)?).await?))
    }

    fn discard_rejected_insert_input(&mut self, input: &Input) -> bool {
        if !self.modal.discard_rejected_insert_input(input) {
            return false;
        }
        if !self.modal.rejecting_insert() {
            self.message.clear();
        }
        true
    }

    pub fn handle(&mut self, input: Input) -> Option<Effect> {
        self.track_coverage_input(|workspace| workspace.handle_input(input))
    }

    fn handle_input(&mut self, input: Input) -> Option<Effect> {
        self.coaching.last_key = Some(std::time::Instant::now());
        // A reply must never consume a newer key or land after a context
        // changed and then returned to the same cursor and mode.
        self.git.review_allowed = false;
        if self.reviewing_git_stage() {
            return self.git_stage_review_input(input);
        }
        self.fence_occurrences(&input);
        self.cancel_clipboard_paste();
        if self.release_nest_navigation(&input) || self.discard_rejected_insert_input(&input) {
            return None;
        }
        if self.direct_search_feedback().is_some() {
            if matches!(input, Input::Escape | Input::Control('c')) {
                self.cancel_search();
                self.modal.cancel_pending();
                self.message.clear();
                self.stop_recording("search canceled");
            }
            return None;
        }
        if self.switching_branch {
            self.message = "Wait for the Git branch switch to finish".into();
            return None;
        }
        if self.explorer_is_applying() {
            self.message = "Wait for explorer changes to finish".into();
            return None;
        }
        // A second key can arrive before a frontend drains the previous result.
        self.take_feedback();
        if self.coverage_menu_open() {
            return self.coverage_menu_input(input);
        }
        if self.command_opening() {
            if matches!(input, Input::Escape | Input::Control('c')) {
                self.cancel_open();
            }
            return None;
        }
        if self.diff_tree_loading() {
            if matches!(input, Input::Escape | Input::Control('c')) {
                self.cancel_diff_request();
            }
            return None;
        }
        self.cancel_git_read();
        if self.explorer_review().is_some() {
            return self.explorer_review_input(input);
        }
        if self.terminal_input_mode() {
            return self.handle_terminal_input(input);
        }
        if self.agent_choice.is_some() {
            return self.agent_choice_input(input);
        }
        if self.confirming_buffer_close() {
            return self.buffer_close_input(input);
        }
        if self.disk_comparison().is_some() || self.comparison_pending() {
            self.disk_comparison_input(input);
            return None;
        }
        if self.has_refactor_input() {
            return self.handle_refactor_input(input);
        }
        if self.spell_input(&input) {
            return None;
        }
        self.cancel_pending_refactor();
        if input == Input::Char('~') && self.blame_preview_active() {
            return self.blame_git_parent();
        }
        let input = self.preview_input(input)?;
        if self.picker_opening() {
            return self.picker_input(input);
        }
        self.lookups.pending = None;
        self.cancel_pending_lookup_open();
        if !matches!(input, Input::Control('o' | 'i')) {
            self.cancel_pending_jump();
        }
        if self.active_report().is_some() {
            self.handle_report(input);
            return None;
        }
        if self.prompt.is_some() && !self.picker.as_ref().is_some_and(Picker::is_keymaps) {
            return self.handle_prompt(input);
        }
        if self.picker.is_some() {
            return self.picker_input(input);
        }
        if matches!(input, Input::Escape | Input::Control('c')) {
            self.cancel_open();
        }
        if self.quickfix_focused() {
            return self.quickfix_window_input(input);
        }
        if input == Input::Control('q')
            && self.modal.mode() == Mode::Normal
            && self.history_selection.is_none()
        {
            self.toggle_quickfix_window();
            return None;
        }
        if self.diff_tool_focus() {
            return self.diff_key(input);
        }
        if self.is_explorer(self.active_document_id())
            && input == Input::Enter
            && self.modal.mode() == Mode::Normal
        {
            return self.explorer_enter();
        }
        if let Some(id) = self.history_selection {
            self.record_usage_key("History", &input);
            match input {
                Input::Escape | Input::Control('c') | Input::Char('q') => {
                    self.history_selection = None
                }
                Input::Enter => return self.execute(Command::VisitHistory(id)),
                Input::Char('j') | Input::Down => {
                    self.history_selection = Some((id + 1).min(self.document.history_len() - 1))
                }
                Input::Char('k') | Input::Up => self.history_selection = Some(id.saturating_sub(1)),
                Input::Home => self.history_selection = Some(0),
                Input::End => self.history_selection = Some(self.document.history_len() - 1),
                _ => {}
            }
            return None;
        }
        if input == Input::Control('s') && self.draft_capacity().is_some() {
            self.retain_agent_draft();
            return None;
        }
        if let Some(effect) = self.nest_draft_input(&input) {
            return effect;
        }
        if input == Input::Enter
            && self.modal.mode() == Mode::Normal
            && self.is_nest_conversation_pane(self.active_pane())
        {
            return self.execute(Command::Pane(crate::editing::panes::PaneCommand::Nest(
                crate::editing::panes::NestCommand::Prompt,
            )));
        }
        if let Some(effect) = self.pi_draft_input(&input) {
            return effect;
        }
        if input == Input::Enter
            && self.modal.mode() == Mode::Normal
            && (self.document.is_pi() || self.document.is_pi_draft())
        {
            if let Some(key) = self.pi_tool_key() {
                return self.change_pi_tools(Some(key));
            }
            return self.execute(Command::Pane(crate::editing::panes::PaneCommand::Pi(
                crate::editing::panes::PiCommand::Prompt,
            )));
        }
        // Cancel before a partial command (such as `d`) can acquire a new
        // cursor underneath it. A pending search repeat may still use a count.
        if !matches!(input, Input::Char('n' | 'N' | '0'..='9')) {
            self.cancel_search();
        }
        if self.is_terminal_buffer(self.active_document_id())
            || self.is_explorer(self.active_document_id())
            || self.document.read_only_reason().is_some()
        {
            return self.handle_editing_key(input);
        }
        self.handle_completion(input)
    }
    pub fn cursor_line(&self) -> usize {
        self.document.line_of(self.view.cursor)
    }
    pub fn cursor_column(&self) -> usize {
        self.view.cursor_column(&self.document)
    }
    pub fn ensure_visible(&mut self, width: usize, height: usize) {
        self.view.ensure_visible(&self.document, width, height);
    }
    fn clamp_cursor(&mut self) {
        let visual_eol = self
            .view
            .selection
            .is_some_and(|selection| selection.to_eol);
        self.view.cursor = self.clamped_cursor(self.view.cursor, self.modal.mode(), visual_eol);
    }

    fn clamped_cursor(&self, cursor: usize, mode: Mode, visual_eol: bool) -> usize {
        let line = self.document.line_of(cursor);
        let end = self.document.line_end(line);
        let mut cursor = cursor.min(end);
        if !matches!(mode, Mode::Insert | Mode::Visual(SelectionKind::Blockwise))
            && !visual_eol
            && cursor == end
            && end > self.document.line_start(line)
        {
            cursor = self.document.previous_grapheme(end);
        }
        if !matches!(mode, Mode::Visual(SelectionKind::Blockwise))
            && let Some(start) = self.explorer_name_start(line)
        {
            cursor = cursor.max(start);
        }
        let rope = self.document.snapshot();
        while !rope.is_grapheme_boundary(cursor) {
            cursor -= 1;
        }
        cursor
    }
    fn edit(&mut self, range: std::ops::Range<usize>, text: String, after: usize) {
        self.apply_edits(Transaction::replace(range, text), after);
    }

    fn apply_edits(&mut self, transaction: Transaction, after: usize) -> bool {
        if !self.explorer_accepts_edits(&transaction) {
            return false;
        }
        if let Some(limit) = self
            .prompt_limit
            .or_else(|| self.document.is_pi_draft().then_some(pi::MAX_DRAFT_BYTES))
            .or_else(|| {
                self.document
                    .is_nest_draft()
                    .then_some(nest::MAX_DRAFT_BYTES)
            })
        {
            let mut bytes = self.document.len() as i128;
            for edit in &transaction.edits {
                if self.prompt_limit.is_some() && edit.text.contains(['\r', '\n']) {
                    self.message = "This prompt accepts a single line".into();
                    return false;
                }
                bytes += edit.text.len() as i128 - edit.range.len() as i128;
            }
            if bytes > limit as i128 {
                self.message = format!("Prompt is limited to {limit} bytes");
                return false;
            }
        }
        if !self.macros.charge_edits(&transaction, &mut self.message) {
            return false;
        }
        let before = if self.modal.mode() == Mode::Insert {
            self.insert_origin
        } else {
            self.view.cursor
        };
        let revision = self.document.revision();
        match self.document.apply_observing(
            transaction,
            before,
            after,
            |start, removed, inserted, following| {
                self.view
                    .map_previous_selection(start, removed, inserted, following);
                if let Some((_, range)) = &mut self.visual_change {
                    use panes::translate;
                    // Keep the start anchored before insertion at that boundary.
                    if range.start > start {
                        range.start = translate(range.start, start, removed, inserted);
                    }
                    if range.end >= start {
                        range.end = translate(range.end, start, removed, inserted);
                    }
                }
                self.panes.map_views(start, removed, inserted, following);
            },
        ) {
            Ok(()) => {
                if revision != self.document.revision() {
                    self.view.normalize_previous_selection(&self.document);
                    self.panes.normalize_views(&self.document, false);
                }
                self.view.cursor = after;
                if self.modal.mode() == Mode::Insert {
                    // Inserting a joiner can merge clusters across the caret.
                    // Keep subsequent insertions after the newly merged cluster.
                    let rope = self.document.snapshot();
                    while self.view.cursor < self.document.len()
                        && !rope.is_grapheme_boundary(self.view.cursor)
                    {
                        self.view.cursor += 1;
                    }
                }
                self.clamp_cursor();
                if self.modal.mode() == Mode::Insert {
                    // The history node retains its original cursor; subsequent edits
                    // need a cursor valid in the current document.
                    self.insert_origin = self.view.cursor;
                }
            }
            Err(error) => {
                self.message = error.into();
                return false;
            }
        }
        self.view.desired_column = None;
        if revision != self.document.revision() && self.call.is_some() {
            self.update_call_after_edit(revision);
        }
        revision != self.document.revision()
    }
    fn move_find(&mut self, motion: Motion, count: usize) {
        if let Some(at) = find_target(&self.document, self.view.cursor, motion, count) {
            self.view.cursor = at;
            self.view.desired_column = None;
            if let Some(selection) = &mut self.view.selection {
                selection.to_eol = false;
            }
            self.clamp_cursor();
        } else {
            self.message = "Character not found on this line".into();
        }
    }

    fn move_cursor(&mut self, motion: Motion) {
        self.move_cursor_counted(motion, 1);
    }

    fn move_cursor_counted(&mut self, motion: Motion, count: usize) {
        if matches!(motion, Motion::ScreenUp | Motion::ScreenDown) {
            self.move_screen_rows(count, motion == Motion::ScreenDown);
            return;
        }
        if self.modal.mode() == Mode::Visual(SelectionKind::Blockwise)
            && matches!(motion, Motion::Left | Motion::Right)
        {
            self.move_block_horizontal(motion == Motion::Right, count);
            return;
        }
        if matches!(motion, Motion::Find { .. }) {
            self.move_find(motion, 1);
            return;
        }
        if let Motion::Paragraph { backward } = motion {
            self.move_paragraph(backward, 1);
            return;
        }
        let line = self.cursor_line();
        let start = self.document.line_start(line);
        let end = self.document.line_end(line);
        let vertical = matches!(motion, Motion::Up | Motion::Down);
        match motion {
            Motion::Left | Motion::Right => {
                let right = motion == Motion::Right;
                if let Some(target) = self
                    .document
                    .rendered_markdown()
                    .and_then(|_| self.active_wrap_width(self.active_edit_area()))
                    .and_then(|width| {
                        wrap::table::horizontal_target(
                            &self.document,
                            self.view.cursor,
                            width,
                            right,
                        )
                    })
                {
                    self.view.cursor = target;
                } else if right && self.view.cursor < end {
                    self.view.cursor = self.document.next_grapheme(self.view.cursor);
                } else if !right && self.view.cursor > start {
                    self.view.cursor = self.document.previous_grapheme(self.view.cursor);
                }
            }
            Motion::LineStart => self.view.cursor = start,
            Motion::FirstNonBlank => self.view.cursor = first_nonblank(&self.document, line),
            Motion::ScreenLine(position) => {
                self.view.cursor = self.screen_target(position, count, true);
            }
            Motion::PercentLine(percent) => {
                self.view.cursor = first_nonblank(
                    &self.document,
                    percent_line(self.document.line_count(), percent),
                );
            }
            Motion::FirstNonBlankLine(step) => {
                let target = step.target(line, count, self.document.line_count() - 1);
                self.view.cursor = first_nonblank(&self.document, target);
            }
            Motion::LastNonBlank => {
                let target = line
                    .saturating_add(count - 1)
                    .min(self.document.line_count() - 1);
                self.view.cursor = last_nonblank(&self.document, target);
            }
            Motion::PreviousWordEnd { big } => {
                self.view.cursor = previous_word_end(&self.document, self.view.cursor, count, big);
            }
            Motion::Find { .. }
            | Motion::Paragraph { .. }
            | Motion::ScreenUp
            | Motion::ScreenDown => unreachable!(),
            Motion::FunctionBoundary { backward, end } => {
                match crate::editing::objects::rust::function_boundary(
                    &self.document,
                    self.view.cursor,
                    backward,
                    end,
                    count,
                ) {
                    Ok(at) => self.view.cursor = at,
                    Err(message) => {
                        self.message = message.into();
                        return;
                    }
                }
            }
            Motion::LineEnd => self.view.cursor = end,
            Motion::MatchBracket => {
                // Visual `$` keeps an endpoint at the line break for selection
                // semantics, but `%` starts on the line's last actual grapheme.
                let cursor = if self.view.cursor == end
                    && start < end
                    && self
                        .view
                        .selection
                        .is_some_and(|selection| selection.to_eol)
                {
                    self.document.previous_grapheme(end)
                } else {
                    self.view.cursor
                };
                let Some(at) = matching_bracket(&self.document, cursor) else {
                    self.message = "No matching bracket".into();
                    return;
                };
                self.view.cursor = at;
            }
            Motion::FirstLine => self.view.cursor = 0,
            Motion::LastLine => {
                self.view.cursor = self.document.line_start(self.document.line_count() - 1)
            }
            Motion::Line(line) => {
                self.view.cursor = self
                    .document
                    .line_start(line.min(self.document.line_count() - 1));
            }
            Motion::WordForward
            | Motion::WordBackward
            | Motion::WordEnd
            | Motion::BigWordForward
            | Motion::BigWordBackward
            | Motion::BigWordEnd => {
                self.view.cursor = word_target(&self.document, self.view.cursor, motion, 1);
            }
            Motion::Up | Motion::Down => {
                let target = if motion == Motion::Up {
                    line.saturating_sub(count)
                } else {
                    line.saturating_add(count)
                        .min(self.document.line_count() - 1)
                };
                self.move_to_line_column(target);
            }
        }
        if let Some(selection) = &mut self.view.selection
            && !(vertical && selection.kind == SelectionKind::Blockwise)
        {
            selection.to_eol = motion == Motion::LineEnd;
        }
        if !vertical {
            self.view.desired_column = None;
        }
        self.clamp_cursor();
    }
    fn move_screen_rows(&mut self, count: usize, down: bool) {
        if !self.pane_wraps(self.active_pane()) || self.is_explorer(self.active_document_id()) {
            self.view.wrap_goal = None;
            self.move_cursor_counted(if down { Motion::Down } else { Motion::Up }, count);
            return;
        }
        let area = self.active_edit_area();
        let Some(width) = self.active_wrap_width(area) else {
            self.view.wrap_goal = None;
            return;
        };
        let document = &self.document;
        let cursor = self.view.cursor;
        let revision = document.revision();
        let prepared = self
            .view
            .prepared_wrap(document, self.active_document_id(), area);
        let (cell, target) = if let Some(pair) = prepared.and_then(|layout| {
            layout
                .step(count, down)
                .map(|row| (layout.caret_column, row))
        }) {
            pair
        } else {
            let Some((from, target)) = wrap::step(document, cursor, width, count, down) else {
                return;
            };
            (wrap::caret_cell(document, &self.view, from), target)
        };
        let cell = self
            .view
            .wrap_goal
            .filter(|goal| {
                goal.width == width
                    && goal.cursor == cursor
                    && goal.landed_cell == cell
                    && goal.revision == revision
            })
            .map_or(cell, |goal| goal.preferred_cell);
        let destination = wrap::at_cell(document, target, cell);
        self.view.cursor = destination.text;
        self.view.desired_column = None;
        if let Some(selection) = &mut self.view.selection {
            selection.to_eol = false;
            if selection.kind == SelectionKind::Blockwise
                && let Some(endpoint) = destination.block
            {
                self.view.cursor = endpoint.byte;
                self.view.desired_column = Some(endpoint.column);
            }
        }
        self.clamp_cursor();
        self.view.wrap_goal = Some(wrap::Goal {
            width,
            preferred_cell: cell,
            cursor: self.view.cursor,
            landed_cell: wrap::caret_cell(&self.document, &self.view, target),
            revision,
        });
    }

    fn move_paragraph(&mut self, backward: bool, count: usize) {
        let Some((at, _)) = paragraph_target(&self.document, self.view.cursor, backward, count)
        else {
            return;
        };
        self.view.cursor = at;
        self.view.desired_column = None;
        if let Some(selection) = &mut self.view.selection {
            selection.to_eol = false;
        }
        self.clamp_cursor();
    }

    fn move_to_line_column(&mut self, line: usize) {
        if self
            .view
            .selection
            .is_some_and(|selection| selection.kind == SelectionKind::Blockwise && selection.to_eol)
        {
            self.view.cursor = self.document.line_end(line);
            return;
        }
        let goal = self
            .view
            .desired_column
            .unwrap_or_else(|| self.cursor_column());
        self.view.desired_column = Some(goal);
        let text = self.document.line(line);
        let mut column = 0;
        let offset = text
            .grapheme_indices(true)
            .find_map(|(at, grapheme)| {
                column += display_width(grapheme, column);
                (column > goal).then_some(at)
            })
            .unwrap_or(text.len());
        self.view.cursor = self.document.line_start(line) + offset;
    }

    fn scroll_to(
        &mut self,
        position: ScrollPosition,
        line: Option<usize>,
        to_first_nonblank: bool,
    ) {
        if !matches!(self.modal.mode(), Mode::Normal | Mode::Visual(_)) {
            return;
        }
        let current = self.cursor_line();
        let target = line.unwrap_or(current).min(self.document.line_count() - 1);
        if to_first_nonblank || target != current {
            if to_first_nonblank {
                self.view.cursor = first_nonblank(&self.document, target);
                self.view.desired_column = None;
            } else {
                self.move_to_line_column(target);
            }
            if let Some(selection) = &mut self.view.selection {
                selection.to_eol = false;
            }
            self.clamp_cursor();
        }
        let area = self.active_pane_area();
        let height = usize::from(area.height).max(1);
        let (above, below) = scroll::cursor_context(height);
        let last_row = height - 1;
        let row = match position {
            ScrollPosition::Top => above,
            ScrollPosition::Center => last_row / 2,
            ScrollPosition::Bottom => last_row - below,
        };
        if let Some(width) = self.active_wrap_width(area) {
            let top = wrap::top_for(&self.document, self.view.cursor, width, row);
            self.view.top_line = top.line;
            self.view.wrap_top = Some(top);
        } else {
            self.view.top_line = target.saturating_sub(row);
        }
    }

    fn operate(
        &mut self,
        operator: Operator,
        target: Target,
        count: usize,
        register: Option<RegisterName>,
    ) -> Option<Effect> {
        if let Target::Selection(shape) = target {
            let shape = shape.scaled(count);
            if shape.kind == SelectionKind::Blockwise {
                let block = self
                    .visual_block()
                    .unwrap_or_else(|| shape.block(&self.document, self.view.cursor));
                return self.operate_block(operator, block, register);
            }
            let active_selection = self.view.selection.is_some();
            let (selection, endpoint) = if let Some(selection) = self.view.selection {
                (selection, self.view.cursor)
            } else {
                shape.selection(&self.document, self.view.cursor)
            };
            let range = selection.range(&self.document, endpoint);
            let linewise = selection.kind == SelectionKind::Linewise;
            let start = range.start;
            let effect = self.apply_range(operator, range, linewise, register, active_selection);
            if active_selection && operator == Operator::Change && self.modal.mode() == Mode::Insert
            {
                self.view.previous_selection = None;
                self.visual_change = Some((selection.kind, start..start));
            }
            if operator.is_yank() {
                self.view.cursor = start;
                self.clamp_cursor();
            }
            return effect;
        }
        let resolved = if matches!(operator, Operator::Surround(_)) {
            self.current_surround_preview((target, count))
                .map(|preview| preview.range.clone())
        } else {
            None
        }
        .unwrap_or_else(|| self.operator_range(operator, target, count));
        if matches!(operator, Operator::Surround(_)) {
            self.surround_preview = None;
        }
        match resolved {
            Ok(Some(range)) => {
                self.apply_range(operator, range.bytes, range.linewise, register, false)
            }
            Ok(None) => None,
            Err(message) => {
                self.message = message.into();
                None
            }
        }
    }

    fn text_object_range(
        &self,
        object: crate::editing::objects::TextObject,
        count: usize,
    ) -> Result<(Range<usize>, bool), &'static str> {
        if object.kind == crate::editing::objects::ObjectKind::GitHunk {
            return self.git_hunk_object(count).map(|range| (range, true));
        }
        object
            .range(&self.document, self.view.cursor, count)
            .ok_or("No matching text object")
    }

    fn operator_range(
        &self,
        operator: Operator,
        target: Target,
        count: usize,
    ) -> Result<Option<OperatorRange>, &'static str> {
        fn resolved(
            bytes: Range<usize>,
            linewise: bool,
        ) -> Result<Option<OperatorRange>, &'static str> {
            Ok(Some(OperatorRange { bytes, linewise }))
        }
        let cursor = self.view.cursor;
        if let Target::Object(object) = target {
            let (bytes, linewise) = self.text_object_range(object, count)?;
            return resolved(bytes, linewise);
        }
        if let Target::Motion(Motion::FunctionBoundary { backward, end }) = target {
            let at = crate::editing::objects::rust::function_boundary(
                &self.document,
                cursor,
                backward,
                end,
                count,
            )?;
            let right = cursor.max(at);
            let right = if end {
                self.document.next_grapheme(right)
            } else {
                right
            };
            return resolved(cursor.min(at)..right, false);
        }
        if let Target::Motion(Motion::Paragraph { backward }) = target {
            let Some((at, inclusive)) = paragraph_target(&self.document, cursor, backward, count)
            else {
                return Ok(None);
            };
            let mut start = cursor.min(at);
            let mut end = cursor.max(at);
            let mut linewise = false;
            let start_line = self.document.line_of(start);
            let end_line = self.document.line_of(end);
            if inclusive {
                end = self.document.next_grapheme(end);
            } else if start_line < end_line && end == self.document.line_start(end_line) {
                // Neovim excludes the line break at a column-zero endpoint
                // unless the operator starts at or before the first nonblank.
                linewise = start <= first_nonblank(&self.document, start_line);
                if linewise {
                    start = self.document.line_start(start_line);
                } else {
                    end = self.document.line_end(end_line - 1);
                }
            }
            return resolved(start..end, linewise);
        }
        let line = self.cursor_line();
        let last = self.document.line_count() - 1;
        if let Target::Motion(
            motion @ (Motion::LastNonBlank | Motion::MatchBracket | Motion::PreviousWordEnd { .. }),
        ) = target
        {
            let at = match motion {
                Motion::LastNonBlank => {
                    last_nonblank(&self.document, line.saturating_add(count - 1).min(last))
                }
                Motion::MatchBracket => {
                    let Some(at) = matching_bracket(&self.document, cursor) else {
                        return Err("No matching bracket");
                    };
                    at
                }
                Motion::PreviousWordEnd { big } => {
                    let at = previous_word_end(&self.document, cursor, count, big);
                    if at == cursor {
                        return Ok(None);
                    }
                    at
                }
                _ => unreachable!(),
            };
            let end = cursor.max(at);
            let end = if end < self.document.line_end(self.document.line_of(end)) {
                self.document.next_grapheme(end)
            } else {
                end
            };
            return resolved(cursor.min(at)..end, false);
        }
        let line_target = match target {
            Target::Lines => Some(line.saturating_add(count - 1).min(last)),
            Target::Motion(Motion::Up) if line == 0 => return Ok(None),
            Target::Motion(Motion::Up) => Some(line.saturating_sub(count)),
            Target::Motion(Motion::ScreenLine(position)) => Some(
                self.document
                    .line_of(self.screen_target(position, count, false)),
            ),
            Target::Motion(Motion::PercentLine(percent)) => Some(percent_line(last + 1, percent)),
            Target::Motion(Motion::Down) if line == last => return Ok(None),
            Target::Motion(Motion::Down) => Some(line.saturating_add(count).min(last)),
            Target::Motion(Motion::FirstNonBlankLine(step)) => {
                let target = step.target(line, count, last);
                if line == target && step != LineStep::Current {
                    return Ok(None);
                }
                Some(target)
            }
            Target::Motion(Motion::FirstLine) => Some(0),
            Target::Motion(Motion::LastLine) => Some(last),
            Target::Motion(Motion::Line(target)) => Some(target.min(last)),
            _ => None,
        };
        let (start, end) = if let Some(target) = line_target {
            let first = line.min(target);
            let last = line.max(target);
            (
                self.document.line_start(first),
                self.document.line_start(last + 1),
            )
        } else {
            let Target::Motion(motion) = target else {
                unreachable!()
            };
            let mut end = cursor;
            match motion {
                Motion::Left | Motion::Right => {
                    for _ in 0..count {
                        let next = if motion == Motion::Left {
                            self.document
                                .previous_grapheme(end)
                                .max(self.document.line_start(line))
                        } else {
                            self.document
                                .next_grapheme(end)
                                .min(self.document.line_end(line))
                        };
                        if next == end {
                            break;
                        }
                        end = next;
                    }
                }
                Motion::LineStart => end = self.document.line_start(line),
                Motion::FirstNonBlank => end = first_nonblank(&self.document, line),
                Motion::Find { backward, .. } => {
                    let Some(at) = find_target(&self.document, cursor, motion, count) else {
                        return Err("Character not found on this line");
                    };
                    end = if backward {
                        at
                    } else {
                        self.document.next_grapheme(at)
                    };
                }
                Motion::LineEnd => {
                    end = self
                        .document
                        .line_end(line.saturating_add(count - 1).min(last))
                }
                Motion::WordForward | Motion::BigWordForward if operator == Operator::Change => {
                    end = crate::editing::motions::change_word_end(
                        &self.document,
                        cursor,
                        count,
                        motion == Motion::BigWordForward,
                    );
                }
                Motion::WordForward | Motion::BigWordForward => {
                    end = crate::editing::motions::forward_words(
                        &self.document,
                        cursor,
                        count,
                        motion == Motion::BigWordForward,
                        true,
                    );
                }
                Motion::WordBackward
                | Motion::WordEnd
                | Motion::BigWordBackward
                | Motion::BigWordEnd => {
                    end = word_target(&self.document, cursor, motion, count);
                    if matches!(motion, Motion::WordEnd | Motion::BigWordEnd) {
                        end = self.document.next_grapheme(end);
                    }
                }
                _ => unreachable!("linewise motion handled above"),
            }
            (cursor.min(end), cursor.max(end))
        };
        resolved(start..end, line_target.is_some())
    }

    fn current_surround_preview(&self, target: (Target, usize)) -> Option<&SurroundPreview> {
        self.surround_preview.as_ref().filter(|preview| {
            preview.target == target
                && preview.pane == self.active_pane()
                && preview.document == self.active_document_id()
                && preview.revision == self.document.revision()
                && preview.cursor == self.view.cursor
        })
    }

    pub(crate) fn surround_preview(&self) -> Option<std::ops::Range<usize>> {
        let range = self
            .current_surround_preview(self.modal.pending_surround()?)?
            .range
            .as_ref()
            .ok()?
            .as_ref()?;
        Some(self.surround_text_range(range.bytes.clone(), range.linewise))
    }

    fn surround_text_range(
        &self,
        range: std::ops::Range<usize>,
        linewise: bool,
    ) -> std::ops::Range<usize> {
        if !linewise {
            return range;
        }
        let first = self.document.line_of(range.start);
        let last = self
            .document
            .line_of(self.document.previous_grapheme(range.end).max(range.start));
        first_nonblank(&self.document, first)..self.document.line_end(last)
    }

    fn editing_command(&mut self, input: Input) -> Option<Command> {
        let (command, binding) = match self.modal.handle_audited(input) {
            (Some(Command::Pane(PaneCommand::FollowFile { with_line, .. })), _)
                if !self.file_reference_available()
                    && (with_line || !self.is_explorer(self.active_document_id())) =>
            {
                (None, None)
            }
            recognized => recognized,
        };
        if let Some(id) = binding {
            self.record_usage(id);
        }
        if let Some(Command::Operate {
            operator: Operator::Surround(_),
            target,
            count,
            ..
        }) = command
        {
            // A delimiter applies the range shown, never a different range after an edit or focus change.
            if self.surround_preview.is_some()
                && self.current_surround_preview((target, count)).is_none()
            {
                self.surround_preview = None;
                return None;
            }
            return command;
        }
        self.surround_preview = self.modal.pending_surround().and_then(|target| {
            (!self.is_terminal_buffer(self.active_document_id())).then(|| SurroundPreview {
                pane: self.active_pane(),
                document: self.active_document_id(),
                revision: self.document.revision(),
                cursor: self.view.cursor,
                target,
                range: self.operator_range(Operator::Yank, target.0, target.1),
            })
        });
        if let Some(preview) = &self.surround_preview {
            let failure = match &preview.range {
                Err(message) => Some(*message),
                Ok(Some(range)) if range.linewise || !range.bytes.is_empty() => None,
                _ => Some("No text to surround"),
            };
            if let Some(message) = failure {
                self.modal.cancel_pending();
                self.surround_preview = None;
                return Some(Command::Message(message.into()));
            }
        }
        command
    }

    fn apply_range(
        &mut self,
        operator: Operator,
        range: std::ops::Range<usize>,
        linewise: bool,
        register: Option<RegisterName>,
        from_selection: bool,
    ) -> Option<Effect> {
        if let Operator::Surround(delimiter) = operator {
            if from_selection {
                self.take_selection();
            }
            if range.is_empty() && !linewise {
                return None;
            }
            let range = self.surround_text_range(range, linewise);
            self.surround_ranges(vec![range], false, Some(delimiter));
            return None;
        }
        let cursor = self.view.cursor;
        let mut start = range.start;
        let end = if operator == Operator::Change && linewise && range.end > start {
            let last = self
                .document
                .line_of(self.document.previous_grapheme(range.end));
            self.document.line_end(last)
        } else {
            range.end
        };
        let register_start = start;
        if operator.is_yank() {
            if from_selection {
                self.take_selection();
            }
            if start == end && !linewise {
                return None;
            }
            let value = RegisterValue::new(
                &self.document.slice(start..end),
                if linewise {
                    RegisterKind::Linewise
                } else {
                    RegisterKind::Characterwise
                },
            );
            let shape = if linewise {
                let last = if start == end {
                    end
                } else {
                    self.document.previous_grapheme(end)
                };
                YankShape::Lines(self.document.line_of(start)..=self.document.line_of(last))
            } else {
                YankShape::Bytes(start..end)
            };
            return self.finish_yank(operator, register, value, shape);
        }
        let value = RegisterValue::new(
            &self.document.slice(register_start..end),
            if linewise {
                RegisterKind::Linewise
            } else {
                RegisterKind::Characterwise
            },
        );
        if !self.clipboard_cut_ready(operator, register, &value) {
            return None;
        }
        if from_selection {
            self.take_selection();
        }
        if operator == Operator::Change {
            self.modal.enter_insert();
            self.insert_origin = cursor;
            self.document.begin_group();
        } else if linewise && start == end && self.document.line_of(start) > 0 {
            // The prototype represents EOF after a newline as an editable line.
            start = self.document.line_end(self.document.line_of(start) - 1);
        }
        let revision = self.document.revision();
        self.edit(start..end, String::new(), start);
        if self.document.revision() != revision {
            return self.store_cut(register, value);
        }
        None
    }

    fn finish_yank(
        &mut self,
        operator: Operator,
        register: Option<RegisterName>,
        value: RegisterValue,
        shape: YankShape,
    ) -> Option<Effect> {
        if operator == Operator::ClipboardYank || register == Some(RegisterName::CLIPBOARD) {
            let effect = self.copy_to_clipboard(value.text().to_owned())?;
            self.clipboard_request = Some(ClipboardRequest::Yank(self.pending_yank(shape)));
            return Some(effect);
        }
        if register != RegisterName::parse('_') {
            self.mark_yank(shape);
        }
        self.registers.write(register, value, true);
        None
    }

    fn store_cut(
        &mut self,
        register: Option<RegisterName>,
        value: RegisterValue,
    ) -> Option<Effect> {
        if register == Some(RegisterName::CLIPBOARD) {
            // Repeat the edit, not the explicit external clipboard write.
            if !self.repeating {
                self.last_cut = Some(value);
                return self.send_last_cut();
            }
        } else {
            self.registers.write(register, value, false);
        }
        None
    }

    fn finish_visual_change(&mut self) {
        self.finish_block_insert();
        let Some((kind, range)) = self.visual_change.take() else {
            return;
        };
        let rope = self.document.snapshot();
        if range.is_empty()
            || range.end > self.document.len()
            || !rope.is_grapheme_boundary(range.start)
            || !rope.is_grapheme_boundary(range.end)
        {
            return;
        }
        let endpoint = self.document.previous_grapheme(range.end);
        let mut selection = Selection {
            anchor: range.start,
            kind,
            to_eol: endpoint == self.document.line_end(self.document.line_of(endpoint)),
            block_anchor_column: None,
        };
        let cursor = self.clamped_cursor(endpoint, Mode::Visual(kind), selection.to_eol);
        if selection.range(&self.document, cursor) != range {
            // A linewise change can leave original text on the same row as
            // the replacement. Prefer exact bytes over the old mode.
            selection.kind = SelectionKind::Characterwise;
        }
        if selection.range(&self.document, cursor) == range {
            self.view.previous_selection = Some((selection, cursor, None));
        }
    }

    fn take_selection(&mut self) -> Option<Selection> {
        let selection = self.view.selection.take()?;
        self.view.previous_selection =
            Some((selection, self.view.cursor, self.view.desired_column));
        self.view.desired_column = None;
        self.modal.leave_insert();
        Some(selection)
    }

    fn replace_selection(
        &mut self,
        shape: crate::editing::selection::SelectionShape,
        preserve: bool,
        count: usize,
        register: Option<RegisterName>,
    ) {
        let Some(value) = self
            .registers
            .get(register)
            .filter(|value| !value.text().is_empty())
        else {
            self.message = "Register is empty".into();
            return;
        };
        if shape.kind == SelectionKind::Blockwise {
            let value = value.clone();
            let block = self
                .visual_block()
                .unwrap_or_else(|| shape.block(&self.document, self.view.cursor));
            self.replace_block(block, &value, preserve, count);
            return;
        }
        let (selection, endpoint) = self.view.selection.map_or_else(
            || shape.selection(&self.document, self.view.cursor),
            |selection| (selection, self.view.cursor),
        );
        let range = selection.range(&self.document, endpoint);
        let linewise = selection.kind == SelectionKind::Linewise;
        let body = value.text().replace('\n', self.document.newline());
        let suffix = if linewise && !body.ends_with(self.document.newline()) {
            self.document.newline()
        } else {
            ""
        };
        if !self.check_put_size(body.len() + suffix.len(), count, 0) {
            return;
        }
        let inserted = format!("{body}{suffix}").repeat(count);
        let removed = RegisterValue::new(
            &self.document.slice(range.clone()),
            if linewise {
                RegisterKind::Linewise
            } else {
                RegisterKind::Characterwise
            },
        );
        self.take_selection();
        let revision = self.document.revision();
        let start = range.start;
        let end = start + inserted.len();
        self.edit(range, inserted, start);
        if self.document.revision() != revision {
            if !preserve && !removed.text().is_empty() {
                self.registers.write(None, removed, false);
            }
            let last = self.document.previous_grapheme(end);
            let last = if linewise || last >= start {
                last.max(self.view.cursor)
            } else {
                self.view.cursor
            };
            self.view.previous_selection = Some((
                Selection {
                    anchor: self.view.cursor,
                    kind: selection.kind,
                    to_eol: last == self.document.line_end(self.document.line_of(last)),
                    block_anchor_column: None,
                },
                last,
                None,
            ));
        }
    }

    fn check_put_size(&mut self, body: usize, count: usize, prefix: usize) -> bool {
        const MAX_PUT_BYTES: usize = 64 * 1024 * 1024;
        if body
            .checked_mul(count)
            .and_then(|len| len.checked_add(prefix))
            .is_none_or(|len| len > MAX_PUT_BYTES)
        {
            self.message = "Put exceeds the 64 MiB per-command limit".into();
            false
        } else {
            true
        }
    }

    fn put(
        &mut self,
        before: bool,
        leave_after: bool,
        count: usize,
        register: Option<RegisterName>,
    ) {
        let Some(value) = self.registers.get(register).cloned() else {
            self.message = "Register is empty".into();
            return;
        };
        self.put_value(&value, before, leave_after, count);
    }

    fn put_value(&mut self, value: &RegisterValue, before: bool, leave_after: bool, count: usize) {
        if value.kind() == RegisterKind::Blockwise {
            self.put_block(value, before, leave_after, count);
            return;
        }
        if value.text().is_empty() {
            self.message = "Register is empty".into();
            return;
        }
        let line = self.cursor_line();
        let linewise = value.kind() == RegisterKind::Linewise;
        let at = if linewise {
            self.document
                .line_start(if before { line } else { line + 1 })
        } else if !before && self.view.cursor < self.document.line_end(line) {
            self.document.next_grapheme(self.view.cursor)
        } else {
            self.view.cursor
        };
        // A final unterminated line (including the prototype's editable EOF
        // line) needs a separator before putting whole lines below it.
        let prefix = if linewise
            && !before
            && !self.document.is_empty()
            && self.document.line_end(line) == self.document.len()
        {
            self.document.newline()
        } else {
            ""
        };
        let body = value.text().replace('\n', self.document.newline());
        if !self.check_put_size(body.len(), count, prefix.len()) {
            return;
        }
        let inserted = format!("{prefix}{}", body.repeat(count));
        let after = if leave_after {
            let end = at + inserted.len();
            if linewise && at < self.document.len() {
                let next = self.document.line(self.document.line_of(at));
                end + next.len() - next.trim_start_matches([' ', '\t']).len()
            } else {
                end
            }
        } else if linewise {
            let first = value.text().split('\n').next().unwrap_or("");
            at + prefix.len() + first.len() - first.trim_start_matches([' ', '\t']).len()
        } else if body.contains('\n') {
            at
        } else {
            at + inserted
                .grapheme_indices(true)
                .next_back()
                .map_or(0, |(offset, _)| offset)
        };
        self.edit(at..at, inserted, after);
    }

    /// Route semantic commands, recording repeatable actions rather than keys or
    /// absolute edit coordinates. Save/quit/undo never enter a repeat recipe.
    pub fn execute(&mut self, command: Command) -> Option<Effect> {
        self.execute_with_import(command, Vec::new())
    }

    // Only the live acceptance sees the extra edits. Repeat and macro recipes
    // contain the caret-relative command, never a server's absolute ranges.
    fn execute_with_import(
        &mut self,
        command: Command,
        import: Vec<crate::document::Edit>,
    ) -> Option<Effect> {
        // A macro or repeat can replay thousands of internal steps in one
        // command. Don't fit every intermediate caret just for the frontend.
        let prepare = !self.replaying_macro() && !self.repeating;
        if prepare {
            self.prepare_active_viewport();
        }
        let effect = self.execute_command(command, import);
        if prepare {
            self.prepare_active_viewport();
        }
        effect
    }

    fn execute_command(
        &mut self,
        command: Command,
        import: Vec<crate::document::Edit>,
    ) -> Option<Effect> {
        self.completion = None;
        self.preview = None;
        self.forget_coaching_motion();
        // A counted Visual command sets a new endpoint, even if the byte
        // offset on a blank line doesn't move. A plain mode toggle needn't.
        let keep_wrap_goal = match &command {
            Command::Counted { command, .. } => {
                matches!(
                    command.as_ref(),
                    Command::Move(Motion::ScreenUp | Motion::ScreenDown)
                )
            }
            Command::Move(Motion::ScreenUp | Motion::ScreenDown)
            | Command::ToggleVisual(_)
            | Command::CancelSelection => true,
            _ => false,
        };
        if !keep_wrap_goal {
            self.view.wrap_goal = None;
        }
        if let Some(effect) = self.route_diff_command(&command) {
            return effect;
        }
        if matches!(
            command,
            Command::Search { .. }
                | Command::RepeatSearch { .. }
                | Command::SearchSelection
                | Command::SearchWord { .. }
        ) {
            if !self.macros.route(&command, &mut self.message) {
                return None;
            }
            if self.prompt_limit.is_some() {
                self.invalidate_macro_recording();
            } else {
                self.capture_macro_command(&command);
            }
        }
        match command {
            Command::Search {
                pattern,
                backward,
                count,
            } => {
                self.cancel_search();
                return self.search(Some(pattern), Some(backward), false, count);
            }
            Command::RepeatSearch { reverse, count } => return self.repeat_search(reverse, count),
            Command::SearchSelection => return self.search_selection(),
            Command::SearchWord { backward, count } => {
                self.cancel_search();
                return self.search_word(backward, count);
            }
            _ => self.cancel_search(),
        }
        let before = (
            self.view.cursor,
            self.active_pane(),
            self.active_document_id(),
        );
        let navigation = self
            .prompt_limit
            .is_none()
            .then(|| jumps::Navigation::classify(&command))
            .flatten();
        if !matches!(navigation, Some(jumps::Navigation::Routine(..))) {
            self.end_nearby_run();
        }
        let effect = self.execute_editing(command, import);
        if before.0 != self.view.cursor
            && before.1 == self.active_pane()
            && before.2 == self.active_document_id()
        {
            self.view.forget_search_hit();
            match navigation {
                Some(jumps::Navigation::Deliberate) => self.record_jump(jumps::Location::Loaded {
                    document: before.2,
                    offset: before.0,
                }),
                Some(jumps::Navigation::Routine(movement, count)) => {
                    self.record_movement(movement, count, before.0)
                }
                None => {}
            }
        }
        effect
    }

    fn execute_editing(
        &mut self,
        command: Command,
        import: Vec<crate::document::Edit>,
    ) -> Option<Effect> {
        if !self.route_read_only_command(&command) {
            return None;
        }
        if !self.macros.route(&command, &mut self.message) {
            return None;
        }
        let recording = self.recording_macro().is_some();
        self.capture_macro_command(&command);
        // Keep the rejection visible even when the action has its own feedback.
        let rejection = (recording && self.recording_macro().is_none())
            .then(|| std::mem::take(&mut self.message));
        let effect = self.execute_recorded(command, import);
        if let Some(mut notice) = rejection {
            if !self.message.is_empty() {
                notice.push_str("; ");
                notice.push_str(&self.message);
            }
            self.message = notice;
        }
        effect
    }

    fn execute_recorded(
        &mut self,
        command: Command,
        import: Vec<crate::document::Edit>,
    ) -> Option<Effect> {
        match command {
            Command::RecordMacro(name) => {
                self.record_macro(name);
                return None;
            }
            Command::PlayMacro { name, count } => return self.play_macro(name, count),
            Command::RepeatEx => return self.repeat_ex(),
            _ => {}
        }
        let command = match command {
            Command::Surround {
                old: None,
                new: Some(delimiter),
            } if self.view.selection.is_some() => Command::SurroundSelection {
                shape: self.selection_shape(self.view.selection.unwrap()),
                delimiter,
                count: 1,
            },
            Command::AdjustNumber {
                subtract,
                progressive,
                count,
                shape: None,
            } if self.view.selection.is_some() => Command::AdjustNumber {
                subtract,
                progressive,
                count,
                shape: self
                    .view
                    .selection
                    .map(|selection| self.selection_shape(selection)),
            },
            Command::JoinLines { literal, .. } if self.view.selection.is_some() => {
                let count = self.selected_line_count().expect("active selection");
                if count < 2 {
                    self.message = "Select two or more lines".into();
                    return None;
                }
                if count > MAX_COUNT {
                    self.message = format!("Join limit: {MAX_COUNT} rows");
                    return None;
                }
                Command::JoinLines { count, literal }
            }
            Command::ToggleComment(count) => Command::ToggleComment(
                self.selected_line_count()
                    .unwrap_or(count.clamp(1, MAX_COUNT)),
            ),
            Command::ShiftIndent { right, count } => Command::ShiftIndent {
                right,
                count: self
                    .selected_line_count()
                    .unwrap_or(count.clamp(1, MAX_COUNT)),
            },
            Command::Indent => Command::Insert(self.document.indent_unit().into()),
            Command::EnterBlockInsert {
                append,
                shape: None,
                count,
            } => {
                let Some(selection) = self
                    .view
                    .selection
                    .filter(|s| s.kind == SelectionKind::Blockwise)
                else {
                    self.message = "No block selection".into();
                    return None;
                };
                Command::EnterBlockInsert {
                    append,
                    shape: Some(self.selection_shape(selection)),
                    count,
                }
            }
            Command::VisualPut {
                preserve,
                count,
                register,
            } => {
                let Some(selection) = self.view.selection else {
                    self.message = "No visual selection".into();
                    return None;
                };
                Command::ReplaceSelection {
                    shape: self.selection_shape(selection),
                    preserve,
                    count,
                    register,
                }
            }
            Command::ApplySelection { operator, register } => {
                if register.is_none_or(|register| register == RegisterName::CLIPBOARD)
                    && let Some(effect) = self.yank_markdown_image(operator)
                {
                    return effect;
                }
                let Some(selection) = self.view.selection else {
                    self.message = "No visual selection".into();
                    return None;
                };
                Command::Operate {
                    operator,
                    target: Target::Selection(self.selection_shape(selection)),
                    count: 1,
                    register,
                }
            }
            // Record normalized insertion text. Joining raw input events could
            // accidentally turn a trailing CR plus a later LF into one newline.
            Command::Insert(text) => Command::Insert(
                text.replace("\r\n", "\n")
                    .replace('\r', "\n")
                    .replace('\n', self.document.newline()),
            ),
            Command::DeleteLine => Command::Operate {
                operator: Operator::Delete,
                target: Target::Lines,
                count: 1,
                register: None,
            },
            Command::Counted { count, command }
                if matches!(*command, Command::Delete | Command::DeleteLine) =>
            {
                Command::Operate {
                    operator: Operator::Delete,
                    target: if *command == Command::Delete {
                        Target::Motion(Motion::Right)
                    } else {
                        Target::Lines
                    },
                    count: count.clamp(1, MAX_COUNT),
                    register: None,
                }
            }
            other => other,
        };
        if let Command::Repeat(count) = command {
            self.repeat(count);
            return None;
        }
        if self.repeating {
            return self.execute_inner(command);
        }
        let starts_insert = command.enters_insert();
        let mirroring = self.block_insert.is_some();
        let cursor_before = self.view.cursor;
        let mut split_insert =
            self.pending_recipe.is_some() && matches!(command, Command::Save | Command::SaveQuit);
        if split_insert {
            self.finish_interrupted_insert_recipe();
        }
        if command == Command::LeaveInsert
            && let Some((revision, recipe)) = self.pending_recipe.take()
        {
            self.extend_insert(&recipe);
            self.pending_recipe = Some((revision, recipe));
        }
        let revision = self.document.revision();
        if starts_insert {
            self.pending_recipe = Some((revision, vec![command.clone()]));
        } else if !mirroring
            && let Some((_, recipe)) = &mut self.pending_recipe
            && matches!(
                command,
                Command::Insert(_)
                    | Command::AcceptCompletion { .. }
                    | Command::NextCallArgument
                    | Command::Newline
                    | Command::Backspace
                    | Command::DeleteWordBackward
                    | Command::DeleteToLineStart
                    | Command::Delete
            )
        {
            // Coalesce adjacent typing events without interpreting literal paste as keys.
            if let (Command::Insert(previous), Command::Insert(text)) =
                (recipe.last_mut().unwrap(), &command)
            {
                previous.push_str(text);
            } else {
                recipe.push(command.clone());
            }
        }
        let result = if !import.is_empty()
            && let Command::AcceptCompletion {
                prefix,
                replacement,
                call,
            } = &command
        {
            self.accept_completion(prefix, replacement.clone(), call.clone(), import);
            None
        } else {
            self.execute_inner(command.clone())
        };
        if mirroring
            && self.document.revision() != revision
            && let Some((_, recipe)) = &mut self.pending_recipe
            && matches!(
                command,
                Command::Insert(_)
                    | Command::Backspace
                    | Command::DeleteWordBackward
                    | Command::DeleteToLineStart
                    | Command::Delete
            )
        {
            // Mirrored input may be rejected or may join graphemes and advance
            // past existing text. Replay each accepted edit at its own boundary.
            recipe.push(command.clone());
        }
        if starts_insert && self.modal.mode() != Mode::Insert {
            self.pending_recipe = None;
        }
        if matches!(command, Command::Move(_))
            && self.pending_recipe.is_some()
            && self.view.cursor != cursor_before
        {
            self.finish_interrupted_insert_recipe();
            split_insert = true;
        }
        if command == Command::LeaveInsert {
            self.finish_recipe();
        } else if split_insert && self.modal.mode() == Mode::Insert {
            self.pending_recipe = Some((
                self.document.revision(),
                vec![Command::EnterInsert(Placement::Here)],
            ));
        } else if self.pending_recipe.is_none()
            && self.document.revision() != revision
            && matches!(
                command,
                Command::Delete
                    | Command::Put { .. }
                    | Command::ReplaceSelection { .. }
                    | Command::Surround { .. }
                    | Command::SurroundSelection { .. }
                    | Command::ToggleComment(_)
                    | Command::ShiftIndent { .. }
                    | Command::ShiftLastChange(_)
                    | Command::SwapStructure { .. }
                    | Command::ReplaceGrapheme { .. }
                    | Command::JoinLines { .. }
                    | Command::AdjustNumber { .. }
                    | Command::Operate {
                        operator: Operator::Delete | Operator::Surround(_),
                        ..
                    }
            )
        {
            self.last_recipe = vec![command];
        }
        result
    }

    fn abort_macro_edit(&mut self) {
        self.modal.cancel_pending();
        match self.modal.mode() {
            Mode::Insert => {
                // Close the group without executing a counted Insert tail.
                self.pending_recipe = None;
                self.execute_inner(Command::LeaveInsert);
            }
            Mode::Visual(_) => {
                self.execute_inner(Command::CancelSelection);
            }
            _ => {}
        }
    }

    fn finish_interrupted_insert_recipe(&mut self) {
        if let Some((_, recipe)) = &mut self.pending_recipe {
            match &mut recipe[0] {
                Command::CountedInsert { placement, .. } => {
                    recipe[0] = Command::EnterInsert(*placement)
                }
                Command::OpenComment { count, .. } => *count = 1,
                _ => {}
            }
        }
        self.finish_recipe();
    }

    fn insert_newline(
        &mut self,
        offset: usize,
        line: usize,
        budget: &mut auto_indent::SyntaxBudget,
        leader: &str,
    ) {
        let mut text = self.document.newline().to_owned();
        text.push_str(&auto_indent::after_break(
            &self.document,
            line,
            offset,
            budget,
        ));
        text.push_str(leader);
        let after = offset + text.len();
        self.edit(offset..offset, text, after);
    }

    fn begin_insert(&mut self) {
        self.modal.enter_insert();
        self.insert_origin = self.view.cursor;
        self.document.begin_group();
    }

    fn open_insert_line(&mut self, above: bool, leader: &str) {
        let line = self.cursor_line();
        let end = self.document.line_end(line);
        if above {
            let offset = self.document.line_start(line);
            let mut text = auto_indent::indentation(&self.document, line, end);
            text.push_str(leader);
            let after = offset + text.len();
            text.push_str(self.document.newline());
            self.edit(offset..offset, text, after);
        } else {
            self.insert_newline(end, line, &mut auto_indent::SyntaxBudget::new(), leader);
        }
    }

    fn comment_leader(&self) -> Option<String> {
        let prefix = crate::editing::extras::comment_prefix(self.document.path())?;
        Some(format!("{prefix} "))
    }

    fn extend_insert(&mut self, recipe: &[Command]) {
        let (count, open, leader) = match recipe.first() {
            Some(Command::CountedInsert { placement, count }) => (
                *count,
                matches!(placement, Placement::Above | Placement::Below),
                String::new(),
            ),
            Some(Command::OpenComment { count, .. }) if *count > 1 => {
                let Some(leader) = self.comment_leader() else {
                    return;
                };
                (*count, true, leader)
            }
            _ => return,
        };
        let repeats = count.clamp(1, MAX_COUNT) - 1;
        let body =
            &recipe[1..recipe.len() - usize::from(recipe.last() == Some(&Command::LeaveInsert))];
        if repeats == 0 || (!open && body.is_empty()) {
            return;
        }
        let steps = (body.len() + usize::from(open)).saturating_mul(repeats);
        let newline_bytes = self.document.newline().len() + auto_indent::MAX_AUTO_INDENT;
        let bytes = body.iter().fold(
            usize::from(open) * (newline_bytes + leader.len()),
            |sum, command| {
                sum.saturating_add(match command {
                    Command::Insert(text) => text.len(),
                    Command::AcceptCompletion { replacement, .. } => replacement.len(),
                    Command::Newline => newline_bytes,
                    _ => 0,
                })
            },
        );
        if steps > MAX_COUNT || !self.check_put_size(bytes, repeats, 0) {
            self.message = "Counted insert expansion exceeds the per-command limit".into();
            return;
        }
        let mut budget = auto_indent::SyntaxBudget::new();
        for _ in 0..repeats {
            for (command, leader) in open
                .then_some((&Command::Newline, leader.as_str()))
                .into_iter()
                .chain(body.iter().map(|command| (command, "")))
            {
                if !self.macros.route(command, &mut self.message) {
                    return;
                }
                if *command == Command::Newline && self.block_insert.is_none() {
                    self.insert_newline(self.view.cursor, self.cursor_line(), &mut budget, leader);
                } else {
                    self.execute_inner(command.clone());
                }
                if self.replaying_macro() && !self.message.is_empty() {
                    return;
                }
            }
        }
    }

    fn finish_recipe(&mut self) {
        if let Some((revision, mut recipe)) = self.pending_recipe.take()
            && revision != self.document.revision()
        {
            recipe.push(Command::LeaveInsert);
            self.last_recipe = recipe;
        }
    }

    fn repeat(&mut self, count: Option<usize>) {
        if self.last_recipe.is_empty() {
            self.message = "No change to repeat".into();
            return;
        }
        let mut recipe = self.last_recipe.clone();
        if let Some(count) = count {
            let count = count.clamp(1, MAX_COUNT);
            match &mut recipe[0] {
                Command::Operate {
                    count: previous,
                    target,
                    ..
                } => {
                    *previous = count;
                    if matches!(
                        target,
                        Target::Motion(Motion::FirstLine | Motion::LastLine | Motion::Line(_))
                    ) {
                        *target = Target::Motion(Motion::Line(count - 1));
                    } else if matches!(
                        target,
                        Target::Motion(Motion::PercentLine(_) | Motion::MatchBracket)
                    ) {
                        if count > 100 {
                            self.message = "Percentage must be between 1 and 100".into();
                            return;
                        }
                        *target = Target::Motion(Motion::PercentLine(count));
                    }
                }
                Command::Delete => {
                    recipe[0] = Command::Operate {
                        operator: Operator::Delete,
                        target: Target::Motion(Motion::Right),
                        count,
                        register: None,
                    }
                }
                Command::Put {
                    count: previous, ..
                }
                | Command::ReplaceSelection {
                    count: previous, ..
                } => *previous = count,
                Command::EnterInsert(placement) => {
                    recipe[0] = Command::CountedInsert {
                        placement: *placement,
                        count,
                    }
                }
                Command::CountedInsert {
                    count: previous, ..
                }
                | Command::OpenComment {
                    count: previous, ..
                }
                | Command::AdjustNumber {
                    count: previous, ..
                }
                | Command::ToggleComment(previous)
                | Command::ShiftIndent {
                    count: previous, ..
                }
                | Command::ReplaceGrapheme {
                    count: previous, ..
                }
                | Command::EnterBlockInsert {
                    count: previous, ..
                } => *previous = count,
                Command::JoinLines {
                    count: previous, ..
                } => *previous = count.max(2),
                Command::BlankLine {
                    count: previous, ..
                } => *previous = count,
                Command::SurroundSelection {
                    count: previous, ..
                } => *previous = count,
                Command::Surround { .. } => {
                    self.message = "A count does not apply to this surround command".into();
                    return;
                }
                _ => {
                    self.message = "A count does not apply to this change".into();
                    return;
                }
            }
        }
        let revision = self.document.revision();
        self.repeating = true;
        for (index, command) in recipe.iter().enumerate() {
            if *command == Command::LeaveInsert {
                self.extend_insert(&recipe);
                if self.replaying_macro() && !self.message.is_empty() {
                    break;
                }
            }
            // Recipes contain editing commands only; no asynchronous effects.
            self.execute(command.clone());
            if self.replaying_macro() && !self.message.is_empty() {
                break;
            }
            if index == 0 && recipe.len() > 1 && self.modal.mode() != Mode::Insert {
                break;
            }
        }
        self.repeating = false;
        if self.document.revision() != revision {
            self.last_recipe = recipe;
        }
    }

    fn execute_inner(&mut self, command: Command) -> Option<Effect> {
        if self.is_explorer(self.active_document_id())
            && let Command::Reload { discard_edits } = command
        {
            return self.refresh_explorer(discard_edits);
        }
        if self.explorer_command(&command) || !self.route_read_only_command(&command) {
            return None;
        }
        use Command::*;
        if !matches!(
            command,
            Insert(_)
                | Backspace
                | Delete
                | DeleteWordBackward
                | DeleteToLineStart
                | AcceptCompletion { call: None, .. }
                | NextCallArgument
        ) {
            self.call = None;
        }
        if self.prompt_limit.is_some() {
            if command.uses_clipboard_register() {
                if command.enters_insert() && !self.replaying_macro() {
                    self.modal.reject_insert_body();
                }
                self.message = "Workspace commands are not available inside a prompt".into();
                return None;
            }
            match command {
                OpenPrompt {
                    prefix: ':' | '*' | '+',
                    ..
                } => {
                    self.message =
                        "Finish editing the prompt before running another command".into();
                    return None;
                }
                EnterInsert(Placement::Above | Placement::Below)
                | CountedInsert {
                    placement: Placement::Above | Placement::Below,
                    ..
                }
                | OpenComment { .. }
                | BlankLine { .. } => {
                    self.message = "This prompt accepts a single line".into();
                    return None;
                }
                Save
                | SaveQuit
                | CloseBuffer { .. }
                | Reload { .. }
                | Quit { .. }
                | QuitAll { .. }
                | Pane(_)
                | ProjectRoot(_)
                | AutoProjectRoot
                | Lookup(_)
                | FormatDocument
                | DiagnosticDetails
                | GitJump { .. }
                | DiffFileJump { .. }
                | GitPreview
                | GitStage
                | GitStageAll
                | GitStageProject
                | GitBlame { .. }
                | GitBlameFile
                | GitReset
                | GitResetAll
                | PickQuickfix
                | QuickfixJump { .. }
                | QuickfixEdge { .. }
                | DiagnosticJump { .. }
                | DefinitionBack
                | TraverseJumps { .. }
                | NearbyBack
                | GrepWord
                | LiveGrep { .. }
                | PickGitFiles { .. }
                | PickDocuments
                | PickFilesystem
                | PickDiagnostics
                | PickChangedFiles
                | PickBranches
                | PickTodos
                | PickKeybindings
                | TodoJump { .. }
                | HeadingJump { .. }
                | PickMarkdownHeadings
                | RenameSymbol
                | QuickFixes
                | SpellCheck(_)
                | SoftWrap(_)
                | SpellSuggestions
                | AddSpelling
                | PickRecentFiles
                | ResumePicker
                | PickProjects
                | PickBookmarks
                | BookmarkCurrent
                | VisitBookmark(_)
                | OpenTerminal
                | HideTerminal
                | StopTerminal
                | RestartTerminal
                | ProjectTerminal
                | ToggleBottomTerminal
                | LazyGit
                | ShowHistory
                | ShowUsage
                | ShowMessages
                | ShowHealth(_)
                | VisitHistory(_)
                | CopyClipboard
                | RetryCut
                | PutCut
                | ExportCopy(_)
                | RenameReview
                | CopyPath
                | CopyLink
                | ShowCwd
                | PasteClipboard
                | Operate {
                    operator: Operator::ClipboardYank,
                    ..
                } => {
                    self.message = "Workspace commands are not available inside a prompt".into();
                    return None;
                }
                _ => {}
            }
        }
        match command {
            Put {
                register: Some(RegisterName::CLIPBOARD),
                ..
            }
            | ReplaceSelection {
                register: Some(RegisterName::CLIPBOARD),
                ..
            } => {
                self.message =
                    "Terminal clipboard reads are unavailable; use your terminal's paste shortcut"
                        .into();
            }
            OpenPrompt { prefix, count } => self.open_prompt(prefix, count),
            Repeat(_)
            | ApplySelection { .. }
            | VisualPut { .. }
            | RecordMacro(_)
            | PlayMacro { .. }
            | RepeatEx
            | Search { .. }
            | RepeatSearch { .. }
            | SearchSelection
            | SearchWord { .. }
            | Indent => return None,
            ReplaceSelection {
                shape,
                preserve,
                count,
                register,
            } => self.replace_selection(shape, preserve, count.clamp(1, MAX_COUNT), register),
            Surround { old, new } => self.surround(old, new, None),
            SurroundSelection {
                shape,
                delimiter,
                count,
            } => self.surround(
                None,
                Some(delimiter),
                Some(shape.scaled(count.clamp(1, MAX_COUNT))),
            ),
            ToggleComment(count) => self.toggle_comment(count.max(1)),
            ShiftIndent { right, count } => self.shift_indent(right, count.max(1)),
            ShiftLastChange(right) => self.shift_last_change(right),
            SwapStructure { function, backward } => self.swap_structure(function, backward),
            ReplaceGrapheme { text, count } => {
                self.replace_grapheme(&text, count.clamp(1, MAX_COUNT))
            }
            JoinLines { count, literal } => {
                if let Some(selection) = self.take_selection() {
                    let line = self
                        .document
                        .line_of(selection.anchor.min(self.view.cursor));
                    self.view.cursor = self.document.line_start(line);
                }
                self.join_lines(count.clamp(2, MAX_COUNT), literal);
            }
            AdjustNumber {
                subtract,
                progressive,
                count,
                shape,
            } => {
                self.adjust_number(subtract, progressive, count.clamp(1, MAX_COUNT), shape);
            }
            ClearSearchHighlight => self.view.search.clear_highlight(),
            SelectObject { object, count } => {
                let target = self.text_object_range(object, count.clamp(1, MAX_COUNT));
                if let Ok((ref range, linewise)) = target
                    && (!range.is_empty() || linewise)
                {
                    let kind = if linewise {
                        SelectionKind::Linewise
                    } else {
                        SelectionKind::Characterwise
                    };
                    self.view.cursor = if range.is_empty() {
                        range.start
                    } else {
                        self.document.previous_grapheme(range.end)
                    };
                    self.view.selection = Some(Selection {
                        anchor: range.start,
                        kind,
                        to_eol: self.view.cursor == self.document.line_end(self.cursor_line()),
                        block_anchor_column: None,
                    });
                    self.view.desired_column = None;
                    self.modal.enter_visual(kind);
                } else {
                    self.message = target.err().unwrap_or("No nonempty text object").into();
                }
            }
            Reselect => {
                if let Some((selection, endpoint, desired)) = self.view.previous_selection.take() {
                    self.take_selection();
                    self.view.selection = Some(selection);
                    self.view.cursor = endpoint;
                    self.view.desired_column = desired;
                    self.modal.enter_visual(selection.kind);
                    self.clamp_cursor();
                } else {
                    self.message = "No previous visual selection".into();
                }
            }
            ToggleVisual(kind) => {
                if self
                    .view
                    .selection
                    .is_some_and(|selection| selection.kind == kind)
                {
                    self.take_selection();
                    self.clamp_cursor();
                } else {
                    let previous = self.view.selection;
                    self.view.selection = Some(Selection {
                        anchor: previous.map_or(self.view.cursor, |selection| selection.anchor),
                        kind,
                        to_eol: false,
                        block_anchor_column: previous
                            .and_then(|selection| selection.block_anchor_column),
                    });
                    if previous.is_none() {
                        self.view.desired_column = None;
                    }
                    self.modal.enter_visual(kind);
                }
            }
            CancelSelection => {
                self.take_selection();
                self.clamp_cursor();
            }
            SwapSelectionEnds => {
                let open_block_column = self
                    .visual_block()
                    .filter(|block| block.to_eol)
                    .map(|block| block.columns.start);
                if let Some(selection) = &mut self.view.selection {
                    if selection.kind == SelectionKind::Blockwise {
                        std::mem::swap(
                            &mut selection.block_anchor_column,
                            &mut self.view.desired_column,
                        );
                    } else {
                        self.view.desired_column = None;
                    }
                    std::mem::swap(&mut selection.anchor, &mut self.view.cursor);
                    if selection.kind == SelectionKind::Blockwise {
                        if let Some(column) = open_block_column {
                            selection.block_anchor_column = Some(column);
                        }
                    } else {
                        selection.to_eol = self.view.cursor
                            == self
                                .document
                                .line_end(self.document.line_of(self.view.cursor));
                    }
                }
            }
            Counted { count, command } => {
                if let ToggleVisual(kind) = *command {
                    let count = count.clamp(1, MAX_COUNT);
                    let shape = SelectionShape {
                        kind,
                        lines: if kind == SelectionKind::Linewise {
                            count
                        } else {
                            1
                        },
                        end_column: count,
                        to_eol: false,
                    };
                    let (selection, mut endpoint) =
                        shape.selection(&self.document, self.view.cursor);
                    self.view.desired_column = None;
                    if kind == SelectionKind::Blockwise {
                        let mut block = shape.block(&self.document, self.view.cursor);
                        let last = block.columns.end - 1;
                        block.columns.start = last;
                        endpoint = block.row(&self.document, self.cursor_line()).0.start;
                        self.view.desired_column = Some(last);
                    }
                    self.view.selection = Some(selection);
                    self.view.cursor = endpoint;
                    self.modal.enter_visual(kind);
                    self.clamp_cursor();
                    return None;
                }
                if let Move(motion @ (Motion::Left | Motion::Right)) = *command
                    && self.modal.mode() == Mode::Visual(SelectionKind::Blockwise)
                {
                    self.move_cursor_counted(motion, count.clamp(1, MAX_COUNT));
                    return None;
                }
                if let Move(motion @ Motion::Find { .. }) = *command {
                    self.move_find(motion, count.clamp(1, MAX_COUNT));
                    return None;
                }
                if let Move(
                    motion @ (Motion::FirstNonBlankLine(_)
                    | Motion::ScreenLine(_)
                    | Motion::LastNonBlank
                    | Motion::FunctionBoundary { .. }
                    | Motion::PreviousWordEnd { .. }),
                ) = *command
                {
                    self.move_cursor_counted(motion, count.clamp(1, MAX_COUNT));
                    return None;
                }
                if let Move(Motion::Paragraph { backward }) = *command {
                    self.move_paragraph(backward, count.clamp(1, MAX_COUNT));
                    return None;
                }
                if let Move(motion @ (Motion::ScreenUp | Motion::ScreenDown)) = *command {
                    self.move_cursor_counted(motion, count.clamp(1, MAX_COUNT));
                    return None;
                }
                if *command == Move(Motion::LineEnd) {
                    let line = self
                        .cursor_line()
                        .saturating_add(count.clamp(1, MAX_COUNT) - 1);
                    self.view.cursor = self
                        .document
                        .line_end(line.min(self.document.line_count() - 1));
                    if let Some(selection) = &mut self.view.selection {
                        selection.to_eol = true;
                    }
                    self.view.desired_column = None;
                    self.clamp_cursor();
                    return None;
                }
                for _ in 0..count.clamp(1, MAX_COUNT) {
                    if let Some(effect) = self.execute_inner(*command.clone()) {
                        return Some(effect);
                    }
                    if self.replaying_macro() && !self.message.is_empty() {
                        break;
                    }
                }
            }
            Operate {
                operator,
                target,
                count,
                register,
            } => return self.operate(operator, target, count.clamp(1, MAX_COUNT), register),
            Put {
                before,
                leave_after,
                count,
                register,
            } => self.put(before, leave_after, count.clamp(1, MAX_COUNT), register),
            Lookup(kind) => return self.request_lookup(kind),
            FormatDocument => return self.request_format(),
            GitJump { backward, count } => self.jump_git(backward, count),
            DiffFileJump { .. } => {
                self.message = "Open :gitdiffall to jump between changed files".into()
            }
            GitPreview => self.show_git_hunk(),
            GitStage => return self.stage_git_hunk(),
            GitStageAll => return self.stage_all_git_hunks(),
            GitStageProject => return self.stage_git_project(),
            GitBlame { full } => return self.blame_git_line(full),
            GitBlameFile => return self.blame_git_file(),
            GitReset => return self.reset_git_hunk(),
            GitResetAll => return self.reset_all_git_hunks(),
            DiagnosticDetails => self.open_diagnostic_details(),
            DiagnosticJump { backward, count } => self.jump_to_diagnostic(backward, count),
            DefinitionBack => self.return_from_definition(),
            TraverseJumps { backward, count } => {
                return self.traverse_jumps(backward, count.clamp(1, MAX_COUNT));
            }
            NearbyBack => self.nearby_back(),
            ProjectRoot(path) => self.set_project_root(path),
            AutoProjectRoot => {
                self.project_root = None;
                self.set_project_root(None);
            }
            ScrollPage { down, size, count } => self.scroll_page(down, size, count),
            ScrollTo {
                position,
                line,
                first_nonblank,
            } => self.scroll_to(position, line, first_nonblank),
            Move(motion) => {
                let before = self.view.cursor;
                self.move_cursor(motion);
                if self.view.cursor != before {
                    self.finish_visual_change();
                    if self.modal.mode() == Mode::Insert {
                        self.document.end_group(before);
                        self.insert_origin = self.view.cursor;
                        self.document.begin_group();
                    }
                }
            }
            EnterBlockInsert {
                append,
                shape,
                count,
            } => {
                let block = self.visual_block().or_else(|| {
                    shape.map(|shape| {
                        shape
                            .scaled(count.clamp(1, MAX_COUNT))
                            .block(&self.document, self.view.cursor)
                    })
                });
                if let Some(block) = block {
                    self.enter_block_insert(block, append);
                }
            }
            OpenComment { above, .. } => {
                let Some(leader) = self.comment_leader() else {
                    self.message = if self.repeating || self.replaying_macro() {
                        "No comment marker"
                    } else {
                        "No comment; Esc"
                    }
                    .into();
                    return None;
                };
                self.begin_insert();
                self.open_insert_line(above, &leader);
            }
            EnterInsert(placement) | CountedInsert { placement, .. } => {
                if self.is_explorer(self.active_document_id())
                    && matches!(placement, Placement::Above | Placement::Below)
                {
                    self.new_explorer_entry(placement == Placement::Above);
                    return None;
                }
                self.begin_insert();
                let line = self.cursor_line();
                match placement {
                    Placement::Here => {}
                    Placement::After => {
                        self.view.cursor = self
                            .document
                            .next_grapheme(self.view.cursor)
                            .min(self.document.line_end(line))
                    }
                    Placement::LineStart => {
                        self.view.cursor = self
                            .explorer_name_start(line)
                            .unwrap_or_else(|| first_nonblank(&self.document, line))
                    }
                    Placement::LineEnd => self.view.cursor = self.document.line_end(line),
                    Placement::Above | Placement::Below => {
                        self.open_insert_line(placement == Placement::Above, "");
                    }
                }
            }
            LeaveInsert => {
                self.finish_visual_change();
                self.modal.leave_insert();
                let start = self.document.line_start(self.cursor_line());
                if self.view.cursor > start {
                    self.view.cursor = self.document.previous_grapheme(self.view.cursor);
                }
                self.clamp_cursor();
                self.document.end_group(self.view.cursor);
            }
            Insert(text) => {
                // Bracketed paste is literal text, not replayed commands; normalize only new input.
                let text = text
                    .replace("\r\n", "\n")
                    .replace('\r', "\n")
                    .replace('\n', self.document.newline());
                if self.block_insert.is_some() {
                    self.edit_block_insert(BlockInput::Insert(&text));
                } else {
                    let at = self.view.cursor;
                    let range = self.selected_argument().unwrap_or(at..at);
                    if let Some(call) = &mut self.call {
                        call.selected = false;
                    }
                    let after = range.start + text.len();
                    self.edit(range, text, after);
                }
            }
            AcceptCompletion {
                prefix,
                replacement,
                call,
            } => {
                self.accept_completion(&prefix, replacement, call, Vec::new());
            }
            NextCallArgument => self.step_call(),
            Newline => {
                if self.block_insert.is_some() {
                    self.edit_block_insert(BlockInput::Insert("\n"));
                    return None;
                }
                self.insert_newline(
                    self.view.cursor,
                    self.cursor_line(),
                    &mut auto_indent::SyntaxBudget::new(),
                    "",
                );
            }
            Backspace => {
                if self.block_insert.is_some() {
                    self.edit_block_insert(BlockInput::Backspace);
                    return None;
                }
                if self.remove_selected_argument() {
                    return None;
                }
                let end = self.view.cursor;
                let start = self.document.previous_grapheme(end);
                self.edit(start..end, String::new(), start);
            }
            DeleteWordBackward => {
                if self.block_insert.is_some() {
                    self.edit_block_insert(BlockInput::DeleteWordBackward);
                    return None;
                }
                if self.remove_selected_argument() {
                    return None;
                }
                let end = self.view.cursor;
                let line_start = self.document.line_start(self.cursor_line());
                let start = if end == line_start {
                    self.document.previous_grapheme(end)
                } else {
                    word_backward(&self.document, end, line_start, false)
                };
                if start != end {
                    self.edit(start..end, String::new(), start);
                }
            }
            DeleteToLineStart => {
                if self.block_insert.is_some() {
                    self.edit_block_insert(BlockInput::DeleteToStart);
                    return None;
                }
                if self.remove_selected_argument() {
                    return None;
                }
                let start = self.document.line_start(self.cursor_line());
                if start < self.view.cursor {
                    self.edit(start..self.view.cursor, String::new(), start);
                }
            }
            Delete => {
                if self.block_insert.is_some() {
                    self.edit_block_insert(BlockInput::Delete);
                    return None;
                }
                if self.remove_selected_argument() {
                    return None;
                }
                let at = self.view.cursor;
                let end = if self.modal.mode() == Mode::Insert {
                    self.document.len()
                } else {
                    self.document.line_end(self.cursor_line())
                };
                if at < end {
                    let end = self.document.next_grapheme(at);
                    let value = RegisterValue::new(
                        &self.document.slice(at..end),
                        RegisterKind::Characterwise,
                    );
                    let revision = self.document.revision();
                    self.edit(at..end, String::new(), at);
                    if self.modal.mode() != Mode::Insert && self.document.revision() != revision {
                        self.registers.write(None, value, false);
                    }
                }
            }
            DeleteLine => return self.operate(Operator::Delete, Target::Lines, 1, None),
            Undo => {
                if let Some(cursor) = self
                    .document
                    .undo_observing(|s, r, i| self.panes.map_views(s, r, i, None))
                {
                    self.sync_explorer_history();
                    self.panes.normalize_views(&self.document, true);
                    self.take_selection();
                    self.view.previous_selection = None;
                    self.view.cursor = cursor;
                    self.clamp_cursor();
                } else {
                    self.message = "Already at oldest change".into();
                }
                self.view.desired_column = None;
            }
            Redo => {
                if let Some(cursor) = self
                    .document
                    .redo_observing(|s, r, i| self.panes.map_views(s, r, i, None))
                {
                    self.sync_explorer_history();
                    self.panes.normalize_views(&self.document, true);
                    self.take_selection();
                    self.view.previous_selection = None;
                    self.view.cursor = cursor;
                    self.clamp_cursor();
                } else {
                    self.message = "Already at newest change".into();
                }
                self.view.desired_column = None;
            }
            BlankLine { above, count } => {
                let line = self.cursor_line();
                let at = if above {
                    self.document.line_start(line)
                } else {
                    self.document.line_end(line)
                };
                let newline = self.document.newline();
                let count = count.clamp(1, MAX_COUNT);
                let cursor = if above { at } else { at + newline.len() };
                let revision = self.document.revision();
                self.edit(at..at, newline.repeat(count), cursor);
                if self.document.revision() != revision && !self.repeating {
                    self.last_recipe = vec![BlankLine { above, count }];
                }
            }
            CopyLink => return self.copy_git_link(),
            CopyPath => {
                let Some(path) = self.document.path() else {
                    self.message = "Buffer has no file path".into();
                    return None;
                };
                let Some(path) = path.to_str() else {
                    self.message = "File path is not UTF-8".into();
                    return None;
                };
                return self.copy_to_clipboard(path.to_owned());
            }
            RenameReview => self.show_rename_review(),
            RetryCut => return self.send_last_cut(),
            PutCut => {
                if let Some(value) = self.last_cut.clone() {
                    self.put_value(&value, false, false, 1);
                } else {
                    self.message = "No clipboard cut to recover".into();
                }
            }
            ExportCopy(path) => {
                if self.clipboard_request.is_some() {
                    self.message = "Clipboard request already in progress".into();
                    return None;
                }
                let Some(text) = self.oversized_copy.clone() else {
                    self.message = "No oversized copy to export".into();
                    return None;
                };
                self.clipboard_request = Some(ClipboardRequest::Export);
                return Some(Effect::ExportCopy { path, text });
            }
            CopyClipboard | PasteClipboard => {
                if self.clipboard_request.is_some() {
                    self.message = "Clipboard request already in progress".into();
                    return None;
                }
                if command == CopyClipboard {
                    let Some(value) = self.registers.get(None) else {
                        self.message = "Unnamed register is empty".into();
                        return None;
                    };
                    return self.copy_to_clipboard(value.text().into());
                }
                self.clipboard_request = Some(ClipboardRequest::Paste {
                    revision: self.document.revision(),
                    cursor: self.view.cursor,
                });
                return Some(Effect::Clipboard { copy: None });
            }
            ShowHistory => self.history_selection = Some(self.document.current_history_id()),
            ShowUsage => self.show_usage(),
            ShowMessages => self.show_messages(),
            ShowHealth(tool) => return self.show_health(tool),
            PickFilesystem => return self.start_filesystem_picker(),
            PickDiagnostics => return self.start_diagnostics_picker(),
            PickChangedFiles => return self.start_changed_files_picker(),
            PickBranches => return self.start_branches_picker(),
            PickTodos => return self.start_todo_picker(),
            PickKeybindings => self.start_buffer_keymaps(),
            PickQuickfix => return self.start_quickfix_picker(),
            QuickfixJump { backward, count } => return self.jump_quickfix(backward, count),
            QuickfixEdge { last } => return self.jump_quickfix_edge(last),
            TodoJump { backward, count } => self.jump_to_todo(backward, count),
            HeadingJump {
                backward,
                count,
                level,
            } => self.jump_to_heading(backward, count, level),
            PickMarkdownHeadings => self.pick_markdown_headings(),
            MediaJump {
                backward,
                count,
                video,
            } => self.jump_to_media(backward, count, video),
            ToggleMarkdownVideo => {
                if let Some(message) = self.document.toggle_markdown_video(self.view.cursor) {
                    self.message = message.into();
                }
            }
            RenameSymbol => return self.start_rename(),
            QuickFixes => return self.start_quick_fixes(),
            SpellCheck(enabled) => self.set_spell_check(enabled),
            SoftWrap(enabled) => self.set_soft_wrap(enabled),
            ShowCwd => {
                self.message = std::env::current_dir().map_or_else(
                    |error| format!("Cannot read working directory: {error}"),
                    |path| path.display().to_string(),
                );
            }
            SpellSuggestions => return self.request_spell_suggestions(),
            AddSpelling => return self.add_spelling(),
            GrepWord => return self.start_word_grep(),
            LiveGrep { whole_word } => self.start_live_grep(whole_word),
            PickRecentFiles => return self.start_recent_files(),
            ResumePicker => return self.resume_picker(),
            PickProjects => return self.start_projects(),
            PickBookmarks => return self.start_bookmark_picker(),
            BookmarkCurrent => self.mark_file(),
            OpenTerminal => self.start_terminal(),
            HideTerminal | StopTerminal | RestartTerminal => {
                if !self.is_terminal_buffer(self.active_document_id()) {
                    self.message = "Focus a terminal buffer first".into();
                } else if command == HideTerminal {
                    self.hide_terminal();
                } else if command == StopTerminal {
                    self.close_exited_shell(self.active_document_id());
                } else {
                    self.restart_terminal();
                }
            }
            ProjectTerminal => self.project_terminal(),
            ToggleBottomTerminal => self.toggle_bottom_terminal(),
            LazyGit => return self.start_lazygit(),
            VisitBookmark(slot) => return self.visit_bookmark(slot),
            PickGitFiles { query } => return self.start_picker(Some(query)),
            PickDocuments => return self.start_picker(None),
            VisitHistory(id) => {
                if let Some(cursor) = self
                    .document
                    .visit_history_observing(id, |s, r, i| self.panes.map_views(s, r, i, None))
                {
                    self.sync_explorer_history();
                    self.panes.normalize_views(&self.document, true);
                    self.history_selection = None;
                    self.take_selection();
                    self.view.previous_selection = None;
                    self.view.cursor = cursor;
                    self.view.desired_column = None;
                    self.clamp_cursor();
                }
            }
            Reload { discard_edits } => return self.start_reload(discard_edits),
            Save | SaveQuit => {
                if self.draft_capacity().is_some() {
                    self.retain_agent_draft();
                    return None;
                }
                if self.is_reloading(self.active_document_id()) {
                    self.message = "A reload is already in progress".into();
                    return None;
                }
                self.finish_visual_change();
                if self.saving {
                    self.message = "A save is already in progress".into();
                    return None;
                }
                if self.document.path().is_none() {
                    self.ask_destination(if command == SaveQuit {
                        panes::SaveIntent::Quit
                    } else {
                        panes::SaveIntent::Save
                    });
                    return None;
                }
                match self.document.prepare_save(self.view.cursor) {
                    Ok(request) => {
                        self.saving = true;
                        if self.modal.mode() == Mode::Insert {
                            self.insert_origin = self.view.cursor;
                            self.document.begin_group();
                        }
                        return Some(Effect::Save {
                            request,
                            quit_after: command == SaveQuit,
                        });
                    }
                    Err(error) => {
                        self.message = error.to_string();
                        if self.modal.mode() == Mode::Insert {
                            self.insert_origin = self.view.cursor;
                            self.document.begin_group();
                        }
                    }
                }
            }
            CloseBuffer { force } => self.request_buffer_close(force),
            Quit { force } => self.quit_panes(force, false),
            QuitAll { force } => self.quit_panes(force, true),
            Pane(command) => return self.pane_command(command),
            Message(text) => self.message = text,
        }
        None
    }
    fn clipboard_cut_ready(
        &mut self,
        operator: Operator,
        register: Option<RegisterName>,
        value: &RegisterValue,
    ) -> bool {
        let ready = register != Some(RegisterName::CLIPBOARD)
            || self.repeating
            || self.clipboard_copy_ready(value.text());
        if !ready && operator == Operator::Change && !self.replaying_macro() {
            self.modal.reject_insert_body();
        }
        ready
    }

    fn send_last_cut(&mut self) -> Option<Effect> {
        let Some(value) = &self.last_cut else {
            self.message = "No clipboard cut to retry".into();
            return None;
        };
        let effect = self.copy_to_clipboard(value.text().to_owned())?;
        self.clipboard_request = Some(ClipboardRequest::Cut);
        Some(effect)
    }

    fn clipboard_copy_ready(&mut self, text: &str) -> bool {
        if self.clipboard_request.is_some() {
            self.message = "Clipboard request already in progress".into();
            return false;
        }
        self.oversized_copy = None;
        if text.len() > CLIPBOARD_COPY_LIMIT {
            self.message = CLIPBOARD_COPY_TOO_LARGE.into();
            if text.len() <= 16 * 1024 * 1024 {
                self.oversized_copy = Some(text.into());
                self.message.push_str("; export with :copyfile PATH");
            } else {
                self.message.push_str("; file export limited to 16 MiB");
            }
            return false;
        }
        true
    }

    fn copy_to_clipboard(&mut self, text: String) -> Option<Effect> {
        if !self.clipboard_copy_ready(&text) {
            return None;
        }
        self.clipboard_request = Some(ClipboardRequest::Copy);
        Some(Effect::Clipboard { copy: Some(text) })
    }

    fn cancel_clipboard_paste(&mut self) {
        if matches!(self.clipboard_request, Some(ClipboardRequest::Paste { .. })) {
            self.clipboard_request = Some(ClipboardRequest::CanceledPaste);
        }
    }
    pub fn finish_clipboard(&mut self, result: io::Result<Option<String>>) {
        let Some(request) = self.clipboard_request.take() else {
            return;
        };
        match (request, result) {
            (ClipboardRequest::CanceledPaste, _) => {
                self.message = "Clipboard paste canceled (editing context changed)".into()
            }
            (ClipboardRequest::Export, Ok(None)) => {
                self.oversized_copy = None;
                self.message = "Exported oversized copy".into();
            }
            (ClipboardRequest::Export, Err(error)) => {
                self.message = format!("Export failed: {error}; retry :copyfile PATH");
            }
            (ClipboardRequest::Cut, Ok(None)) => {
                self.message = "Cut sent (unconfirmed); :putcut or :retrycut".into();
            }
            (ClipboardRequest::Cut, Err(error)) => {
                self.message = format!("Cut retained; :putcut or :retrycut — {error}");
            }
            (ClipboardRequest::Yank(pending), Ok(None)) => self.finish_sent_yank(pending),
            (ClipboardRequest::QuickfixYank(pending), Ok(None)) => {
                if let Some(buffer) = self.quickfix_buffer_mut() {
                    buffer.finish_sent_yank(pending);
                }
            }
            (_, Err(error)) => self.message = format!("Clipboard: {error}"),
            (ClipboardRequest::Copy, Ok(None)) => {}
            (ClipboardRequest::Paste { revision, cursor }, Ok(Some(text))) => {
                if self.document.revision() != revision
                    || self.view.cursor != cursor
                    || self.modal.mode() != Mode::Normal
                    || self.history_selection.is_some()
                {
                    self.message = "Clipboard paste canceled (editing context changed)".into();
                    return;
                }
                self.modal.cancel_pending();
                let value = RegisterValue::new(
                    &text.replace("\r\n", "\n").replace('\r', "\n"),
                    RegisterKind::Characterwise,
                );
                self.put_value(&value, false, false, 1);
                if self.document.revision() != revision {
                    self.message = "Pasted clipboard text".into();
                }
            }
            _ => self.message = "Unexpected clipboard response".into(),
        }
    }

    pub fn prepare_file_check(&self) -> Option<FileCheck> {
        if self.saving
            || self.is_reloading(self.active_document_id())
            || self.disk_comparison().is_some()
        {
            None
        } else {
            self.document.prepare_file_check()
        }
    }

    pub fn finish_file_check(&mut self, result: io::Result<FileObservation>) {
        // A save owns the disk baseline until its completion is processed.
        if self.saving
            || self.is_reloading(self.active_document_id())
            || self.disk_comparison().is_some()
        {
            return;
        }
        let change = result.and_then(|observation| self.document.observe_file(observation));
        self.finish_active_file_change(change, false);
    }

    fn finish_active_file_change(&mut self, result: io::Result<ExternalChange>, explicit: bool) {
        match result {
            Ok(ExternalChange::Unchanged) => {}
            Ok(ExternalChange::Stale) => self.message = "Reload canceled (document changed)".into(),
            Ok(ExternalChange::Reloaded) => {
                self.reset_search_preview_after_reload();
                self.panes.normalize_views(&self.document, true);
                if self.view.selection.take().is_some() {
                    self.modal.leave_insert();
                }
                self.clamp_cursor();
                self.view.desired_column = None;
                self.view.previous_selection = None;
                self.history_selection = None;
                self.view.top_line = self.view.top_line.min(self.document.line_count() - 1);
                self.modal.cancel_pending();
                self.pending_recipe = None;
                self.block_insert = None;
                self.visual_change = None;
                if self.modal.mode() == Mode::Insert {
                    self.insert_origin = self.view.cursor;
                    self.document.begin_group();
                    self.pending_recipe = Some((
                        self.document.revision(),
                        vec![Command::EnterInsert(Placement::Here)],
                    ));
                }
                self.message = if explicit {
                    explicit_reload_message(Ok(ExternalChange::Reloaded))
                } else {
                    "Reloaded external changes (undo history reset)".into()
                };
            }
            change if explicit => self.message = explicit_reload_message(change),
            Ok(ExternalChange::Conflict) => {
                self.message =
                    "File changed on disk; unsaved edits preserved; save will be refused · :compare · :w PATH · :e! reload".into();
            }
            Ok(ExternalChange::Missing) => {
                self.message =
                    "File removed from disk; document preserved; save will be refused · :recreate or :w PATH".into();
            }
            Err(error) => self.message = format!("File check failed: {error}"),
        }
    }

    pub fn finish_save(&mut self, result: io::Result<Saved>, quit_after: bool) {
        self.saving = false;
        match result {
            Ok(saved) => {
                let copy = self.document.path().is_some_and(|path| path != saved.path);
                self.document.finish_save(saved);
                if copy {
                    self.message = "Copy written; original buffer unchanged".into();
                    return;
                }
                self.message = "Written".into();
                let warning = self.document.take_history_warning();
                if quit_after {
                    if self.document.is_dirty() {
                        self.message = "Written snapshot; newer edits remain unsaved".into();
                    } else if self.modal.mode() != Mode::Normal || self.history_selection.is_some()
                    {
                        self.message = "Written; pane kept open (editing mode changed)".into();
                    } else {
                        self.quit_panes(false, false);
                    }
                }
                if let Some(warning) = warning {
                    self.message.push_str("; ");
                    self.message.push_str(&warning);
                }
            }
            Err(error) => self.message = format!("Save failed: {error}"),
        }
    }
}
