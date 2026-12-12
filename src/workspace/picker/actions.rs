//! Source capabilities are independent of whether the current result is ready.
//! Single-key actions use typed input; the modal parser still owns sequences.
use super::{Context, Input, LookupKind, Picker, Source};
use crate::{
    editing::Mode,
    workspace::{coverage::menu::List, keybindings::Keymap},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Previous,
    Next,
    Accept,
    SplitBelow,
    SplitRight,
    FocusWindow,
    InsertPath,
    Mark,
    ReviewMarks,
    ClearMarks,
    Pin,
    CycleFilter,
    QueryEnd,
    Close,
    Help,
    ToggleScope,
    Example,
    EditSearch,
    SearchCase,
    SearchDisk,
    UseFilesystem,
    TogglePiSessionScope,
    RefreshPiCommands,
    TogglePiReplies,
    Remove,
    ClearRegister,
    MoveBookmarkDown,
    MoveBookmarkUp,
    PauseExploration,
    ResetExploration,
    DeleteExploration,
}

use Action::*;

impl Action {
    pub(super) fn accepts_result(self) -> bool {
        matches!(self, Accept | SplitBelow | SplitRight | FocusWindow)
    }

    pub(super) fn needs_results(self) -> bool {
        self.accepts_result()
            || matches!(
                self,
                Previous
                    | Next
                    | Mark
                    | InsertPath
                    | Pin
                    | Remove
                    | ClearRegister
                    | MoveBookmarkDown
                    | MoveBookmarkUp
                    | ResetExploration
                    | DeleteExploration
            )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Key {
    Run(Action),
    Query,
    Unavailable,
}

impl Key {
    pub(super) fn action(self) -> Option<Action> {
        match self {
            Self::Run(action) => Some(action),
            Self::Query | Self::Unavailable => None,
        }
    }
}

#[derive(Clone, Copy)]
pub(in crate::workspace) struct Actions {
    source: Source,
    offer_filesystem: bool,
}

impl Actions {
    fn new(source: Source, offer_filesystem: bool) -> Self {
        Self {
            source,
            offer_filesystem,
        }
    }

    pub(super) fn supports(self, action: Action) -> bool {
        match action {
            Previous | Next | Close | QueryEnd => true,
            Accept => self.source != Source::Keybindings,
            Help => !matches!(self.source, Source::Keybindings | Source::PiQuestion),
            Example | ToggleScope => self.source == Source::Keybindings,
            CycleFilter => !matches!(self.source, Source::LiveGrep | Source::Exploration(_)),
            // These sources accept file or location targets, including the contents
            // of an already pinned Quickfix list. Quickfix cannot pin itself.
            SplitBelow | SplitRight | Mark | ReviewMarks | ClearMarks | Pin => match self.source {
                Source::Git
                | Source::Filesystem
                | Source::ChangedFiles
                | Source::Diagnostics
                | Source::Todos
                | Source::Documents
                | Source::Recent
                | Source::Bookmarks
                | Source::Grep
                | Source::LiveGrep
                | Source::Lookup(_) => true,
                Source::Quickfix => action != Pin,
                Source::Branches
                | Source::PiModels
                | Source::PiThinking
                | Source::PiSessions
                | Source::PiCommands
                | Source::PiConversation
                | Source::PiQuestion
                | Source::NestSessions
                | Source::NestBranches
                | Source::NestFork
                | Source::Keybindings
                | Source::Registers
                | Source::Projects
                | Source::MarkdownHeadings
                | Source::Exploration(_) => false,
            },
            FocusWindow => self.source == Source::Documents,
            InsertPath => self.source.offers_path_insertion(),
            Remove => matches!(self.source, Source::Bookmarks | Source::Quickfix),
            ClearRegister => self.source == Source::Registers,
            MoveBookmarkDown | MoveBookmarkUp => self.source == Source::Bookmarks,
            EditSearch => self.source == Source::Grep,
            SearchCase => matches!(self.source, Source::Grep | Source::LiveGrep),
            SearchDisk => matches!(self.source, Source::Grep | Source::LiveGrep | Source::Todos),
            UseFilesystem => self.offer_filesystem,
            TogglePiSessionScope => self.source == Source::PiSessions,
            RefreshPiCommands => self.source == Source::PiCommands,
            TogglePiReplies => self.source == Source::PiConversation,
            PauseExploration | ResetExploration | DeleteExploration => {
                self.source == Source::Exploration(List::Sets)
            }
        }
    }

    pub(in crate::workspace) fn context(self) -> Context {
        match self.source {
            Source::Grep => Context::SearchResults,
            Source::LiveGrep => Context::LiveGrep,
            Source::Todos => Context::Todos,
            Source::Bookmarks => Context::Bookmarks,
            Source::Quickfix => Context::Quickfix,
            Source::Registers => Context::Registers,
            Source::Documents => Context::Buffers,
            Source::Branches => Context::Branches,
            Source::Projects => Context::Projects,
            Source::MarkdownHeadings => Context::MarkdownHeadings,
            Source::Keybindings => Context::Keymaps,
            Source::PiModels => Context::PiModels,
            Source::PiThinking => Context::PiThinking,
            Source::PiSessions => Context::PiSessions,
            Source::PiCommands => Context::PiCommands,
            Source::PiConversation => Context::PiConversation,
            Source::NestSessions => Context::NestSessions,
            Source::NestBranches => Context::NestBranches,
            Source::NestFork => Context::NestFork,
            Source::Exploration(List::Sets) => Context::Explorations,
            Source::Exploration(List::Files { exclude: true, .. }) => Context::ExplorationExclude,
            Source::Exploration(List::Files { exclude: false, .. }) => Context::ExplorationFiles,
            _ => Context::Picker,
        }
    }

    fn accepts_escape_immediately(self) -> bool {
        matches!(self.source, Source::Lookup(kind) if kind != LookupKind::Definition)
            || matches!(
                self.source,
                Source::PiQuestion | Source::NestSessions | Source::NestBranches | Source::NestFork
            )
    }

    fn bindings(self) -> impl Iterator<Item = &'static Binding> {
        BINDINGS
            .iter()
            .filter(move |binding| self.supports(binding.action))
    }

    fn mode_for(self, binding: &Binding) -> KeyMode {
        if binding.input == Some(Input::Escape) && self.accepts_escape_immediately() {
            KeyMode::All
        } else {
            binding.mode
        }
    }

    fn for_input(self, input: &Input, mode: Mode) -> Key {
        let mut fallback = Key::Query;
        for binding in BINDINGS.iter().filter(|binding| {
            binding.input.as_ref() == Some(input) && self.mode_for(binding).includes(mode)
        }) {
            if self.supports(binding.action) {
                return Key::Run(binding.action);
            }
            // Do not turn unavailable picker-only shortcuts into workspace
            // commands (e.g. Save or DefinitionBack) in the query editor.
            if matches!(binding.action, SplitBelow | SplitRight | CycleFilter | Pin) {
                fallback = Key::Unavailable;
            }
        }
        fallback
    }

    pub(in crate::workspace) fn keymaps(self) -> impl Iterator<Item = Keymap> {
        self.bindings().map(move |binding| {
            let (context, description) = match (binding.action, self.source) {
                (Accept, Source::Exploration(list)) => (self.context(), list.accept_description()),
                (Accept, Source::Registers) => (
                    self.context(),
                    "Put the selected register at the originating caret",
                ),
                (Accept, Source::PiCommands) => (
                    self.context(),
                    "Open the action or insert editable Pi command text",
                ),
                (Accept, _) if !self.supports(Mark) => {
                    (self.context(), "Accept the current result")
                }
                (
                    FocusWindow | Remove | ClearRegister | MoveBookmarkUp | MoveBookmarkDown
                    | EditSearch | SearchCase | SearchDisk | Example | ToggleScope
                    | TogglePiSessionScope | TogglePiReplies | RefreshPiCommands | PauseExploration
                    | ResetExploration | DeleteExploration,
                    _,
                ) => (self.context(), binding.description),
                _ => (Context::Picker, binding.description),
            };
            let mode = self.mode_for(binding);
            let alias = if mode == binding.mode {
                binding.alias
            } else {
                ""
            };
            Keymap::picker(context, mode.label(), binding.mapping, alias, description)
        })
    }

    pub(super) fn primary_key(self, action: Action) -> Option<&'static str> {
        Some(
            self.bindings()
                .find(|binding| binding.action == action)?
                .mapping,
        )
    }

