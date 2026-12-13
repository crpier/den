//! A prompt is an ephemeral editing target, not a second modal engine.
use super::{
    Effect, Routing, Workspace,
    modal_target::{EditSession, ModalTarget},
    search::{
        SearchCase, SearchMode,
        substitute::{VISUAL_RANGE, is_substitution},
    },
};
use crate::editing::{
    Command, Input, MAX_PATTERN_BYTES, Mode, panes::PaneCommand, selection::SelectionKind,
};
use std::ops::Range;

mod commands;
mod paths;
use commands::LastEx;
pub(super) use commands::PromptHistories;
pub use commands::{MAX_COMMAND_BYTES, PROMPT_HISTORY_LIMIT, PromptSuggestions};

impl PromptSuggestions<'_> {
    pub(crate) fn tab_fills(&self) -> bool {
        self.selected.is_none() && self.accepted().is_some()
    }
}

enum SuggestionAction<'a> {
    PassThrough,
    Ignore,
    Select { index: usize, text: &'a str },
    Recall(&'a str),
}

fn suggestion_action<'a>(
    input: &Input,
    prompt: Option<&PromptEditor>,
    suggestions: impl FnOnce() -> Option<PromptSuggestions<'a>>,
) -> SuggestionAction<'a> {
    if !matches!(input, Input::Up | Input::Down | Input::Tab) {
        return SuggestionAction::PassThrough;
    }
    let (Some(prompt), Some(suggestions)) = (prompt, suggestions()) else {
        return SuggestionAction::PassThrough;
    };
    let len = suggestions.rows.len();
    if len == 0 || !prompt.suggestion_rows_visible {
        return SuggestionAction::Ignore;
    }
    if *input == Input::Tab {
        return suggestions
            .accepted()
            .map_or(SuggestionAction::Ignore, SuggestionAction::Recall);
    }
    let selected = suggestions.selected.filter(|&index| index < len);
    let index = if *input == Input::Up {
        selected.and_then(|i| i.checked_sub(1)).unwrap_or(len - 1)
    } else {
        selected.map_or(0, |i| (i + 1) % len)
    };
    SuggestionAction::Select {
        index,
        text: suggestions.rows[index],
    }
}

pub struct PromptView<'a> {
    pub prefix: char,
    pub text: &'a str,
    pub cursor: usize,
    pub mode: Mode,
    pub(crate) awaits_motion_or_replacement: bool,
    pub(crate) insert_rejection: Option<crate::editing::InsertRejection>,
    pub(crate) recording_macro: Option<char>,
    pub(crate) pending_keys: &'a str,
    pub selection: Option<Range<usize>>,
}

#[derive(Default)]
pub(super) struct SearchDrafts {
    mode: SearchMode,
    parked: [Option<PromptEditor>; SearchMode::COUNT],
    cases: [SearchCase; SearchMode::COUNT],
}

pub(super) struct PromptEditor {
    pub(super) editor: Box<ModalTarget>,
    text: String,
    history_selection: Option<usize>,
    command_preview: Option<String>,
    paths: paths::CommandPaths,
    suggestion_rows_visible: bool,
    pub(super) visual_origin: Option<SelectionKind>,
    grep_options: super::picker::grep::Options,
    previous_grep: Option<Box<super::picker::LastPicker>>,
    pub(super) destination: Option<(super::DocumentId, super::panes::SaveIntent)>,
}

impl PromptEditor {
    pub(super) fn new(text: &str, byte_limit: usize) -> Self {
        let mut editor = Box::new(ModalTarget::new(text, Some(byte_limit)));
        editor.view.cursor = text.len();
        editor.start_insert();
        Self {
            editor,
            text: text.into(),
            history_selection: None,
            command_preview: None,
            paths: paths::CommandPaths::default(),
            suggestion_rows_visible: true,
            visual_origin: None,
            grep_options: Default::default(),
            previous_grep: None,
            destination: None,
        }
    }

