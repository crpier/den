//! Shared picker interaction and background work. Candidate labels are for
//! display and matching only; acceptance uses the original path or document ID.
use super::{
    DocumentId, Effect, Mode, PromptView, Workspace,
    coverage::menu::{self, List},
    keybindings::{self, Context, Keymap, Scope},
    prompt::PromptEditor,
    resume::{self, BookmarkEdit},
    search::{SearchMode, exact_literal, exact_pattern, pcre},
};
use crate::editing::{Input, LookupKind, MAX_PATTERN_BYTES, panes::Axis};
use nucleo_matcher::{
    Config, Matcher, Utf32Str,
    pattern::{CaseMatching, Normalization, Pattern},
};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use std::{
    borrow::Cow,
    collections::BTreeSet,
    ffi::OsStr,
    io::{self, Read, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

pub(super) mod actions;
use actions::{Action, Key};
mod branches;
pub(super) mod grep;
mod insert_path;
use insert_path::PathOrigin;
mod paths;
mod pi_commands;
mod pi_controls;
pub(super) mod pi_conversation;
mod preview;
mod quickfix;
mod registers;
mod trail;
pub use branches::BranchSwitch;
pub use preview::{PickerPreviewRequest, PickerPreviewResponse};
pub(crate) use preview::{Preview as PickerPreview, RowKind as PickerRowKind};
pub(super) use quickfix::{EMPTY_MESSAGE as QUICKFIX_EMPTY, Quickfix};
pub(super) use trail::LastPicker;
#[cfg(test)]
mod tests;

const MAX_GIT_OUTPUT: usize = 32 * 1024 * 1024;
const MAX_CANDIDATES: usize = 250_000;

pub(super) enum Target {
    Path {
        root: Arc<Path>,
        relative: PathBuf,
    },
    Document {
        id: DocumentId,
        status: &'static str,
        dirty: bool,
        tabs: Vec<(usize, bool)>,
    },
    SavedPath(PathBuf),
    ChangedPath {
        path: PathBuf,
        status: String,
    },
    Diagnostic {
        document: DocumentId,
        revision: u64,
        issue: crate::document::Diagnostic,
        detail: String,
    },
    Keybinding(Keymap, String),
    Branch {
        root: Arc<Path>,
        name: String,
        current: bool,
    },
    PiModel {
        model: super::pi::PiModel,
        current: bool,
        epoch: u64,
    },
    PiThinking {
        level: String,
        model: Option<super::pi::PiModel>,
        current: bool,
        epoch: u64,
    },
    PiCommand {
        epoch: u64,
        label: String,
        kind: super::pi::PiCommandKind,
        detail: String,
    },
    PiChoice(usize),
    PiExchange(pi_conversation::Passage),
    PiSession {
        path: PathBuf,
        title_bytes: usize,
        named: bool,
        attached: bool,
        name_sampled: bool,
        outside_scope: bool,
        last_message_age: Option<String>,
        opening_prompt: Option<String>,
    },
    Nest {
        source: Option<u64>,
        choice: super::nest::NestChoice,
    },
    Project(PathBuf),
    Register(registers::Entry),
    Grep(grep::Hit),
    Pinned(Arc<quickfix::FileLocation>),
    Lookup(crate::lsp::LookupTarget),
    MarkdownHeading {
        origin: super::lookups::Origin,
        offset: usize,
    },
    Exploration(menu::Choice),
}

impl Target {
    fn search_fields<'a>(&'a self, label: &'a str) -> Option<[&'a str; 2]> {
        match self {
            Self::Grep(hit) => Some([hit.path_label(), hit.text()]),
            Self::Lookup(hit) => Some([&hit.label, hit.text()]),
            Self::Pinned(location) => Some([label, &location.text]),
            Self::Register(entry) => Some([label, entry.value.text()]),
            Self::PiExchange(passage) => Some([label, &passage.text]),
            Self::Nest { choice, .. } => Some([label, &choice.detail]),
            Self::PiCommand { detail, .. } => Some([label, detail]),
            Self::PiSession { opening_prompt, .. } => {
                Some([label, opening_prompt.as_deref().unwrap_or(label)])
            }
            Self::ChangedPath { status, .. } => Some([label, status]),
            Self::Diagnostic { detail, .. } | Self::Keybinding(_, detail) => Some([label, detail]),
            _ => None,
        }
    }
}

mod pi_sessions;

pub(super) struct Candidate {
    pub(super) label: String,
    pub(super) target: Target,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Git,
    Filesystem,
    ChangedFiles,
    Branches,
    PiModels,
    PiThinking,
    PiSessions,
    PiCommands,
    PiConversation,
    PiQuestion,
    NestSessions,
    NestBranches,
    NestFork,
    Diagnostics,
    Todos,
    Keybindings,
    Documents,
    Recent,
    Projects,
    Bookmarks,
    Quickfix,
    Registers,
    Grep,
    LiveGrep,
    Lookup(LookupKind),
    MarkdownHeadings,
    Exploration(List),
}

struct KeymapScope {
    origin: Scope,
    all: bool,
    example: bool,
    previous: Option<Box<Picker>>,
}

#[derive(Default)]
struct Marks {
    order: Vec<usize>,
    members: BTreeSet<usize>,
    hidden: usize,
    counts: Option<(usize, usize)>,
}

impl Marks {
    fn is_empty(&self) -> bool {
        self.order.is_empty()
    }
    fn len(&self) -> usize {
        self.order.len()
    }
    fn clear(&mut self) {
        *self = Self::default();
    }

    fn toggle(&mut self, matches: &[usize], selected: usize) -> bool {
        let Some(&index) = matches.get(selected) else {
            return false;
        };
        self.counts = None;
        if self.members.remove(&index) {
            self.order.retain(|&marked| marked != index);
        } else {
            if self.len() >= quickfix::MAX_ENTRIES {
                return false;
            }
            let successor = matches[selected + 1..]
                .iter()
                .find(|index| self.members.contains(index));
            let slot = successor
                .and_then(|next| self.order.iter().position(|index| index == next))
                .unwrap_or(self.len());
            self.order.insert(slot, index);
            self.members.insert(index);
        }
        true
    }

    /// Visible marks follow the picker ranking. A filter can hide a mark, but
    /// doesn't remove it or move its slot in the selection.
    fn ranked(&mut self, matches: &[usize]) -> Vec<usize> {
        self.hidden = 0;
        if self.is_empty() {
            return Vec::new();
        }
        let mut visible = BTreeSet::new();
        let mut ranked = Vec::new();
        for &index in matches {
            if self.members.contains(&index) {
                visible.insert(index);
                ranked.push(index);
                if ranked.len() == self.len() {
                    return ranked;
                }
            }
        }
        self.hidden = self.len() - visible.len();
        let mut ranked = ranked.into_iter();
        self.order
            .iter()
            .map(|&index| {
                if visible.contains(&index) {
                    ranked
                        .next()
                        .expect("each visible marked slot has one ranked candidate")
                } else {
                    index
                }
            })
            .collect()
    }

    fn remove_candidate(&mut self, removed: usize) {
        self.counts = None;
        self.order.retain_mut(|index| {
            if *index == removed {
                return false;
            }
            *index -= usize::from(*index > removed);
            true
        });
        self.members = self.order.iter().copied().collect();
    }
}

struct FilteredRows {
    matches: Vec<usize>,
    selected: usize,
    first_visible: usize,
}

pub struct Picker {
    source: Source,
    mode: SearchMode,
    queries: Vec<PromptEditor>,
    candidates: Option<Arc<[Candidate]>>,
    matches: Vec<usize>,
    marked: Marks,
    review: Option<FilteredRows>,
    acceptance: Option<Input>,
    path_origin: Option<PathOrigin>,
    scope: Option<ProjectScope>,
    restore: Option<trail::Restored>,
    selected: usize,
    first_visible: usize,
    results_visible: bool,
    error: Option<String>,
    pending: Option<Arc<AtomicBool>>,
    bookmark_root: Option<PathBuf>,
    remove_pending: bool,
    reselect_bookmark: Option<PathBuf>,
    fixed_search: Option<(String, bool)>,
    live_whole_word: bool,
    grep_options: grep::Options,
    modified_count: usize,
    offer_filesystem: bool,
    pi_sessions: Option<pi_sessions::Listing>,
    pi_commands: Option<pi_commands::List>,
    pi_replies: bool,
    pi_search: Option<pi_conversation::Search>,
    question_title: Option<String>,
    display_root: Option<String>,
    preview: preview::Selection,
    row_syntax: preview::RowSyntax,
    keymap_scope: Option<KeymapScope>,
}

impl Picker {
    const DEFAULT_FILTER: SearchMode = SearchMode::Fuzzy;

    fn new(source: Source) -> Self {
        Self {
            source,
            mode: Self::DEFAULT_FILTER,
            queries: if matches!(source, Source::Exploration(_)) {
                vec![PromptEditor::new("", 1024)]
            } else {
                (0..SearchMode::COUNT)
                    .map(|_| PromptEditor::new("", MAX_PATTERN_BYTES))
                    .collect()
            },
            candidates: None,
            matches: Vec::new(),
            marked: Marks::default(),
            review: None,
            acceptance: None,
            path_origin: None,
            scope: None,
            restore: None,
            selected: 0,
            first_visible: 0,
            results_visible: true,
            error: None,
            pending: None,
            bookmark_root: None,
            remove_pending: false,
            reselect_bookmark: None,
            fixed_search: None,
            live_whole_word: false,
            grep_options: grep::Options::default(),
            modified_count: 0,
            offer_filesystem: false,
            pi_sessions: None,
            pi_commands: None,
            pi_replies: false,
            pi_search: None,
            question_title: None,
            display_root: std::env::current_dir()
                .ok()
                .map(|path| format!("{}/", path.display())),
            preview: preview::Selection::default(),
            row_syntax: preview::RowSyntax::default(),
            keymap_scope: None,
        }
    }

    fn with_candidates(source: Source, candidates: Arc<[Candidate]>) -> Self {
        let mut picker = Self::new(source);
        picker.matches = (0..candidates.len()).collect();
        picker.candidates = Some(candidates);
        picker
    }

    pub(super) fn pi_question(title: &str, options: &[String]) -> Self {
        let rows = options
            .iter()
            .enumerate()
            .map(|(index, option)| Candidate {
                label: if option.trim().is_empty() {
                    "(empty option)".into()
                } else {
                    option
                        .chars()
                        .map(|ch| if ch.is_control() { ' ' } else { ch })
                        .collect()
                },
                target: Target::PiChoice(index),
            })
            .collect();
        let mut picker = Self::with_candidates(Source::PiQuestion, rows);
        picker.question_title = Some(title.to_owned());
        picker
    }

    pub(super) fn is_pi_question(&self) -> bool {
        self.source == Source::PiQuestion
    }

    pub(super) fn exploration(list: List, candidates: Vec<Candidate>) -> Self {
        Self::with_candidates(Source::Exploration(list), candidates.into())
    }

    pub(crate) fn is_exploration(&self) -> bool {
        matches!(self.source, Source::Exploration(_))
    }

    pub(super) fn has_exploration(&self) -> bool {
        self.is_exploration()
            || self
                .keymap_scope
                .as_ref()
                .and_then(|scope| scope.previous.as_deref())
                .is_some_and(Picker::has_exploration)
    }

    pub(super) fn lookup(kind: LookupKind, results: Vec<crate::lsp::LookupTarget>) -> Self {
        Self::with_candidates(
            Source::Lookup(kind),
            results
                .into_iter()
                .map(|result| Candidate {
                    label: format!("{}:{}", result.label, result.line + 1),
                    target: Target::Lookup(result),
                })
                .collect(),
        )
    }

    pub(super) fn markdown_headings(
        origin: super::lookups::Origin,
        headings: &[crate::document::rendered_markdown::MarkdownHeading],
    ) -> Self {
        Self::with_candidates(
            Source::MarkdownHeadings,
            headings
                .iter()
                .map(|heading| Candidate {
                    label: format!("H{}  {}", heading.level, heading.title),
                    target: Target::MarkdownHeading {
                        origin,
                        offset: heading.range.start,
                    },
                })
                .collect(),
        )
    }

    pub(super) fn nest_choices(
        source: Option<u64>,
        fork: bool,
        choices: Vec<super::nest::NestChoice>,
    ) -> Self {
        let current = choices
            .iter()
            .position(|choice| choice.current)
            .unwrap_or_default();
        let mut picker = Self::with_candidates(
            match (source, fork) {
                (None, _) => Source::NestSessions,
                (Some(_), true) => Source::NestFork,
                (Some(_), false) => Source::NestBranches,
            },
            choices
                .into_iter()
                .map(|choice| Candidate {
                    label: choice.label.clone(),
                    target: Target::Nest { source, choice },
                })
                .collect(),
        );
        picker.selected = current;
        picker
    }

    pub fn title(&self) -> &'static str {
        match self.source {
            Source::Git => "Git files",
            Source::Filesystem => "Files",
            Source::ChangedFiles => "Changed files",
            Source::Branches => "Local branches",
            Source::PiModels => "Pi models",
            Source::PiThinking => "Pi thinking",
            Source::PiSessions => "Pi sessions",
            Source::PiCommands => "Pi commands",
            Source::PiConversation => "Pi conversation",
            Source::PiQuestion => "Pi question",
            Source::NestSessions => "Nest sessions",
            Source::NestBranches => "Nest branches",
            Source::NestFork => "Fork Nest · recent completed turns",
            Source::Diagnostics => "Diagnostics",
            Source::Todos => "TODOs",
            Source::Keybindings => "Keybindings",
            Source::Documents => "Open buffers",
            Source::Recent => "Recent files",
            Source::Projects => "Projects",
            Source::MarkdownHeadings => "Markdown headings",
            Source::Bookmarks => "Project bookmarks",
            Source::Quickfix => "Quickfix",
            Source::Registers => "Registers",
            Source::Grep => "Project search",
            Source::LiveGrep => "Live project grep",
            Source::Lookup(kind) => kind.picker_title(),
            Source::Exploration(list) => list.title(),
        }
    }
    pub(crate) fn heading(&self) -> String {
        match self.source {
            Source::Git => "Git Files".into(),
            Source::Filesystem => "Files · Filesystem".into(),
            Source::ChangedFiles => "Git Status".into(),
            Source::PiQuestion => format!(
                "Pi · {}",
                self.question_title.as_deref().unwrap_or("Choose")
            ),
            Source::Documents => "Buffers · Enter open · Ctrl-o focus".into(),
            Source::PiSessions if self.shows_all_pi_sessions() => "Pi sessions · All".into(),
            Source::PiSessions => "Pi sessions · Current".into(),
            Source::PiConversation if self.pi_replies => "Pi · Prompts & replies".into(),
            Source::PiConversation => "Pi · Prompts".into(),
            Source::Recent => "Recent".into(),
            Source::Grep | Source::LiveGrep | Source::Todos => {
                let operation = match &self.fixed_search {
                    Some((_, true)) => "Filter · Grep Word",
                    Some(_) => "Filter · Grep",
                    None if self.source == Source::Todos => "Filter · TODOs",
                    None if self.live_whole_word => "Live Regex Word",
                    None => "Live Regex",
                };
                let source = if self.grep_options.disk_only {
                    "Disk only".to_owned()
                } else if self.modified_count > 0 {
                    format!("Disk + {} modified", self.modified_count)
                } else {
                    "Disk + edits".to_owned()
                };
                format!(
                    "{operation} · {} · {source}",
                    self.grep_options.case.label()
                )
            }
            Source::Keybindings => {
                let scope = self.keymap_scope.as_ref().unwrap();
                let label = if scope.all {
                    "All contexts"
                } else {
                    scope.origin.context.label()
                };
                format!("Keymaps: {label}")
            }
            Source::Lookup(kind) => format!(
                "Lsp {}",
                match kind {
                    LookupKind::Symbols => "Symbols",
                    _ => kind.picker_title(),
                }
            ),
            _ => self.title().into(),
        }
    }
    pub(crate) fn title_badge(&self) -> &'static str {
        if self.is_live_grep() {
            "󰐰"
        } else {
            self.mode.label()
        }
    }
    pub(crate) fn literal_hits(&self, text: &str) -> Vec<std::ops::Range<usize>> {
        let Some((literal, _)) = &self.fixed_search else {
            return Vec::new();
        };
        let ignore_case = match self.grep_options.case {
            grep::Case::Sensitive => false,
            grep::Case::Ignore => true,
            grep::Case::Smart => !literal.chars().any(char::is_uppercase),
        };
        if ignore_case && let Some(pattern) = exact_pattern(literal, true) {
            // Only style the visible prefix, even for an unusually long preview line.
            let mut end = text.len().min(4096);
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            let mut hits = Self::exact_highlights(&format!("(?i){pattern}"), &text[..end]);
            hits.truncate(128);
            return hits;
        }
        text.match_indices(literal)
            .take(128)
            .map(|(start, matched)| start..start + matched.len())
            .collect()
    }
    pub(crate) fn static_pattern(&self) -> Option<String> {
        match self.source {
            Source::Grep => self
                .fixed_search
                .as_ref()
                .map(|(query, _)| preview::short_pattern(query)),
            Source::Todos => Some(preview::short_pattern(&format!(
                r"\b({})\b",
                crate::syntax::TODO_TAGS
            ))),
            _ => None,
        }
    }
    pub(crate) fn result_marked(&self, row: usize) -> bool {
        self.matches
            .get(row)
            .is_some_and(|index| self.marked.members.contains(index))
    }

    pub(crate) fn uses_large_layout(&self) -> bool {
        self.shows_preview() || self.is_keymaps() || self.source == Source::PiSessions
    }

    pub(crate) fn shows_preview(&self) -> bool {
        !matches!(
            self.source,
            Source::Branches
                | Source::PiModels
                | Source::PiThinking
                | Source::PiSessions
                | Source::PiCommands
                | Source::PiQuestion
                | Source::Keybindings
                | Source::Exploration(_)
        )
    }

    pub(crate) fn is_keymaps(&self) -> bool {
        self.source == Source::Keybindings
    }

    pub(crate) fn keymap_example(&self) -> Option<String> {
        let scope = self.keymap_scope.as_ref().filter(|scope| scope.example)?;
        let binding = self.keymap(self.selection())?;
        Some(format!(
            "Example: {}\nCtrl-c: return to {}\n{}",
            binding.example(),
            scope.origin.context.label(),
            binding.description
        ))
    }

    pub fn shows_all_keymaps(&self) -> bool {
        self.keymap_scope.as_ref().is_some_and(|scope| scope.all)
    }

    pub fn keymap(&self, row: usize) -> Option<&Keymap> {
        let Target::Keybinding(binding, _) = self.target(row)? else {
            return None;
        };
        Some(binding)
    }

    fn keymap_candidates(scope: &KeymapScope) -> Arc<[Candidate]> {
        keybindings::bindings((!scope.all).then_some(scope.origin))
            .into_iter()
            .map(|binding| {
                let context = if scope.all {
                    binding.context.label()
                } else {
                    ""
                };
                Candidate {
                    label: binding.mapping.into(),
                    target: Target::Keybinding(
                        binding,
                        format!(
                            "{} {} {context} {}",
                            binding.mode, binding.alias, binding.description
                        ),
                    ),
                }
            })
            .collect()
    }

    fn toggle_keymap_scope(&mut self) -> Option<Effect> {
        let scope = self.keymap_scope.as_mut()?;
        scope.all = !scope.all;
        self.candidates = Some(Self::keymap_candidates(scope));
        self.refresh()
    }

    pub(crate) fn marked_count(&self) -> usize {
        self.marked.len()
    }

    pub(crate) fn hidden_marks(&self) -> usize {
        if self.review.is_some() {
            0
        } else if self.pending.is_some() || self.is_empty() {
            self.marked.len()
        } else {
            self.marked.hidden
        }
    }

    pub(crate) fn mark_summary(&self, width: usize) -> String {
        let Some((files, locations)) = self.marked.counts else {
            return String::new();
        };
        let actions = self.actions();
        let Some(accept) = actions.primary_key(Action::Accept) else {
            return String::new();
        };
        let opens = format!(
            "{accept}: {files} file{}",
            if files == 1 { "" } else { "s" }
        );
        let Some(pin) = actions.primary_key(Action::Pin) else {
            return opens;
        };
        let suffix = if locations == 1 { "" } else { "s" };
        let full = format!("{opens} · {pin}: {locations} location{suffix}");
        if super::display_width(&full, 0) <= width {
            full
        } else {
            format!("{opens} · {pin}: {locations} pin{suffix}")
        }
    }

    pub(crate) fn reviewing_marks(&self) -> bool {
        self.review.is_some()
    }

    fn review_marks(&mut self) {
        if let Some(filtered) = self.review.take() {
            self.matches = filtered.matches;
            self.selected = filtered.selected;
            self.first_visible = filtered.first_visible;
        } else if !self.marked.is_empty() {
            self.review = Some(FilteredRows {
                matches: std::mem::replace(&mut self.matches, self.marked.order.clone()),
                selected: std::mem::take(&mut self.selected),
                first_visible: std::mem::take(&mut self.first_visible),
            });
        }
        self.preview.clear();
        self.error = None;
    }

    pub(crate) fn candidate_count(&self) -> usize {
        if !self.pi_replies
            && let Some(search) = &self.pi_search
        {
            return search.prompt_count;
        }
        self.candidates.as_ref().map_or(0, |items| items.len())
    }
    pub fn filter_mode(&self) -> &'static str {
        if self.source == Source::LiveGrep {
            match self.grep_options.case {
                grep::Case::Smart => "Regex · Smart case",
                grep::Case::Sensitive => "Regex · Aa",
                grep::Case::Ignore => "Regex · aa",
            }
        } else if self.is_exploration() {
            "Filter"
        } else {
            self.mode.label()
        }
    }
    pub(crate) fn exact_highlight_pattern(&self) -> Option<String> {
        (self.mode == SearchMode::Exact && !self.is_live_grep() && self.query().len() <= 128)
            .then(|| exact_pattern(self.query(), false))
            .flatten()
    }
    pub(crate) fn exact_highlights(
        pattern: &str,
        clipped_text: &str,
    ) -> Vec<std::ops::Range<usize>> {
        // The renderer only passes one already-clipped visible field here.
        pcre::match_ranges(pattern, clipped_text, &AtomicBool::new(false)).unwrap_or_default()
    }
    pub fn query(&self) -> &str {
        self.query_editor().text()
    }
    pub fn query_cursor(&self) -> usize {
        self.query_view().cursor
    }
    pub fn query_view(&self) -> PromptView<'_> {
        self.query_editor().view('>')
    }
    fn query_editor(&self) -> &PromptEditor {
        &self.queries[self.query_slot()]
    }
    pub(super) fn query_editor_mut(&mut self) -> &mut PromptEditor {
        let slot = self.query_slot();
        &mut self.queries[slot]
    }
    fn query_slot(&self) -> usize {
        if self.is_exploration() {
            0
        } else {
            self.mode.index()
        }
    }
    fn is_live_grep(&self) -> bool {
        self.source == Source::LiveGrep
    }
    pub fn selection(&self) -> usize {
        self.selected
    }
    /// Both layouts use the same scroll and report result capacity here. A
    /// pending query can queue Enter even before its first row is available.
    pub(crate) fn layout_results(&mut self, rows: usize) -> std::ops::Range<usize> {
        self.results_visible = rows != 0;
        if rows > 0 {
            self.first_visible = self
                .first_visible
                .min(self.len().saturating_sub(rows))
                .clamp(self.selected.saturating_sub(rows - 1), self.selected);
        }
        let start = self.first_visible;
        self.row_syntax.viewport = start..start.saturating_add(rows.min(64));
        start..start.saturating_add(rows)
    }
    pub fn len(&self) -> usize {
        self.matches.len()
    }
    pub fn is_empty(&self) -> bool {
        self.matches.is_empty()
    }
    pub fn status(&self) -> Option<&str> {
        if self.acceptance.is_some() {
            return Some("Opening when ready · Esc cancels");
        }
        self.error.as_deref().or_else(|| {
            if self.review.is_some() {
                return Some("Marked rows · Ctrl-g return · Ctrl-z clear");
            }
            if !self.marked.is_empty() && self.pending.is_none() {
                return Some(if self.is_live_grep() {
                    "Ctrl-g review · Ctrl-q pin · Ctrl-z clear to edit"
                } else {
                    "Ctrl-g review · Ctrl-z clear"
                });
            }
            if self.pending.is_none() {
                let message = &self.query_editor().editor.message;
                if !message.is_empty() {
                    Some(message.as_str())
                } else if self.source == Source::LiveGrep && self.query().is_empty() {
                    Some("Type a ripgrep pattern")
                } else if self.source == Source::PiSessions && self.candidate_count() == 0 {
                    Some(if self.shows_all_pi_sessions() {
                        "No saved Pi conversations found"
                    } else {
                        "No saved Pi conversations here · Ctrl-f: show all"
                    })
                } else if self.source == Source::PiSessions && self.pi_session_names_sampled() {
                    Some(if self.is_empty() {
                        "No matches · Names sampled; use :pi /absolute/session.jsonl"
                    } else {
                        "Name may be incomplete · :pi /absolute/session.jsonl"
                    })
                } else if self.source == Source::PiConversation && self.is_empty() {
                    Some(if self.pi_replies {
                        "No matching messages"
                    } else {
                        "No matching prompts · Ctrl-f: include replies"
                    })
                } else if self.source == Source::Registers && self.candidate_count() == 0 {
                    Some("No local registers with contents")
                } else if self.is_exploration() && self.is_empty() {
                    Some(if self.candidate_count() == 0 {
                        "No files available yet; try Space xr to refresh"
                    } else {
                        "No matches"
                    })
                } else {
                    None
                }
            } else if self.candidates.is_none() {
                Some(match self.source {
                    Source::Grep | Source::LiveGrep => "Searching with ripgrep…",
                    Source::Todos => "Searching for TODOs…",
                    Source::Filesystem => "Listing files…",
                    Source::ChangedFiles => "Listing changed files…",
                    Source::Branches => "Listing local branches…",
                    Source::PiSessions => "Reading native Pi sessions…",
                    Source::Projects => "Finding Git projects…",
                    Source::Recent => "Finding recent files…",
                    _ => "Listing Git files…",
                })
            } else {
                Some("Filtering…")
            }
        })
    }
    pub fn label(&self, row: usize) -> Option<&str> {
        let &index = self.matches.get(row)?;
        Some(&self.candidates.as_ref()?[index].label)
    }
    pub(crate) fn display_label(&self, row: usize) -> Option<Cow<'_, str>> {
        let label = self.label(row)?;
        let label = self
            .display_root
            .as_ref()
            .and_then(|root| label.strip_prefix(root))
            .unwrap_or(label);
        Some(match self.target(row)? {
            Target::Grep(hit) => Cow::Owned(format!("{label}:{}", hit.position().1 + 1)),
            Target::Lookup(hit) if self.source != Source::Lookup(LookupKind::Symbols) => {
                Cow::Owned(format!("{label}:{}", hit.column + 1))
            }
            _ => Cow::Borrowed(label),
        })
    }
    pub(crate) fn match_line(&self, row: usize) -> Option<&str> {
        Some(self.target(row)?.search_fields(self.label(row)?)?[1])
    }
    pub(crate) fn row_colors(&self, row: usize) -> &[crate::syntax::Span] {
        self.matches
            .get(row)
            .map_or(&[], |&index| self.row_syntax.colors(index))
    }

    pub(crate) fn grep_location(&self, row: usize) -> Option<(&str, usize, usize)> {
        let Target::Grep(hit) = self.target(row)? else {
            return None;
        };
        let (line, column) = hit.position();
        Some((hit.path_label(), line + 1, column + 1))
    }

    pub(crate) fn fallback_preview(
        &self,
        rows: usize,
    ) -> impl Iterator<Item = (usize, &str, bool)> {
        let target = self.target(self.selected);
        target
            .and_then(|target| match target {
                Target::Grep(hit) => Some(hit.preview(rows)),
                _ => None,
            })
            .into_iter()
            .flatten()
            .chain(
                target
                    .and_then(|target| match target {
                        Target::Lookup(hit) => Some(hit.preview(rows)),
                        _ => None,
                    })
                    .into_iter()
                    .flatten(),
            )
    }
    fn target(&self, row: usize) -> Option<&Target> {
        Some(&self.candidates.as_ref()?[*self.matches.get(row)?].target)
    }
    fn previous_picker_mut(&mut self) -> Option<&mut Picker> {
        self.keymap_scope.as_mut()?.previous.as_deref_mut()
    }

    fn find_pending(&mut self, token: &Arc<AtomicBool>) -> Option<&mut Picker> {
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| Arc::ptr_eq(pending, token))
        {
            Some(self)
        } else {
            self.previous_picker_mut()?.find_pending(token)
        }
    }

    fn cancel(&mut self) {
        if let Some(token) = self.pending.take() {
            token.store(true, Ordering::Relaxed);
        }
    }
    fn request(&mut self, mut work: Work) -> Effect {
        self.cancel();
        if let Some(scope) = work.scope_mut() {
            self.scope = Some(scope.clone());
        }
        if let Work::PiSessions(listing) = &work {
            self.pi_sessions = Some(listing.clone());
        }
        self.error = None;
        let token = Arc::new(AtomicBool::new(false));
        self.pending = Some(token.clone());
        let not_before = matches!(
            work,
            Work::Grep {
                pattern: grep::Pattern::Regex { .. },
                ..
            }
        )
        .then(|| Instant::now() + Duration::from_millis(100));
        Effect::Picker(PickerRequest {
            work,
            token,
            not_before,
            anchors: None,
        })
    }
    fn shows_all_pi_sessions(&self) -> bool {
        self.pi_sessions
            .as_ref()
            .is_some_and(|listing| listing.scope == pi_sessions::Scope::All)
    }

    fn refresh_grep(&mut self, scope: ProjectScope, inputs: grep::Inputs) -> Option<Effect> {
        self.acceptance = None;
        self.review = None;
        self.modified_count = 0;
        self.cancel();
        self.preview.clear();
        self.row_syntax = preview::RowSyntax::default();
        self.error = None;
        self.candidates = None;
        self.matches.clear();
        self.marked.clear();
        self.selected = 0;
        self.first_visible = 0;
        let (query, pattern) = match &self.fixed_search {
            Some((query, true)) => (query.clone(), grep::Pattern::Word),
            Some((query, false)) => (query.clone(), grep::Pattern::Literal),
            None if self.source == Source::Todos => (
                format!(r"\b({})\b", crate::syntax::TODO_TAGS),
                grep::Pattern::Todo,
            ),
            None => (
                self.query().to_owned(),
                grep::Pattern::Regex {
                    whole_word: self.live_whole_word,
                },
            ),
        };
        (!query.is_empty()).then(|| {
            self.request(Work::Grep {
                scope,
                query,
                pattern,
                inputs,
            })
        })
    }

    fn refresh(&mut self) -> Option<Effect> {
        let candidates = self.candidates.clone()?;
        self.preview.clear();
        self.selected = 0;
        self.first_visible = 0;
        self.matches.clear();
        if let Some(search) = &mut self.pi_search {
            search.clear_query_results();
            if self.query().is_empty() {
                self.cancel();
                self.error = None;
                self.matches = self.scope_exchange_matches((0..candidates.len()).collect());
                return None;
            }
        }
        if self.is_exploration() {
            self.error = None;
            let query = self.query().to_lowercase();
            self.matches.extend(
                candidates
                    .iter()
                    .enumerate()
                    .filter_map(|(index, candidate)| {
                        (query.is_empty() || candidate.label.to_lowercase().contains(&query))
                            .then_some(index)
                    }),
            );
            return None;
        }
        Some(self.request(Work::Filter {
            candidates,
            query: self.query().to_owned(),
            mode: self.mode,
        }))
    }
}