    fn hint(self, action: Action, label: &str, compact: bool) -> Option<String> {
        let key = self.primary_key(action)?;
        if compact && let Some(control) = key.strip_prefix("Ctrl-") {
            return Some(format!("^{} {label}", control.to_ascii_uppercase()));
        }
        Some(if label.is_empty() {
            key.into()
        } else {
            format!("{key} {label}")
        })
    }
}

pub(in crate::workspace) fn catalog() -> impl Iterator<Item = Keymap> {
    use Source::*;
    // One representative of each distinct set of picker-specific controls.
    [
        Git,
        Documents,
        Bookmarks,
        Quickfix,
        Registers,
        Grep,
        LiveGrep,
        Todos,
        Keybindings,
        PiSessions,
        PiCommands,
        PiConversation,
        Exploration(List::Sets),
        Exploration(List::Files {
            id: 0,
            exclude: false,
        }),
        Exploration(List::Files {
            id: 0,
            exclude: true,
        }),
    ]
    .into_iter()
    .flat_map(|source| Actions::new(source, source == Git).keymaps())
}

impl Source {
    pub(super) fn offers_path_insertion(self) -> bool {
        matches!(
            self,
            Self::Git | Self::Filesystem | Self::ChangedFiles | Self::Recent
        )
    }
}