    pub(super) fn recall(&mut self, text: String, session: &mut EditSession<'_>) {
        self.history_selection = None;
        self.command_preview = None;
        self.paths = paths::CommandPaths::default();
        let after = text.len();
        if text != self.text {
            if self.editor.recall(text, session) {
                self.text = self.editor.document.snapshot().to_string();
            }
        } else {
            self.editor.view.cursor = after;
            self.editor.state.insert_origin = after;
        }
    }

    pub(super) fn text(&self) -> &str {
        &self.text
    }

    pub(super) fn view(&self, prefix: char) -> PromptView<'_> {
        self.editor.prompt().unwrap_or_else(|| PromptView {
            prefix,
            text: self.command_preview.as_deref().unwrap_or(&self.text),
            cursor: self
                .command_preview
                .as_ref()
                .map_or(self.editor.view.cursor, String::len),
            mode: self.editor.modal.mode(),
            awaits_motion_or_replacement: self.editor.modal.awaits_motion_or_replacement(),
            insert_rejection: self.editor.modal.insert_rejection,
            recording_macro: self.editor.recording_macro(),
            pending_keys: self.editor.modal.pending_keys(),
            selection: self
                .editor
                .view
                .visual_block(&self.editor.document)
                .map(|block| block.row(&self.editor.document, 0).0)
                .or_else(|| {
                    self.editor
                        .view
                        .selection
                        .map(|s| s.range(&self.editor.document, self.editor.view.cursor))
                })
                .or_else(|| self.editor.surround_preview()),
        })
    }

    fn suggests(&self) -> bool {
        self.editor.prompt.is_none() && self.editor.modal.mode() == Mode::Insert
    }

    pub(super) fn dismisses(&self, input: &Input) -> bool {
        *input == Input::Control('c')
            || (*input == Input::Escape && self.editor.modal.mode() == Mode::Normal)
    }

    pub(super) fn handle(
        &mut self,
        input: Input,
        session: &mut EditSession<'_>,
    ) -> (Option<Effect>, bool) {
        let revision = self.editor.document.revision();
        let effect = self.editor.handle_field(input, session);
        (effect, self.sync_after_edit(revision))
    }

    pub(super) fn finish_expanding_insert(
        &mut self,
        session: &mut EditSession<'_>,
    ) -> Result<(), super::modal_target::EditRefused> {
        let revision = self.editor.document.revision();
        let mut editor = self.editor.editor(session);
        if !editor.insert_will_expand() {
            return Ok(());
        }
        let result = editor.finish_submission_edit();
        self.sync_after_edit(revision);
        result
    }

    fn sync_after_edit(&mut self, revision: u64) -> bool {
        let changed = revision != self.editor.document.revision();
        if changed {
            self.paths = paths::CommandPaths::default();
            self.text = self.editor.document.snapshot().to_string();
        }
        if changed || self.editor.modal.mode() != Mode::Insert {
            self.history_selection = None;
        }
        changed
    }
}

