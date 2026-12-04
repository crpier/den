//! A prompt is an ephemeral editing target, not a second modal engine.
use super::{
    Effect, Workspace, macros::Macros, panes::git_diff::TreeSearchOrigin, search::SearchMode,
};
use crate::{
    document::{Document, Transaction},
    editing::{
        Command, Input, MAX_PATTERN_BYTES, Mode, Placement, panes::PaneCommand,
        registers::Registers, selection::SelectionKind,
    },
};
use std::{mem, ops::Range};

mod commands;
pub(super) use commands::PromptHistories;
pub use commands::{MAX_COMMAND_BYTES, PROMPT_HISTORY_LIMIT, PromptSuggestions};

pub struct PromptView<'a> {
    pub prefix: char,
    pub text: &'a str,
    pub cursor: usize,
    pub mode: Mode,
    pub(crate) awaits_motion_or_replacement: bool,
    pub(crate) rejecting_insert: bool,
    pub(crate) recording_macro: Option<char>,
    pub(crate) pending_keys: &'a str,
    pub selection: Option<Range<usize>>,
}

#[derive(Default)]
pub(super) struct SearchDrafts {
    mode: SearchMode,
    parked: [Option<PromptEditor>; SearchMode::COUNT],
}

pub(super) struct PromptEditor {
    pub(super) editor: Box<Workspace>,
    text: String,
    history_selection: Option<usize>,
    suggestion_rows_visible: bool,
    tree_search: Option<TreeSearchOrigin>,
    visual_origin: Option<SelectionKind>,
    tree_feedback: Option<&'static str>,
}

impl PromptEditor {
    pub(super) fn new(text: &str, byte_limit: usize) -> Self {
        let mut editor = Box::new(Workspace::new(Document::from_text(text)));
        editor.prompt_limit = Some(byte_limit);
        editor.view.cursor = text.len();
        editor.execute(Command::EnterInsert(Placement::Here));
        Self {
            editor,
            text: text.into(),
            history_selection: None,
            suggestion_rows_visible: true,
            tree_search: None,
            visual_origin: None,
            tree_feedback: None,
        }
    }

    fn recall(&mut self, text: String) {
        self.history_selection = None;
        let editor = &mut self.editor;
        let after = text.len();
        if text != self.text {
            // Keep the replacement separate from typing before and after it.
            editor.document.end_group(editor.view.cursor);
            editor.insert_origin = editor.view.cursor;
            let edit = Transaction::replace(0..editor.document.len(), text);
            if editor.apply_edits(edit, after) {
                self.text = editor.document.snapshot().to_string();
            }
            editor.document.begin_group();
        } else {
            editor.view.cursor = after;
        }
        editor.insert_origin = editor.view.cursor;
    }

    pub(super) fn text(&self) -> &str {
        &self.text
    }