impl Picker {
    pub(super) fn actions(&self) -> Actions {
        Actions::new(self.source, self.offer_filesystem)
    }

    pub(super) fn key_for(&self, input: &Input) -> Key {
        let editor = &self.query_editor().editor;
        match self.actions().for_input(input, editor.modal.mode()) {
            key if editor.prompt.is_none() => key,
            Key::Run(Close) if self.query_editor().dismisses(input) || *input == Input::Escape => {
                Key::Run(Close)
            }
            _ => Key::Query,
        }
    }

    pub(crate) fn insert_path_key(&self) -> Option<&'static str> {
        if self.path_origin.is_some() && self.pending.is_none() && !self.is_empty() {
            self.actions().primary_key(InsertPath)
        } else {
            None
        }
    }

    pub(crate) fn source_controls(&self, width: u16) -> String {
        let actions = self.actions();
        if self.source == Source::PiConversation {
            return actions
                .hint(
                    TogglePiReplies,
                    if self.pi_replies {
                        "prompts only"
                    } else {
                        "include replies"
                    },
                    width < 24,
                )
                .unwrap_or_default();
        }
        if let Some(list) = &self.pi_commands {
            let refresh = actions
                .hint(RefreshPiCommands, "refresh", width < 24)
                .unwrap_or_default();
            return match &list.notice {
                Some(notice) if width >= 32 => format!("{refresh} · {notice}"),
                Some(notice) => notice.clone(),
                None => refresh,
            };
        }
        if self.source == Source::PiSessions {
            let scope = match (self.shows_all_pi_sessions(), width >= 55) {
                (true, true) => "current · * attached · ! outside scope",
                (true, false) => "current",
                (false, true) => "all · * attached",
                (false, false) => "all",
            };
            return actions
                .hint(TogglePiSessionScope, scope, false)
                .unwrap_or_default();
        }
        [
            (EditSearch, "edit"),
            (SearchCase, "case"),
            (SearchDisk, "disk/edits"),
        ]
        .into_iter()
        .filter_map(|(action, label)| actions.hint(action, label, false))
        .collect::<Vec<_>>()
        .join(" · ")
    }

    pub(crate) fn exploration_hints(&self, width: u16) -> Option<(String, Option<String>)> {
        let Source::Exploration(list) = self.source else {
            return None;
        };
        let actions = self.actions();
        let compact = list == List::Sets && width < 40;
        let accept = actions.hint(
            Accept,
            if compact { "" } else { list.accept_label() },
            compact,
        )?;
        let close = actions.hint(Close, "Close", compact)?;
        let extra = (list == List::Sets).then(|| {
            [
                (
                    PauseExploration,
                    if width >= 50 { "Pause/resume" } else { "Pause" },
                ),
                (ResetExploration, "Reset"),
                (DeleteExploration, if compact { "Del" } else { "Delete" }),
            ]
            .into_iter()
            .filter_map(|(action, label)| actions.hint(action, label, compact))
            .collect::<Vec<_>>()
            .join(if width >= 50 { "   " } else { " " })
        });
        let keys = match list {
            List::Sets if width >= 50 => format!("↑↓ Select   {accept}   {close}"),
            List::Sets if compact => format!("↑↓ {accept} {close}"),
            _ if list != List::Sets && usize::from(width) >= 50 + list.accept_label().len() => {
                format!("Type to filter   ↑↓ Select   {accept}   {close}")
            }
            _ => format!("↑↓  {accept}  {close}"),
        };
        Some((keys, extra))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum KeyMode {
    All,
    Insert,
    Normal,
}

impl KeyMode {
    fn includes(self, mode: Mode) -> bool {
        matches!(
            (self, mode),
            (Self::All, _) | (Self::Insert, Mode::Insert) | (Self::Normal, Mode::Normal)
        )
    }

    fn label(self) -> &'static str {
        match self {
            Self::All => "niv",
            Self::Insert => "i",
            Self::Normal => "n",
        }
    }
}

