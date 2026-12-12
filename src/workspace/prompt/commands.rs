//! Prompt recall and registered command-name completion.
use crate::editing::{Command, usage::EX_NAMES};

use super::{SearchMode, VISUAL_RANGE, is_substitution};
use std::collections::VecDeque;

pub const PROMPT_HISTORY_LIMIT: usize = 64;
pub const MAX_COMMAND_BYTES: usize = 64 * 1024;

#[derive(Default)]
pub(super) struct History(VecDeque<String>);

#[derive(Default)]
pub(in crate::workspace) struct PromptHistories {
    pub(super) commands: History,
    pub(super) submitted_commands: History,
    pub(super) last_ex: Option<LastEx>,
    pub(super) local: [History; SearchMode::COUNT],
    pub(super) tree: History,
    pub(super) project: History,
}

#[derive(Clone)]
pub(super) enum LastEx {
    Command(Command),
    Substitute(String),
}

pub struct PromptSuggestions<'a> {
    pub rows: Vec<&'a str>,
    pub selected: Option<usize>,
    history_count: usize,
    sole_completion: bool,
    pub(crate) path_completions: bool,
    pub(super) directory: Option<std::path::PathBuf>,
}

impl<'a> PromptSuggestions<'a> {
    pub fn is_completion(&self, index: usize) -> bool {
        (self.history_count..self.rows.len()).contains(&index)
    }

    pub fn path_directory(&self) -> Option<&std::path::Path> {
        self.directory.as_deref()
    }

    pub(super) fn accepted(&self) -> Option<&'a str> {
        self.selected
            .or(self.sole_completion.then_some(0))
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
        paths: &'a [String],
    ) -> PromptSuggestions<'a> {
        let mut suggestions = self.filtered_suggestions(selected, |entry| {
            entry != filter
                && entry.contains(filter)
                && (!visual
                    || is_substitution(entry)
                    || entry.strip_prefix(VISUAL_RANGE).unwrap_or(entry) == "copylink")
        });
        if !paths.is_empty() {
            suggestions.path_completions = true;
            for path in paths {
                if !suggestions.rows.contains(&path.as_str()) {
                    suggestions.rows.push(path);
                }
            }
            suggestions.sole_completion =
                suggestions.history_count == 0 && suggestions.rows.len() == 1;
            return suggestions;
        }
        if filter.is_empty() || filter.contains(char::is_whitespace) {
            return suggestions;
        }
        let history_count = suggestions.history_count;
        let registered = if visual && filter.starts_with(VISUAL_RANGE) {
            &["'<,'>copylink", "'<,'>s"][..]
        } else if visual {
            &["copylink", "s"][..]
        } else {
            EX_NAMES
        };
        let mut names: Vec<_> = registered
            .iter()
            .copied()
            .filter(|&name| name != filter && name.starts_with(filter))
            .filter(|name| !suggestions.rows.contains(name))
            .collect();
        names.sort_unstable();
        suggestions.rows.extend(names);
        // Tab can accept a sole completion without an arrow press. Keep history
        // opt-in, and never extend a complete name (e.g. quit into quit!).
        suggestions.sole_completion =
            history_count == 0 && suggestions.rows.len() == 1 && !registered.contains(&filter);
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
            selected,
            path_completions: false,
            sole_completion: false,
            directory: None,
            history_count: rows.len(),
            rows,
        }
    }
}
