//! Shared picker interaction and background work. Candidate labels are for
//! display and matching only; acceptance uses the original path or document ID.
use super::{
    DocumentId, Effect, Mode, PromptView, Workspace,
    keybindings::{self, Context, Keymap, Scope},
    prompt::PromptEditor,
    resume::{self, BookmarkEdit},
    search::{SearchMode, exact_pattern, pcre},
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
    io::{self, Read},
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

mod branches;
mod grep;
mod paths;
mod preview;
mod quickfix;
pub use branches::BranchSwitch;
pub use preview::{PickerPreviewRequest, PickerPreviewResponse};
pub(crate) use preview::{Preview as PickerPreview, RowKind as PickerRowKind};
pub(super) use quickfix::{EMPTY_MESSAGE as QUICKFIX_EMPTY, Quickfix};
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
        generation: u64,
    },
    PiSession {
        path: PathBuf,
        named_title_bytes: Option<usize>,
        last_message_age: Option<String>,
        opening_prompt: Option<String>,
    },
    Nest {
        source: Option<u64>,
        choice: super::nest::NestChoice,
    },
    Project(PathBuf),
    Grep(grep::Hit),
    Pinned(Arc<quickfix::FileLocation>),
    Lookup(crate::lsp::LookupTarget),
    MarkdownHeading {
        origin: super::lookups::Origin,
        offset: usize,
    },
}