struct Binding {
    action: Action,
    mode: KeyMode,
    input: Option<Input>,
    mapping: &'static str,
    alias: &'static str,
    description: &'static str,
}

macro_rules! bind {
    ($action:ident, $mode:ident, $input:expr, $mapping:expr, $alias:expr, $description:expr) => {
        Binding {
            action: $action,
            mode: KeyMode::$mode,
            input: $input,
            mapping: $mapping,
            alias: $alias,
            description: $description,
        }
    };
}

#[rustfmt::skip]
const BINDINGS: &[Binding] = &[
    bind!(Previous, All, Some(Input::Control('k')), "Ctrl-k", "", "Select previous result"),
    bind!(Previous, All, Some(Input::Up), "Up Arrow", "Ctrl-k", "Select previous result"),
    bind!(Next, All, Some(Input::Control('j')), "Ctrl-j", "", "Select next result"),
    bind!(Next, All, Some(Input::Down), "Down Arrow", "Ctrl-j", "Select next result"),
    bind!(Accept, All, Some(Input::Enter), "Enter", "", "Open marked buffers or accept the current result"),
    bind!(SplitBelow, All, Some(Input::Control('s')), "Ctrl-s", "", "Open in a split below"),
    bind!(SplitRight, Insert, Some(Input::Control('v')), "Ctrl-v", "", "Open result in a split right"),
    bind!(FocusWindow, All, Some(Input::Control('o')), "Ctrl-o", "", "Focus an existing window for this buffer; Enter shows it here"),
    bind!(InsertPath, All, Some(Input::Control('y')), "Ctrl-y", "", "Insert the selected file path at the original caret; clear marks first"),
    bind!(Mark, All, Some(Input::Tab), "Tab", "", "Toggle result mark and advance"),
    bind!(ReviewMarks, All, Some(Input::Control('g')), "Ctrl-g", "", "Review marked results or return to the filter"),
    bind!(ClearMarks, All, Some(Input::Control('z')), "Ctrl-z", "", "Clear all marks"),
    bind!(Pin, All, Some(Input::Control('q')), "Ctrl-q", "", "Pin marked or filtered file locations and open Quickfix"),
    bind!(CycleFilter, All, Some(Input::Control('t')), "Ctrl-t", "", "Cycle Fuzzy, Regex, and Exact"),
    bind!(CycleFilter, Insert, Some(Input::Control('r')), "Ctrl-r", "Ctrl-t", "Cycle Fuzzy, Regex, and Exact"),
    bind!(QueryEnd, Insert, None, "Ctrl-e", "End", "End of query"),
    bind!(Close, All, Some(Input::Control('c')), "Ctrl-c", "", "Close picker"),
    bind!(Close, Normal, Some(Input::Char('Q')), "Q", "", "Close picker"),
    bind!(Close, Normal, Some(Input::Escape), "Esc", "Q", "Close picker"),
    bind!(Help, Normal, None, "sk", "", "Find keymaps for this picker"),
    bind!(ToggleScope, All, Some(Input::Control('g')), "Ctrl-g", "", "Toggle originating context or all contexts"),
    bind!(Example, All, Some(Input::Enter), "Enter", "", "Toggle an example and return instructions"),
    bind!(SearchCase, All, Some(Input::Control('y')), "Ctrl-y", "", "Cycle project search case: sensitive, insensitive, smart"),
    bind!(SearchDisk, All, Some(Input::Control('d')), "Ctrl-d", "", "Toggle disk only or include modified buffers"),
    bind!(EditSearch, All, Some(Input::Control('o')), "Ctrl-o", "", "Edit submitted project search"),
    bind!(UseFilesystem, All, Some(Input::Control('f')), "Ctrl-f", "", "Search the filesystem outside a Git worktree"),
    bind!(TogglePiSessionScope, All, Some(Input::Control('f')), "Ctrl-f", "", "Toggle current checkout or all saved Pi sessions"),
    bind!(RefreshPiCommands, All, Some(Input::Control('f')), "Ctrl-f", "", "Refresh commands from the attached Pi session"),
    bind!(TogglePiReplies, All, Some(Input::Control('f')), "Ctrl-f", "", "Toggle including assistant replies"),
    bind!(Remove, Normal, None, "dd", "", "Remove the selected entry"),
    bind!(ClearRegister, All, Some(Input::Control('d')), "Ctrl-d", "", "Clear the selected local register"),
    bind!(MoveBookmarkDown, Normal, Some(Input::Char('J')), "J", "", "Move bookmark down"),
    bind!(MoveBookmarkUp, Normal, Some(Input::Char('K')), "K", "", "Move bookmark up"),
    bind!(PauseExploration, All, Some(Input::Control('p')), "Ctrl-p", "", "Pause or resume the active exploration"),
    bind!(ResetExploration, All, Some(Input::Control('r')), "Ctrl-r", "", "Reset the selected exploration (confirmation required)"),
    bind!(DeleteExploration, All, Some(Input::Control('d')), "Ctrl-d", "", "Delete the selected exploration (confirmation required)"),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::keybindings::{Scope, bindings};

    #[test]
    fn contextual_bindings_match_dispatch_even_without_candidates() {
        use Source::*;
        let file = &["Ctrl-s", "Ctrl-v", "Tab", "Ctrl-q", "Ctrl-t", "Ctrl-y"][..];
        let chooser = &["Ctrl-t"][..];
        for (source, expected) in [
            (Git, file),
            (Branches, chooser),
            (PiModels, chooser),
            (PiThinking, chooser),
            (PiSessions, &["Ctrl-t", "Ctrl-f"]),
            (NestSessions, chooser),
            (NestBranches, chooser),
            (NestFork, chooser),
            (Keybindings, chooser),
            (Quickfix, &["Ctrl-s", "Ctrl-v", "Tab", "Ctrl-t"]),
            (
                LiveGrep,
                &["Ctrl-s", "Ctrl-v", "Tab", "Ctrl-q", "Ctrl-d", "Ctrl-y"],
            ),
            (Exploration(List::Sets), &["Ctrl-d", "Ctrl-p", "Ctrl-r"]),
        ] {
            let picker = Picker::new(source);
            let maps = bindings(Some(Scope::for_picker(picker.actions())));
            for (mapping, input) in [
                ("Ctrl-s", Input::Control('s')),
                ("Ctrl-v", Input::Control('v')),
                ("Tab", Input::Tab),
                ("Ctrl-q", Input::Control('q')),
                ("Ctrl-t", Input::Control('t')),
                ("Ctrl-d", Input::Control('d')),
                ("Ctrl-y", Input::Control('y')),
                ("Ctrl-f", Input::Control('f')),
                ("Ctrl-p", Input::Control('p')),
                ("Ctrl-r", Input::Control('r')),
            ] {
                let expected = expected.contains(&mapping)
                    || mapping == "Ctrl-r" && expected.contains(&"Ctrl-t");
                assert_eq!(
                    maps.iter()
                        .any(|map| map.mapping == mapping && map.mode.contains('i')),
                    expected,
                    "{} help: {mapping}",
                    picker.title()
                );
                assert_eq!(
                    picker.key_for(&input).action().is_some(),
                    expected,
                    "{} input: {mapping}",
                    picker.title()
                );
            }
            let enter = if source == Keybindings {
                Example
            } else {
                Accept
            };
            assert!(picker.key_for(&Input::Enter) == Key::Run(enter));
        }
    }
}