impl Drop for Picker {
    fn drop(&mut self) {
        self.cancel();
    }
}

pub struct PickerRequest {
    work: Work,
    token: Arc<AtomicBool>,
    not_before: Option<Instant>,
    anchors: Option<Box<trail::Anchors>>,
}

pub struct PickerResponse {
    token: Arc<AtomicBool>,
    result: Result<Output, String>,
    restored: Option<trail::Restored>,
}

#[derive(Clone)]
enum ProjectScope {
    Automatic(Option<PathBuf>),
    Explicit(PathBuf),
}

impl ProjectScope {
    fn directory(&self, canceled: &AtomicBool) -> io::Result<Arc<Path>> {
        match self {
            Self::Explicit(path) => Ok(Arc::from(path.as_path())),
            Self::Automatic(dir) => git_root(dir.as_deref(), canceled),
        }
    }

    /// Use the checkout when possible, but allow project tools that do not
    /// require Git to fall back to the buffer's directory (or the launch cwd).
    fn filesystem_directory(&self, canceled: &AtomicBool) -> io::Result<Arc<Path>> {
        match self {
            Self::Explicit(path) => Ok(Arc::from(path.as_path())),
            Self::Automatic(dir) => {
                let dir = match dir {
                    Some(dir) => dir.clone(),
                    None => std::env::current_dir()?,
                };
                Ok(git_root(Some(&dir), canceled).unwrap_or_else(|_| Arc::from(dir)))
            }
        }
    }
}