    pub(super) fn view(&self, prefix: char) -> PromptView<'_> {
        self.editor.prompt().unwrap_or_else(|| PromptView {
            prefix,
            text: &self.text,
            cursor: self.editor.view.cursor,
            mode: self.editor.modal.mode(),
            awaits_motion_or_replacement: self.editor.modal.awaits_motion_or_replacement(),
            rejecting_insert: self.editor.modal.rejecting_insert(),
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

    pub(super) fn dismisses(&self, input: &Input) -> bool {
        *input == Input::Control('c')
            || (*input == Input::Escape && self.editor.modal.mode() == Mode::Normal)
    }

    pub(super) fn handle(
        &mut self,
        input: Input,
        registers: &mut Registers,
        macros: &mut Macros,
    ) -> (Option<Effect>, bool) {
        // Registers and completed macros belong to the workspace. Undo, repeat,
        // pending key sequences, and in-progress recordings belong to the target.
        mem::swap(registers, &mut self.editor.registers);
        macros.swap_slots(&mut self.editor.macros);
        let revision = self.editor.document.revision();
        let effect = self.editor.handle(input);
        macros.swap_slots(&mut self.editor.macros);
        mem::swap(registers, &mut self.editor.registers);
        let changed = revision != self.editor.document.revision();
        if changed {
            self.text = self.editor.document.snapshot().to_string();
        }
        if changed || self.editor.modal.mode() != Mode::Insert {
            self.history_selection = None;
        }
        (effect, changed)
    }
}

impl Workspace {
    pub fn prompt(&self) -> Option<PromptView<'_>> {
        self.refactor_prompt()
            .or_else(|| Some(self.prompt.as_ref()?.view(self.modal.prompt_prefix())))
            .or_else(|| self.quickfix_buffer()?.prompt())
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
        if !self.ex_allowed(&command, false) {
            return None;
        }
        self.execute(command)
    }

    fn ex_allowed(&mut self, command: &Command, visual: bool) -> bool {
        if visual && !matches!(command, Command::CopyLink) {
            self.message = "Only :copylink is available from a Visual selection".into();
            return false;
        }
        if self.quickfix_focused()
            && !matches!(
                command,
                Command::Quit { .. }
                    | Command::QuitAll { .. }
                    | Command::Pane(
                        PaneCommand::Close
                            | PaneCommand::Coverage(
                                super::CoverageCommand::Quickfix
                                    | super::CoverageCommand::Status
                                    | super::CoverageCommand::Stop,
                            )
                    )
                    | Command::ShowHealth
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
        let visual_origin = match self.modal.mode() {
            Mode::Normal if matches!(prefix, ':' | '/' | '?' | '*' | '+') => None,
            Mode::Visual(kind) if prefix == ':' && self.prompt_limit.is_none() => Some(kind),
            _ => return,
        };
        if self.history_selection.is_some() {
            return;
        }
        if self.prompt_depth >= 8 {
            self.message = "Too many nested prompts".into();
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
        let tree_search = search.then(|| self.diff_tree_search_origin()).flatten();
        if self.prompt_limit.is_none() && search && tree_search.is_none() {
            self.begin_search_preview(prefix == '?', count);
        }
        self.search_drafts = (search && tree_search.is_none()).then(SearchDrafts::default);
        let mut prompt = PromptEditor::new("", limit);
        prompt.tree_search = tree_search;
        prompt.visual_origin = visual_origin;
        prompt.editor.prompt_depth = self.prompt_depth + 1;
        self.prompt = Some(prompt);
    }

    fn restore_prompt_mode(&mut self, visual_origin: Option<SelectionKind>) {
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
        self.prompt
            .as_ref()
            .is_some_and(|prompt| prompt.tree_search.is_some())
    }

    pub(super) fn tree_search_feedback(&self) -> Option<&'static str> {
        self.prompt.as_ref()?.tree_feedback
    }

    pub(super) fn update_tree_search(&mut self, submit: bool) {
        let Some(mut prompt) = self.prompt.take() else {
            return;
        };
        let origin = prompt.tree_search.as_ref().expect("tree search prompt");
        let backward = self.modal.prompt_prefix() == '?';
        let count = self.modal.prompt_count();
        prompt.tree_feedback = self
            .search_diff_tree(origin, prompt.text(), backward, count, submit)
            .err();
        if submit && prompt.tree_feedback.is_none() {
            self.prompt_histories.tree.remember(prompt.text);
            self.modal.dismiss_prompt();
        } else {
            self.prompt = Some(prompt);
        }
    }

    pub fn search_mode_label(&self) -> Option<&'static str> {
        if self.tree_search_prompt() {
            return Some("Exact");
        }
        self.search_drafts
            .as_ref()
            .map(|drafts| drafts.mode.label())
    }

    pub(super) fn remember_search(&mut self, mode: SearchMode, text: String) {
        self.prompt_histories.local[mode.index()].remember(text);
    }

    pub fn prompt_suggestions(&self) -> Option<PromptSuggestions<'_>> {
        let prompt = self.prompt.as_ref()?;
        if self.prompt_limit.is_some()
            || prompt.editor.prompt.is_some()
            || prompt.editor.modal.mode() != Mode::Insert
        {
            return None;
        }
        let prefix = self.modal.prompt_prefix();
        if prefix == ':' {
            return Some(self.prompt_histories.commands.command_suggestions(
                prompt.text().trim_start(),
                prompt.history_selection,
                prompt.visual_origin.is_some(),
            ));
        }
        let history = match prefix {
            '/' | '?' if prompt.tree_search.is_some() => &self.prompt_histories.tree,
            '/' | '?' => &self.prompt_histories.local[self.search_drafts.as_ref()?.mode.index()],
            '*' | '+' => &self.prompt_histories.project,
            _ => return None,
        };
        Some(history.suggestions(prompt.text(), prompt.history_selection))
    }

    pub(crate) fn set_prompt_suggestion_visibility(&mut self, visible: bool) {
        if let Some(prompt) = &mut self.prompt {
            prompt.suggestion_rows_visible = visible;
            if !visible {
                prompt.history_selection = None;
            }
        }
    }

    fn handle_prompt_suggestions(&mut self, input: &Input) -> Option<Option<Effect>> {
        if !matches!(input, Input::Up | Input::Down | Input::Tab) {
            return None;
        }
        let suggestions = self.prompt_suggestions()?;
        let len = suggestions.rows.len();
        if len == 0 || !self.prompt.as_ref()?.suggestion_rows_visible {
            return Some(None);
        }
        if *input == Input::Tab {
            let Some(text) = suggestions.accepted().map(str::to_owned) else {
                return Some(None);
            };
            let prompt = self.prompt.as_mut()?;
            let tree_search = prompt.tree_search.is_some();
            prompt.recall(text.clone());
            self.record_usage_key("Prompt", input);
            if tree_search {
                self.update_tree_search(false);
            } else if let Some(drafts) = &self.search_drafts {
                return Some(self.update_search_preview(drafts.mode, text));
            }
            return Some(None);
        }
        let selection = if *input == Input::Up {
            suggestions
                .selected
                .and_then(|i| i.checked_sub(1))
                .unwrap_or(len - 1)
        } else {
            suggestions.selected.map_or(0, |i| (i + 1) % len)
        };
        self.prompt.as_mut()?.history_selection = Some(selection);
        self.record_usage_key("Prompt", input);
        Some(None)
    }