impl Target {
    fn search_fields<'a>(&'a self, label: &'a str) -> Option<[&'a str; 2]> {
        match self {
            Self::Grep(hit) => Some([hit.path_label(), hit.text()]),
            Self::Lookup(hit) => Some([&hit.label, hit.text()]),
            Self::Pinned(location) => Some([label, &location.text]),
            Self::Nest { choice, .. } => Some([label, &choice.detail]),
            Self::PiSession {
                opening_prompt: Some(prompt),
                ..
            } => Some([label, prompt]),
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
    PiSessions,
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
    Grep,
    LiveGrep,
    Lookup(LookupKind),
    MarkdownHeadings,
}

impl Source {
    fn can_mark(self) -> bool {
        self == Self::Quickfix || self.can_pin()
    }

    fn can_pin(self) -> bool {
        match self {
            Self::Git
            | Self::Filesystem
            | Self::ChangedFiles
            | Self::Diagnostics
            | Self::Todos
            | Self::Documents
            | Self::Recent
            | Self::Bookmarks
            | Self::Grep
            | Self::LiveGrep
            | Self::Lookup(_) => true,
            Self::Branches
            | Self::PiModels
            | Self::PiSessions
            | Self::Keybindings
            | Self::Projects
            | Self::Quickfix
            | Self::MarkdownHeadings
            | Self::NestSessions
            | Self::NestBranches
            | Self::NestFork => false,
        }
    }
}

struct KeymapScope {
    origin: Scope,
    all: bool,
    previous: Option<Box<Picker>>,
}

#[derive(Default)]
struct Marks {
    order: Vec<usize>,
    members: BTreeSet<usize>,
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
    fn ranked(&self, matches: &[usize]) -> Vec<usize> {
        if self.len() < 2 {
            return self.order.clone();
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

pub struct Picker {
    source: Source,
    mode: SearchMode,
    queries: [PromptEditor; SearchMode::COUNT],
    candidates: Option<Arc<[Candidate]>>,
    matches: Vec<usize>,
    marked: Marks,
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
            queries: std::array::from_fn(|_| PromptEditor::new("", MAX_PATTERN_BYTES)),
            candidates: None,
            matches: Vec::new(),
            marked: Marks::default(),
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
            Source::PiSessions => "Pi sessions",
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
            Source::Grep => "Project search",
            Source::LiveGrep => "Live project grep",
            Source::Lookup(kind) => kind.picker_title(),
        }
    }
    pub(crate) fn heading(&self) -> String {
        match self.source {
            Source::Git => "Git Files".into(),
            Source::Filesystem => "Files".into(),
            Source::ChangedFiles => "Git Status".into(),
            Source::Documents => "Buffers".into(),
            Source::Recent => "Recent".into(),
            Source::Grep => match &self.fixed_search {
                Some((_, true)) => "Grep Word".into(),
                Some((query, false)) => format!("Grep: {}", preview::short_pattern(query)),
                None => "Grep".into(),
            },
            Source::LiveGrep if self.live_whole_word => "Grep Word".into(),
            Source::LiveGrep => "Grep".into(),
            Source::Todos => "TODOs".into(),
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
    pub(crate) fn literal_match(&self) -> Option<&str> {
        self.fixed_search.as_ref().map(|(query, _)| query.as_str())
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
            Source::Branches | Source::PiModels | Source::PiSessions | Source::Keybindings
        )
    }

    pub(crate) fn is_keymaps(&self) -> bool {
        self.source == Source::Keybindings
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

    fn keymap_context(&self) -> Context {
        match self.source {
            Source::Grep | Source::Todos => Context::SearchResults,
            Source::LiveGrep => Context::LiveGrep,
            Source::Bookmarks => Context::Bookmarks,
            Source::Quickfix => Context::Quickfix,
            Source::Branches => Context::Branches,
            Source::Projects => Context::Projects,
            Source::MarkdownHeadings => Context::MarkdownHeadings,
            _ => Context::Picker,
        }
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

    pub(crate) fn candidate_count(&self) -> usize {
        self.candidates.as_ref().map_or(0, |items| items.len())
    }
    pub fn filter_mode(&self) -> &'static str {
        if self.source == Source::LiveGrep {
            "Regex · Smart case"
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
        &self.queries[self.mode.index()]
    }
    pub(super) fn query_editor_mut(&mut self) -> &mut PromptEditor {
        &mut self.queries[self.mode.index()]
    }
    fn is_live_grep(&self) -> bool {
        self.source == Source::LiveGrep
    }
    pub fn selection(&self) -> usize {
        self.selected
    }
    /// Keep the current viewport unless the selection crosses an edge or the
    /// new height leaves room for earlier results.
    pub(crate) fn first_visible_row(&mut self, rows: usize) -> usize {
        if rows > 0 {
            self.first_visible = self
                .first_visible
                .min(self.len().saturating_sub(rows))
                .clamp(self.selected.saturating_sub(rows - 1), self.selected);
        }
        self.first_visible
    }
    pub fn len(&self) -> usize {
        self.matches.len()
    }
    pub fn is_empty(&self) -> bool {
        self.matches.is_empty()
    }
    pub fn status(&self) -> Option<&str> {
        self.error.as_deref().or_else(|| {
            if self.pending.is_none() {
                let message = &self.query_editor().editor.message;
                if !message.is_empty() {
                    Some(message.as_str())
                } else if self.source == Source::LiveGrep && self.query().is_empty() {
                    Some("Type a ripgrep pattern")
                } else if self.source == Source::PiSessions && self.candidate_count() == 0 {
                    Some("No saved Pi conversations found")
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
    pub(crate) fn set_results_viewport(&mut self, start: usize, rows: usize) {
        self.results_visible = rows != 0;
        self.row_syntax.viewport = start..start.saturating_add(rows.min(64));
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
    fn request(&mut self, work: Work) -> Effect {
        self.cancel();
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
        })
    }
    fn refresh_live_grep(&mut self, scope: ProjectScope) -> Option<Effect> {
        self.cancel();
        self.preview.clear();
        self.row_syntax = preview::RowSyntax::default();
        self.error = None;
        self.candidates = None;
        self.matches.clear();
        self.marked.clear();
        self.selected = 0;
        self.first_visible = 0;
        let query = self.query().to_owned();
        (!query.is_empty()).then(|| {
            self.request(Work::Grep {
                scope,
                query,
                pattern: grep::Pattern::Regex {
                    whole_word: self.live_whole_word,
                },
            })
        })
    }

    fn refresh(&mut self) -> Option<Effect> {
        let candidates = self.candidates.clone()?;
        self.preview.clear();
        self.selected = 0;
        self.first_visible = 0;
        self.matches.clear();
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
}

pub struct PickerResponse {
    token: Arc<AtomicBool>,
    result: Result<Output, String>,
}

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
    PiSessions(PathBuf),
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
    },
    Filter {
        candidates: Arc<[Candidate]>,
        query: String,
        mode: SearchMode,
    },
}

enum Output {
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
                Work::Discover(scope) => scope
                    .directory(&self.token)
                    .and_then(|root| discover_git(root, &self.token))
                    .map(Output::Candidates)
                    .map_err(|err| err.to_string()),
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
                Work::PiSessions(directory) => pi_sessions::list(&directory, &self.token)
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
                } => (if matches!(pattern, grep::Pattern::Todo) {
                    scope.filesystem_directory(&self.token)
                } else {
                    scope.directory(&self.token)
                })
                .and_then(|root| grep::discover(root, &query, pattern, &self.token))
                .map(Output::Candidates)
                .map_err(|err| err.to_string()),
                Work::Filter {
                    candidates,
                    query,
                    mode,
                } => filter(&candidates, &query, mode, &self.token).map(Output::Matches),
            }
        };
        PickerResponse {
            token: self.token,
            result,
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
        return Err(io::Error::other(if args[0] == "rev-parse" {
            "No Git worktree found for the current document or directory"
        } else {
            "Git could not list files"
        }));
    }
    Ok(output)
}

fn capture(
    command: &mut Command,
    name: &str,
    limit: usize,
    canceled: &AtomicBool,
) -> io::Result<(std::process::ExitStatus, Vec<u8>)> {
    if canceled.load(Ordering::Relaxed) {
        return Err(io::Error::other("Picker canceled"));
    }
    let mut child = command
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|err| io::Error::other(format!("Could not start {name}: {err}")))?;
    let mut pipe = child.stdout.take().expect("piped stdout");
    let deadline = Instant::now() + Duration::from_secs(5);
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
                    .path()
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
            .flat_map(|(document, doc)| {
                let label = super::panes::buffer_label(document, doc);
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
        self.start_picker_work(
            Source::Todos,
            Work::Grep {
                scope: self.project_scope(),
                query: format!(r"\b({})\b", crate::syntax::TODO_TAGS),
                pattern: grep::Pattern::Todo,
            },
        )
    }

    pub(super) fn start_buffer_keymaps(&mut self) {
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
        } else if self.document.rendered_markdown().is_some() {
            origin.language = Some("rendered-markdown");
            origin.markdown_outline = true;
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
        self.start_keymaps(origin);
    }

    pub(super) fn start_keymaps(&mut self, origin: Scope) {
        self.cancel_open();
        self.cancel_clipboard_paste();
        let scope = KeymapScope {
            origin,
            all: false,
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
        self.project_root = Some(root);
        self.start_picker(Some(""))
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
        self.start_fixed_grep(self.document.slice(range), grep::Pattern::Word)
    }

    pub(super) fn start_grep(&mut self, literal: String, whole_word: bool) -> Option<Effect> {
        self.start_fixed_grep(
            literal,
            if whole_word {
                grep::Pattern::Word
            } else {
                grep::Pattern::Literal
            },
        )
    }

    fn start_fixed_grep(&mut self, query: String, pattern: grep::Pattern) -> Option<Effect> {
        if query.is_empty() {
            return None;
        }
        self.invalidate_macro_recording();
        self.cancel_open();
        self.cancel_clipboard_paste();
        let mut picker = Picker::new(Source::Grep);
        picker.fixed_search = Some((query.clone(), matches!(pattern, grep::Pattern::Word)));
        let effect = picker.request(Work::Grep {
            scope: self.project_scope(),
            query,
            pattern,
        });
        self.picker = Some(picker);
        Some(effect)
    }

    pub(super) fn start_pi_models_picker(&mut self) {
        self.cancel_open();
        self.cancel_clipboard_paste();
        let mut picker = Picker::new(Source::PiModels);
        picker.error = Some("Listing models from Pi…".into());
        self.picker = Some(picker);
    }

    pub(super) fn finish_pi_models_picker(
        &mut self,
        generation: u64,
        result: Result<(Vec<super::pi::PiModel>, Option<super::pi::PiModel>), String>,
    ) {
        let mut picker = self.picker.as_mut();
        while let Some(p) = picker {
            if p.source != Source::PiModels {
                picker = p.previous_picker_mut();
                continue;
            }
            let (models, current) = match result {
                Ok((models, current)) if !models.is_empty() => (models, current),
                Ok(_) => {
                    p.error = Some("Pi has no available models".into());
                    return;
                }
                Err(error) => {
                    p.error = Some(error);
                    return;
                }
            };
            let candidates: Arc<[Candidate]> = models
                .into_iter()
                .map(|model| Candidate {
                    label: model.label(),
                    target: Target::PiModel {
                        current: current.as_ref() == Some(&model),
                        model,
                        generation,
                    },
                })
                .collect();
            // The async reply can arrive after the user has typed a query.
            match filter(&candidates, p.query(), p.mode, &AtomicBool::new(false)) {
                Ok(matches) => {
                    p.matches = matches;
                    p.error = None;
                }
                Err(error) => {
                    p.matches.clear();
                    p.error = Some(error);
                }
            }
            p.selected = p
                .matches
                .iter()
                .position(|&i| {
                    matches!(candidates[i].target, Target::PiModel { current: true, .. })
                })
                .unwrap_or(0);
            p.candidates = Some(candidates);
            return;
        }
    }

    pub(super) fn start_pi_sessions_picker(&mut self, directory: PathBuf) -> Option<Effect> {
        self.start_picker_work(Source::PiSessions, Work::PiSessions(directory))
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
        if self.picker_opening() || !picker.results_visible || picker.pending.is_some() {
            return false;
        }
        let editor = &picker.query_editor().editor;
        if editor.prompt.is_some() || editor.modal.rejecting_insert() {
            return false;
        }
        match input {
            Input::Control('q') => {
                return picker.source.can_pin()
                    && (!picker.is_empty() || !picker.marked.is_empty());
            }
            Input::Enter | Input::Control('s') => {}
            Input::Control('v') if editor.modal.mode() == Mode::Insert => {}
            _ => return false,
        }
        if !picker.marked.is_empty() {
            return false; // A marked batch uses the guarded file-open reply.
        }
        matches!(
            picker.target(picker.selection()),
            Some(
                Target::Document { .. }
                    | Target::Diagnostic { .. }
                    | Target::Project(_)
                    | Target::Branch { .. }
                    | Target::PiModel { .. }
                    | Target::PiSession { .. }
                    | Target::Nest { .. }
                    | Target::MarkdownHeading { .. }
            )
        )
    }

    pub(super) fn picker_input(&mut self, input: Input) -> Option<Effect> {
        if self.picker_opening() {
            if matches!(input, Input::Escape | Input::Control('c')) {
                self.cancel_open();
            }
            return None;
        }
        let picker = self.picker.as_mut()?;
        let editor = &mut picker.query_editor_mut().editor;
        if editor.discard_rejected_insert_input(&input) {
            self.message.clone_from(&editor.message);
            return None;
        }
        let closes_window = input == Input::Char('Q')
            && editor.modal.mode() == Mode::Normal
            && editor.prompt.is_none();
        if closes_window
            || picker.query_editor().dismisses(&input)
            || input == Input::Escape
                && (matches!(picker.source, Source::Lookup(kind) if kind != LookupKind::Definition)
                    || matches!(
                        picker.source,
                        Source::NestSessions | Source::NestBranches | Source::NestFork
                    ))
        {
            self.picker = picker
                .keymap_scope
                .as_mut()
                .and_then(|scope| scope.previous.take())
                .map(|previous| *previous);
            self.record_usage_key("Picker", &input);
            return None;
        }
        if picker.query_editor().editor.prompt.is_none() {
            if picker.is_keymaps() {
                if input == Input::Enter {
                    return None;
                }
                if input == Input::Control('g') {
                    return picker.toggle_keymap_scope();
                }
            } else if picker
                .query_editor_mut()
                .editor
                .modal
                .take_keymap_request(&input)
            {
                let context = picker.keymap_context();
                self.start_keymaps(Scope::new(context));
                return None;
            }
        }
        let editing_query = picker.query_editor().editor.prompt.is_none();
        if editing_query && input == Input::Control('q') {
            picker.remove_pending = false;
            if picker.source.can_pin() {
                if !picker.results_visible {
                    self.message = "Resize to view results".into();
                    return None;
                }
                self.record_usage_key("Picker", &input);
                self.pin_quickfix();
            }
            return None;
        }
        if editing_query && picker.source.can_mark() && input == Input::Tab {
            picker.remove_pending = false;
            if !picker.results_visible {
                self.message = "Resize to view results".into();
                return None;
            }
            if picker.pending.is_some() {
                picker.error = Some("Wait for picker results".into());
                return None;
            }
            if !picker.is_empty() {
                if !picker.marked.toggle(&picker.matches, picker.selected) {
                    picker.error = Some(format!("Mark at most {} results", quickfix::MAX_ENTRIES));
                    return None;
                }
                picker.error = None;
                picker.selected = (picker.selected + 1) % picker.len();
                self.record_usage_key("Picker", &input);
            }
            return None;
        }
        if matches!(picker.source, Source::Bookmarks | Source::Quickfix)
            && picker.query_editor().editor.modal.mode() == Mode::Normal
            && picker.query_editor().editor.prompt.is_none()
        {
            let pending = std::mem::take(&mut picker.remove_pending);
            if input == Input::Char('d') {
                if pending {
                    if !picker.results_visible {
                        self.message = "Resize to view results".into();
                        return None;
                    }
                    if picker.source == Source::Quickfix {
                        self.record_usage("Quickfix dd".into());
                        return self.remove_quickfix();
                    }
                    self.record_usage("Bookmark dd".into());
                    return self.manage_bookmark(BookmarkEdit::Remove);
                }
                picker.remove_pending = true;
                return None;
            }
            if pending {
                picker.query_editor_mut().handle(
                    Input::Char('d'),
                    &mut self.registers,
                    &mut self.macros,
                );
            }
            if !pending
                && picker.source == Source::Bookmarks
                && matches!(input, Input::Char('J' | 'K'))
            {
                if !picker.results_visible {
                    self.message = "Resize to view results".into();
                    return None;
                }
                self.record_usage_key("Bookmark", &input);
                return self.manage_bookmark(BookmarkEdit::Move(if input == Input::Char('J') {
                    1
                } else {
                    -1
                }));
            }
        }
        let live = picker.is_live_grep();
        let editor = &picker.query_editor().editor;
        let editing_query = editor.prompt.is_none();
        let inserting = editing_query && editor.modal.mode() == Mode::Insert;
        let accepting = matches!(input, Input::Enter | Input::Control('s'))
            || inserting && input == Input::Control('v');
        let navigating = matches!(input, Input::Up | Input::Down | Input::Control('j' | 'k'));
        if editing_query && (accepting || navigating) {
            if !picker.results_visible {
                self.message = "Resize to view results".into();
                self.record_usage_key("Picker", &input);
                return None;
            }
            if picker.pending.is_some() {
                picker.error = Some("Wait for picker results".into());
                self.record_usage_key("Picker", &input);
                return None;
            }
        }
        if editing_query
            && matches!(
                picker.source,
                Source::Projects
                    | Source::Keybindings
                    | Source::Branches
                    | Source::PiModels
                    | Source::PiSessions
                    | Source::NestSessions
                    | Source::NestBranches
                    | Source::NestFork
                    | Source::MarkdownHeadings
            )
            && (input == Input::Control('s') || inserting && input == Input::Control('v'))
        {
            return None;
        }
        if editing_query
            && live
            && (input == Input::Control('t') || inserting && input == Input::Control('r'))
        {
            return None;
        }
        if editing_query
            && (matches!(
                input,
                Input::Control('t' | 'k' | 'j' | 's') | Input::Up | Input::Down | Input::Enter
            ) || (inserting && matches!(input, Input::Control('r' | 'v'))))
        {
            self.record_usage_key("Picker", &input);
        }
        let picker = self.picker.as_mut().unwrap();
        match input {
            Input::Control('t') | Input::Control('r')
                if editing_query && (input == Input::Control('t') || inserting) =>
            {
                picker.query_editor_mut().editor.cancel_search();
                picker.mode = picker.mode.next();
                picker.refresh()
            }
            Input::Up | Input::Control('k') if editing_query => {
                picker.selected = picker
                    .selected
                    .checked_sub(1)
                    .unwrap_or_else(|| picker.len().saturating_sub(1));
                None
            }
            Input::Down | Input::Control('j') if editing_query => {
                picker.selected = (picker.selected + 1).checked_rem(picker.len()).unwrap_or(0);
                None
            }
            Input::Enter | Input::Control('s' | 'v')
                if editing_query && (input != Input::Control('v') || inserting) =>
            {
                let split = match input {
                    Input::Control('s') => Some(Axis::Rows),
                    Input::Control('v') => Some(Axis::Columns),
                    _ => None,
                };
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
                let effect = if picker.source == Source::Quickfix {
                    self.open_quickfix(index, split)
                } else {
                    self.accept_candidate(&candidate.target, split)
                };
                if matches!(effect, Some(Effect::Open(_))) {
                    self.guard_picker_open();
                    self.picker = Some(picker);
                } else if effect.is_none() && !self.message.is_empty() {
                    self.picker = Some(picker);
                }
                effect
            }
            input => {
                let (effect, changed) =
                    picker
                        .query_editor_mut()
                        .handle(input, &mut self.registers, &mut self.macros);
                let editor = &mut picker.query_editor_mut().editor;
                if editor.modal.rejecting_insert() {
                    self.message.clone_from(&editor.message);
                }
                let counts = editor.take_usage_delta();
                let effect = if changed && live {
                    let scope = self.project_scope();
                    self.picker.as_mut()?.refresh_live_grep(scope)
                } else if changed {
                    picker.refresh()
                } else {
                    effect
                };
                self.absorb_usage(counts);
                effect
            }
        }
    }

    pub fn finish_picker(&mut self, response: PickerResponse) -> Option<Effect> {
        let picker = self.picker.as_mut()?.find_pending(&response.token)?;
        picker.pending = None;
        picker.error = None;
        match response.result {
            Ok(Output::Candidates(candidates)) => {
                if picker.source == Source::LiveGrep {
                    picker.matches = (0..candidates.len()).collect();
                    picker.candidates = Some(candidates);
                    None
                } else {
                    picker.candidates = Some(candidates);
                    picker.refresh()
                }
            }
            Ok(Output::Matches(matches)) => {
                if picker.marked.len() > 1 {
                    picker.marked.order = picker.marked.ranked(&matches);
                }
                picker.matches = matches;
                if let Some(path) = picker.reselect_bookmark.take()
                    && let Some(index) = (0..picker.len()).find(|&row| matches!(picker.target(row), Some(Target::SavedPath(candidate)) if *candidate == path))
                {
                    picker.selected = index;
                }
                None
            }
            Err(error) => {
                picker.error = Some(error);
                None
            }
        }
    }
}