enum Work {
    Discover(ProjectScope),
    Filesystem(ProjectScope),
    ChangedFiles(ProjectScope),
    Branches(ProjectScope),
    PiSessions(pi_sessions::Listing),
    Recent(Vec<PathBuf>),
    Projects {
        recent: Vec<PathBuf>,
        bases: Vec<PathBuf>,
        cwd: Option<PathBuf>,
    },
    Grep {
        scope: ProjectScope,
        query: String,
        pattern: grep::Pattern,
        inputs: grep::Inputs,
    },
    Filter {
        candidates: Arc<[Candidate]>,
        query: String,
        mode: SearchMode,
    },
}

enum Output {
    OutsideGit,
    Grep(Arc<[Candidate]>, usize),
    Candidates(Arc<[Candidate]>),
    Matches(Vec<usize>),
}

impl PickerRequest {
    pub fn canceled(&self) -> bool {
        self.token.load(Ordering::Relaxed)
    }

    pub fn not_before(&self) -> Option<Instant> {
        self.not_before
            .filter(|_| !self.token.load(Ordering::Relaxed))
    }

    pub fn run(self) -> PickerResponse {
        let result = if self.token.load(Ordering::Relaxed) {
            Err("Picker canceled".into())
        } else {
            match self.work {
                Work::Discover(scope) => {
                    paths::git_files(&scope, &self.token).map_err(|err| err.to_string())
                }
                Work::Filesystem(scope) => scope
                    .filesystem_directory(&self.token)
                    .and_then(|root| paths::filesystem(root, &self.token))
                    .map(Output::Candidates)
                    .map_err(|err| err.to_string()),
                Work::ChangedFiles(scope) => paths::changed(&scope, &self.token)
                    .map(Output::Candidates)
                    .map_err(|err| err.to_string()),
                Work::Branches(scope) => scope
                    .directory(&self.token)
                    .and_then(|dir| branches::list(&dir, &self.token))
                    .map(Output::Candidates)
                    .map_err(|err| err.to_string()),
                Work::PiSessions(listing) => listing
                    .list(&self.token)
                    .map(Output::Candidates)
                    .map_err(|error| error.to_string()),
                Work::Recent(paths) => Ok(Output::Candidates(
                    paths
                        .into_iter()
                        .take_while(|_| !self.token.load(Ordering::Relaxed))
                        .filter(|path| path.is_file())
                        .map(|path| Candidate {
                            label: path.display().to_string(),
                            target: Target::SavedPath(path),
                        })
                        .collect(),
                )),
                Work::Projects { recent, bases, cwd } => {
                    resume::find_projects(&recent, &bases, cwd.as_deref(), &self.token)
                        .map(|roots| {
                            Output::Candidates(
                                roots
                                    .into_iter()
                                    .map(|path| Candidate {
                                        label: path.display().to_string(),
                                        target: Target::Project(path),
                                    })
                                    .collect(),
                            )
                        })
                        .map_err(|err| err.to_string())
                }
                Work::Grep {
                    scope,
                    query,
                    pattern,
                    inputs,
                } => (if matches!(pattern, grep::Pattern::Todo) {
                    scope.filesystem_directory(&self.token)
                } else {
                    scope.directory(&self.token)
                })
                .and_then(|root| grep::discover(root, &query, pattern, inputs, &self.token))
                .map_err(|err| err.to_string()),
                Work::Filter {
                    candidates,
                    query,
                    mode,
                } => filter(&candidates, &query, mode, &self.token).map(Output::Matches),
            }
        };
        let restored = match (&result, self.anchors) {
            (Ok(Output::Candidates(rows) | Output::Grep(rows, _)), Some(anchors)) => {
                Some(anchors.resolve(rows, &self.token))
            }
            _ => None,
        };
        PickerResponse {
            token: self.token,
            result,
            restored,
        }
    }
}