impl Workspace {
    pub fn prompt(&self) -> Option<PromptView<'_>> {
        self.refactor_prompt()
            .or_else(|| Some(self.prompt.as_ref()?.view(self.modal.prompt_prefix())))
            .or_else(|| self.quickfix_buffer()?.prompt())
            .or_else(|| self.pi_queue_buffer()?.prompt())
            .or_else(|| self.diff_text()?.prompt())
    }

    /// Seed recall at startup without marking old commands as new submissions.
    pub fn restore_command_history(&mut self, newest_first: Vec<String>) {
        self.prompt_histories.commands.restore(newest_first);
    }

    /// Drain this session's submissions, newest first, for merging on exit.
    pub(super) fn repeat_ex(&mut self) -> Option<Effect> {
        let Some(command) = self.prompt_histories.last_ex.clone() else {
            self.message = "No previous colon command".into();
            return None;
        };
        match command {
            LastEx::Command(command) if self.ex_allowed(&command, false) => self.execute(command),
            LastEx::Substitute(text) => self.repeat_substitution(text),
            _ => None,
        }
    }

    fn ex_allowed(&mut self, command: &Command, visual: bool) -> bool {
        if visual && !matches!(command, Command::CopyLink) {
            self.message = "Use :copylink or :s from a Visual selection".into();
            return false;
        }
        if self.pi_queue_focused() && !Self::pi_queue_ex_command(command) {
            self.message = "Focus the draft or transcript to run this command".into();
            return false;
        }
        if self.quickfix_focused()
            && !matches!(
                command,
                Command::Quit { .. }
                    | Command::QuitAll { .. }
                    | Command::Pane(
                        PaneCommand::Close
                            | PaneCommand::SwapQuickfix
                            | PaneCommand::CycleQuickfix { .. }
                            | PaneCommand::Coverage(
                                super::CoverageCommand::Quickfix
                                    | super::CoverageCommand::Previous
                                    | super::CoverageCommand::Status
                                    | super::CoverageCommand::Stop
                                    | super::CoverageCommand::Pause
                                    | super::CoverageCommand::Refresh,
                            )
                    )
                    | Command::ShowMessages
                    | Command::ShowHealth(_)
                    | Command::ShowUsage
            )
        {
            self.message = "Focus an editor to run this command".into();
            return false;
        }
        true
    }

    pub fn take_command_history_delta(&mut self) -> Vec<String> {
        self.prompt_histories.submitted_commands.take()
    }

    pub(super) fn open_prompt(&mut self, prefix: char, count: usize) {
        self.open_prompt_with(prefix, count, "");
    }

    pub(super) fn seed_command_prompt(&mut self, text: &str) {
        if self.modal.mode() == Mode::Insert {
            self.execute(Command::LeaveInsert);
        }
        self.open_prompt_with(':', 1, text);
    }

    fn open_prompt_with(&mut self, prefix: char, count: usize, seed: &str) {
        let visual_origin = match self.modal.mode() {
            Mode::Normal if matches!(prefix, ':' | '/' | '?' | '*' | '+') => None,
            Mode::Visual(kind) if prefix == ':' => Some(kind),
            _ => return,
        };
        if self.history_selection.is_some() {
            return;
        }
        let limit = if prefix == ':' {
            MAX_COMMAND_BYTES
        } else {
            MAX_PATTERN_BYTES
        };
        self.cancel_open();
        self.cancel_clipboard_paste();
        self.modal.begin_prompt(prefix, count);
        let search = matches!(prefix, '/' | '?');
        if search {
            self.begin_search_preview(prefix == '?', count);
        }
        self.search_drafts = search.then(SearchDrafts::default);
        let mut prompt = PromptEditor::new(
            if visual_origin.is_some() {
                VISUAL_RANGE
            } else {
                seed
            },
            limit,
        );
        prompt.visual_origin = visual_origin;
        prompt.editor.prompt_depth = 1;
        self.prompt = Some(prompt);
    }

    pub(super) fn edit_grep_prompt(
        &mut self,
        query: &str,
        word: bool,
        options: super::picker::grep::Options,
        previous: super::picker::LastPicker,
    ) {
        self.open_prompt(if word { '+' } else { '*' }, 1);
        if let Some(prompt) = &mut self.prompt {
            prompt.recall(
                query.to_owned(),
                &mut EditSession::new(
                    &mut self.registers,
                    &mut self.macro_slots,
                    &mut self.usage.delta,
                ),
            );
            prompt.grep_options = options;
            prompt.previous_grep = Some(Box::new(previous));
        }
    }

    pub(crate) fn grep_prompt_label(&self) -> String {
        let options = self
            .prompt
            .as_ref()
            .map(|p| p.grep_options)
            .unwrap_or_default();
        let source = if options.disk_only {
            "Disk only"
        } else {
            "Disk + edits"
        };
        format!("Grep · literal · {} · {source}", options.case.label())
    }

    pub(super) fn restore_prompt_mode(&mut self, visual_origin: Option<SelectionKind>) {
        self.modal.dismiss_prompt();
        if let Some(kind) = visual_origin {
            self.modal.enter_visual(kind);
        }
    }

    pub(super) fn search_draft(&self) -> Option<(SearchMode, String)> {
        Some((
            self.search_drafts.as_ref()?.mode,
            self.prompt.as_ref()?.text().to_owned(),
        ))
    }

    pub(super) fn close_search_prompt(&mut self) {
        self.prompt = None;
        self.search_drafts = None;
        self.modal.dismiss_prompt();
    }

    pub(crate) fn tree_search_prompt(&self) -> bool {
        self.diff_tree_focused()
            && self
                .diff_text()
                .is_some_and(|target| target.prompt().is_some())
    }

    pub(super) fn search_case(&self) -> SearchCase {
        self.search_drafts
            .as_ref()
            .map_or(SearchCase::Default, |drafts| {
                drafts.cases[drafts.mode.index()]
            })
    }

    pub(crate) fn search_case_label(&self, compact: bool) -> Option<&'static str> {
        let drafts = self.search_drafts.as_ref()?;
        Some(drafts.case_label(self.prompt.as_ref()?.text(), compact))
    }

    pub fn search_mode_label(&self) -> Option<&'static str> {
        self.search_drafts
            .as_ref()
            .map(|drafts| drafts.mode.label())
    }

    pub(super) fn remember_search(&mut self, mode: SearchMode, text: String) {
        self.prompt_histories.local[mode.index()].remember(text);
    }

    pub(crate) fn choosing_save_path(&self) -> bool {
        self.prompt
            .as_ref()
            .is_some_and(|prompt| prompt.destination.is_some())
    }

    pub fn prompt_suggestions(&self) -> Option<PromptSuggestions<'_>> {
        let prompt = self.prompt.as_ref()?;
        if self.reviewing_substitution()
            || self.substitution_submission_pending()
            || !prompt.suggests()
        {
            return None;
        }
        let prefix = self.modal.prompt_prefix();
        if prefix == ':' {
            let mut list = self.prompt_histories.commands.command_suggestions(
                prompt.text().trim_start(),
                prompt.history_selection,
                prompt.visual_origin.is_some(),
                &prompt.paths.rows,
            );
            let visible = prompt.command_preview.as_deref().unwrap_or(prompt.text());
            list.directory = paths::argument(visible, self.launch_directory.as_deref())
                .map(|path| path.directory);
            return Some(list);
        }
        let history = match prefix {
            '/' | '?' => &self.prompt_histories.local[self.search_drafts.as_ref()?.mode.index()],
            '*' | '+' => &self.prompt_histories.project,
            _ => return None,
        };
        Some(history.suggestions(prompt.text(), prompt.history_selection))
    }

    pub(crate) fn set_prompt_suggestion_visibility(&mut self, visible: bool) {
        if let Some(prompt) = &mut self.prompt {
            prompt.suggestion_rows_visible = visible;
            if !visible && prompt.command_preview.is_none() {
                prompt.history_selection = None;
            }
        }
    }

    fn handle_prompt_suggestions(&mut self, input: &Input) -> Routing {
        match suggestion_action(input, self.prompt.as_ref(), || self.prompt_suggestions()) {
            SuggestionAction::PassThrough => Routing::PassThrough,
            SuggestionAction::Ignore => Routing::Handled,
            SuggestionAction::Select { index, text } => {
                let preview = (self.modal.prompt_prefix() == ':').then(|| text.to_owned());
                let prompt = self
                    .prompt
                    .as_mut()
                    .expect("suggestions belong to the prompt");
                prompt.command_preview.clone_from(&preview);
                prompt.history_selection = Some(index);
                self.record_usage_key("Prompt", input);
                Routing::handled(preview.and_then(|text| self.update_substitution(text, false)))
            }
            SuggestionAction::Recall(text) => {
                let text = text.to_owned();
                let prompt = self
                    .prompt
                    .as_mut()
                    .expect("suggestions belong to the prompt");
                prompt.recall(
                    text.clone(),
                    &mut EditSession::new(
                        &mut self.registers,
                        &mut self.macro_slots,
                        &mut self.usage.delta,
                    ),
                );
                self.record_usage_key("Prompt", input);
                if let Some(drafts) = &self.search_drafts {
                    return Routing::handled(self.update_search_preview(drafts.mode, text));
                }
                Routing::handled(self.update_substitution(text, false))
            }
        }
    }

    pub(super) fn remember_substitution(&mut self, text: String) {
        self.invalidate_macro_recording();
        self.record_usage(":s".into());
        self.remember_ex(text, LastEx::Substitute);
    }

    fn remember_ex(&mut self, text: String, command: impl FnOnce(String) -> LastEx) {
        self.prompt_histories.last_ex = Some(command(text.clone()));
        self.prompt_histories.commands.remember(text.clone());
        self.prompt_histories.submitted_commands.remember(text);
    }

    pub(super) fn handle_prompt(&mut self, input: Input) -> Option<Effect> {
        if self.handle_substitution_input(&input) {
            return None;
        }
        if self.search_submission_pending() {
            if matches!(input, Input::Escape | Input::Control('c')) {
                self.dismiss_search_preview();
                self.close_search_prompt();
            }
            return None;
        }
        let prompt = self.prompt.as_mut()?;
        if prompt.editor.discard_rejected_insert_input(&input) {
            self.message.clone_from(&prompt.editor.message);
            return None;
        }
        match self.handle_prompt_suggestions(&input) {
            Routing::PassThrough => {}
            Routing::Handled => return None,
            Routing::Effect(effect) => return Some(effect),
        }
        let prompt = self.prompt.as_mut()?;
        // Browsing never mutates the prompt editor: Escape restores even its
        // original cursor and undo group. Submission and editing use visible text.
        if let Some(preview) = prompt.command_preview.take() {
            if input == Input::Escape {
                prompt.history_selection = None;
                let text = prompt.text().to_owned();
                return self.update_substitution(text, false);
            }
            if input != Input::Control('c') {
                prompt.recall(
                    preview,
                    &mut EditSession::new(
                        &mut self.registers,
                        &mut self.macro_slots,
                        &mut self.usage.delta,
                    ),
                );
            }
        }
        let mode = self.search_drafts.as_ref().map(|drafts| drafts.mode);
        if prompt.editor.prompt.is_none() && prompt.editor.modal.take_keymap_request(&input) {
            use super::keybindings::{Context, Scope};
            let context = if mode.is_some() {
                Context::Search
            } else {
                Context::Prompt
            };
            self.start_keymaps(Scope::new(context));
            return None;
        }
        if matches!(self.modal.prompt_prefix(), '*' | '+') && prompt.editor.prompt.is_none() {
            match input {
                Input::Control('y') => {
                    prompt.grep_options.case.toggle();
                    return None;
                }
                Input::Control('d') => {
                    prompt.grep_options.disk_only = !prompt.grep_options.disk_only;
                    return None;
                }
                _ => {}
            }
        }
        if input == Input::Control('y')
            && prompt.editor.prompt.is_none()
            && let Some(drafts) = &mut self.search_drafts
        {
            let mode = drafts.mode;
            let query = prompt.text().to_owned();
            drafts.toggle_case(&query);
            self.record_usage_key("Prompt", &input);
            return self.update_search_preview(mode, query);
        }
        if input == Input::Control('t')
            && prompt.editor.prompt.is_none()
            && let Some(drafts) = &mut self.search_drafts
        {
            drafts.cycle(prompt);
            let (next, query) = (drafts.mode, prompt.text().to_owned());
            self.record_usage_key("Prompt", &input);
            return self.update_search_preview(next, query);
        }
        if prompt.dismisses(&input) {
            let prompt = self.prompt.take()?;
            self.dismiss_search_preview();
            self.search_drafts = None;
            self.record_usage_key("Prompt", &input);
            self.restore_prompt_mode(prompt.visual_origin);
            return prompt
                .previous_grep
                .and_then(|previous| self.restore_grep_edit(*previous));
        }
        if input == Input::Enter && prompt.editor.prompt.is_none() {
            if let Some(mode) = mode {
                let text = prompt.text().to_owned();
                self.record_usage_key("Prompt", &input);
                return self.submit_search_preview(mode, text);
            }
            let prefix = self.modal.prompt_prefix();
            let text = prompt.text().to_owned();
            if prefix == ':' && prompt.destination.is_none() && is_substitution(&text) {
                self.record_usage_key("Prompt", &input);
                return self.update_substitution(text, true);
            }
            let command = if matches!(prefix, '*' | '+') {
                None
            } else {
                let parse = if prompt.visual_origin.is_some() {
                    text.strip_prefix(VISUAL_RANGE)
                        .filter(|rest| rest.trim() == "copylink")
                        .unwrap_or(&text)
                } else {
                    &text
                };
                self.modal.parse_prompt(parse)
            };
            if prompt.destination.is_some()
                && !matches!(command, Some(Command::Pane(PaneCommand::Write(_))))
            {
                self.message = "Enter w PATH or cancel with Ctrl-c".into();
                return None;
            }
            if prefix == ':' {
                let visual = prompt.visual_origin.is_some();
                if let Some(Command::Message(error)) = command {
                    self.message = error;
                    return None;
                }
                if let Some(command) = &command
                    && !self.ex_allowed(command, visual)
                {
                    return None;
                }
            }
            let prompt = self.prompt.take().unwrap();
            let text = prompt.text;
            self.search_drafts = None;
            self.record_usage_key("Prompt", &input);
            self.restore_prompt_mode(prompt.visual_origin);
            if let Some((id, intent)) = prompt.destination {
                if id != self.active_document_id() {
                    self.message = "Save canceled: buffer changed".into();
                    return None;
                }
                if let Some(Command::Pane(PaneCommand::Write(path))) = command {
                    return self.write_destination(path, intent);
                }
                return None;
            }
            if matches!(prefix, '*' | '+') {
                let effect = self.submit_grep_prompt(
                    text.clone(),
                    prefix == '+',
                    prompt.grep_options,
                    prompt.previous_grep.map(|previous| *previous),
                );
                if effect.is_some() && !text.is_empty() {
                    self.prompt_histories.project.remember(text);
                }
                return effect;
            }
            let command = command?;
            if prefix == ':' {
                if let Some(name) = text
                    .strip_prefix(VISUAL_RANGE)
                    .unwrap_or(&text)
                    .split_whitespace()
                    .next()
                    .filter(|name| crate::editing::usage::EX_NAMES.contains(name))
                {
                    self.record_usage(format!(":{name}"));
                }
                // A Visual copylink still recalls the same plain command;
                // only substitution interprets the prefilled addresses.
                let history = if matches!(command, Command::CopyLink) {
                    text.trim()
                        .strip_prefix(VISUAL_RANGE)
                        .unwrap_or(text.trim())
                        .trim_start()
                } else {
                    text.trim()
                };
                self.remember_ex(history.to_owned(), |_| LastEx::Command(command.clone()));
            }
            return if prefix == ':' {
                self.execute_ex_with_coaching(command)
            } else {
                self.execute(command)
            };
        }
        let (effect, changed) = prompt.handle(
            input,
            &mut EditSession::new(
                &mut self.registers,
                &mut self.macro_slots,
                &mut self.usage.delta,
            ),
        );
        self.message.clone_from(&prompt.editor.message);
        if let Some(mode) = mode
            && changed
        {
            let pattern = prompt.text().to_owned();
            self.update_search_preview(mode, pattern)
        } else if changed && self.modal.prompt_prefix() == ':' {
            let text = prompt.text().to_owned();
            self.update_substitution(text, false).or(effect)
        } else {
            if mode.is_some() && !self.message.is_empty() {
                self.report_search_error(self.message.clone());
            }
            effect
        }
    }
}

