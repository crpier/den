//! Prompt recall and registered command-name completion.
use crate::editing::{Command, usage::EX_NAMES};

use super::SearchMode;
use std::collections::VecDeque;

pub const PROMPT_HISTORY_LIMIT: usize = 64;
pub const MAX_COMMAND_BYTES: usize = 64 * 1024;

#[derive(Default)]
pub(super) struct History(VecDeque<String>);

#[derive(Default)]
pub(in crate::workspace) struct PromptHistories {
    pub(super) commands: History,
    pub(super) submitted_commands: History,
    pub(super) last_ex: Option<Command>,
    pub(super) local: [History; SearchMode::COUNT],
    pub(super) tree: History,
    pub(super) project: History,
}

pub struct PromptSuggestions<'a> {
    pub rows: Vec<&'a str>,
    pub selected: Option<usize>,
    history_count: usize,
}

impl<'a> PromptSuggestions<'a> {
    pub fn is_completion(&self, index: usize) -> bool {
        (self.history_count..self.rows.len()).contains(&index)
    }

    pub(super) fn accepted(&self) -> Option<&'a str> {
        self.selected
            .and_then(|index| self.rows.get(index).copied())
    }
}

impl History {
    pub(super) fn remember(&mut self, text: String) {
        if text.is_empty() {
            return;
        }
        self.0.retain(|entry| entry != &text);
        self.0.push_front(text);
        self.0.truncate(PROMPT_HISTORY_LIMIT);
    }

    pub(super) fn restore(&mut self, newest_first: Vec<String>) {
        for entry in newest_first.into_iter().rev() {
            self.remember(entry);
        }
    }

    pub(super) fn take(&mut self) -> Vec<String> {
        std::mem::take(&mut self.0).into()
    }

    pub(super) fn command_suggestions<'a>(
        &'a self,
        filter: &str,
        selected: Option<usize>,
        visual: bool,
    ) -> PromptSuggestions<'a> {
        let mut suggestions =
            self.filtered_suggestions(selected, |entry| entry != filter && entry.contains(filter));
        if filter.is_empty() || filter.contains(char::is_whitespace) {
            return suggestions;
        }
        let history_count = suggestions.history_count;
        let mut names: Vec<_> = EX_NAMES
            .iter()
            .copied()
            .filter(|&name| !visual || name == "copylink")
            .filter(|&name| name != filter && name.starts_with(filter))
            .filter(|name| !suggestions.rows.contains(name))
            .collect();
        names.sort_unstable();
        suggestions.rows.extend(names);
        // Tab can accept a sole completion without an arrow press. Keep history
        // opt-in, and never extend a complete name (e.g. quit into quit!).
        let unique =
            history_count == 0 && suggestions.rows.len() == 1 && !EX_NAMES.contains(&filter);
        suggestions.selected = selected
            .filter(|&index| index < suggestions.rows.len())
            .or(unique.then_some(0));
        suggestions
    }

    pub(super) fn suggestions<'a>(
        &'a self,
        filter: &str,
        selected: Option<usize>,
    ) -> PromptSuggestions<'a> {
        self.filtered_suggestions(selected, |entry| entry.contains(filter))
    }

    fn filtered_suggestions(
        &self,
        selected: Option<usize>,
        matches: impl Fn(&str) -> bool,
    ) -> PromptSuggestions<'_> {
        let rows: Vec<_> = self
            .0
            .iter()
            .map(String::as_str)
            .filter(|entry| matches(entry))
            .collect();
        PromptSuggestions {
            selected: selected.filter(|&index| index < rows.len()),
            history_count: rows.len(),
            rows,
        }
    }
}