fn git(dir: &Path, args: &[&str], limit: usize, canceled: &AtomicBool) -> io::Result<Vec<u8>> {
    let (status, output) = capture(
        Command::new("git").args(args).current_dir(dir),
        "Git",
        limit,
        canceled,
    )?;
    if !status.success() {
        return Err(if args[0] == "rev-parse" {
            io::Error::new(
                io::ErrorKind::NotFound,
                "No Git worktree found for the current document or directory",
            )
        } else {
            io::Error::other("Git could not list files")
        });
    }
    Ok(output)
}

fn capture(
    command: &mut Command,
    name: &str,
    limit: usize,
    canceled: &AtomicBool,
) -> io::Result<(std::process::ExitStatus, Vec<u8>)> {
    capture_input(
        command,
        name,
        limit,
        canceled,
        None,
        Instant::now() + Duration::from_secs(5),
    )
}

fn capture_input(
    command: &mut Command,
    name: &str,
    limit: usize,
    canceled: &AtomicBool,
    input: Option<crop::Rope>,
    deadline: Instant,
) -> io::Result<(std::process::ExitStatus, Vec<u8>)> {
    if canceled.load(Ordering::Relaxed) {
        return Err(io::Error::other("Picker canceled"));
    }
    let mut child = command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|error| {
            let tool = command.get_program().to_str().unwrap_or(name);
            super::tool_start_error(tool, command.get_current_dir(), error)
        })?;
    let mut pipe = child.stdout.take().expect("piped stdout");
    // Drain stdout concurrently with feeding a buffer: both pipes can fill.
    // On cancellation, killing the reader also releases a blocked writer.
    let writer = if let Some(text) = input {
        let mut stdin = child.stdin.take().expect("piped stdin");
        match thread::Builder::new().spawn(move || {
            for chunk in text.chunks() {
                stdin.write_all(chunk.as_bytes())?;
            }
            Ok::<_, io::Error>(())
        }) {
            Ok(writer) => Some(writer),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        }
    } else {
        None
    };
    let check_budget = || {
        if canceled.load(Ordering::Relaxed) {
            Err(io::Error::other("Picker canceled"))
        } else if Instant::now() >= deadline {
            Err(io::Error::other(format!(
                "{name} exceeded picker time limit"
            )))
        } else {
            Ok(())
        }
    };
    let mut output = Vec::new();
    let status = (|| {
        const POLL_INTERVAL: Timespec = Timespec {
            tv_sec: 0,
            tv_nsec: 25_000_000,
        };
        let mut chunk = [0; 8192];
        loop {
            check_budget()?;
            match poll(
                &mut [PollFd::new(&pipe, PollFlags::IN)],
                Some(&POLL_INTERVAL),
            ) {
                Ok(0) | Err(rustix::io::Errno::INTR) => continue,
                Ok(_) => {}
                Err(error) => return Err(error.into()),
            }
            let n = pipe.read(&mut chunk)?;
            if n == 0 {
                break;
            }
            if output.len() + n > limit {
                return Err(io::Error::other(format!(
                    "{name} output exceeds picker limit"
                )));
            }
            output.extend_from_slice(&chunk[..n]);
        }
        loop {
            check_budget()?;
            if let Some(status) = child.try_wait()? {
                return Ok(status);
            }
            thread::sleep(Duration::from_millis(5));
        }
    })();
    drop(pipe);
    if status.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    if let Some(writer) = writer {
        let written = writer
            .join()
            .map_err(|_| io::Error::other("Picker input failed"))?;
        if status
            .as_ref()
            .is_ok_and(|s| matches!(s.code(), Some(0 | 1)))
        {
            written?;
        }
    }
    Ok((status?, output))
}