pub(super) type LocalSearchHistory = [commands::History; SearchMode::COUNT];

pub(super) struct LocalSearch {
    pub(super) input: PromptEditor,
    drafts: SearchDrafts,
}

impl SearchDrafts {
    fn case(&self) -> SearchCase {
        self.cases[self.mode.index()]
    }

    fn toggle_case(&mut self, text: &str) {
        let case = &mut self.cases[self.mode.index()];
        *case = if case.insensitive(self.mode, text) {
            SearchCase::Sensitive
        } else {
            SearchCase::Insensitive
        };
    }

    fn cycle(&mut self, prompt: &mut PromptEditor) {
        let next = self.mode.next();
        // A seed isn't an edit. Re-seed on reentry until the user actually
        // edits that mode, even if they later undo back to an empty draft.
        let target = self.parked[next.index()]
            .take()
            .filter(|target| {
                target.editor.document.revision() != 0 || target.text() == prompt.text()
            })
            .unwrap_or_else(|| {
                let mut editor = PromptEditor::new(prompt.text(), MAX_PATTERN_BYTES);
                editor.editor.prompt_depth = prompt.editor.prompt_depth;
                editor
            });
        prompt.editor.cancel_search();
        self.parked[self.mode.index()] = Some(std::mem::replace(prompt, target));
        self.mode = next;
    }

