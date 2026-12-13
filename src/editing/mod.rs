//! Frontend-independent modal input and named editing commands.
pub mod columns;
pub(crate) mod extras;
pub(crate) mod motions;
pub mod objects;
pub mod panes;
pub mod registers;
pub mod selection;
pub(crate) mod showcmd;
pub(crate) mod usage;
use objects::{ObjectKind, TextObject};
use panes::{Axis, Direction, PaneCommand};
use registers::RegisterName;
use selection::{SelectionKind, SelectionShape};
use std::ops::Range;

/// A validated, single-line call inserted by completion. Offsets are relative
/// to the start of its already-expanded replacement text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallTemplate {
    pub(crate) arguments: Vec<Range<usize>>,
    pub(crate) exit: usize,
    pub(crate) signature: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Input {
    Char(char),
    Control(char),
    Escape,
    Enter,
    Backspace,
    Delete,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    Tab,
    Paste(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Normal,
    Insert,
    Command,
    Visual(SelectionKind),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
    Left,
    Right,
    Up,
    Down,
    ScreenUp,
    ScreenDown,
    LineStart,
    FirstNonBlank,
    FirstNonBlankLine(LineStep),
    LastNonBlank,
    MatchBracket,
    FunctionBoundary {
        backward: bool,
        end: bool,
    },
    PercentLine(usize),
    ScreenLine(ScrollPosition),
    LineEnd,
    FirstLine,
    LastLine,
    Line(usize),
    WordForward,
    WordBackward,
    WordEnd,
    BigWordForward,
    BigWordBackward,
    BigWordEnd,
    PreviousWordEnd {
        big: bool,
    },
    Paragraph {
        backward: bool,
    },
    Find {
        needle: char,
        backward: bool,
        till: bool,
        skip_adjacent: bool,
    },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineStep {
    Up,
    Down,
    Current,
}

impl LineStep {
    pub(crate) fn target(self, line: usize, count: usize, last: usize) -> usize {
        match self {
            Self::Up => line.saturating_sub(count),
            Self::Down => line.saturating_add(count).min(last),
            Self::Current => line.saturating_add(count - 1).min(last),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    Here,
    After,
    LineStart,
    LineEnd,
    Below,
    Above,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operator {
    Delete,
    Change,
    Yank,
    ClipboardYank,
    Surround(char),
}

impl Operator {
    pub(crate) fn is_yank(self) -> bool {
        matches!(self, Self::Yank | Self::ClipboardYank)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Motion(Motion),
    Lines,
    Selection(SelectionShape),
    Object(TextObject),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageSize {
    Half,
    Full,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollPosition {
    Top,
    Center,
    Bottom,
}

/// Bound interactive work even for accidental enormous counts.
pub const MAX_COUNT: usize = 10_000;
pub(crate) const MAX_PATTERN_BYTES: usize = 4096;
pub(crate) const MAX_REPLACEMENT_BYTES: usize = 4096;
pub(crate) const REPLACEMENT_PASTE_HINT: &str = "Paste one grapheme";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PiJumpKind {
    Prompt,
    Reply,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    ToggleVisual(SelectionKind),
    CancelSelection,
    SwapSelectionEnds,
    Reselect,
    Surround {
        old: Option<char>,
        new: Option<char>,
    },
    SurroundSelection {
        shape: SelectionShape,
        delimiter: char,
        count: usize,
    },
    ToggleComment(usize),
    OpenComment {
        above: bool,
        count: usize,
    },
    ShiftIndent {
        right: bool,
        count: usize,
    },
    ReplaceGrapheme {
        text: String,
        count: usize,
    },
    JoinLines {
        count: usize,
        literal: bool,
    },
    AdjustNumber {
        subtract: bool,
        progressive: bool,
        count: usize,
        shape: Option<SelectionShape>,
    },
    SelectObject {
        object: TextObject,
        count: usize,
    },
    VisualPut {
        preserve: bool,
        count: usize,
        register: Option<RegisterName>,
    },
    ReplaceSelection {
        shape: SelectionShape,
        preserve: bool,
        count: usize,
        register: Option<RegisterName>,
    },
    RecordMacro(Option<char>),
    PlayMacro {
        name: char,
        count: usize,
    },
    RepeatEx,
    ApplySelection {
        operator: Operator,
        register: Option<RegisterName>,
    },
    Move(Motion),
    Lookup(LookupKind),
    FormatDocument,
    DefinitionBack,
    DiagnosticDetails,
    GitJump {
        backward: bool,
        count: usize,
    },
    DiffFileJump {
        backward: bool,
        count: usize,
    },
    GitPreview,
    GitStage,
    GitStageAll,
    GitStageProject,
    GitReset,
    GitResetAll,
    GitBlame {
        full: bool,
    },
    GitBlameFile,
    ShiftLastChange(bool),
    SwapStructure {
        function: bool,
        backward: bool,
    },
    DiagnosticJump {
        backward: bool,
        count: usize,
    },
    TraverseJumps {
        backward: bool,
        count: usize,
    },
    NearbyBack,
    ProjectRoot(Option<std::path::PathBuf>),
    AutoProjectRoot,
    ScrollPage {
        down: bool,
        size: PageSize,
        count: Option<usize>,
    },
    ScrollTo {
        position: ScrollPosition,
        line: Option<usize>,
        first_nonblank: bool,
    },
    Counted {
        count: usize,
        command: Box<Command>,
    },
    Operate {
        operator: Operator,
        target: Target,
        count: usize,
        register: Option<RegisterName>,
    },
    Put {
        before: bool,
        leave_after: bool,
        count: usize,
        register: Option<RegisterName>,
    },
    Repeat(Option<usize>),
    OpenPrompt {
        prefix: char,
        count: usize,
    },
    Search {
        pattern: String,
        backward: bool,
        count: usize,
    },
    RepeatSearch {
        reverse: bool,
        count: usize,
    },
    SearchSelection,
    SearchWord {
        backward: bool,
        count: usize,
    },
    ClearSearchHighlight,
    EnterInsert(Placement),
    CountedInsert {
        placement: Placement,
        count: usize,
    },
    EnterBlockInsert {
        append: bool,
        shape: Option<SelectionShape>,
        count: usize,
    },
    LeaveInsert,
    Insert(String),
    AcceptCompletion {
        prefix: String,
        replacement: String,
        call: Option<CallTemplate>,
    },
    NextCallArgument,
    Indent,
    Newline,
    Backspace,
    DeleteWordBackward,
    DeleteToLineStart,
    Delete,
    DeleteLine,
    Undo,
    Redo,
    ShowHistory,
    ShowUsage,
    ShowMessages,
    ShowHealth(Option<String>),
    GrepWord,
    LiveGrep {
        whole_word: bool,
    },
    PickRecentFiles,
    ResumePicker,
    PickProjects,
    PickBookmarks,
    PickRegisters,
    BookmarkCurrent,
    OpenTerminal,
    HideTerminal,
    StopTerminal,
    RestartTerminal,
    ProjectTerminal,
    ToggleBottomTerminal,
    LazyGit,
    VisitBookmark(usize),
    PickGitFiles {
        query: &'static str,
    },
    PickDocuments,
    VisitHistory(usize),
    Save,
    CopyClipboard,
    RetryCut,
    PutCut,
    ExportCopy(std::path::PathBuf),
    RenameReview,
    CopyPath,
    CopyLink,
    ShowCwd,
    PickFilesystem,
    PickDiagnostics,
    PickChangedFiles,
    PickBranches,
    PickTodos,
    PickKeybindings,
    PickQuickfix,
    QuickfixJump {
        backward: bool,
        count: usize,
    },
    QuickfixEdge {
        last: bool,
    },
    TodoJump {
        backward: bool,
        count: usize,
    },
    PiJump {
        kind: PiJumpKind,
        backward: bool,
        count: usize,
    },
    MediaJump {
        backward: bool,
        count: usize,
        video: bool,
    },
    ToggleMarkdownVideo,
    PickMarkdownHeadings,
    HeadingJump {
        backward: bool,
        count: usize,
        level: Option<u8>,
    },
    RenameSymbol,
    QuickFixes,
    SpellCheck(Option<bool>),
    SoftWrap(Option<bool>),
    SpellSuggestions,
    AddSpelling,
    BlankLine {
        above: bool,
        count: usize,
    },
    PasteClipboard,
    Quit {
        force: bool,
    },
    QuitAll {
        force: bool,
    },
    Pane(PaneCommand),
    SaveQuit,
    CloseBuffer {
        force: bool,
    },
    Reload {
        discard_edits: bool,
    },
    Message(String),
}

impl Command {
    pub(crate) fn enters_insert(&self) -> bool {
        matches!(
            self,
            Self::EnterInsert(_)
                | Self::CountedInsert { .. }
                | Self::OpenComment { .. }
                | Self::EnterBlockInsert { .. }
                | Self::Operate {
                    operator: Operator::Change,
                    ..
                }
                | Self::ApplySelection {
                    operator: Operator::Change,
                    ..
                }
        )
    }

    pub(crate) fn uses_clipboard_register(&self) -> bool {
        match self {
            Self::Operate { register, .. }
            | Self::ApplySelection { register, .. }
            | Self::Put { register, .. }
            | Self::VisualPut { register, .. }
            | Self::ReplaceSelection { register, .. } => *register == Some(RegisterName::CLIPBOARD),
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LookupKind {
    Definition,
    References,
    OccurrencePreview,
    Occurrences { backward: bool, count: usize },
    Implementations,
    Symbols,
    Hover,
}

impl LookupKind {
    pub(crate) fn is_occurrence(self) -> bool {
        matches!(self, Self::OccurrencePreview | Self::Occurrences { .. })
    }
}

#[derive(Clone, Copy)]
enum PendingExtra {
    Quit,
    Lookup,
    SurroundAdd,
    SurroundDelete,
    SurroundChange,
    SurroundReplace(char),
    SurroundTarget(Target, usize),
    RejectedSurroundDelimiter,
    Comment,
    Shift(bool),
    WindowOption(Option<bool>),
}

#[derive(Clone, Copy)]
enum PickerPrefix {
    VisualSearch,
    LazyGit,
    Bookmark,
    Search,
    FileType,
    Git,
    CoverageLeader,
    NestLeader,
    PiLeader,
    Swap,
    RetiredLeaderTail,
    RetiredTreeLeader,
}

#[derive(Clone, Copy)]
enum LeaderKey {
    Explorer { left: bool },
    CloseBuffer,
    ClipboardYank,
    Prefix(PickerPrefix),
    Ignore,
}

#[derive(Clone, Copy)]
pub(crate) enum InsertRejection {
    Canceled,
    Comment,
}

#[derive(Clone)]
pub struct Modal {
    mode: Mode,
    prompt_prefix: char,
    search_count: usize,
    count: Option<usize>,
    count_overflow: bool,
    pub(crate) insert_rejection: Option<InsertRejection>,
    operator: Option<(Operator, Option<usize>)>,
    pending_g: bool,
    pending_leader: bool,
    pending_diagnostic_jump: Option<bool>,
    pending_scroll: bool,
    pending_picker: Option<PickerPrefix>,
    pending_pane: Option<usize>,
    register: Option<RegisterName>,
    pending_register: bool,
    pending_macro: Option<bool>,
    pending_object: Option<bool>,
    pending_extra: Option<PendingExtra>,
    surround_target: bool,
    pending_find: Option<(bool, bool)>,
    last_find: Option<(char, bool, bool)>,
    pending_replace: bool,
    recording: bool,
    usage_prefix: String,
    pending_keys: String,
}

impl Default for Modal {
    fn default() -> Self {
        Self {
            mode: Mode::Normal,
            prompt_prefix: ':',
            search_count: 1,
            count: None,
            count_overflow: false,
            insert_rejection: None,
            operator: None,
            pending_g: false,
            pending_leader: false,
            pending_diagnostic_jump: None,
            pending_scroll: false,
            pending_picker: None,
            pending_pane: None,
            register: None,
            pending_register: false,
            pending_macro: None,
            pending_object: None,
            pending_extra: None,
            surround_target: false,
            pending_find: None,
            last_find: None,
            pending_replace: false,
            recording: false,
            usage_prefix: String::new(),
            pending_keys: String::new(),
        }
    }
}
impl Modal {
    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub(crate) fn is_idle_normal(&self) -> bool {
        self.mode == Mode::Normal
            && !self.rejecting_insert()
            && self.count.is_none()
            && !self.count_overflow
            && !self.pending_register
            && self.register.is_none()
            && !self.has_usage_prefix()
    }

    /// Whether an operator needs a motion or `r` needs a replacement character.
    /// Prompt editors share the normal `s` prefix, but Keymaps belongs to
    /// the outer workspace rather than to the temporary text editor.
    pub(crate) fn take_keymap_request(&mut self, input: &Input) -> bool {
        if self.mode == Mode::Normal
            && !self.count_overflow
            && matches!(self.pending_picker, Some(PickerPrefix::Search))
            && *input == Input::Char('k')
        {
            self.cancel_pending();
            true
        } else {
            false
        }
    }

    pub(crate) fn awaits_motion_or_replacement(&self) -> bool {
        self.operator.is_some()
            || self.pending_replace
            || self.pending_find.is_some()
            || self.awaiting_surround_delimiter()
    }

    pub(crate) fn awaiting_replacement(&self) -> bool {
        self.pending_replace
    }

    pub(crate) fn rejecting_insert(&self) -> bool {
        self.insert_rejection.is_some()
    }

    pub(crate) fn awaiting_surround_delimiter(&self) -> bool {
        matches!(
            self.pending_extra,
            Some(
                PendingExtra::SurroundAdd
                    | PendingExtra::SurroundDelete
                    | PendingExtra::SurroundChange
                    | PendingExtra::SurroundReplace(_)
                    | PendingExtra::SurroundTarget(..)
            )
        )
    }

    pub fn prompt_prefix(&self) -> char {
        self.prompt_prefix
    }
    pub fn leave_insert(&mut self) {
        self.mode = Mode::Normal;
        self.cancel_pending();
    }
    pub fn enter_visual(&mut self, kind: SelectionKind) {
        self.mode = Mode::Visual(kind);
        self.cancel_pending();
    }
    pub fn enter_insert(&mut self) {
        self.mode = Mode::Insert;
        self.cancel_pending();
    }
    pub(crate) fn set_recording(&mut self, recording: bool) {
        self.recording = recording;
    }
    pub(crate) fn pending_surround(&self) -> Option<(Target, usize)> {
        match self.pending_extra {
            Some(PendingExtra::SurroundTarget(target, count)) if !self.count_overflow => {
                Some((target, count))
            }
            _ => None,
        }
    }

    pub fn pending_keys(&self) -> &str {
        &self.pending_keys
    }

    pub fn cancel_pending(&mut self) {
        self.usage_prefix.clear();
        self.pending_keys.clear();
        self.count = None;
        self.count_overflow = false;
        self.operator = None;
        self.pending_g = false;
        self.pending_leader = false;
        self.pending_diagnostic_jump = None;
        self.pending_scroll = false;
        self.pending_picker = None;
        self.pending_pane = None;
        self.register = None;
        self.pending_register = false;
        self.pending_macro = None;
        self.pending_object = None;
        self.pending_extra = None;
        self.surround_target = false;
        self.pending_find = None;
        self.pending_replace = false;
    }
    fn push_count_digit(&mut self, digit: char) {
        let count = self.count.unwrap_or(0) * 10 + (digit as usize - '0' as usize);
        self.count_overflow |= count > MAX_COUNT;
        self.count = Some(count.min(MAX_COUNT));
    }

    fn reject_count(&mut self) -> Command {
        self.count_overflow = true;
        Command::Message(format!("Count exceeds {MAX_COUNT}"))
    }

    fn counted(command: Command, count: usize) -> Command {
        if count == 1 {
            command
        } else {
            Command::Counted {
                count,
                command: Box::new(command),
            }
        }
    }
    fn operation(
        &mut self,
        operator: Operator,
        target: Target,
        count: usize,
        register: Option<RegisterName>,
    ) -> Command {
        // Keep the command's identity until handle() rejects the overflow.
        self.count_overflow |= count > MAX_COUNT;
        Command::Operate {
            operator,
            target,
            count: count.min(MAX_COUNT),
            register,
        }
    }

    fn motion(&mut self, mut motion: Motion) -> Command {
        let count = self.count.take();
        let operator = self.operator.take();
        let register = self.register.take();
        let total = count
            .unwrap_or(1)
            .saturating_mul(operator.map_or(1, |(_, n)| n.unwrap_or(1)));
        if total > MAX_COUNT {
            return if let Some((operator, _)) = operator {
                self.operation(operator, Target::Motion(motion), total, register)
            } else {
                self.reject_count()
            };
        }
        if (count.is_some() || operator.is_some_and(|(_, n)| n.is_some()))
            && matches!(motion, Motion::FirstLine | Motion::LastLine)
        {
            motion = Motion::Line(total - 1);
        }
        if motion == Motion::MatchBracket
            && (count.is_some() || operator.is_some_and(|(_, n)| n.is_some()))
        {
            if total > 100 {
                return Command::Message("Percentage must be between 1 and 100".into());
            }
            motion = Motion::PercentLine(total);
        }
        if let Some((operator, _)) = operator {
            Command::Operate {
                operator,
                target: Target::Motion(motion),
                count: total,
                register,
            }
        } else if matches!(motion, Motion::Line(_) | Motion::PercentLine(_)) {
            Command::Move(motion)
        } else {
            Self::counted(Command::Move(motion), total)
        }
    }
    pub(crate) fn begin_prompt(&mut self, prefix: char, count: usize) {
        self.mode = Mode::Command;
        self.prompt_prefix = prefix;
        self.search_count = count;
        self.cancel_pending();
    }

    pub(crate) fn dismiss_prompt(&mut self) {
        self.mode = Mode::Normal;
        self.cancel_pending();
    }

    pub(crate) fn parse_prompt(&self, prompt: &str) -> Option<Command> {
        use Command::*;
        if self.prompt_prefix != ':' {
            return Some(Search {
                pattern: prompt.to_owned(),
                backward: self.prompt_prefix == '?',
                count: self.search_count,
            });
        }
        let text = prompt.trim();
        if let Some(("project", path)) = text.split_once(char::is_whitespace) {
            return Some(ProjectRoot(Some(path.trim().into())));
        }
        let (name, args) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
        if name == "copyfile" {
            return Some(if args.trim().is_empty() {
                Message("Usage: :copyfile PATH".into())
            } else {
                ExportCopy(args.trim().into())
            });
        }
        if matches!(name, "gitdiff" | "gitdiffall") {
            return Some(
                panes::GitDiffOptions::parse(name == "gitdiffall", args)
                    .map_or_else(Message, |options| Pane(PaneCommand::GitDiff(options))),
            );
        }
        Some(match text {
            "w" | "write" => Save,
            "e" | "edit" => Reload {
                discard_edits: false,
            },
            "e!" | "edit!" => Reload {
                discard_edits: true,
            },
            "history" => ShowHistory,
            "usage" => ShowUsage,
            "messages" => ShowMessages,
            _ if name == "health" => ShowHealth((!args.is_empty()).then(|| args.trim().to_owned())),
            "noh" | "nohlsearch" => ClearSearchHighlight,
            "files" => PickGitFiles { query: "" },
            "buffers" => PickDocuments,
            "registers" | "reg" => PickRegisters,
            "project" => ProjectRoot(None),
            "project!" => AutoProjectRoot,
            "nearback" => NearbyBack,
            "copy" => CopyClipboard,
            "retrycut" => RetryCut,
            "putcut" => PutCut,
            "renamereview" => RenameReview,
            "copypath" => CopyPath,
            "copylink" => CopyLink,
            "blame" | "gitblame" | "Git blame" => GitBlameFile,
            "paste" => PasteClipboard,
            "q" | "quit" => Quit { force: false },
            "q!" | "quit!" => Quit { force: true },
            "qa" | "qall" => QuitAll { force: false },
            "qa!" | "qall!" => QuitAll { force: true },
            "wq" | "x" | "xit" => SaveQuit,
            "terminal" | "term" => OpenTerminal,
            "hide" => HideTerminal,
            "stop" => StopTerminal,
            "restart" => RestartTerminal,
            "bd" | "bdelete" => CloseBuffer { force: false },
            "bd!" | "bdelete!" => CloseBuffer { force: true },
            "" => return None,
            other => PaneCommand::from_prompt(other)
                .map_or_else(|| Message(format!("Not implemented: :{prompt}")), Pane),
        })
    }

    pub(crate) fn reject_insert_body(&mut self) {
        self.cancel_pending();
        self.insert_rejection = Some(InsertRejection::Canceled);
    }

    pub(crate) fn discard_rejected_insert_input(&mut self, input: &Input) -> bool {
        if !self.rejecting_insert() {
            return false;
        }
        if matches!(input, Input::Escape | Input::Control('c')) {
            self.insert_rejection = None;
        }
        true
    }

    pub fn handle(&mut self, input: Input) -> Option<Command> {
        if self.discard_rejected_insert_input(&input) {
            return None;
        }
        let show_keys = matches!(self.mode, Mode::Normal | Mode::Visual(_));
        let mut bytes = [0; 4];
        let label = if show_keys {
            showcmd::label(&input, &mut bytes)
        } else {
            ""
        };
        // Some multi-step bindings reset the parser before arming another
        // prefix. Keep the entered keys across that internal transition.
        let mut keys = std::mem::take(&mut self.pending_keys);
        let command = self.handle_key(input);
        if show_keys
            && matches!(self.mode, Mode::Normal | Mode::Visual(_))
            && (command.is_none() || self.count_overflow)
            && (self.count.is_some()
                || self.pending_register
                || self.register.is_some()
                || self.has_usage_prefix())
        {
            keys.push_str(label);
            let start = keys.len() - showcmd::suffix(&keys, showcmd::SHOWCMD_COLUMNS).len();
            keys.drain(..start);
            self.pending_keys = keys;
        }
        command
    }

    fn handle_key(&mut self, input: Input) -> Option<Command> {
        let surrounding = self.surround_target;
        let was_overflow = self.count_overflow;
        let previous_find = self.last_find;
        let cancel = matches!(input, Input::Escape | Input::Control('c'));
        let mut command = self.parse_key(input);
        let overflow = was_overflow || self.count_overflow;
        if surrounding {
            if let Some(Command::Operate {
                operator: Operator::Yank,
                target,
                count,
                ..
            }) = command
            {
                self.cancel_pending();
                self.pending_extra = Some(if overflow {
                    PendingExtra::RejectedSurroundDelimiter
                } else {
                    PendingExtra::SurroundTarget(target, count)
                });
                command = None;
            } else if self.count_overflow && matches!(command, Some(Command::Message(_))) {
                self.cancel_pending();
                self.pending_extra = Some(PendingExtra::RejectedSurroundDelimiter);
                command = None;
            } else if self.operator.is_none() {
                self.surround_target = false;
            }
        }
        if overflow && !cancel {
            // Parse the rest of an over-limit sequence to its real command boundary.
            // Never let its suffix become a separate uncounted edit.
            self.last_find = previous_find;
            if command.as_ref().is_some_and(Command::enters_insert) {
                self.reject_insert_body();
                return Some(Command::Message(format!(
                    "Count exceeds {MAX_COUNT}; Insert canceled (Esc to return)"
                )));
            }
            if command.is_some()
                || !(self.count.is_some() || self.has_usage_prefix() || self.pending_register)
            {
                self.cancel_pending();
                if matches!(command, Some(Command::Pane(_))) {
                    return Some(Command::Pane(PaneCommand::RejectedCount));
                }
                return Some(Command::Message(format!("Count exceeds {MAX_COUNT}")));
            }
            self.count_overflow = true;
            return (!was_overflow).then(|| Command::Message(format!("Count exceeds {MAX_COUNT}")));
        }
        command
    }

    fn parse_key(&mut self, input: Input) -> Option<Command> {
        use Command::*;
        use Input as K;
        if input == K::Control('s') {
            self.cancel_pending();
            return Some(Save);
        }
        match self.mode {
            Mode::Command => None,
            Mode::Insert => Some(match input {
                K::Escape | K::Control('c') => LeaveInsert,
                K::Char(c) => Insert(c.to_string()),
                K::Paste(text) => Insert(text),
                K::Enter => Newline,
                K::Tab => Indent,
                K::Backspace => Backspace,
                K::Control('w') => DeleteWordBackward,
                K::Control('u') => DeleteToLineStart,
                K::Delete => Delete,
                K::Left => Move(Motion::Left),
                K::Right => Move(Motion::Right),
                K::Up => Move(Motion::Up),
                K::Down => Move(Motion::Down),
                K::Home | K::Control('a') => Move(Motion::LineStart),
                K::End | K::Control('e') => Move(Motion::LineEnd),
                _ => return None,
            }),
            Mode::Normal | Mode::Visual(_) => self.normal(input),
        }
    }

    fn leader_key(&self, input: &Input) -> Option<LeaderKey> {
        if !self.pending_leader {
            return None;
        }
        use Input::Char;
        use LeaderKey::*;
        Some(match (self.mode, input) {
            (Mode::Normal, Char(key @ ('e' | 'E'))) => Explorer { left: *key == 'e' },
            (Mode::Normal, Char('d')) => CloseBuffer,
            (_, Char('y')) => ClipboardYank,
            (Mode::Normal, Char('l')) => Prefix(PickerPrefix::LazyGit),
            (_, Char('x')) => Prefix(PickerPrefix::CoverageLeader),
            (_, Char('n')) => Prefix(PickerPrefix::NestLeader),
            (_, Char(' ')) => Prefix(PickerPrefix::PiLeader),
            // Eat the rest of a retired chord without exposing its suffix
            // as a new edit (e.g. put, delete, or character find).
            (_, Char('p' | 'b' | 'g')) => Prefix(PickerPrefix::RetiredLeaderTail),
            (_, Char('t')) => Prefix(PickerPrefix::RetiredTreeLeader),
            (_, Char('m' | 'r')) => Ignore,
            _ => return None,
        })
    }

    fn normal(&mut self, input: Input) -> Option<Command> {
        use Command::*;
        use Input as K;
        if matches!(input, K::Escape | K::Control('c')) {
            self.cancel_pending();
            return if matches!(self.mode, Mode::Visual(_)) {
                Some(CancelSelection)
            } else {
                (input == K::Escape).then_some(ClearSearchHighlight)
            };
        }
        if self.mode == Mode::Normal && matches!(input, K::Control('/' | '_')) {
            self.cancel_pending();
            return Some(ToggleBottomTerminal);
        }
        let leader = self.leader_key(&input);
        self.pending_leader = false;
        if let Some(key) = leader {
            if matches!(key, LeaderKey::ClipboardYank) && self.mode == Mode::Normal {
                self.register = None;
                self.operator = Some((Operator::ClipboardYank, self.count.take()));
                return None;
            }
            self.cancel_pending();
            return match key {
                LeaderKey::Explorer { left } => Some(Pane(PaneCommand::ContextExplorer { left })),
                LeaderKey::CloseBuffer => Some(CloseBuffer { force: false }),
                LeaderKey::ClipboardYank => Some(ApplySelection {
                    operator: Operator::ClipboardYank,
                    register: None,
                }),
                LeaderKey::Prefix(prefix) => {
                    self.pending_picker = Some(prefix);
                    None
                }
                LeaderKey::Ignore => None,
            };
        }
        if let Some(prefix) = self.pending_picker.take() {
            return match (prefix, input) {
                (PickerPrefix::VisualSearch, K::Char('/')) => Some(SearchSelection),
                (PickerPrefix::Bookmark, K::Char('m')) => Some(BookmarkCurrent),
                (PickerPrefix::Bookmark, K::Char('q')) => Some(PickBookmarks),
                (PickerPrefix::Bookmark, K::Char('g')) => Some(ProjectTerminal),
                (PickerPrefix::Bookmark, K::Char(c)) => "asdf".find(c).map(VisitBookmark),
                (PickerPrefix::Search, K::Char('r')) if self.mode == Mode::Normal => {
                    Some(ResumePicker)
                }
                (PickerPrefix::Search, K::Char('"')) if self.mode == Mode::Normal => {
                    Some(PickRegisters)
                }
                (PickerPrefix::Search, K::Char('o')) if self.mode == Mode::Normal => {
                    Some(PickRecentFiles)
                }
                (PickerPrefix::Search, K::Char('p')) if self.mode == Mode::Normal => {
                    Some(PickProjects)
                }
                (PickerPrefix::Search, K::Char(key @ ('u' | 'U'))) => {
                    use crate::workspace::CoverageCommand;
                    Some(Pane(PaneCommand::Coverage(if key == 'u' {
                        CoverageCommand::Menu
                    } else {
                        CoverageCommand::Files
                    })))
                }
                (PickerPrefix::Search, K::Char('w')) if self.mode == Mode::Normal => Some(GrepWord),
                (PickerPrefix::Search, K::Char(key @ ('l' | 'W'))) if self.mode == Mode::Normal => {
                    Some(LiveGrep {
                        whole_word: key == 'W',
                    })
                }
                (PickerPrefix::Search, K::Char('f')) => Some(PickGitFiles { query: "" }),
                (PickerPrefix::Search, K::Char('F')) => Some(PickFilesystem),
                (PickerPrefix::Search, K::Char('d')) => Some(PickDiagnostics),
                (PickerPrefix::Search, K::Char('k')) => Some(PickKeybindings),
                (PickerPrefix::Search, K::Char('h')) if self.mode == Mode::Normal => {
                    Some(PickMarkdownHeadings)
                }
                (PickerPrefix::Search, K::Char('q')) => Some(PickQuickfix),
                (PickerPrefix::RetiredTreeLeader, K::Char('s')) => {
                    self.pending_picker = Some(PickerPrefix::RetiredLeaderTail);
                    None
                }
                (PickerPrefix::Swap, K::Char(c @ ('p' | 'P' | 'f' | 'F'))) => {
                    if self.count.take().unwrap_or(1) > 1 {
                        Some(Message("Swap takes no count".into()))
                    } else {
                        Some(SwapStructure {
                            function: matches!(c, 'f' | 'F'),
                            backward: c.is_ascii_uppercase(),
                        })
                    }
                }
                (PickerPrefix::Swap, _) => {
                    self.cancel_pending();
                    None
                }
                (PickerPrefix::Search, K::Char('g')) => {
                    self.pending_picker = Some(PickerPrefix::Git);
                    None
                }
                (PickerPrefix::Git, K::Char('c')) => Some(PickChangedFiles),
                (PickerPrefix::Git, K::Char('b')) => Some(PickBranches),
                (PickerPrefix::CoverageLeader, K::Char(key)) => {
                    use crate::workspace::CoverageCommand;
                    let command = match key {
                        'v' | 'u' => CoverageCommand::Mark(key == 'v'),
                        's' if self.mode == Mode::Normal => CoverageCommand::ToggleShading,
                        'p' if self.mode == Mode::Normal => CoverageCommand::Pause,
                        'e' if self.mode == Mode::Normal => CoverageCommand::Exclude,
                        'r' if self.mode == Mode::Normal => CoverageCommand::Refresh,
                        _ => return None,
                    };
                    Some(Pane(PaneCommand::Coverage(command)))
                }
                (PickerPrefix::LazyGit, K::Char('g')) => Some(LazyGit),
                (PickerPrefix::NestLeader, K::Char('b')) if self.mode == Mode::Normal => {
                    Some(Pane(PaneCommand::Nest(panes::NestCommand::Branches)))
                }
                (PickerPrefix::NestLeader, K::Char('f')) if self.mode == Mode::Normal => {
                    Some(Pane(PaneCommand::Nest(panes::NestCommand::Fork)))
                }
                (PickerPrefix::NestLeader, K::Char(key @ ('a' | 'f')))
                    if matches!(self.mode, Mode::Visual(_)) =>
                {
                    Some(Pane(PaneCommand::Nest(panes::NestCommand::Annotate {
                        fork: key == 'f',
                    })))
                }
                (PickerPrefix::PiLeader, K::Char('a')) if matches!(self.mode, Mode::Visual(_)) => {
                    Some(Pane(PaneCommand::Pi(panes::PiCommand::Annotate)))
                }
                (PickerPrefix::PiLeader, K::Char(key)) if self.mode == Mode::Normal => {
                    use panes::PiCommand::*;
                    let action = match key {
                        'p' => Open(None),
                        'i' => Prompt,
                        '/' => Commands,
                        't' => Tools,
                        'T' => ToggleThinking,
                        'f' => Find,
                        'm' => Model,
                        'M' => CycleModel,
                        'h' => Thinking,
                        'H' => CycleThinking,
                        'n' => New,
                        'N' => Rename,
                        's' => Sessions,
                        'S' => SessionInfo,
                        'q' => Question,
                        'u' => Queue,
                        'a' => Abort,
                        'c' => Close,
                        'C' => Compact(String::new()),
                        'z' => Stash,
                        'v' => PasteImage,
                        'o' => ChooseImage,
                        'B' => History(panes::PiHistoryAction::Open),
                        _ => return None,
                    };
                    Some(Pane(PaneCommand::Pi(action)))
                }
                (PickerPrefix::FileType, K::Char('o')) => Some(PickTodos),
                (PickerPrefix::Search, K::Char(key @ ('/' | '?'))) => Some(OpenPrompt {
                    prefix: if key == '?' { '+' } else { '*' },
                    count: 1,
                }),
                (PickerPrefix::Search, K::Char(' ')) => Some(PickDocuments),
                (PickerPrefix::Search, K::Char('t')) => {
                    self.pending_picker = Some(PickerPrefix::FileType);
                    None
                }
                (PickerPrefix::FileType, K::Char('p')) => Some(PickGitFiles {
                    query: "!tests .py",
                }),
                (PickerPrefix::FileType, K::Char('P')) => Some(PickGitFiles { query: "tests .py" }),
                (PickerPrefix::FileType, K::Char('l')) => Some(PickGitFiles { query: ".lua" }),
                _ => None,
            };
        }
        if self.pending_scroll {
            let line = self.count.map(|count| count - 1);
            self.cancel_pending();
            let position = match input {
                K::Char('=') => return Some(SpellSuggestions),
                K::Char('g') => return Some(AddSpelling),
                K::Char('t') | K::Enter => ScrollPosition::Top,
                K::Char('z' | '.') => ScrollPosition::Center,
                K::Char('b' | '-') => ScrollPosition::Bottom,
                _ => {
                    return Some(Message(
                        "Use zt, zz, or zb to position the cursor line".into(),
                    ));
                }
            };
            return Some(ScrollTo {
                position,
                line,
                first_nonblank: matches!(input, K::Enter | K::Char('.' | '-')),
            });
        }
        if let Some(before) = self.pending_pane {
            if let K::Char(digit @ '0'..='9') = input {
                self.push_count_digit(digit);
                return None;
            }
            let combined = before.max(1).saturating_mul(self.count.unwrap_or(1).max(1));
            let number = (before != 0 || self.count.is_some()).then_some(combined);
            self.cancel_pending();
            if combined > MAX_COUNT {
                return Some(Pane(PaneCommand::RejectedCount));
            }
            let count = combined;
            let key = match input {
                K::Char(key) | K::Control(key) => key,
                K::Left | K::Backspace => 'h',
                K::Right => 'l',
                K::Up => 'k',
                K::Down => 'j',
                _ => return None,
            };
            return Some(Pane(match key {
                's' | 'S' => PaneCommand::Split(Axis::Rows),
                'v' => PaneCommand::Split(Axis::Columns),
                'h' => PaneCommand::Focus(Direction::Left, count),
                'j' => PaneCommand::Focus(Direction::Down, count),
                'k' => PaneCommand::Focus(Direction::Up, count),
                'l' => PaneCommand::Focus(Direction::Right, count),
                'w' | 'W' => PaneCommand::Cycle {
                    backward: key == 'W',
                    number,
                },
                't' | 'b' => PaneCommand::Edge { last: key == 'b' },
                'H' | 'J' | 'K' | 'L' => PaneCommand::MoveToEdge(match key {
                    'H' => Direction::Left,
                    'J' => Direction::Down,
                    'K' => Direction::Up,
                    _ => Direction::Right,
                }),
                'p' => PaneCommand::Previous,
                'c' => PaneCommand::Close,
                'q' => return Some(Quit { force: false }),
                'o' => PaneCommand::Only,
                '=' => PaneCommand::Equalize,
                '+' | '-' => PaneCommand::Resize {
                    axis: Axis::Rows,
                    grow: key == '+',
                    count,
                },
                '>' | '<' => PaneCommand::Resize {
                    axis: Axis::Columns,
                    grow: key == '>',
                    count,
                },
                '_' | '|' => PaneCommand::SetSize {
                    axis: if key == '_' {
                        Axis::Rows
                    } else {
                        Axis::Columns
                    },
                    size: number,
                },
                _ => return Some(Message("Unknown Ctrl-w command".into())),
            }));
        }
        if self.pending_replace {
            let count = self.count.unwrap_or(1);
            self.cancel_pending();
            let text = match input {
                K::Char(ch) => ch.to_string(),
                K::Enter => "\n".into(),
                K::Tab => "\t".into(),
                K::Paste(text) if text.len() <= MAX_REPLACEMENT_BYTES => text,
                K::Paste(_) => return Some(Message(REPLACEMENT_PASTE_HINT.into())),
                _ => return Some(Message("Use one key or paste one grapheme".into())),
            };
            return Some(ReplaceGrapheme { text, count });
        }
        if let Some((backward, till)) = self.pending_find.take() {
            if let K::Char(needle) = input {
                self.last_find = Some((needle, backward, till));
                return Some(self.motion(Motion::Find {
                    needle,
                    backward,
                    till,
                    skip_adjacent: false,
                }));
            }
            self.cancel_pending();
            return None;
        }
        if let Some(extra) = self.pending_extra.take() {
            let K::Char(c) = input else {
                self.cancel_pending();
                return None;
            };
            let count = self.count.unwrap_or(1);
            self.cancel_pending();
            return match extra {
                PendingExtra::Quit => (c == 'Q').then_some(Quit { force: true }),
                PendingExtra::Lookup => match c {
                    'r' => Some(Lookup(LookupKind::References)),
                    'i' => Some(Lookup(LookupKind::Implementations)),
                    's' => Some(Lookup(LookupKind::Symbols)),
                    'n' => Some(RenameSymbol),
                    'a' => Some(QuickFixes),
                    _ => None,
                },
                PendingExtra::WindowOption(enabled) => match c {
                    's' => Some(SpellCheck(enabled)),
                    'w' => Some(SoftWrap(enabled)),
                    _ => None,
                },
                PendingExtra::Shift(right) => {
                    if c == 'p' {
                        Some(ShiftLastChange(right))
                    } else {
                        (c == if right { '>' } else { '<' }).then_some(ShiftIndent { right, count })
                    }
                }
                PendingExtra::Comment => match c {
                    'c' => Some(ToggleComment(count)),
                    'o' | 'O' => Some(OpenComment {
                        above: c == 'O',
                        count,
                    }),
                    _ => Some(Message(
                        "Use gcc to toggle or gco/gcO to start a comment".into(),
                    )),
                },
                _ if extras::pair(c).is_none() => Some(Message(
                    "Use a bracket or quote as a surround delimiter".into(),
                )),
                PendingExtra::SurroundAdd
                | PendingExtra::SurroundDelete
                | PendingExtra::SurroundReplace(_)
                    if count > 1 =>
                {
                    Some(Message("Counts are not supported for gs, ds, or cs".into()))
                }
                PendingExtra::SurroundAdd => Some(Surround {
                    old: None,
                    new: Some(c),
                }),
                PendingExtra::SurroundDelete => Some(Surround {
                    old: Some(c),
                    new: None,
                }),
                PendingExtra::SurroundChange => {
                    self.count = Some(count);
                    self.pending_extra = Some(PendingExtra::SurroundReplace(c));
                    None
                }
                PendingExtra::SurroundReplace(old) => Some(Surround {
                    old: Some(old),
                    new: Some(c),
                }),
                PendingExtra::RejectedSurroundDelimiter => Some(self.reject_count()),
                PendingExtra::SurroundTarget(target, count) => Some(Operate {
                    operator: Operator::Surround(c),
                    target,
                    count,
                    register: None,
                }),
            };
        }
        if let Some(record) = self.pending_macro.take() {
            let count = self.count.unwrap_or(1);
            self.cancel_pending();
            return Some(match input {
                K::Char(name) if record && name.is_ascii_alphabetic() => RecordMacro(Some(name)),
                K::Char(':') if !record && self.mode == Mode::Normal => {
                    if count == 1 {
                        RepeatEx
                    } else {
                        Message("@: takes no count".into())
                    }
                }
                K::Char(name) if !record && (name.is_ascii_alphabetic() || name == '@') => {
                    PlayMacro { name, count }
                }
                _ => Message("Use a letter for a macro slot, or @@ to replay the last slot".into()),
            });
        }
        if let Some(around) = self.pending_object.take() {
            let count = self.count.take().unwrap_or(1);
            let operator = self.operator.take();
            let register = self.register.take();
            let Some(object) = (match input {
                K::Char(c) => TextObject::parse(c, around),
                _ => None,
            }) else {
                return Some(Message("Unsupported text object".into()));
            };
            return Some(if let Some((operator, prefix)) = operator {
                let count = count.saturating_mul(prefix.unwrap_or(1));
                self.operation(operator, Target::Object(object), count, register)
            } else {
                SelectObject { object, count }
            });
        }
        if self.pending_register {
            self.pending_register = false;
            if let K::Char(name) = input
                && let Some(name) = RegisterName::parse(name)
            {
                self.register = Some(name);
                return None;
            }
            self.cancel_pending();
            return Some(Message(
                "Unsupported register (use letters, digits, +, -, _, or the unnamed register)"
                    .into(),
            ));
        }
        if !self.pending_g && self.operator.is_none() && input == K::Char('"') {
            self.pending_register = true;
            return None;
        }
        if self.pending_g {
            self.pending_g = false;
            let motion = match input {
                K::Char('g') => Some(Motion::FirstLine),
                K::Char('_') => Some(Motion::LastNonBlank),
                K::Char(key @ ('e' | 'E')) => Some(Motion::PreviousWordEnd { big: key == 'E' }),
                _ => None,
            };
            if let Some(motion) = motion {
                return Some(self.motion(motion));
            }
            if self.operator.is_none() {
                let register = self.register;
                let count = self.count.unwrap_or(1);
                let command = match (self.mode, &input) {
                    (Mode::Normal, K::Char(key @ ('t' | 'T'))) => {
                        Some(Pane(PaneCommand::SwitchTab {
                            backward: *key == 'T',
                            count: self.count,
                        }))
                    }
                    (Mode::Normal, K::Char(key @ ('f' | 'F'))) => {
                        Some(Pane(PaneCommand::FollowFile {
                            with_line: *key == 'F',
                            count,
                        }))
                    }
                    (Mode::Normal, K::Char('d')) => Some(Lookup(LookupKind::Definition)),
                    (Mode::Normal, K::Char('D')) => {
                        Some(Pane(PaneCommand::GitDiff(panes::GitDiffOptions::new(true))))
                    }
                    (Mode::Normal, K::Char('A')) => Some(GitStageProject),
                    (Mode::Normal, K::Char('m')) => Some(Pane(PaneCommand::ToggleRenderedMarkdown)),
                    (Mode::Normal, K::Char('q')) => Some(FormatDocument),
                    (Mode::Normal, K::Char(';')) => Some(DiagnosticDetails),
                    (Mode::Normal, K::Char('/')) => Some(GitPreview),
                    (Mode::Normal, K::Char('.')) => Some(GitStage),
                    (Mode::Normal, K::Char('>')) => Some(GitStageAll),
                    (Mode::Normal, K::Char(',')) => Some(GitReset),
                    (Mode::Normal, K::Char('<')) => Some(GitResetAll),
                    (Mode::Normal, K::Char(key @ ('l' | 'L'))) => {
                        Some(GitBlame { full: *key == 'L' })
                    }
                    (Mode::Normal, K::Char('r')) => {
                        self.cancel_pending();
                        self.pending_extra = Some(PendingExtra::Lookup);
                        return None;
                    }
                    (_, K::Char('J')) => Some(JoinLines {
                        count: count.max(2),
                        literal: true,
                    }),
                    (Mode::Normal, K::Char(key @ ('p' | 'P'))) => Some(Put {
                        before: *key == 'P',
                        leave_after: true,
                        count,
                        register,
                    }),
                    (Mode::Visual(_), K::Control(key @ ('a' | 'x'))) => Some(AdjustNumber {
                        subtract: *key == 'x',
                        progressive: true,
                        count,
                        shape: None,
                    }),
                    _ => None,
                };
                if command.is_some() {
                    self.cancel_pending();
                    return command;
                }
            }
            if self.operator.is_none() && input == K::Char('c') {
                if matches!(self.mode, Mode::Visual(_)) {
                    self.cancel_pending();
                    return Some(ToggleComment(1));
                }
                self.pending_extra = Some(PendingExtra::Comment);
                return None;
            }
            if self.operator.is_none() && input == K::Char('s') {
                let count = self.count;
                self.cancel_pending();
                self.count = count;
                self.pending_extra = Some(PendingExtra::SurroundAdd);
                return None;
            }
            let reselect = input == K::Char('v') && self.operator.is_none() && self.count.is_none();
            self.cancel_pending();
            return reselect.then_some(Reselect);
        }
        if let Some(backward) = self.pending_diagnostic_jump.take() {
            if let K::Char(c @ ('m' | 'M')) = input {
                return Some(self.motion(Motion::FunctionBoundary {
                    backward,
                    end: c == 'M',
                }));
            }
            let count = self.count.unwrap_or(1).max(1);
            let normal = self.mode == Mode::Normal && self.operator.is_none();
            self.cancel_pending();
            if !normal {
                return None;
            }
            return match input {
                K::Char('d') => Some(DiagnosticJump { backward, count }),
                K::Char('c') => Some(GitJump { backward, count }),
                K::Char('f') => Some(DiffFileJump { backward, count }),
                K::Char('u') => Some(Pane(PaneCommand::Coverage(
                    crate::workspace::CoverageCommand::Jump { backward },
                ))),
                K::Char('b') => Some(Pane(PaneCommand::SwitchDocument { backward, count })),
                K::Char('q') => Some(QuickfixJump { backward, count }),
                K::Char('Q') => Some(QuickfixEdge { last: !backward }),
                K::Char('o') => {
                    self.pending_extra = Some(PendingExtra::WindowOption(Some(!backward)));
                    None
                }
                K::Char(' ') => Some(BlankLine {
                    above: backward,
                    count,
                }),
                K::Char('t') => Some(TodoJump { backward, count }),
                K::Char(key @ ('p' | 'a' | 'e')) => Some(PiJump {
                    kind: match key {
                        'p' => PiJumpKind::Prompt,
                        'a' => PiJumpKind::Reply,
                        _ => PiJumpKind::Error,
                    },
                    backward,
                    count,
                }),
                K::Char(key @ ('[' | ']')) if (key == '[') == backward => Some(HeadingJump {
                    backward,
                    count,
                    level: None,
                }),
                K::Char(level @ '1'..='6') => Some(HeadingJump {
                    backward,
                    count,
                    level: Some(level as u8 - b'0'),
                }),
                K::Char(key @ ('i' | 'v')) => Some(MediaJump {
                    backward,
                    count,
                    video: key == 'v',
                }),
                _ => None,
            };
        }
        if let K::Char(key @ ('[' | ']')) = input {
            self.pending_diagnostic_jump = Some(key == '[');
            return None;
        }
        if self.mode == Mode::Normal
            && self.operator == Some((Operator::Yank, None))
            && self.register.is_none()
            && self.count.is_none()
            && matches!(input, K::Char('o' | '!'))
        {
            self.cancel_pending();
            if input == K::Char('!') {
                return Some(ShowCwd);
            }
            self.pending_extra = Some(PendingExtra::WindowOption(None));
            return None;
        }
        if let K::Char(c @ '0'..='9') = input
            && (c != '0' || self.count.is_some())
        {
            self.push_count_digit(c);
            return None;
        }
        if (self.operator.is_some() || matches!(self.mode, Mode::Visual(_)))
            && let K::Char(key @ ('n' | 'r')) = input
        {
            let object = TextObject {
                kind: if key == 'n' {
                    ObjectKind::NearEnd
                } else {
                    ObjectKind::RestOfParagraph
                },
                around: false,
            };
            let count = self.count.unwrap_or(1);
            let operator = self.operator;
            let register = self.register;
            self.cancel_pending();
            return Some(if let Some((operator, prefix)) = operator {
                let count = count.saturating_mul(prefix.unwrap_or(1));
                self.operation(operator, Target::Object(object), count, register)
            } else {
                SelectObject { object, count }
            });
        }
        if (self.operator.is_some() || matches!(self.mode, Mode::Visual(_)))
            && matches!(input, K::Char('i' | 'a'))
        {
            self.pending_object = Some(input == K::Char('a'));
            return None;
        }
        if matches!(input, K::Char('f' | 'F' | 't' | 'T')) {
            self.pending_find = Some((
                matches!(input, K::Char('F' | 'T')),
                matches!(input, K::Char('t' | 'T')),
            ));
            return None;
        }
        if matches!(input, K::Char(';' | ',')) {
            if let Some((needle, backward, till)) = self.last_find {
                return Some(self.motion(Motion::Find {
                    needle,
                    backward: backward ^ (input == K::Char(',')),
                    till,
                    skip_adjacent: till,
                }));
            }
            self.cancel_pending();
            return Some(Message("No character find to repeat".into()));
        }
        let motion = match input {
            K::Char('h') | K::Left => Some(Motion::Left),
            K::Char('l') | K::Right => Some(Motion::Right),
            // Standalone j/k follow wraps; operator targets and arrows stay logical.
            K::Char('j') if self.operator.is_none() => Some(Motion::ScreenDown),
            K::Char('k') if self.operator.is_none() => Some(Motion::ScreenUp),
            K::Char('j') | K::Down => Some(Motion::Down),
            K::Char('k') | K::Up => Some(Motion::Up),
            K::Char('0') | K::Home => Some(Motion::LineStart),
            K::Char('^') => Some(Motion::FirstNonBlank),
            K::Char('+') => Some(Motion::FirstNonBlankLine(LineStep::Down)),
            K::Char('-') => Some(Motion::FirstNonBlankLine(LineStep::Up)),
            K::Char('_') => Some(Motion::FirstNonBlankLine(LineStep::Current)),
            K::Char('$') | K::End => Some(Motion::LineEnd),
            K::Char('%') => Some(Motion::MatchBracket),
            K::Char('H') => Some(Motion::ScreenLine(ScrollPosition::Top)),
            K::Char('M') => Some(Motion::ScreenLine(ScrollPosition::Center)),
            K::Char('L') => Some(Motion::ScreenLine(ScrollPosition::Bottom)),
            K::Char('G') => Some(Motion::LastLine),
            K::Char('w') => Some(Motion::WordForward),
            K::Char('b') => Some(Motion::WordBackward),
            K::Char('e') => Some(Motion::WordEnd),
            K::Char('W') => Some(Motion::BigWordForward),
            K::Char('B') => Some(Motion::BigWordBackward),
            K::Char('E') => Some(Motion::BigWordEnd),
            K::Char(brace @ ('{' | '}')) => Some(Motion::Paragraph {
                backward: brace == '{',
            }),
            _ => None,
        };
        if let Some(motion) = motion {
            return Some(self.motion(motion));
        }
        if input == K::Char('g') {
            self.pending_g = true;
            return None;
        }
        if self.operator.is_none()
            && let K::Control(key @ ('d' | 'u' | 'f' | 'b')) = input
        {
            let count = self.count;
            self.cancel_pending();
            return Some(ScrollPage {
                down: matches!(key, 'd' | 'f'),
                size: if matches!(key, 'd' | 'u') {
                    PageSize::Half
                } else {
                    PageSize::Full
                },
                count,
            });
        }
        if self.operator.is_none() && input == K::Char('z') {
            self.pending_scroll = true;
            return None;
        }
        if self.operator.is_none() && self.recording && input == K::Char('q') {
            self.cancel_pending();
            return Some(RecordMacro(None));
        }
        if input == K::Char('s')
            && self.mode == Mode::Normal
            && self
                .operator
                .is_some_and(|(operator, _)| operator == Operator::Yank)
        {
            if !self.surround_target {
                self.surround_target = true;
                return None;
            }
            let prefix = self
                .operator
                .take()
                .and_then(|(_, count)| count)
                .unwrap_or(1);
            let count = prefix.saturating_mul(self.count.take().unwrap_or(1));
            return Some(if count > MAX_COUNT {
                self.reject_count()
            } else {
                Operate {
                    operator: Operator::Yank,
                    target: Target::Lines,
                    count,
                    register: None,
                }
            });
        }
        if self.surround_target && input == K::Char('y') {
            self.cancel_pending();
            return None;
        }
        if input == K::Char('s')
            && let Some((operator @ (Operator::Delete | Operator::Change), prefix)) = self.operator
        {
            let count = prefix.unwrap_or(1).saturating_mul(self.count.unwrap_or(1));
            self.cancel_pending();
            self.count = Some(count);
            self.pending_extra = Some(if operator == Operator::Delete {
                PendingExtra::SurroundDelete
            } else {
                PendingExtra::SurroundChange
            });
            return None;
        }
        if input == K::Enter && self.mode == Mode::Normal && self.operator.is_none() {
            self.cancel_pending();
            return Some(ToggleMarkdownVideo);
        }
        if input == K::Char(' ') && self.operator.is_none() {
            self.pending_leader = true;
            return None;
        }
        if input == K::Char('S') && self.mode == Mode::Normal && self.operator.is_none() {
            self.pending_picker = Some(PickerPrefix::Swap);
            return None;
        }
        if matches!(self.mode, Mode::Visual(_)) {
            if input == K::Char('/') {
                self.cancel_pending();
                self.pending_picker = Some(PickerPrefix::VisualSearch);
                return None;
            }
            if input == K::Char('S') {
                self.cancel_pending();
                self.pending_extra = Some(PendingExtra::SurroundAdd);
                return None;
            }
            let register = self.register.take();
            let count = self.count.take().unwrap_or(1);
            return Some(match input {
                K::Char(':') => OpenPrompt {
                    prefix: ':',
                    count: 1,
                },
                K::Char('v') => ToggleVisual(SelectionKind::Characterwise),
                K::Char('V') => ToggleVisual(SelectionKind::Linewise),
                K::Control('v') => ToggleVisual(SelectionKind::Blockwise),
                K::Char('o') => SwapSelectionEnds,
                K::Char('I' | 'A') if self.mode == Mode::Visual(SelectionKind::Blockwise) => {
                    EnterBlockInsert {
                        append: input == K::Char('A'),
                        shape: None,
                        count: 1,
                    }
                }
                K::Char('>' | '<') => ShiftIndent {
                    right: input == K::Char('>'),
                    count: 1,
                },
                K::Char('J') => JoinLines {
                    count: 2,
                    literal: false,
                },
                K::Control(key @ ('a' | 'x')) => AdjustNumber {
                    subtract: key == 'x',
                    progressive: false,
                    count,
                    shape: None,
                },
                K::Char('p' | 'P') => VisualPut {
                    preserve: input == K::Char('P'),
                    count,
                    register,
                },
                K::Char('d' | 'x') | K::Delete => ApplySelection {
                    operator: Operator::Delete,
                    register,
                },
                K::Char('c') => ApplySelection {
                    operator: Operator::Change,
                    register,
                },
                K::Char('y') => ApplySelection {
                    operator: Operator::Yank,
                    register,
                },
                _ => Message(
                    "Visual mode: use motions, d/c/y, v/V, o, or Escape (unsupported action)"
                        .into(),
                ),
            });
        }
        if matches!(input, K::Char('d' | 'c' | 'y')) {
            let operator = match input {
                K::Char('y')
                    if self
                        .operator
                        .is_some_and(|(operator, _)| operator == Operator::ClipboardYank) =>
                {
                    Operator::ClipboardYank
                }
                K::Char('d') => Operator::Delete,
                K::Char('c') => Operator::Change,
                _ => Operator::Yank,
            };
            let count = self.count.take();
            if let Some((pending, prefix)) = self.operator.take() {
                if pending != operator {
                    self.cancel_pending();
                    return None;
                }
                let register = self.register.take();
                let count = prefix.unwrap_or(1).saturating_mul(count.unwrap_or(1));
                return Some(self.operation(operator, Target::Lines, count, register));
            }
            self.operator = Some((operator, count));
            return None;
        }
        if self.operator.take().is_some() {
            self.cancel_pending();
            return None;
        }
        if input == K::Control('w') {
            self.pending_pane = Some(self.count.take().unwrap_or(0));
            return None;
        }
        if let K::Control(key @ ('h' | 'j' | 'k' | 'l')) = input {
            let count = self.count.take().unwrap_or(1);
            return Some(Pane(PaneCommand::Focus(
                match key {
                    'h' => Direction::Left,
                    'j' => Direction::Down,
                    'k' => Direction::Up,
                    _ => Direction::Right,
                },
                count,
            )));
        }
        if input == K::Char('r') {
            self.pending_replace = true;
            return None;
        }
        if matches!(input, K::Char('>' | '<')) {
            self.pending_extra = Some(PendingExtra::Shift(input == K::Char('>')));
            return None;
        }
        if matches!(input, K::Char('q' | '@')) {
            self.pending_macro = Some(input == K::Char('q'));
            return None;
        }
        let count = self.count.take();
        let register = self.register.take();
        let command = match input {
            K::Control('6' | '^') => Pane(PaneCommand::AlternateDocument),
            K::Control('t') => DefinitionBack,
            K::Control(key @ ('n' | 'p')) => Lookup(LookupKind::Occurrences {
                backward: key == 'p',
                count: count.unwrap_or(1),
            }),
            K::Char('K') => Lookup(LookupKind::Hover),
            K::Control(key @ ('o' | 'i')) => {
                return Some(TraverseJumps {
                    backward: key == 'o',
                    count: count.unwrap_or(1),
                });
            }
            K::Char('m') => {
                self.pending_picker = Some(PickerPrefix::Bookmark);
                return None;
            }
            K::Char('s') => {
                self.pending_picker = Some(PickerPrefix::Search);
                return None;
            }
            K::Char('v' | 'V') | K::Control('v') => ToggleVisual(match input {
                K::Char('v') => SelectionKind::Characterwise,
                K::Char('V') => SelectionKind::Linewise,
                _ => SelectionKind::Blockwise,
            }),
            K::Char('i' | 'a' | 'I' | 'A' | 'o' | 'O') => {
                let placement = match input {
                    K::Char('i') => Placement::Here,
                    K::Char('a') => Placement::After,
                    K::Char('I') => Placement::LineStart,
                    K::Char('A') => Placement::LineEnd,
                    K::Char('o') => Placement::Below,
                    _ => Placement::Above,
                };
                return Some(if let Some(count @ 2..) = count {
                    CountedInsert { placement, count }
                } else {
                    EnterInsert(placement)
                });
            }
            K::Char('x') | K::Delete if register.is_some() => {
                return Some(Operate {
                    operator: Operator::Delete,
                    target: Target::Motion(Motion::Right),
                    count: count.unwrap_or(1),
                    register,
                });
            }
            K::Char('x') | K::Delete => Delete,
            K::Char('X') => {
                return Some(Operate {
                    operator: Operator::Delete,
                    target: Target::Motion(Motion::Left),
                    count: count.unwrap_or(1),
                    register,
                });
            }
            K::Char('p' | 'P') => {
                return Some(Put {
                    before: input == K::Char('P'),
                    leave_after: false,
                    count: count.unwrap_or(1),
                    register,
                });
            }
            K::Char('D' | 'C' | 'Y') => {
                return Some(Operate {
                    operator: match input {
                        K::Char('D') => Operator::Delete,
                        K::Char('C') => Operator::Change,
                        _ => Operator::Yank,
                    },
                    target: if input == K::Char('Y') {
                        Target::Lines
                    } else {
                        Target::Motion(Motion::LineEnd)
                    },
                    count: count.unwrap_or(1),
                    register,
                });
            }
            K::Char('J') => {
                return Some(JoinLines {
                    count: count.unwrap_or(2).max(2),
                    literal: false,
                });
            }
            K::Control(key @ ('a' | 'x')) => {
                return Some(AdjustNumber {
                    subtract: key == 'x',
                    progressive: false,
                    count: count.unwrap_or(1),
                    shape: None,
                });
            }
            K::Char(key @ ('*' | '#')) => {
                return Some(SearchWord {
                    backward: key == '#',
                    count: count.unwrap_or(1),
                });
            }
            K::Char('u') => Undo,
            K::Control('r') => Redo,
            K::Char('.') => return Some(Repeat(count)),
            K::Char('Q') => Quit { force: false },
            K::Char('Z') if self.mode == Mode::Normal => {
                self.pending_extra = Some(PendingExtra::Quit);
                return None;
            }
            K::Char('n' | 'N') => {
                return Some(RepeatSearch {
                    reverse: input == K::Char('N'),
                    count: count.unwrap_or(1),
                });
            }
            K::Char(prefix @ (':' | '/' | '?')) => {
                return Some(OpenPrompt {
                    prefix,
                    count: count.unwrap_or(1),
                });
            }
            K::Paste(_) => Message("Enter insert mode before pasting".into()),
            _ => return None,
        };
        Some(Self::counted(command, count.unwrap_or(1)))
    }
}