fn git_root(dir: Option<&Path>, canceled: &AtomicBool) -> io::Result<Arc<Path>> {
    let cwd;
    let dir = if let Some(dir) = dir {
        dir
    } else {
        cwd = std::env::current_dir()?;
        &cwd
    };
    let root = git(dir, &["rev-parse", "--show-toplevel"], 64 * 1024, canceled)?;
    Ok(Path::new(OsStr::from_bytes(root.strip_suffix(b"\n").unwrap_or(&root))).into())
}

fn discover_git(root: Arc<Path>, canceled: &AtomicBool) -> io::Result<Arc<[Candidate]>> {
    let paths = git(
        &root,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            "--deduplicate",
        ],
        MAX_GIT_OUTPUT,
        canceled,
    )?;
    let mut candidates = Vec::new();
    for bytes in paths
        .split(|&byte| byte == 0)
        .filter(|part| !part.is_empty())
    {
        if canceled.load(Ordering::Relaxed) {
            return Err(io::Error::other("Picker canceled"));
        }
        if candidates.len() == MAX_CANDIDATES {
            return Err(io::Error::other("Git file list exceeds 250,000 paths"));
        }
        let path = Path::new(OsStr::from_bytes(bytes));
        candidates.push(Candidate {
            label: path.to_string_lossy().into_owned(),
            target: Target::Path {
                root: root.clone(),
                relative: path.to_path_buf(),
            },
        });
    }
    candidates.sort_unstable_by(|a, b| {
        let (Target::Path { relative: a, .. }, Target::Path { relative: b, .. }) =
            (&a.target, &b.target)
        else {
            unreachable!()
        };
        a.cmp(b)
    });
    Ok(candidates.into())
}

fn filter(
    candidates: &[Candidate],
    query: &str,
    mode: SearchMode,
    canceled: &AtomicBool,
) -> Result<Vec<usize>, String> {
    if query.is_empty() {
        return Ok((0..candidates.len()).collect());
    }
    let mut matches = filter_matches(candidates, query, mode, canceled)?;
    if mode != SearchMode::Regex
        && candidates
            .first()
            .is_some_and(|item| matches!(item.target, Target::Keybinding(..)))
    {
        let (literal, insensitive) = match mode {
            SearchMode::Exact => exact_literal(query, false),
            _ => (query, !query.chars().any(char::is_uppercase)),
        };
        let starts_with = |text: &str| {
            if insensitive {
                text.get(..literal.len())
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(literal))
            } else {
                text.starts_with(literal)
            }
        };
        // Keep the original ranking within each tier. A literal key wins,
        // followed by action prefixes, then matches anywhere else.
        matches.sort_by_key(|&index| {
            let Target::Keybinding(binding, _) = &candidates[index].target else {
                return 2;
            };
            if binding.mapping == literal {
                0
            } else if starts_with(binding.mapping)
                || starts_with(binding.alias)
                || starts_with(binding.description)
            {
                1
            } else {
                2
            }
        });
    }
    Ok(matches)
}

fn filter_matches(
    candidates: &[Candidate],
    query: &str,
    mode: SearchMode,
    canceled: &AtomicBool,
) -> Result<Vec<usize>, String> {
    if mode != SearchMode::Fuzzy {
        let exact;
        let query = if mode == SearchMode::Exact {
            let Some(pattern) = exact_pattern(query, false) else {
                return Ok((0..candidates.len()).collect());
            };
            exact = pattern;
            exact.as_str()
        } else {
            query
        };
        if candidates
            .first()
            .is_some_and(|item| item.target.search_fields(&item.label).is_some())
        {
            let fields = candidates
                .iter()
                .flat_map(|item| item.target.search_fields(&item.label).unwrap());
            let mut matches = pcre::filter(query, fields, canceled)?;
            matches.iter_mut().for_each(|index| *index /= 2);
            matches.dedup();
            return Ok(matches);
        }
        return pcre::filter(
            query,
            candidates.iter().map(|item| item.label.as_str()),
            canceled,
        );
    }
    let pattern = Pattern::parse(query, CaseMatching::Smart, Normalization::Smart);
    let mut matcher = Matcher::new(Config::DEFAULT.match_paths());
    let mut utf32 = Vec::new();
    let mut ranked = Vec::new();
    for (index, item) in candidates.iter().enumerate() {
        if canceled.load(Ordering::Relaxed) {
            return Err("Picker canceled".into());
        }
        let score = if let Some([path, line]) = item.target.search_fields(&item.label) {
            pattern
                .score(Utf32Str::new(path, &mut utf32), &mut matcher)
                .max(pattern.score(Utf32Str::new(line, &mut utf32), &mut matcher))
        } else {
            pattern.score(Utf32Str::new(&item.label, &mut utf32), &mut matcher)
        };
        if let Some(score) = score {
            ranked.push((std::cmp::Reverse(score), index));
        }
    }
    ranked.sort_unstable();
    Ok(ranked.into_iter().map(|(_, index)| index).collect())
}

impl Workspace {
    pub fn picker(&self) -> Option<&Picker> {
        self.picker.as_ref()
    }

    pub(crate) fn picker_mut(&mut self) -> Option<&mut Picker> {
        let picker = self.picker.as_ref()?;
        if !picker.marked.is_empty() && picker.marked.counts.is_none() {
            let counts = picker.mark_counts(self);
            self.picker.as_mut()?.marked.counts = Some(counts);
        }
        self.picker.as_mut()
    }

    pub(super) fn set_project_root(&mut self, path: Option<PathBuf>) {
        if let Some(mut path) = path {
            if let Ok(rest) = path.strip_prefix("~")
                && let Some(home) = std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .filter(|p| p.is_absolute())
            {
                path = home.join(rest);
            }
            match path.canonicalize() {
                Ok(root) if root.is_dir() => self.project_root = Some(root),
                Ok(_) => {
                    self.message = format!("Not a directory: {}", path.display());
                    return;
                }
                Err(error) => {
                    self.message = format!("Cannot set project root {}: {error}", path.display());
                    return;
                }
            }
        }
        self.message = self.project_root.as_ref().map_or_else(
            || "Project root: automatic (focused document's Git checkout)".into(),
            |root| format!("Project root: {}", root.display()),
        );
    }

    fn scoped_project_root(&self) -> Option<&Path> {
        self.project_root
            .as_deref()
            .or_else(|| self.explorer_root())
    }

    pub(super) fn git_project_directory(&self) -> Option<&Path> {
        self.scoped_project_root()
            .or_else(|| self.document.local_source_path().and_then(Path::parent))
            .or(self.launch_directory.as_deref())
    }

    pub(crate) fn pinned_project(&self) -> Option<&Path> {
        self.project_root.as_deref()
    }

    pub(crate) fn status_file_path(&self) -> Option<String> {
        let path = self.document.local_source_path()?;
        let root = self
            .scoped_project_root()
            .or_else(|| self.document.checkout_root())
            .or(self.launch_directory.as_deref());
        let home = std::env::var_os("HOME");
        Some(crate::project_path::display(
            path,
            root,
            home.as_deref().map(Path::new),
        ))
    }

    fn project_scope(&self) -> ProjectScope {
        match self.scoped_project_root() {
            Some(root) => ProjectScope::Explicit(root.to_path_buf()),
            None => ProjectScope::Automatic(
                self.document
                    .local_source_path()
                    .and_then(Path::parent)
                    .map(Path::to_path_buf),
            ),
        }
    }