    fn case_label(&self, text: &str, compact: bool) -> &'static str {
        let case = self.case();
        let smart = case == SearchCase::Default
            && self.mode != SearchMode::Regex
            && !(self.mode == SearchMode::Exact && text.starts_with(r"\C"));
        match (compact, smart, case.insensitive(self.mode, text)) {
            (true, _, true) => "aa",
            (true, _, false) => "Aa",
            (false, true, true) => "smart · ignore case",
            (false, true, false) => "smart · match case",
            (false, false, true) => "ignore case",
            (false, false, false) => "match case",
        }
    }
}

impl ModalTarget {
    pub(super) fn open_search_prompt(
        &mut self,
        prefix: char,
        count: usize,
        session: &mut EditSession<'_>,
    ) {
        if self.modal.mode() != Mode::Normal {
            return;
        }
        if self.prompt_depth >= 8 {
            self.message = "Too many nested prompts".into();
            return;
        }
        self.modal.begin_prompt(prefix, count);
        if self.search_history.is_some() {
            self.editor(session)
                .begin_search_preview(prefix == '?', count);
        }
        let mut input = PromptEditor::new("", MAX_PATTERN_BYTES);
        input.editor.prompt_depth = self.prompt_depth + 1;
        self.prompt = Some(Box::new(LocalSearch {
            input,
            drafts: SearchDrafts::default(),
        }));
    }

