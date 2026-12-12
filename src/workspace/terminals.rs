//! Terminal programs have buffer identities; input routing is window focus state.
use super::{DocumentId, Effect, Workspace};
use crate::editing::{
    Command, Input, Operator, Placement,
    panes::{Direction, PaneCommand},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::Arc,
};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ShellViewport {
    pub epoch: u64,
    pub row: i64,
}

pub const MAX_TERMINALS: usize = 16;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TerminalProgram {
    Shell,
    Project(PathBuf),
    LazyGit(PathBuf),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ShellSize {
    pub cols: u16,
    pub rows: u16,
}

#[derive(Default)]
pub struct ShellCell {
    pub text: String,
    pub width: u8,
    pub fg: Option<[u8; 3]>,
    pub bg: Option<[u8; 3]>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub inverse: bool,
    pub dim: bool,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum ShellState {
    #[default]
    Running,
    Exited,
    Failed,
}

#[derive(Clone, Copy, Default)]
pub enum ShellCursorShape {
    #[default]
    Block,
    Bar,
    Underline,
}

#[derive(Clone, Copy, Default)]
pub struct ShellCursorStyle {
    pub shape: ShellCursorShape,
    pub blinking: bool,
}

#[derive(Default)]
pub struct ShellScreen {
    pub rows: Vec<Vec<ShellCell>>,
    pub cursor: Option<(u16, u16)>,
    pub program_cursor: Option<(u16, u16)>,
    pub cursor_style: ShellCursorStyle,
    pub viewport: Option<ShellViewport>,
    pub status: Option<String>,
    pub state: ShellState,
}

pub struct ShellOutput {
    pub epoch: u64,
    pub first_row: i64,
    pub text: String,
}

pub(super) struct TerminalBuffer {
    pub(super) program: TerminalProgram,
    pub(super) output: Option<Arc<ShellOutput>>,
    pub(super) screen: Option<Arc<ShellScreen>>,
    pub(super) history: Arc<BTreeMap<ShellViewport, ShellScreen>>,
}

impl TerminalBuffer {
    pub(super) fn running(&self) -> bool {
        self.screen
            .as_ref()
            .is_none_or(|screen| screen.state == ShellState::Running)
    }
}

#[derive(Default)]
pub(super) struct TerminalBuffers {
    pub(super) buffers: BTreeMap<DocumentId, TerminalBuffer>,
    pub(super) sizes: BTreeMap<DocumentId, ShellSize>,
    viewports: BTreeMap<DocumentId, BTreeSet<ShellViewport>>,
    mode: TerminalMode,
}

#[derive(Default, PartialEq, Eq)]
enum TerminalMode {
    #[default]
    Inspect,
    Input,
    EscapePrefix,
}

impl Workspace {
    pub fn terminal_programs(&self) -> impl Iterator<Item = (DocumentId, &TerminalProgram)> {
        self.terminals
            .buffers
            .iter()
            .map(|(&id, term)| (id, &term.program))
    }

    pub fn terminal_sizes(&self) -> &BTreeMap<DocumentId, ShellSize> {
        &self.terminals.sizes
    }

    pub(crate) fn begin_terminal_layout(&mut self) {
        self.terminals.sizes.clear();
        self.terminals.viewports.clear();
    }

    pub fn terminal_viewports(&self, id: DocumentId) -> Option<&BTreeSet<ShellViewport>> {
        self.terminals.viewports.get(&id)
    }

    pub(crate) fn request_terminal_viewport(
        &mut self,
        id: DocumentId,
        top: usize,
    ) -> Option<(ShellViewport, usize)> {
        let term = self.terminals.buffers.get(&id)?;
        let output = term.output.as_ref()?;
        let live = term.screen.as_ref().and_then(|screen| screen.viewport);
        let top = output.first_row + top as i64;
        let row = live
            .filter(|at| at.epoch == output.epoch)
            .map_or(top, |at| top.min(at.row));
        let viewport = ShellViewport {
            epoch: output.epoch,
            row,
        };
        if live != Some(viewport) {
            self.terminals
                .viewports
                .entry(id)
                .or_default()
                .insert(viewport);
        }
        Some((viewport, (top - row) as usize))
    }

    pub(crate) fn terminal_viewport(
        &self,
        id: DocumentId,
        viewport: ShellViewport,
    ) -> Option<&ShellScreen> {
        let term = self.terminals.buffers.get(&id)?;
        term.screen
            .as_deref()
            .filter(|screen| screen.viewport == Some(viewport))
            .or_else(|| term.history.get(&viewport))
    }

    pub(crate) fn nearest_terminal_viewport(
        &self,
        id: DocumentId,
        wanted: ShellViewport,
    ) -> Option<&ShellScreen> {
        let term = self.terminals.buffers.get(&id)?;
        term.history
            .iter()
            .map(|(at, screen)| (*at, screen))
            .chain(
                term.screen
                    .as_deref()
                    .and_then(|screen| Some((screen.viewport?, screen))),
            )
            .filter(|(at, _)| at.epoch == wanted.epoch)
            .min_by_key(|(at, _)| at.row.abs_diff(wanted.row))
            .map(|(_, screen)| screen)
    }

    pub fn set_terminal_history_frames(
        &mut self,
        id: DocumentId,
        history: Arc<BTreeMap<ShellViewport, ShellScreen>>,
    ) {
        if let Some(term) = self.terminals.buffers.get_mut(&id) {
            term.history = history;
        }
    }

    pub(crate) fn size_terminal(&mut self, id: DocumentId, cols: u16, rows: u16, focused: bool) {
        if cols >= 4
            && rows >= 2
            && self.terminals.buffers.contains_key(&id)
            && (focused || !self.terminals.sizes.contains_key(&id))
        {
            self.terminals.sizes.insert(
                id,
                ShellSize {
                    cols: cols.min(512),
                    rows: rows.min(128),
                },
            );
        }
    }

    pub(crate) fn terminal_label(&self, id: DocumentId) -> Option<String> {
        let name = match &self.terminals.buffers.get(&id)?.program {
            TerminalProgram::Shell => format!("Shell {id}"),
            TerminalProgram::Project(root) => format!("Shell {}", root.display()),
            TerminalProgram::LazyGit(root) => format!("LazyGit {}", root.display()),
        };
        Some(format!("[{name}]"))
    }

    pub(super) fn terminal_picker_label(&self, id: DocumentId, visible: bool) -> Option<String> {
        let name = self.terminal_label(id)?;
        let screen = self.terminal_screen(id);
        let state = match screen.map(|screen| screen.state) {
            Some(ShellState::Failed) => "failed",
            Some(ShellState::Exited) => "exited",
            _ if !visible => "hidden · running",
            _ => "running",
        };
        Some(format!("{name} · {state}"))
    }

    pub(super) fn terminal_project(&self) -> Option<&std::path::Path> {
        match &self
            .terminals
            .buffers
            .get(&self.active_document_id())?
            .program
        {
            TerminalProgram::Project(path) | TerminalProgram::LazyGit(path) => Some(path),
            TerminalProgram::Shell => None,
        }
    }

    pub(crate) fn is_terminal_buffer(&self, id: DocumentId) -> bool {
        self.terminals.buffers.contains_key(&id)
    }

    pub fn terminal_input_mode(&self) -> bool {
        self.terminals.mode != TerminalMode::Inspect
            && self.is_terminal_buffer(self.active_document_id())
    }

    pub(crate) fn terminal_screen(&self, id: DocumentId) -> Option<&ShellScreen> {
        self.terminals.buffers.get(&id)?.screen.as_deref()
    }

    /// A new or explicitly restarted buffer has not yet received its first frame.
    pub fn terminal_needs_start(&self, id: DocumentId) -> bool {
        self.terminals
            .buffers
            .get(&id)
            .is_some_and(|term| term.screen.is_none())
    }

    pub(super) fn restart_terminal(&mut self) {
        let id = self.active_document_id();
        let term = &self.terminals.buffers[&id];
        if term.running() {
            self.message = "Terminal is still running".into();
            return;
        }
        if matches!(term.program, TerminalProgram::Project(_))
            && self
                .terminals
                .buffers
                .values()
                .any(|other| other.program == term.program && other.running())
        {
            self.message = "Project shell is already running; use mg".into();
            return;
        }
        let term = self
            .terminals
            .buffers
            .get_mut(&id)
            .expect("focused terminal");
        term.screen = None;
        term.output = None;
        term.history = Default::default();
        self.set_terminal_output(
            id,
            Arc::new(ShellOutput {
                epoch: 0,
                first_row: 0,
                text: String::new(),
            }),
        );
        self.enter_terminal_input();
    }

    pub fn set_terminal_screen(&mut self, id: DocumentId, screen: Arc<ShellScreen>) {
        let Some(term) = self.terminals.buffers.get_mut(&id) else {
            return;
        };
        let state = screen.state;
        if state == ShellState::Exited && !matches!(term.program, TerminalProgram::LazyGit(_)) {
            self.close_exited_shell(id);
            return;
        }
        term.screen = Some(screen);
        if state != ShellState::Running
            && id == self.active_document_id()
            && self.terminal_input_mode()
        {
            self.inspect_terminal();
        }
    }

    pub(super) fn leave_terminal_input(&mut self) {
        if self.terminals.mode != TerminalMode::Inspect {
            self.refresh_git_diffs();
        }
        self.terminals.mode = TerminalMode::Inspect;
    }

    fn inspect_terminal(&mut self) {
        self.leave_terminal_input();
        let Some(term) = self.terminals.buffers.get(&self.active_document_id()) else {
            return;
        };
        let (Some(screen), Some(output)) = (&term.screen, &term.output) else {
            return;
        };
        let Some(viewport) = screen.viewport.filter(|at| at.epoch == output.epoch) else {
            return;
        };
        let top = usize::try_from((viewport.row - output.first_row).max(0)).unwrap_or(0);
        let (x, y) = screen.program_cursor.unwrap_or_default();
        let line = (top + usize::from(y)).min(self.document.line_count() - 1);
        let text = self.document.line(line);
        let mut column = 0;
        let mut byte = 0;
        use unicode_segmentation::UnicodeSegmentation;
        for grapheme in text.graphemes(true) {
            column += crate::editing::columns::cell_width(grapheme, column);
            if column > usize::from(x) {
                break;
            }
            byte += grapheme.len();
        }
        self.view.top_line = top;
        self.view.left_column = 0;
        self.view.cursor = self.document.line_start(line) + byte;
        self.view.normalize_positions(&self.document, false);
    }

    pub(super) fn enter_terminal_input(&mut self) {
        if self
            .terminal_screen(self.active_document_id())
            .is_some_and(|screen| screen.state != ShellState::Running)
        {
            return;
        }
        self.modal.leave_insert();
        self.modal.cancel_pending();
        self.dismiss_search_preview();
        self.cancel_search();
        if self.terminals.mode == TerminalMode::Inspect {
            self.terminals.mode = TerminalMode::Input;
        }
    }

    pub(super) fn start_terminal(&mut self) {
        self.open_terminal_buffer(TerminalProgram::Shell);
    }

    pub(super) fn start_lazygit(&mut self) -> Option<Effect> {
        if let Some(root) = self.bookmark_scope() {
            self.open_terminal_buffer(TerminalProgram::LazyGit(root));
        } else {
            self.message = "No project for LazyGit; use :project PATH".into();
        }
        None
    }

    pub(super) fn project_terminal(&mut self) {
        if let Some(root) = self.bookmark_scope() {
            self.open_terminal_buffer(TerminalProgram::Project(root));
        } else {
            self.message = "No project for a shell; use :project PATH".into();
        }
    }

    pub(super) fn handle_terminal_input(&mut self, input: Input) -> Option<Effect> {
        let document = self.active_document_id();
        if matches!(input, Input::Control('/' | '_')) {
            if self.focused_bottom_terminal() {
                self.toggle_bottom_terminal();
            } else {
                self.inspect_terminal();
            }
            return None;
        }
        // Reserve two editor chords. Double Ctrl-\ or follow it with a
        // different key to send a literal Ctrl-\ to the program.
        let prefixed = match self.terminals.mode {
            TerminalMode::EscapePrefix => {
                self.terminals.mode = TerminalMode::Input;
                true
            }
            TerminalMode::Input if matches!(input, Input::Control('\\' | '4')) => {
                self.terminals.mode = TerminalMode::EscapePrefix;
                return None;
            }
            TerminalMode::Input => false,
            TerminalMode::Inspect => return None,
        };
        if prefixed && matches!(input, Input::Control('n' | 'q')) {
            self.inspect_terminal();
            if input == Input::Control('q') {
                self.quit_panes(false, true);
            }
            return None;
        }
        if !prefixed
            && !matches!(
                self.terminals.buffers[&document].program,
                TerminalProgram::LazyGit(_)
            )
        {
            let direction = match input {
                Input::Control('h') => Some(Direction::Left),
                Input::Control('j') => Some(Direction::Down),
                Input::Control('k') => Some(Direction::Up),
                Input::Control('l') => Some(Direction::Right),
                _ => None,
            };
            if let Some(direction) = direction {
                return self.pane_command(PaneCommand::Focus(direction, 1));
            }
        }
        if let Input::Paste(text) = &input
            && text.len() > 64 * 1024
        {
            self.message = "Terminal paste limited to 64 KiB".into();
            return None;
        }
        let keys = if prefixed {
            if matches!(input, Input::Control('\\' | '4')) {
                vec![Input::Control('\\')]
            } else {
                vec![Input::Control('\\'), input]
            }
        } else {
            vec![input]
        };
        Some(Effect::Terminal { document, keys })
    }

    pub(super) fn route_read_only_command(&mut self, command: &Command) -> bool {
        let terminal = self.is_terminal_buffer(self.active_document_id());
        let read_only = self.document.read_only_reason();
        if !terminal && read_only.is_none() {
            return true;
        }
        use Command::*;
        match command {
            EnterInsert(
                Placement::Here | Placement::After | Placement::LineStart | Placement::LineEnd,
            )
            | CountedInsert {
                placement:
                    Placement::Here | Placement::After | Placement::LineStart | Placement::LineEnd,
                ..
            } if terminal => {
                if !self.replaying_macro() {
                    self.enter_terminal_input();
                }
                false
            }
            Counted { command, .. } => self.route_read_only_command(command),
            Reload {
                discard_edits: false,
            } if self.document.web_snapshot_url().is_some() => true,
            SoftWrap(_) | TodoJump { .. } if !terminal => true,
            GitJump { .. } => self.document.rendered_markdown().is_some_and(|reader| {
                matches!(
                    reader.source,
                    crate::document::rendered_markdown::Source::Local(_)
                )
            }),
            HeadingJump { .. }
            | PickMarkdownHeadings
            | MediaJump { .. }
            | ToggleMarkdownVideo
            | Lookup(crate::editing::LookupKind::Hover) => {
                self.document.rendered_markdown().is_some()
            }
            Move(_)
            | ScrollPage { .. }
            | ScrollTo { .. }
            | ToggleVisual(_)
            | CancelSelection
            | SwapSelectionEnds
            | Reselect
            | SelectObject { .. }
            | OpenPrompt { .. }
            | Search { .. }
            | SearchSelection
            | SearchWord { .. }
            | RepeatSearch { .. }
            | ClearSearchHighlight
            | TraverseJumps { .. }
            | NearbyBack
            | Pane(_)
            | Quit { .. }
            | QuitAll { .. }
            | CloseBuffer { .. }
            | Message(_)
            | ShowUsage
            | ShowMessages
            | ShowHealth(_)
            | ShowCwd
            | RecordMacro(_)
            | PlayMacro { .. }
            | RepeatEx
            | CopyClipboard
            | RetryCut
            | ExportCopy(_)
            | CopyLink
            | PickDocuments
            | PickGitFiles { .. }
            | PickRecentFiles
            | ResumePicker
            | PickProjects
            | PickBookmarks
            | VisitBookmark(_)
            | PickFilesystem
            | PickChangedFiles
            | PickBranches
            | PickTodos
            | PickKeybindings
            | PickQuickfix
            | QuickfixJump { .. }
            | QuickfixEdge { .. }
            | LiveGrep { .. }
            | GrepWord
            | OpenTerminal
            | HideTerminal
            | StopTerminal
            | RestartTerminal
            | ProjectTerminal
            | ToggleBottomTerminal
            | LazyGit
            | ProjectRoot(_)
            | AutoProjectRoot
            | Operate {
                operator: Operator::Yank | Operator::ClipboardYank,
                ..
            }
            | ApplySelection {
                operator: Operator::Yank | Operator::ClipboardYank,
                ..
            } => true,
            _ => {
                self.message = if terminal {
                    "Terminal output is read-only"
                } else {
                    read_only.unwrap_or("Buffer is read-only")
                }
                .into();
                false
            }
        }
    }
}