    pub(super) fn start_picker(&mut self, git_query: Option<&str>) -> Option<Effect> {
        if self.modal.mode() != Mode::Normal || self.history_selection.is_some() {
            return None;
        }
        self.cancel_open();
        self.cancel_clipboard_paste();
        let mut picker = Picker::new(if git_query.is_some() {
            Source::Git
        } else {
            Source::Documents
        });
        picker.path_origin = self.path_insertion_origin(picker.source);
        let effect = if let Some(query) = git_query {
            if !query.is_empty() {
                *picker.query_editor_mut() = PromptEditor::new(query, MAX_PATTERN_BYTES);
            }
            Some(picker.request(Work::Discover(self.project_scope())))
        } else {
            picker.candidates = Some(self.document_candidates());
            picker.refresh()
        };
        self.picker = Some(picker);
        effect
    }

    fn start_picker_work(&mut self, source: Source, work: Work) -> Option<Effect> {
        self.cancel_open();
        self.cancel_clipboard_paste();
        let mut picker = Picker::new(source);
        picker.path_origin = self.path_insertion_origin(source);
        let effect = picker.request(work);
        self.picker = Some(picker);
        Some(effect)
    }

    pub(super) fn start_filesystem_picker(&mut self) -> Option<Effect> {
        self.start_picker_work(Source::Filesystem, Work::Filesystem(self.project_scope()))
    }

    pub(super) fn start_changed_files_picker(&mut self) -> Option<Effect> {
        self.start_picker_work(
            Source::ChangedFiles,
            Work::ChangedFiles(self.project_scope()),
        )
    }

    pub(super) fn start_diagnostics_picker(&mut self) -> Option<Effect> {
        self.cancel_open();
        self.cancel_clipboard_paste();
        let candidates = self
            .open_documents()
            .filter(|(_, doc)| !doc.diagnostics().is_empty())
            .filter_map(|(id, doc)| Some((id, doc, self.open_item(id)?.document_label())))
            .flat_map(|(document, doc, label)| {
                doc.diagnostics().iter().map(move |issue| Candidate {
                    label: format!("{label}:{}", issue.line + 1),
                    target: Target::Diagnostic {
                        document,
                        revision: doc.revision(),
                        issue: issue.clone(),
                        detail: format!(
                            "{}: {}",
                            issue.severity.label(),
                            issue.message.replace('\r', "").replace('\n', "  "),
                        ),
                    },
                })
            })
            .collect();
        self.picker = Some(Picker::with_candidates(Source::Diagnostics, candidates));
        None
    }

    pub(super) fn start_todo_picker(&mut self) -> Option<Effect> {
        self.start_todo_search(grep::Options::default())
    }

    fn start_todo_search(&mut self, options: grep::Options) -> Option<Effect> {
        self.cancel_open();
        self.cancel_clipboard_paste();
        let mut picker = Picker::new(Source::Todos);
        picker.grep_options = options;
        let effect = picker.refresh_grep(self.project_scope(), grep::Inputs::new(self, options));
        self.picker = Some(picker);
        effect
    }

    pub(super) fn start_buffer_keymaps(&mut self) {
        self.start_keymaps(self.buffer_keymap_scope());
    }

    pub(super) fn buffer_keymap_scope(&self) -> Scope {
        let mut origin = Scope::new(Context::File);
        if self.is_terminal_buffer(self.active_document_id()) {
            origin.context = Context::Terminal;
            origin.shell_focus = self.terminal_programs().any(|(id, program)| {
                id == self.active_document_id()
                    && !matches!(program, super::TerminalProgram::LazyGit(_))
            });
        } else if self.diff_tool_focus() {
            origin.context = Context::GitDiff;
        } else if self.is_explorer(self.active_document_id()) {
            origin.context = Context::Explorer;
        } else if self.document.is_pi_draft() {
            origin.context = Context::PiDraft;
        } else if self.document.rendered_markdown().is_some() {
            origin.language = Some("rendered-markdown");
            origin.markdown_outline = true;
            if self.document.is_pi() {
                origin.context = Context::PiTranscript;
                origin.file_references = true;
                origin.saved_pi_history = self.pi_history_focused();
            }
        } else {
            origin.file_references = self.file_reference_available();
            origin.markdown_outline = self.document.has_markdown_outline();
            origin.language = match self
                .document
                .path()
                .and_then(Path::extension)
                .and_then(OsStr::to_str)
            {
                Some("rs") => Some("rust"),
                Some("py" | "pyi") => Some("python"),
                Some("js" | "jsx" | "ts" | "tsx") => Some("js-ts"),
                Some("html")
                    if self
                        .document
                        .path()
                        .is_some_and(crate::angular::named_template) =>
                {
                    Some("angular")
                }
                _ => None,
            };
        }
        origin
    }

    pub(super) fn start_keymaps(&mut self, origin: Scope) {
        self.cancel_open();
        self.cancel_clipboard_paste();
        let scope = KeymapScope {
            origin,
            all: false,
            example: false,
            previous: self.picker.take().map(Box::new),
        };
        let mut picker =
            Picker::with_candidates(Source::Keybindings, Picker::keymap_candidates(&scope));
        picker.keymap_scope = Some(scope);
        self.picker = Some(picker);
    }

    pub(super) fn start_recent_files(&mut self) -> Option<Effect> {
        let paths = self.recent_paths();
        self.start_picker_work(Source::Recent, Work::Recent(paths))
    }

    pub(super) fn start_projects(&mut self) -> Option<Effect> {
        let recent = self.recent_paths();
        let mut bases: Vec<_> = std::env::var_os("DEN_PROJECT_DIRS")
            .as_deref()
            .map(|value| {
                std::env::split_paths(value)
                    .filter(|path| !path.as_os_str().is_empty())
                    .take(32)
                    .collect()
            })
            .unwrap_or_else(|| {
                std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .map(|home| {
                        vec![
                            home.join("Projects"),
                            home.join(".config/nvim"),
                            home.join(".dotfiles"),
                            home.join("vault"),
                        ]
                    })
                    .unwrap_or_default()
            });
        if let Some(root) = &self.project_root {
            bases.insert(0, root.clone());
        }
        let cwd = std::env::current_dir().ok();
        bases.extend(cwd.iter().cloned());
        self.start_picker_work(Source::Projects, Work::Projects { recent, bases, cwd })
    }

    pub(super) fn select_project(&mut self, root: &Path) -> Option<Effect> {
        let root = match root.canonicalize() {
            Ok(root) if root.is_dir() => root,
            _ => {
                self.message = "Project directory is no longer available".into();
                return None;
            }
        };
        // Visiting a checkout scopes this picker, not subsequent commands.
        self.start_picker_work(Source::Git, Work::Discover(ProjectScope::Explicit(root)))
    }

    fn bookmark_candidates(&self, root: &Path) -> Arc<[Candidate]> {
        self.bookmarks_at(root)
            .iter()
            .enumerate()
            .map(|(index, path)| Candidate {
                label: format!(
                    "{}  {}",
                    index + 1,
                    path.strip_prefix(root).unwrap_or(path).display()
                ),
                target: Target::SavedPath(path.clone()),
            })
            .collect()
    }

    pub(super) fn visit_bookmark(&mut self, slot: usize) -> Option<Effect> {
        let Some(path) = self
            .bookmark_scope()
            .and_then(|root| self.bookmarks_at(&root).get(slot).cloned())
        else {
            self.message = format!("No project bookmark in slot {}", slot + 1);
            return None;
        };
        self.accept_candidate(&Target::SavedPath(path), None)
    }

    pub(super) fn start_bookmark_picker(&mut self) -> Option<Effect> {
        let Some(root) = self.bookmark_scope() else {
            self.message = "No project bookmarks here; use :project PATH".into();
            return None;
        };
        self.cancel_open();
        self.cancel_clipboard_paste();
        let mut picker = Picker::new(Source::Bookmarks);
        picker.candidates = Some(self.bookmark_candidates(&root));
        picker.bookmark_root = Some(root);
        let effect = picker.refresh();
        self.picker = Some(picker);
        effect
    }

    fn manage_bookmark(&mut self, edit: BookmarkEdit) -> Option<Effect> {
        let picker = self.picker.as_ref()?;
        let root = picker.bookmark_root.clone()?;
        let Target::SavedPath(path) = picker.target(picker.selected)? else {
            return None;
        };
        let path = path.clone();
        let moved = matches!(edit, BookmarkEdit::Move(_));
        if !self.edit_bookmark(&root, &path, edit) {
            return None;
        }
        let candidates = self.bookmark_candidates(&root);
        let picker = self.picker.as_mut()?;
        picker.candidates = Some(candidates);
        picker.marked.clear(); // Membership and order changed, so old indices are no longer valid.
        picker.reselect_bookmark = moved.then_some(path);
        picker.refresh()
    }

    pub(super) fn start_live_grep(&mut self, whole_word: bool) {
        self.cancel_open();
        self.cancel_clipboard_paste();
        let mut picker = Picker::new(Source::LiveGrep);
        picker.live_whole_word = whole_word;
        picker.grep_options.case = grep::Case::Smart;
        self.picker = Some(picker);
    }

    pub(super) fn start_word_grep(&mut self) -> Option<Effect> {
        let cursor = self.view.cursor;
        let Some((range, true)) = crate::editing::motions::word_on_line(&self.document, cursor)
            .filter(|(range, _)| range.contains(&cursor))
        else {
            self.message = "No word under the cursor".into();
            return None;
        };
        if range.len() > MAX_PATTERN_BYTES {
            self.message = "Search limited to 4 KiB patterns".into();
            return None;
        }
        self.start_grep(self.document.slice(range), true, grep::Options::default())
    }

    pub(super) fn start_grep(
        &mut self,
        query: String,
        whole_word: bool,
        options: grep::Options,
    ) -> Option<Effect> {
        self.submit_grep_prompt(query, whole_word, options, None)
    }