    pub(super) fn close_search_prompt(&mut self) {
        self.prompt = None;
        self.modal.dismiss_prompt();
    }

    pub(super) fn prompt(&self) -> Option<PromptView<'_>> {
        Some(self.prompt.as_ref()?.input.view(self.modal.prompt_prefix()))
    }

    pub(super) fn at_outer_search_prompt(&self) -> bool {
        self.prompt
            .as_ref()
            .is_some_and(|prompt| prompt.input.editor.prompt.is_none())
    }

    pub(crate) fn search_mode_label(&self) -> Option<&'static str> {
        Some(self.prompt.as_ref()?.drafts.mode.label())
    }

    pub(crate) fn search_case_label(&self, compact: bool) -> Option<&'static str> {
        let prompt = self.prompt.as_ref()?;
        Some(prompt.drafts.case_label(prompt.input.text(), compact))
    }

    pub(crate) fn prompt_suggestions(&self) -> Option<PromptSuggestions<'_>> {
        let prompt = self.prompt.as_ref()?;
        if !prompt.input.suggests() {
            return None;
        }
        Some(
            self.search_history.as_ref()?[prompt.drafts.mode.index()]
                .suggestions(prompt.input.text(), prompt.input.history_selection),
        )
    }

    pub(crate) fn set_prompt_suggestion_visibility(&mut self, visible: bool) {
        if let Some(prompt) = &mut self.prompt {
            prompt.input.suggestion_rows_visible = visible;
            if !visible {
                prompt.input.history_selection = None;
            }
        }
    }

    fn local_search_suggestions(
        &mut self,
        input: &Input,
        session: &mut EditSession<'_>,
    ) -> Routing {
        let prompt = self.prompt.as_ref().map(|search| &search.input);
        match suggestion_action(input, prompt, || self.prompt_suggestions()) {
            SuggestionAction::PassThrough => Routing::PassThrough,
            SuggestionAction::Ignore => Routing::Handled,
            SuggestionAction::Select { index, .. } => {
                let prompt = self
                    .prompt
                    .as_mut()
                    .expect("suggestions belong to the search prompt");
                prompt.input.history_selection = Some(index);
                session.record_key("Prompt", input);
                Routing::Handled
            }
            SuggestionAction::Recall(text) => {
                let text = text.to_owned();
                let prompt = self
                    .prompt
                    .as_mut()
                    .expect("suggestions belong to the search prompt");
                prompt.input.recall(text.clone(), session);
                let (mode, case) = (prompt.drafts.mode, prompt.drafts.case());
                session.record_key("Prompt", input);
                Routing::handled(self.update_local_search(mode, case, text, session))
            }
        }
    }

    pub(super) fn handle_search_prompt(
        &mut self,
        input: Input,
        session: &mut EditSession<'_>,
    ) -> Option<Effect> {
        let prompt = self.prompt.as_mut()?;
        if prompt.input.editor.discard_rejected_insert_input(&input) {
            self.message.clone_from(&prompt.input.editor.message);
            return None;
        }
        match self.local_search_suggestions(&input, session) {
            Routing::PassThrough => {}
            Routing::Handled => return None,
            Routing::Effect(effect) => return Some(effect),
        }
        let prompt = self.prompt.as_mut()?;
        if prompt.input.editor.prompt.is_none() {
            match input {
                Input::Control('y') => {
                    prompt.drafts.toggle_case(prompt.input.text());
                    let (mode, case, text) = (
                        prompt.drafts.mode,
                        prompt.drafts.case(),
                        prompt.input.text().to_owned(),
                    );
                    session.record_key("Prompt", &input);
                    return self.update_local_search(mode, case, text, session);
                }
                Input::Control('t') => {
                    prompt.drafts.cycle(&mut prompt.input);
                    let (mode, case, text) = (
                        prompt.drafts.mode,
                        prompt.drafts.case(),
                        prompt.input.text().to_owned(),
                    );
                    session.record_key("Prompt", &input);
                    return self.update_local_search(mode, case, text, session);
                }
                _ => {}
            }
        }
        if prompt.input.dismisses(&input) {
            session.record_key("Prompt", &input);
            self.editor(session).dismiss_search_preview();
            self.close_search_prompt();
            return None;
        }
        if input == Input::Enter && prompt.input.editor.prompt.is_none() {
            let (mode, case, text) = (
                prompt.drafts.mode,
                prompt.drafts.case(),
                prompt.input.text().to_owned(),
            );
            session.record_key("Prompt", &input);
            return self.submit_local_search(mode, case, text, session);
        }
        let (effect, changed) = prompt.input.handle(input, session);
        self.message.clone_from(&prompt.input.editor.message);
        if self.search_history.is_some() {
            if changed {
                let (mode, case, text) = (
                    prompt.drafts.mode,
                    prompt.drafts.case(),
                    prompt.input.text().to_owned(),
                );
                return self.update_local_search(mode, case, text, session);
            }
            if !self.message.is_empty() {
                let message = self.message.clone();
                self.editor(session).report_search_error(message);
            }
        }
        effect
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::Document;

    #[test]
    fn command_prompt_rejects_clipboard_yanks_without_moving_or_leaving_visual() {
        let mut workspace = Workspace::new(Document::from_text("document"));
        for input in ":do not copy"
            .chars()
            .map(Input::Char)
            .chain([Input::Escape])
        {
            assert!(workspace.handle(input).is_none());
        }
        assert!(workspace.handle(Input::Char('0')).is_none());

        for visual in [false, true] {
            if visual {
                for key in ['v', 'e'] {
                    assert!(workspace.handle(Input::Char(key)).is_none());
                }
            }
            let before = workspace.prompt().unwrap();
            assert_eq!(before.selection.is_some(), visual);
            let (mode, cursor, selection) = (before.mode, before.cursor, before.selection);
            let keys = if visual { " y" } else { " yy" };
            for key in keys.chars() {
                assert!(workspace.handle(Input::Char(key)).is_none());
            }
            assert_eq!(
                workspace.message,
                "Workspace commands are not available inside a prompt"
            );
            let after = workspace.prompt().unwrap();
            assert_eq!(after.text, "do not copy");
            assert_eq!(
                (after.mode, after.cursor, after.selection),
                (mode, cursor, selection)
            );
        }
    }
}
