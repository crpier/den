//! Workspace state, document views, and command routing.
use crate::{
    document::{
        Document, ExternalChange, FileCheck, FileObservation, SaveRequest, Saved, Transaction,
    },
    editing::{
        Command, Input, MAX_COUNT, Modal, Mode, Motion, Operator, Placement, Target,
        panes::PaneCommand,
        registers::{RegisterKind, RegisterName, RegisterValue, Registers},
        selection::{Block, Selection, SelectionKind, SelectionShape},
    },
};
use std::{io, ops::Range, path::Path, sync::Arc};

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
mod confirmation;
pub use confirmation::ConfirmationInput;
mod diagnostics;
mod document_commands;
mod extras;
mod file_positions;
mod focus;
pub(crate) use focus::InputOwner;
use focus::Routing;
mod format;
mod git;
mod images;
pub use images::{ImageRequest, ImageSource};
mod jumps;
mod keybindings;
mod lookups;
mod macros;
pub(crate) mod modal_target;
use modal_target::EditorState;
mod markdown;
mod nest;
mod numbers;
mod panes;
pub use nest::{NestReply, NestRequest};
use panes::{
    buffers::SaveTarget,
    open_item::{Editing, WriteDestination},
};
mod pi;
pub(crate) use pi::PiCommandKind;
pub use pi::{
    PiAction, PiAnswer, PiControl, PiDelivery, PiDeliveryKind, PiEvent, PiModel, PiNoticeLevel,
    PiQuestion, PiQuestionKind, PiReply, PiRequest, PiResume, PiSavedSession, PiSessionStats,
    PiThinkingLevels, PiUpdate, run_pi,
};
mod picker;
mod preview;
mod project;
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
pub use completion::PathCompletionRequest;
pub use file_positions::SavedFilePosition;
pub use format::{FormatRequest, FormatResponse};
pub(crate) use git::BlameTable;
pub(crate) use git::viewer::{
    Change as DiffChange, ContextLine as DiffContextLine, DiffHunk, DiffLine, ReviewSpec,
};
pub use git::viewer::{DiffReply, DiffRequest};
pub use git::{
    GitChanges, GitRead, GitReadResult, GitRefresh, GitRefreshResult, GitSign, GitSnapshot,
    GitStage, GitStageOutcome,
};
pub use jumps::{MAX_SHARED_JUMPS, SavedJump};
pub use panes::explorer::{ExplorerReply, ExplorerRequest};
pub(crate) use panes::explorer::{GitMark, RowKind};
pub(crate) use panes::git_diff::{
    DiffViewer, PatchKind, PatchText, WorkingLayout, WorkingRow, review_gutter,
};
pub use panes::live_markdown::{MarkdownUpdate, MarkdownUpdateResult};
pub use panes::refactor::RefactorCheck;
pub use panes::{
    DocumentId, OpenDocument, OpenedDocument, PaneArea, PaneId, PiHistoryReply, PiHistoryRequest,
    ProjectWorkspace,
};
pub(crate) use panes::{PiQuestionView, PiQueueKind, PiQueuePanel, PiQueueRowLabel};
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
pub use usage::UsageCounts;
pub(crate) use viewport::Viewport;
pub(crate) use wrap::table::WrappedLine as WrappedTableLine;