    pub(super) fn restore_grep_edit(&mut self, previous: LastPicker) -> Option<Effect> {
        self.last_picker = Some(previous);
        self.resume_picker()
    }

    pub(super) fn submit_grep_prompt(
        &mut self,
        query: String,
        whole_word: bool,
        options: grep::Options,
        previous: Option<LastPicker>,
    ) -> Option<Effect> {
        if query.is_empty() {
            return previous.and_then(|previous| self.restore_grep_edit(previous));
        }
        let scope = previous
            .as_ref()
            .and_then(LastPicker::scope)
            .unwrap_or_else(|| self.project_scope());
        if let Some(previous) = previous {
            self.last_picker = Some(previous);
        }
        self.stop_recording("project search not supported");
        self.cancel_open();
        self.cancel_clipboard_paste();
        let mut picker = Picker::new(Source::Grep);
        picker.fixed_search = Some((query, whole_word));
        picker.grep_options = options;
        let effect = picker.refresh_grep(scope, grep::Inputs::new(self, options));
        self.picker = Some(picker);
        effect
    }

    pub(super) fn start_pi_sessions_picker(&mut self, directory: PathBuf) -> Option<Effect> {
        let attached = self
            .attached_pi_generation()
            .and_then(|_| self.active_pi_session_path())
            .map(|path| (path, self.pi_session_name()));
        let listing = pi_sessions::Listing::new(directory, attached);
        self.start_picker_work(Source::PiSessions, Work::PiSessions(listing))
    }

    pub(super) fn start_branches_picker(&mut self) -> Option<Effect> {
        self.start_picker_work(Source::Branches, Work::Branches(self.project_scope()))
    }

    /// The terminal must drain the accepting burst before a synchronous action
    /// can draw a new input owner. Asynchronous file opens drain at completion.
    pub fn picker_accepts_synchronously(&self, input: &Input) -> bool {
        let Some(picker) = &self.picker else {
            return false;
        };
        if self.input_owner() != super::InputOwner::Picker
            || !picker.results_visible
            || picker.pending.is_some()
            || picker.acceptance.is_some()
            || picker.query_editor().editor.modal.rejecting_insert()
        {
            return false;
        }
        let Some(action) = picker.key_for(input).action() else {
            return false;
        };
        if action == Action::InsertPath {
            return self.picker_path_can_land(picker);
        }
        if action == Action::Pin {
            return !picker.is_empty() || !picker.marked.is_empty();
        }
        if !action.accepts_result() || !picker.marked.is_empty() {
            return false; // A marked batch uses the guarded file-open reply.
        }
        matches!(
            picker.target(picker.selection()),
            Some(
                Target::Document { .. }
                | Target::Diagnostic { .. }
                | Target::Project(_)
                | Target::Register(_)
                | Target::Branch { .. }
                | Target::PiModel { .. }
                | Target::PiThinking { .. }
                | Target::PiSession { .. }
                | Target::PiCommand { .. }
                | Target::Nest { .. }
                | Target::MarkdownHeading { .. }
                | Target::PiExchange(_)
                // An exploration visit can move within this file, open
                // another file, or start a comparison. Fence before dispatch.
                | Target::Exploration(_)
            )
        )
    }

    pub(super) fn picker_input(&mut self, input: Input) -> Option<Effect> {
        let picker = self.picker.as_mut()?;
        // Never carry an acceptance across a query edit, mode/context change,
        // or cancellation. Repeated accepts don't stack or change the split.
        if picker.acceptance.is_some() {
            if picker
                .key_for(&input)
                .action()
                .is_some_and(Action::accepts_result)
            {
                return None;
            }
            picker.acceptance = None;
            if matches!(input, Input::Escape | Input::Control('c')) {
                return None;
            }
        }
        let editor = &mut picker.query_editor_mut().editor;
        if editor.discard_rejected_insert_input(&input) {
            self.message.clone_from(&editor.message);
            return None;
        }
        // Ending a rejected insert can change the query mode.
        let mut action = match picker.key_for(&input) {
            Key::Run(action) => Some(action),
            Key::Query => None,
            Key::Unavailable => {
                picker.remove_pending = false;
                return None;
            }
        };
        if picker.review.is_some() && input == Input::Escape {
            picker.review_marks();
            return None;
        }
        if action == Some(Action::Close) {
            if picker.is_pi_question() {
                self.picker = None;
                return self.cancel_pi_choice();
            }
            if let Some(last) = LastPicker::capture(picker) {
                self.last_picker = Some(last);
            }
            self.picker = picker
                .keymap_scope
                .as_mut()
                .and_then(|scope| scope.previous.take())
                .map(|previous| *previous);
            self.record_usage_key("Picker", &input);
            return None;
        }
        let actions = picker.actions();
        let editor = &mut picker.query_editor_mut().editor;
        if editor.prompt.is_none()
            && actions.supports(Action::Help)
            && editor.modal.take_keymap_request(&input)
        {
            self.start_keymaps(Scope::for_picker(actions));
            return None;
        }
        if picker.review.is_some()
            && !action.is_some_and(|action| {
                action.accepts_result()
                    || matches!(
                        action,
                        Action::Previous
                            | Action::Next
                            | Action::Mark
                            | Action::ReviewMarks
                            | Action::ClearMarks
                            | Action::InsertPath
                            | Action::Pin
                            | Action::EditSearch
                            | Action::SearchCase
                            | Action::SearchDisk
                    )
            })
        {
            return None;
        }

        // These sequences belong to result management, not to the modal query.
        let editor = &picker.query_editor().editor;
        if actions.supports(Action::Remove)
            && editor.modal.mode() == Mode::Normal
            && editor.prompt.is_none()
            && (action.is_none()
                || matches!(
                    action,
                    Some(
                        Action::MoveBookmarkDown
                            | Action::MoveBookmarkUp
                            | Action::Accept
                            | Action::SplitBelow
                            | Action::Previous
                            | Action::Next
                            | Action::CycleFilter
                    )
                ))
        {
            let pending = std::mem::take(&mut picker.remove_pending);
            if input == Input::Char('d') {
                if !pending {
                    picker.remove_pending = true;
                    return None;
                }
                action = Some(Action::Remove);
            } else if pending {
                picker.query_editor_mut().handle(
                    Input::Char('d'),
                    &mut crate::workspace::modal_target::EditSession::new(
                        &mut self.registers,
                        &mut self.macro_slots,
                        &mut self.usage.delta,
                    ),
                );
                if matches!(
                    action,
                    Some(Action::MoveBookmarkDown | Action::MoveBookmarkUp)
                ) {
                    action = None;
                }
            }
        }

        if let Some(action) = action {
            return self.run_picker_action(action, input);
        }

        if picker.is_live_grep() && !picker.marked.is_empty() && input != Input::Escape {
            // Editing a live grep query would replace the marked source.
            return None;
        }
        let (effect, changed) = picker.query_editor_mut().handle(
            input,
            &mut crate::workspace::modal_target::EditSession::new(
                &mut self.registers,
                &mut self.macro_slots,
                &mut self.usage.delta,
            ),
        );
        let editor = &mut picker.query_editor_mut().editor;
        if editor.modal.rejecting_insert() {
            self.message.clone_from(&editor.message);
        }
        if changed && picker.is_live_grep() {
            self.rerun_grep()
        } else if changed {
            picker.refresh()
        } else {
            effect
        }
    }