    pub(super) fn handle_prompt(&mut self, input: Input) -> Option<Effect> {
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
        if let Some(effect) = self.handle_prompt_suggestions(&input) {
            return effect;
        }
        let prompt = self.prompt.as_mut()?;
        let mode = self.search_drafts.as_ref().map(|drafts| drafts.mode);
        if self.prompt_limit.is_none()
            && prompt.editor.prompt.is_none()
            && prompt.editor.modal.take_keymap_request(&input)
        {
            use super::keybindings::{Context, Scope};
            let context = if mode.is_some() {
                Context::Search
            } else {
                Context::Prompt
            };
            self.start_keymaps(Scope::new(context));
            return None;
        }
        let tree_search = prompt.tree_search.is_some();
        let live_search = self.prompt_limit.is_none() && mode.is_some();
        if tree_search && input == Input::Control('t') && prompt.editor.prompt.is_none() {
            prompt.tree_feedback = Some("Tree search is Exact");
            return None;
        }
        if input == Input::Control('t')
            && prompt.editor.prompt.is_none()
            && let Some(drafts) = &mut self.search_drafts
        {
            let next = drafts.mode.next();
            let target = drafts.parked[next.index()].take().unwrap_or_else(|| {
                let mut editor = PromptEditor::new("", MAX_PATTERN_BYTES);
                editor.editor.prompt_depth = self.prompt_depth + 1;
                editor
            });
            let query = target.text().to_owned();
            prompt.editor.cancel_search();
            drafts.parked[drafts.mode.index()] = self.prompt.replace(target);
            drafts.mode = next;
            self.record_usage_key("Prompt", &input);
            return if live_search {
                self.update_search_preview(next, query)
            } else {
                None
            };
        }
        if prompt.dismisses(&input) {
            let visual_origin = prompt.visual_origin;
            if let Some(origin) = self.prompt.take().and_then(|prompt| prompt.tree_search) {
                self.restore_diff_tree_search(&origin);
            } else {
                self.dismiss_search_preview();
            }
            self.search_drafts = None;
            self.record_usage_key("Prompt", &input);
            self.restore_prompt_mode(visual_origin);
            return None;
        }
        if input == Input::Enter && prompt.editor.prompt.is_none() {
            if tree_search {
                self.record_usage_key("Prompt", &input);
                self.invalidate_macro_recording();
                self.update_tree_search(true);
                return None;
            }
            if live_search && let Some(mode) = mode {
                let text = prompt.text().to_owned();
                self.record_usage_key("Prompt", &input);
                self.invalidate_macro_recording();
                return self.submit_search_preview(mode, text);
            }
            let prefix = self.modal.prompt_prefix();
            let command = if matches!(prefix, '*' | '+') {
                None
            } else {
                self.modal.parse_prompt(prompt.text())
            };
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
            if matches!(prefix, '*' | '+') {
                let effect = self.start_grep(text.clone(), prefix == '+');
                if effect.is_some() {
                    self.prompt_histories.project.remember(text);
                }
                return effect;
            }
            let command = command?;
            if prefix == ':' {
                if let Some(name) = text
                    .split_whitespace()
                    .next()
                    .filter(|name| crate::editing::usage::EX_NAMES.contains(name))
                {
                    self.record_usage(format!(":{name}"));
                }
                if self.prompt_limit.is_none() {
                    self.prompt_histories.last_ex = Some(command.clone());
                    let text = text.trim().to_owned();
                    self.prompt_histories.commands.remember(text.clone());
                    self.prompt_histories.submitted_commands.remember(text);
                }
            }
            if let Some(mode) = mode
                && let Command::Search {
                    pattern,
                    backward,
                    count,
                } = command
            {
                self.invalidate_macro_recording();
                return self.search_prompt_input(mode, pattern, backward, count);
            }
            return if prefix == ':' {
                self.execute_ex_with_coaching(command)
            } else {
                self.execute(command)
            };
        }
        let (effect, changed) = prompt.handle(input, &mut self.registers, &mut self.macros);
        self.message.clone_from(&prompt.editor.message);
        let counts = prompt.editor.take_usage_delta();
        let pattern = (live_search && changed).then(|| prompt.text().to_owned());
        self.absorb_usage(counts);
        if tree_search && changed {
            self.update_tree_search(false);
            return None;
        }
        if let Some(pattern) = pattern {
            self.update_search_preview(mode.unwrap(), pattern)
        } else {
            if live_search && !self.message.is_empty() {
                self.report_search_error(self.message.clone());
            }
            effect
        }
    }
}