#[derive(Default)]
pub struct DocumentView {
    pub cursor: usize,
    pub top_line: usize,
    pub left_column: usize,
    wrap_top: Option<wrap::Start>,
    pi_reading: bool,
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
    AttachImage(ImageRequest),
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
    PiHistory(PiHistoryRequest),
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
    GeneratedYank {
        pending: yank::PendingYank,
        origin: Arc<()>,
    },
    Export,
    Paste {
        revision: u64,
        cursor: usize,
    },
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
    edit_state: EditorState,
    pub registers: Registers,
    pub message: String,
    coaching: coaching::Coaching,
    explorations: coverage::Explorations,
    completion: Option<completion::Completion>,
    completion_id: u64,
    usage: usage::Usage,
    pub should_quit: bool,
    pub history_selection: Option<usize>,
    pub(crate) preview: Option<preview::Preview>,
    picker: Option<Picker>,
    coverage_menu: coverage::menu::Menu,
    confirmations: confirmation::Confirmations,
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
    saving: bool,
    reloading: Option<(DocumentId, bool)>,
    clipboard_request: Option<ClipboardRequest>,
    images: images::Images,
    last_cut: Option<RegisterValue>,
    oversized_copy: Option<std::sync::Arc<str>>,
    macro_slots: macros::MacroSlots,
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
            edit_state: EditorState::default(),
            registers: Registers::default(),
            message,
            coaching: coaching::Coaching::default(),
            explorations: coverage::Explorations::default(),
            completion: None,
            completion_id: 0,
            usage: usage::Usage::default(),
            should_quit: false,
            history_selection: None,
            preview: None,
            picker: None,
            coverage_menu: coverage::menu::Menu::default(),
            confirmations: Default::default(),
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
            saving: false,
            reloading: None,
            clipboard_request: None,
            images: images::Images::default(),
            last_cut: None,
            oversized_copy: None,
            macro_slots: macros::MacroSlots::default(),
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
        if !matches!(input, Input::Escape | Input::Control('c')) {
            self.cancel_pi_prompt_read();
        }
        self.track_coverage_input(|workspace| workspace.handle_input(input))
    }

    fn handle_input(&mut self, input: Input) -> Option<Effect> {
        self.coaching.last_key = Some(std::time::Instant::now());
        self.dismiss_pi_notice();
        // A reply must never consume a newer key or land after a context
        // changed and then returned to the same cursor and mode.
        self.git.review_allowed = false;
        let mut owner = self.input_owner();
        if owner == InputOwner::Editor
            && matches!(input, Input::Control('y' | '\r' | 'g'))
            && self.pi_image_read_pending()
        {
            self.message = "Wait for the image attachment, or press Esc to cancel the read".into();
            return None;
        }
        self.cancel_image_read();
        if owner == InputOwner::PiQuestion {
            return self.pi_question_input(input);
        }
        if owner == InputOwner::PiAnnotation {
            return self.pi_annotation_input(input);
        }
        if owner == InputOwner::PiImagePreview {
            self.pi_image_preview_input(input);
            return None;
        }
        if owner == InputOwner::GitStage {
            return self.git_stage_review_input(input);
        }
        self.fence_occurrences(&input);
        self.cancel_clipboard_paste();
        if self.release_nest_navigation(&input) {
            return None;
        }
        let cancel = matches!(input, Input::Escape | Input::Control('c'));
        match owner {
            InputOwner::RejectedInsert => {
                self.discard_rejected_insert_input(&input);
                return None;
            }
            InputOwner::DirectSearch => {
                if cancel {
                    self.cancel_search();
                    self.modal.cancel_pending();
                    self.message.clear();
                    self.stop_recording("search canceled");
                }
                return None;
            }
            InputOwner::BranchSwitch => {
                self.message = "Wait for the Git branch switch to finish".into();
                return None;
            }
            InputOwner::ExplorerApply => {
                self.message = "Wait for explorer changes to finish".into();
                return None;
            }
            _ => {}
        }
        // A second key can arrive before a frontend drains the previous result.
        self.take_feedback();
        match owner {
            InputOwner::ExplorationDialog => return self.coverage_dialog_input(input),
            InputOwner::CommandOpen => {
                if cancel {
                    self.cancel_open();
                }
                return None;
            }
            InputOwner::DiffLoad => {
                if cancel {
                    self.cancel_diff_request();
                }
                return None;
            }
            _ => {}
        }
        self.cancel_git_read();
        match owner {
            InputOwner::ExplorerReview => return self.explorer_review_input(input),
            InputOwner::Terminal => return self.handle_terminal_input(input),
            InputOwner::AgentChoice => return self.agent_choice_input(input),
            InputOwner::Close => return self.buffer_close_input(input),
            InputOwner::DiskComparison => {
                self.disk_comparison_input(input);
                return None;
            }
            InputOwner::Refactor => return self.handle_refactor_input(input),
            InputOwner::Spell => {
                self.spell_input(&input);
                return None;
            }
            _ => self.cancel_spell_input(),
        }
        self.cancel_pending_refactor();
        if owner == InputOwner::Preview && self.comparison_hunk_focused() {
            return self.diff_key(input);
        }
        let input = if self.preview.is_some() {
            if input == Input::Char('~') && self.blame_preview_active() {
                return self.blame_git_parent();
            }
            // Focused previews consume input. A passive preview may release a
            // withheld prefix into the modal parser before passing this key on.
            let input = self.preview_input(input)?;
            owner = self.input_owner();
            input
        } else {
            input
        };
        if owner == InputOwner::PickerOpen {
            if cancel {
                self.cancel_open();
            }
            return None;
        }
        self.lookups.pending = None;
        self.cancel_pending_lookup_open();
        if !matches!(input, Input::Control('o' | 'i')) {
            self.cancel_pending_jump();
        }
        match owner {
            InputOwner::Report => {
                self.handle_report(input);
                return None;
            }
            InputOwner::Prompt => return self.handle_prompt(input),
            InputOwner::Picker => return self.picker_input(input),
            _ => {}
        }
        if cancel {
            self.cancel_open();
        }
        if owner == InputOwner::Quickfix {
            return self.quickfix_window_input(input);
        }
        if owner == InputOwner::PiQueue {
            return self.pi_queue_input(input);
        }
        if input == Input::Control('q')
            && self.modal.mode() == Mode::Normal
            && self.history_selection.is_none()
        {
            self.toggle_quickfix_window();
            return None;
        }
        if owner == InputOwner::Diff {
            return self.diff_key(input);
        }
        if owner == InputOwner::Explorer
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
        match self.nest_draft_input(&input) {
            Routing::PassThrough => {}
            Routing::Handled => return None,
            Routing::Effect(effect) => return Some(effect),
        }
        if input == Input::Enter
            && self.modal.mode() == Mode::Normal
            && self.is_nest_conversation_pane(self.active_pane())
        {
            return self.execute(Command::Pane(crate::editing::panes::PaneCommand::Nest(
                crate::editing::panes::NestCommand::Prompt,
            )));
        }
        if matches!(input, Input::Escape | Input::Control('c')) && self.cancel_pi_history_read() {
            return None;
        }
        match self.pi_draft_input(&input) {
            Routing::PassThrough => {}
            Routing::Handled => return None,
            Routing::Effect(effect) => return Some(effect),
        }
        if input == Input::Enter
            && self.modal.is_idle_normal()
            && (self.document.is_pi() || self.document.is_pi_draft())
        {
            if let Some(key) = self.pi_fold_key_at_caret() {
                return self.change_pi_tools(Some(key));
            }
            if self.pi_history_focused() {
                return None;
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
        if self
            .open_item(self.active_document_id())
            .is_some_and(|item| matches!(item.editing(), Editing::Ordinary))
        {
            self.handle_completion(input)
        } else {
            self.handle_editing_key(input)
        }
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
        self.view.cursor = modal_target::clamped_cursor(
            &self.document,
            self.view.cursor,
            self.modal.mode(),
            visual_eol,
            self.explorer_name_start(self.cursor_line()),
        );
    }

    fn edit(&mut self, range: Range<usize>, text: String, after: usize) {
        self.editor().edit(range, text, after);
    }

    fn apply_edits(&mut self, transaction: Transaction, after: usize) -> bool {
        self.editor().apply_edits(transaction, after)
    }

    pub fn visual_block(&self) -> Option<Block> {
        self.view.visual_block(&self.document)
    }

    fn take_selection(&mut self) -> Option<Selection> {
        modal_target::take_selection(&mut self.view, &mut self.modal)
    }

    fn finish_visual_change(&mut self) {
        self.editor().finish_visual_change();
    }

    fn put_value(&mut self, value: &RegisterValue, before: bool, leave_after: bool, count: usize) {
        self.editor().put_value(value, before, leave_after, count);
    }

    fn send_last_cut(&mut self) -> Option<Effect> {
        self.editor().send_last_cut()
    }

    fn copy_to_clipboard(&mut self, text: String) -> Option<Effect> {
        self.editor().copy_to_clipboard(text)
    }

    pub(crate) fn surround_preview(&self) -> Option<Range<usize>> {
        modal_target::surround_preview(
            &self.document,
            &self.view,
            &self.modal,
            &self.edit_state,
            self.active_pane(),
            self.active_document_id(),
        )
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
        self.editor().preview_command(command)
    }

    /// Route semantic commands, recording repeatable actions rather than keys or
    /// absolute edit coordinates. Save/quit/undo never enter a repeat recipe.
    pub fn execute(&mut self, command: Command) -> Option<Effect> {
        if self.pi_queue_focused() && Self::pi_queue_ex_command(&command) {
            return self.pi_queue_command(command);
        }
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
        let prepare = !self.replaying_macro() && !self.edit_state.repeating;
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
        modal_target::clear_wrap_goal(&mut self.view, &command);
        match self.route_diff_command(&command) {
            Routing::PassThrough => {}
            Routing::Handled => return None,
            Routing::Effect(effect) => return Some(effect),
        }
        if modal_target::is_search_command(&command) {
            if !self.edit_state.macros.route(&command, &mut self.message) {
                return None;
            }
            self.capture_macro_command(&command);
            return self.execute_search(command);
        }
        self.cancel_search();
        let before = (
            self.view.cursor,
            self.active_pane(),
            self.active_document_id(),
        );
        let pi_tail_command = self.document.is_pi()
            && matches!(command, Command::Move(crate::editing::Motion::LastLine))
            && self.modal.mode() == Mode::Normal;
        let navigation = jumps::Navigation::classify(&command);
        if !matches!(navigation, Some(jumps::Navigation::Routine(..))) {
            self.end_nearby_run();
        }
        let effect = self.execute_editing(command, import);
        if before.0 != self.view.cursor
            && before.1 == self.active_pane()
            && before.2 == self.active_document_id()
        {
            self.view.forget_search_hit();
            if self.document.is_pi() && !pi_tail_command {
                self.view.pi_reading = true;
            }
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
        // Refused commands must not reach macro capture. The workspace gate
        // below also serves recursive counted commands that bypass this phase.
        if !self.route_read_only_command(&command) {
            return None;
        }
        if !self.edit_state.macros.route(&command, &mut self.message) {
            return None;
        }
        let recording = self.recording_macro().is_some();
        self.capture_macro_command(&command);
        // Keep the rejection visible even when the action has its own feedback.
        let rejection = (recording && self.recording_macro().is_none())
            .then(|| std::mem::take(&mut self.message));
        let split_insert = self.edit_state.pending_recipe.is_some()
            && matches!(command, Command::Save | Command::SaveQuit);
        if split_insert {
            self.editor().finish_interrupted_insert_recipe();
        }
        let effect = self.execute_workspace(command, import);
        if split_insert && self.modal.mode() == Mode::Insert {
            self.edit_state.pending_recipe = Some((
                self.document.revision(),
                vec![Command::EnterInsert(Placement::Here)],
            ));
        }
        modal_target::append_feedback(&mut self.message, rejection);
        effect
    }

    fn execute_workspace(
        &mut self,
        command: Command,
        import: Vec<crate::document::Edit>,
    ) -> Option<Effect> {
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
                | NextCallArgument
                | AcceptCompletion { .. }
                | Repeat(_)
                | RecordMacro(_)
                | PlayMacro { .. }
                | RepeatEx
        ) {
            self.edit_state.call = None;
        }
        match command {
            OpenPrompt { prefix, count } => self.open_prompt(prefix, count),
            RepeatEx => return self.repeat_ex(),
            RecordMacro(name) => self.editor().record_macro(name),
            PlayMacro { name, count } => return self.play_macro(name, count),
            // These workspace operations can be wrapped by the Normal parser.
            // Counted motions and edits are interpreted by the text target.
            Counted { count, command }
                if matches!(*command, Pane(_) | DefinitionBack | Lookup(_) | Quit { .. }) =>
            {
                for _ in 0..count.clamp(1, MAX_COUNT) {
                    if let Some(effect) = self.execute_workspace(*command.clone(), Vec::new()) {
                        return Some(effect);
                    }
                    if self.replaying_macro() && !self.message.is_empty() {
                        break;
                    }
                }
            }
            ApplySelection { operator, register }
                if register.is_none_or(|register| register == RegisterName::CLIPBOARD) =>
            {
                if let Some(effect) = self.yank_markdown_image(operator) {
                    return effect;
                }
                return self
                    .editor()
                    .execute_recorded(ApplySelection { operator, register }, import);
            }
            Lookup(kind) => return self.request_lookup(kind),
            Move(crate::editing::Motion::LastLine)
                if self.document.is_pi() && self.modal.mode() == Mode::Normal =>
            {
                self.go_to_pi_tail();
            }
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
            PasteClipboard => {
                if self.clipboard_request.is_some() {
                    self.message = "Clipboard request already in progress".into();
                    return None;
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
            TodoJump { backward, count } if self.document.is_pi() => {
                return self.jump_pi_tool(backward, count);
            }
            TodoJump { backward, count } => self.jump_to_todo(backward, count),
            PiJump {
                kind,
                backward,
                count,
            } => {
                return self.jump_pi_message(kind, backward, count);
            }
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
            PickRegisters => self.start_registers_picker(),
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
                let id = self.active_document_id();
                if self.active_buffer().reloading {
                    self.message = "A reload is already in progress".into();
                    return None;
                }
                self.finish_visual_change();
                if self.active_buffer().saving {
                    self.message = "A save is already in progress".into();
                    return None;
                }
                match self.open_item(id).and_then(|item| item.write_destination()) {
                    Some(WriteDestination::BackingFile) => {}
                    Some(WriteDestination::Scratch) => {
                        self.ask_destination(if command == SaveQuit {
                            panes::SaveIntent::Quit
                        } else {
                            panes::SaveIntent::Save
                        });
                        return None;
                    }
                    None => {
                        self.message = "Focus a writable document to save".into();
                        return None;
                    }
                }
                let prepared = self.start_buffer_save(id, SaveTarget::BackingFile);
                if self.modal.mode() == Mode::Insert {
                    self.edit_state.insert_origin = self.view.cursor;
                    self.document.begin_group();
                }
                match prepared {
                    Ok(save) => {
                        return Some(Effect::Save {
                            request: save.request,
                            quit_after: command == SaveQuit,
                        });
                    }
                    Err(error) => self.message = error.to_string(),
                }
            }
            CloseBuffer { force } => self.request_buffer_close(force),
            Quit { force } => self.quit_panes(force, false),
            QuitAll { force } => self.quit_panes(force, true),
            Pane(command) => return self.pane_command(command),
            command => return self.editor().execute_recorded(command, import),
        }
        None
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
            (ClipboardRequest::GeneratedYank { pending, origin }, Ok(None)) => {
                self.finish_generated_yank(pending, &origin);
            }
            (_, Err(error)) => self.message = format!("Clipboard: {error}"),
            (ClipboardRequest::Copy, Ok(None)) => {}
            (ClipboardRequest::Paste { revision, cursor }, Ok(Some(text))) => {
                if self.document.revision() != revision
                    || self.view.cursor != cursor
                    || self.modal.mode() != Mode::Normal
                    || !matches!(
                        self.input_owner(),
                        InputOwner::Editor | InputOwner::Explorer
                    )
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
        self.prepare_buffer_file_check(self.active_document_id())
    }

    pub fn finish_file_check(&mut self, result: io::Result<FileObservation>) {
        // A save owns the disk baseline until its completion is processed.
        if self.active_buffer().is_busy() || self.disk_comparison().is_some() {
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
                self.edit_state.pending_recipe = None;
                self.edit_state.block_insert = None;
                self.edit_state.visual_change = None;
                if self.modal.mode() == Mode::Insert {
                    self.edit_state.insert_origin = self.view.cursor;
                    self.document.begin_group();
                    self.edit_state.pending_recipe = Some((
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
        let Some(result) = self.complete_buffer_save(self.active_document_id(), result) else {
            return;
        };
        match result {
            Ok(saved) => {
                if saved.exported_copy {
                    self.message = "Copy written; original buffer unchanged".into();
                    return;
                }
                let warning = saved.document.take_history_warning();
                let dirty = saved.document.is_dirty();
                self.message = "Written".into();
                if quit_after {
                    if dirty {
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