    fn run_picker_action(&mut self, action: Action, input: Input) -> Option<Effect> {
        use Action::*;
        let picker = self.picker.as_mut()?;
        if matches!(action, Mark | ReviewMarks | ClearMarks | InsertPath | Pin) {
            picker.remove_pending = false;
        }
        if action.needs_results() && !picker.results_visible {
            self.message = "Resize to view results".into();
            if action.accepts_result() || matches!(action, Previous | Next) {
                self.record_usage_key("Picker", &input);
            }
            return None;
        }
        if picker.pending.is_some()
            && (action.accepts_result()
                || matches!(
                    action,
                    Previous | Next | Mark | ReviewMarks | ClearMarks | InsertPath
                ))
        {
            if action.accepts_result() {
                picker.error = None;
                picker.acceptance = Some(input);
            } else {
                picker.error = Some("Wait for picker results".into());
                if matches!(action, Previous | Next) {
                    self.record_usage_key("Picker", &input);
                }
            }
            return None;
        }
        match action {
            Example => {
                let scope = picker.keymap_scope.as_mut()?;
                scope.example = !scope.example;
                self.record_usage_key("Picker", &input);
                None
            }
            ToggleScope => picker.toggle_keymap_scope(),
            ReviewMarks | ClearMarks => {
                if action == ReviewMarks || picker.review.is_some() {
                    picker.review_marks();
                }
                if action == ClearMarks {
                    picker.marked.clear();
                    picker.error = None;
                }
                None
            }
            UseFilesystem => {
                picker.source = Source::Filesystem;
                picker.offer_filesystem = false;
                picker.acceptance = None;
                let scope = picker.scope.clone()?;
                Some(picker.request(Work::Filesystem(scope)))
            }
            TogglePiReplies => {
                picker.toggle_pi_replies();
                None
            }
            RefreshPiCommands => self.refresh_pi_commands_picker(),
            TogglePiSessionScope => {
                let other = if picker.shows_all_pi_sessions() {
                    pi_sessions::Scope::Current
                } else {
                    pi_sessions::Scope::All
                };
                let mut listing = picker.pi_sessions.clone()?;
                listing.scope = other;
                picker.acceptance = None;
                picker.candidates = None;
                picker.matches.clear();
                picker.selected = 0;
                picker.first_visible = 0;
                let effect = picker.request(Work::PiSessions(listing));
                self.record_usage_key(Context::PiSessions.label(), &input);
                Some(effect)
            }
            EditSearch | SearchCase | SearchDisk => {
                if !picker.marked.is_empty() {
                    self.message =
                        "Ctrl-q to pin or Ctrl-z to clear marks before searching again".into();
                    return None;
                }
                match action {
                    EditSearch => {
                        let (query, word) = picker.fixed_search.clone()?;
                        let options = picker.grep_options;
                        let previous = LastPicker::capture(picker)?;
                        self.picker = None;
                        self.edit_grep_prompt(&query, word, options, previous);
                        None
                    }
                    SearchCase => {
                        picker.grep_options.case.toggle();
                        self.rerun_grep()
                    }
                    _ => {
                        picker.grep_options.disk_only = !picker.grep_options.disk_only;
                        self.rerun_grep()
                    }
                }
            }
            Pin => {
                if let Some(last) = LastPicker::capture(picker) {
                    self.last_picker = Some(last);
                }
                self.record_usage_key("Picker", &input);
                self.pin_quickfix();
                None
            }
            Mark => {
                if picker.is_empty() {
                    return None;
                }
                if !picker.marked.toggle(&picker.matches, picker.selected) {
                    picker.error = Some(format!("Mark at most {} results", quickfix::MAX_ENTRIES));
                    return None;
                }
                picker.error = None;
                if let Some(filtered) = &picker.review {
                    let removed = picker.matches.remove(picker.selected);
                    if !filtered.matches.contains(&removed) {
                        picker.marked.hidden = picker.marked.hidden.saturating_sub(1);
                    }
                    if picker.is_empty() {
                        picker.review_marks();
                    } else {
                        picker.selected %= picker.len();
                    }
                } else {
                    picker.selected = (picker.selected + 1) % picker.len();
                }
                self.record_usage_key("Picker", &input);
                None
            }
            Remove => {
                if picker.source == Source::Quickfix {
                    self.record_usage("Quickfix dd".into());
                    self.remove_quickfix()
                } else {
                    self.record_usage("Bookmark dd".into());
                    self.manage_bookmark(BookmarkEdit::Remove)
                }
            }
            ClearRegister => self.clear_picker_register(&input),
            MoveBookmarkDown | MoveBookmarkUp => {
                self.record_usage_key("Bookmark", &input);
                self.manage_bookmark(BookmarkEdit::Move(if action == MoveBookmarkDown {
                    1
                } else {
                    -1
                }))
            }
            PauseExploration => {
                self.coverage_command(super::coverage::CoverageCommand::Pause);
                self.open_exploration_menu()
            }
            ResetExploration | DeleteExploration => {
                let Some(Target::Exploration(menu::Choice::Resume { id, target })) =
                    picker.target(picker.selection())
                else {
                    picker.error = Some("Select a saved exploration first".into());
                    return None;
                };
                let (id, target) = (*id, target.clone());
                self.picker = None;
                self.confirm_exploration(id, target, action == DeleteExploration);
                None
            }
            InsertPath => {
                self.record_usage_key("Picker", &input);
                self.insert_picker_path();
                None
            }
            FocusWindow => {
                if !picker.marked.is_empty() {
                    self.message = "Clear marks to focus a single window".into();
                    return None;
                }
                let Target::Document { id, .. } = picker.target(picker.selection())? else {
                    return None;
                };
                let id = *id;
                let last = LastPicker::capture(picker);
                self.record_usage_key("Picker", &input);
                match self.focus_open_item_window(id) {
                    Ok(()) => {
                        self.picker = None;
                        self.last_picker = last;
                    }
                    Err(message) => self.message = message.into(),
                }
                None
            }
            CycleFilter => {
                picker.query_editor_mut().editor.cancel_search();
                let next = picker.mode.next();
                let target = &picker.queries[next.index()];
                if target.editor.document.revision() == 0
                    && target.editor.modal.mode() == Mode::Insert
                    && target.text() != picker.query()
                {
                    picker.queries[next.index()] =
                        PromptEditor::new(picker.query(), MAX_PATTERN_BYTES);
                }
                picker.mode = next;
                let effect = picker.refresh();
                self.record_usage_key("Picker", &input);
                effect
            }
            Previous | Next => {
                let selected = picker.selected;
                picker.selected = if action == Previous {
                    picker
                        .selected
                        .checked_sub(1)
                        .unwrap_or_else(|| picker.len().saturating_sub(1))
                } else {
                    (picker.selected + 1).checked_rem(picker.len()).unwrap_or(0)
                };
                if selected != picker.selected
                    && let Some(search) = &mut picker.pi_search
                {
                    search.clear_hidden_reply();
                }
                if picker.is_exploration() {
                    picker.error = None;
                }
                self.record_usage_key("Picker", &input);
                None
            }
            Accept | SplitBelow | SplitRight => {
                let split = match action {
                    SplitBelow => Some(Axis::Rows),
                    SplitRight => Some(Axis::Columns),
                    _ => None,
                };
                self.record_usage_key("Picker", &input);
                self.accept_picker_selection(split)
            }
            Close | Help | QueryEnd => None, // Handled alongside the modal query.
        }
    }

    fn accept_picker_selection(&mut self, split: Option<Axis>) -> Option<Effect> {
        let picker = self.picker.as_ref()?;
        if let Some(last) = LastPicker::capture(picker) {
            self.last_picker = Some(last);
        }
        if !picker.marked.is_empty() {
            let picker = self.picker.take()?;
            let effect = picker.candidates.as_ref().and_then(|candidates| {
                let rows = picker
                    .marked
                    .order
                    .iter()
                    .filter_map(|&index| Some((index, &candidates.get(index)?.target)));
                self.request_picker_batch(rows, split, picker.source == Source::Quickfix)
            });
            self.picker = Some(picker);
            return effect;
        }
        let &index = picker.matches.get(picker.selected)?;
        let picker = self.picker.take()?;
        let candidate = &picker.candidates.as_ref()?[index];
        let effect = match (picker.source, &candidate.target) {
            (Source::Exploration(list), Target::Exploration(choice)) => {
                self.accept_exploration(list, choice.clone())
            }
            (Source::Quickfix, _) => self.open_quickfix(index, split),
            (Source::Registers, Target::Register(entry)) => self.put_picker_register(entry),
            _ => self.accept_candidate(&candidate.target, split),
        };
        if matches!(effect, Some(Effect::Open(_))) {
            self.guard_picker_open();
            self.picker = Some(picker);
        } else if !picker.is_exploration() && effect.is_none() && !self.message.is_empty() {
            self.picker = Some(picker);
        }
        effect
    }

    fn rerun_grep(&mut self) -> Option<Effect> {
        let picker = self.picker.as_ref()?;
        let scope = picker.scope.clone().unwrap_or_else(|| self.project_scope());
        let inputs = grep::Inputs::new(self, picker.grep_options);
        self.picker.as_mut()?.refresh_grep(scope, inputs)
    }

    pub fn finish_picker(&mut self, response: PickerResponse) -> Option<Effect> {
        if let Some(effect) = self.apply_picker_response(response) {
            return Some(effect);
        }
        let accept = self.take_picker_acceptance()?;
        self.picker_input(accept)
    }

    fn picker_has_ready_acceptance(&self) -> bool {
        self.picker
            .as_ref()
            .is_some_and(|picker| picker.pending.is_none() && picker.acceptance.is_some())
    }

    pub fn picker_acceptance_ready(&self) -> bool {
        self.picker_has_ready_acceptance() && self.input_owner() == super::InputOwner::Picker
    }

    pub fn take_picker_acceptance(&mut self) -> Option<Input> {
        if !self.picker_has_ready_acceptance() {
            return None;
        }
        let accepted = self.picker.as_mut()?.acceptance.take()?;
        (self.input_owner() == super::InputOwner::Picker).then_some(accepted)
    }

    /// The terminal uses the two phases separately so it can fence buffered
    /// input before a synchronous acceptance transfers focus to a document.
    pub fn apply_picker_response(&mut self, response: PickerResponse) -> Option<Effect> {
        let picker = self.picker.as_mut()?.find_pending(&response.token)?;
        picker.pending = None;
        picker.error = None;
        if let Ok(Output::Grep(_, count)) = &response.result {
            picker.modified_count = *count;
        }
        let effect = match response.result {
            Ok(Output::OutsideGit) => {
                picker.offer_filesystem = true;
                picker.acceptance = None;
                picker.error = Some("No Git worktree · Ctrl-f: search filesystem (sF)".into());
                None
            }
            Ok(Output::Candidates(candidates) | Output::Grep(candidates, _)) => {
                picker.restore = response.restored;
                if picker.source == Source::LiveGrep {
                    picker.matches = (0..candidates.len()).collect();
                    picker.candidates = Some(candidates);
                    picker.finish_ranking();
                    None
                } else {
                    picker.candidates = Some(candidates);
                    picker.refresh()
                }
            }
            Ok(Output::Matches(matches)) => {
                picker.matches = picker.scope_exchange_matches(matches);
                picker.finish_ranking();
                if let Some(path) = picker.reselect_bookmark.take()
                    && let Some(index) = (0..picker.len()).find(|&row| matches!(picker.target(row), Some(Target::SavedPath(candidate)) if *candidate == path))
                {
                    picker.selected = index;
                }
                None
            }
            Err(error) => {
                picker.acceptance = None;
                self.usage.remember_feedback(&error);
                picker.error = Some(error);
                None
            }
        };
        // Results can still update a parked picker, but a queued Enter may
        // only transfer focus while the picker itself owns input.
        if self.picker_has_ready_acceptance()
            && self.input_owner() != super::InputOwner::Picker
            && let Some(picker) = &mut self.picker
        {
            picker.acceptance = None;
        }
        effect
    }
}
