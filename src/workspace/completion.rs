//! Insert-mode completion sessions, ranking, and guarded reuse of server edits.
use super::{Document, DocumentId, PaneId, Workspace};
use crate::{
    document::Edit,
    editing::{CallTemplate, Command, Input, Mode},
    lsp::{CompletionRequest, CompletionResponse, Source, StartupRetry},
};
use std::{collections::BTreeSet, path::PathBuf};

mod paths;
mod pi_commands;
pub use paths::PathCompletionRequest;
pub(super) use paths::inserted_path;

const SCAN_BYTES: usize = 64 * 1024;
const MAX_WORD: usize = 96;
const MAX_CANDIDATES: usize = 2048;
const MAX_MATCHES: usize = 64;

#[derive(PartialEq, Eq)]
enum Opening {
    Automatic,
    Manual,
    Dismissed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Request {
    Idle,
    Fetching(u64),
    ResolvingImport(u64),
}

impl Request {
    fn id(self) -> Option<u64> {
        match self {
            Self::Idle => None,
            Self::Fetching(id) | Self::ResolvingImport(id) => Some(id),
        }
    }
}

struct PathSession {
    directory: PathBuf,
    context: paths::Context,
    pi_generation: Option<u64>,
}

pub(super) struct Completion {
    opening: Opening,
    document: DocumentId,
    pane: PaneId,
    revision: u64,
    start: usize,
    cursor: usize,
    words: Vec<String>,
    matches: Vec<usize>,
    server: Vec<Candidate>,
    server_matches: Vec<usize>,
    request: Request,
    path: Option<PathSession>,
    slash: Option<pi_commands::Session>,
    selected: usize,
    explicitly_selected: bool,
    docs_offset: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Text,
    Word,
    Method,
    Function,
    Constructor,
    Field,
    Variable,
    Class,
    Interface,
    Module,
    Property,
    Value,
    Enum,
    Keyword,
    File,
    Folder,
    EnumMember,
    Constant,
    Struct,
    Operator,
    TypeParameter,
    Pi(super::PiCommandKind),
}

#[derive(Clone)]
pub(crate) enum Import {
    Edits(Vec<Edit>),
    Resolve(Box<serde_json::Value>),
}

pub(crate) struct Candidate {
    pub kind: Kind,
    pub label: String,
    pub suffix: Option<String>,
    pub detail: Option<String>,
    pub filter: String,
    pub start: usize,
    pub replacement: String,
    pub call: Option<CallTemplate>,
    pub documentation: Option<String>,
    pub import: Option<Import>,
}

pub(crate) struct CompletionItemView<'a> {
    pub label: &'a str,
    pub suffix: Option<&'a str>,
    pub detail: Option<&'a str>,
    pub kind: Kind,
    pub is_import: bool,
}

impl<'a> CompletionItemView<'a> {
    pub(crate) fn word(label: &'a str) -> Self {
        Self {
            label,
            suffix: None,
            detail: None,
            kind: Kind::Word,
            is_import: false,
        }
    }
}

pub(crate) struct CompletionView<'a> {
    pub(crate) tab_hint: &'static str,
    pub prefix: String,
    pub items: Vec<CompletionItemView<'a>>,
    pub selected: usize,
    pub documentation: Option<(&'a str, usize)>,
}

fn word(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn prefix(document: &Document, cursor: usize) -> Option<(usize, String)> {
    let text = document.snapshot();
    if text.byte_slice(cursor..).chars().next().is_some_and(word) {
        return None;
    }
    let mut lower = cursor.saturating_sub(MAX_WORD + 4);
    while !text.is_char_boundary(lower) {
        lower += 1;
    }
    let tail = document.slice(lower..cursor);
    let at = tail
        .rfind(|ch: char| !word(ch))
        .map_or(0, |at| at + tail[at..].chars().next().unwrap().len_utf8());
    (tail.len() - at <= MAX_WORD).then(|| (lower + at, tail[at..].to_owned()))
}

fn words(document: &Document, start: usize, cursor: usize) -> Vec<String> {
    let text = document.snapshot();
    let mut low = cursor.saturating_sub(SCAN_BYTES / 2);
    let mut high = document.len().min(low + SCAN_BYTES);
    while !text.is_char_boundary(low) {
        low += 1;
    }
    while !text.is_char_boundary(high) {
        high -= 1;
    }
    let nearby = document.slice(low..high);
    let mut words = BTreeSet::new();
    let mut tokens = nearby.split(|ch| !word(ch));
    if low != 0 {
        tokens.next();
    }
    if high != document.len() {
        tokens.next_back();
    }
    for token in tokens {
        if token.is_empty() || token.len() > MAX_WORD {
            continue;
        }
        let at = low + (token.as_ptr() as usize - nearby.as_ptr() as usize);
        if !(at < cursor && at + token.len() > start) {
            words.insert(token.to_owned());
            if words.len() == MAX_CANDIDATES {
                break;
            }
        }
    }
    words.into_iter().collect()
}

fn prefix_changed(document: &Document, state: &Completion, cursor: usize, typing: bool) -> bool {
    let Some(mut edits) = document.edits_since(state.revision) else {
        return false;
    };
    let Some(edit) = edits.next() else {
        return false;
    };
    edits.next().is_none()
        && edit.start >= state.start
        && edit.start.checked_add(edit.removed) == Some(state.cursor)
        && edit.start.checked_add(edit.inserted) == Some(cursor)
        && if typing {
            edit.removed == 0 && edit.inserted > 0
        } else {
            edit.inserted == 0 && edit.removed > 0
        }
}

fn rank(label: &str, query: &str) -> Option<(bool, usize, usize)> {
    if label == query {
        return None;
    }
    let mut letters = label.chars().enumerate();
    let mut extent = 0;
    for wanted in query.chars() {
        extent = letters.find(|(_, ch)| *ch == wanted)?.0 + 1;
    }
    Some((!label.starts_with(query), extent, label.len()))
}

// Prefer the exact spelling over partial matches (e.g. `let` over
// `letter_count`), without losing suggestions for an uppercase typo. Keep
// rust-analyzer's order for otherwise equivalent matches.
fn rank_server(label: &str, query: &str) -> Option<(u8, usize)> {
    if query.is_empty() || label == query {
        return Some((0, 0));
    }
    if label.eq_ignore_ascii_case(query) {
        return Some((1, 0));
    }
    let mut letters = label.chars().enumerate();
    let mut extent = 0;
    for wanted in query.chars() {
        extent = letters.find(|(_, ch)| ch.eq_ignore_ascii_case(&wanted))?.0 + 1;
    }
    let prefix = label
        .get(..query.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(query));
    Some((if prefix { 2 } else { 3 }, extent))
}

impl Completion {
    fn documentation(&self) -> Option<&str> {
        let index = *self.server_matches.get(self.selected)?;
        let item = &self.server[index];
        item.documentation.as_deref().or_else(|| {
            item.import.as_ref()?;
            item.suffix.as_deref()
        })
    }

    fn selected_pi_action(&self) -> Option<(u64, &str)> {
        let slash = self.slash?;
        let item = &self.server[*self.server_matches.get(self.selected)?];
        (item.kind == Kind::Pi(super::PiCommandKind::Action)).then_some((slash.epoch, &item.label))
    }

    fn len(&self) -> usize {
        if self.server_matches.is_empty() {
            self.matches.len()
        } else {
            self.server_matches.len()
        }
    }

    fn filter_server(&mut self, query: &str) {
        self.explicitly_selected = false;
        let mut ranked: Vec<_> = self
            .server
            .iter()
            .enumerate()
            .filter_map(|(index, item)| {
                // Equal filter text can still offer a distinct edit (e.g. a call suffix).
                Some((rank_server(&item.filter, query)?, index))
            })
            .collect();
        ranked.sort_unstable();
        self.server_matches.clear();
        self.server_matches
            .extend(ranked.into_iter().take(MAX_MATCHES).map(|(_, index)| index));
        self.selected = 0;
        self.docs_offset = None;
    }

    fn filter_local(&mut self, query: &str) {
        self.explicitly_selected = false;
        if self.opening == Opening::Dismissed
            || (query.is_empty() && self.opening == Opening::Automatic)
        {
            self.matches.clear();
            self.selected = 0;
            return;
        }
        let mut ranked: Vec<_> = self
            .words
            .iter()
            .enumerate()
            .filter_map(|(i, label)| Some((rank(label, query)?, i)))
            .collect();
        ranked.sort_unstable();
        self.matches = ranked
            .into_iter()
            .take(MAX_MATCHES)
            .map(|(_, i)| i)
            .collect();
        self.selected = 0;
    }
}

impl Workspace {
    fn start_completion(
        &mut self,
        start: usize,
        query: &str,
        opening: Opening,
        path: Option<PathSession>,
        slash: Option<pi_commands::Session>,
    ) -> &mut Completion {
        let cursor = self.view.cursor;
        let mut state = Completion {
            opening,
            document: self.active_document_id(),
            pane: self.active_pane(),
            revision: self.document.revision(),
            cursor,
            start,
            words: if path.is_none() && slash.is_none() {
                words(&self.document, start, cursor)
            } else {
                Vec::new()
            },
            matches: Vec::new(),
            server: Vec::new(),
            server_matches: Vec::new(),
            request: Request::Idle,
            path,
            slash,
            selected: 0,
            explicitly_selected: false,
            docs_offset: None,
        };
        state.filter_local(query);
        self.completion.insert(state)
    }

    fn completion_is_current(&self, state: &Completion) -> bool {
        self.modal.mode() == Mode::Insert
            && self.edit_state.block_insert.is_none()
            && state.document == self.active_document_id()
            && state.pane == self.active_pane()
            && state.revision == self.document.revision()
            && state.cursor == self.view.cursor
            && state.path.as_ref().is_none_or(|path| {
                self.input_owner() == super::InputOwner::Editor
                    && path.pi_generation == self.path_completion_pi_generation()
            })
            && state.slash.is_none_or(|slash| {
                self.input_owner() == super::InputOwner::Editor
                    && Some(slash.epoch) == self.pi_command_epoch()
            })
    }

    fn path_completion_pi_generation(&self) -> Option<u64> {
        if self.document.is_pi_draft() {
            self.attached_pi_directory()
                .map(|(generation, _)| generation)
        } else {
            None
        }
    }

    fn path_completion_prefix(&self) -> Option<paths::Prefix> {
        paths::prefix(&self.document, self.view.cursor, self.editor_path_base())
    }

    fn request_completion(
        &mut self,
        trigger: Option<char>,
        resolve: Option<Box<serde_json::Value>>,
    ) -> Option<super::Effect> {
        let source = Source::from_document(&self.document)?;
        let state = self.completion.as_mut()?;
        if state.opening == Opening::Dismissed {
            return None;
        }
        self.completion_id = self.completion_id.wrapping_add(1);
        state.request = if resolve.is_some() {
            Request::ResolvingImport(self.completion_id)
        } else {
            Request::Fetching(self.completion_id)
        };
        Some(super::Effect::Completion(CompletionRequest {
            id: self.completion_id,
            source,
            start: state.start,
            cursor: state.cursor,
            trigger,
            retry_for: None,
            resolve,
        }))
    }

    fn request_path_completion(
        &mut self,
        prefix: paths::Prefix,
        opening: Opening,
    ) -> super::Effect {
        let (path, request) = self.path_completion_request(prefix);
        self.start_completion(request.start, &request.query, opening, Some(path), None)
            .request = Request::Fetching(request.id());
        super::Effect::PathCompletion(request)
    }

    fn path_completion_request(
        &mut self,
        prefix: paths::Prefix,
    ) -> (PathSession, PathCompletionRequest) {
        let paths::Prefix {
            context,
            start,
            directory,
            query,
        } = prefix;
        self.completion_id = self.completion_id.wrapping_add(1);
        let id = self.completion_id;
        let path = PathSession {
            directory: directory.clone(),
            context,
            pi_generation: self.path_completion_pi_generation(),
        };
        (
            path,
            PathCompletionRequest {
                context,
                id,
                directory,
                start,
                query,
            },
        )
    }

    fn pending_completion_request(&self, id: u64) -> Option<Request> {
        self.completion
            .as_ref()
            .filter(|state| state.request.id() == Some(id) && self.completion_is_current(state))
            .map(|state| state.request)
    }

    pub fn completion_pending(&self, id: u64) -> bool {
        self.pending_completion_request(id).is_some()
    }

    pub fn finish_completion(&mut self, response: CompletionResponse) -> Option<StartupRetry> {
        if self.finish_prompt_paths(&response) {
            return None;
        }
        if matches!(
            self.pending_completion_request(response.id)?,
            Request::ResolvingImport(_)
        ) {
            if let Some(item) = response.items.into_iter().next()
                && let Some(Import::Edits(edits)) = item.import
            {
                self.completion = None;
                self.execute_with_import(
                    Command::AcceptCompletion {
                        prefix: self.document.slice(item.start..self.view.cursor),
                        replacement: item.replacement,
                        call: item.call,
                    },
                    edits,
                );
            } else {
                self.completion.as_mut()?.request = Request::Idle;
                self.message = "Import unavailable; Tab retries without editing".into();
            }
            return None;
        }
        let state = self.completion.as_mut()?;
        let query = self.document.slice(state.start..state.cursor);
        if state.slash.is_some() {
            state.merge_slash_paths(&query, response.items);
        } else {
            state.server = response.items;
            state.filter_server(&query);
        }
        if state.server_matches.is_empty() && response.startup_retry.is_some() {
            return response.startup_retry;
        }
        state.request = Request::Idle;
        None
    }

    pub(crate) fn completion_view(&self) -> Option<CompletionView<'_>> {
        let state = self
            .completion
            .as_ref()
            .filter(|state| state.len() > 0 && self.completion_is_current(state))?;
        let items = if state.server_matches.is_empty() {
            state
                .matches
                .iter()
                .map(|&id| CompletionItemView::word(&state.words[id]))
                .collect()
        } else {
            state
                .server_matches
                .iter()
                .map(|&index| &state.server[index])
                .map(|item| CompletionItemView {
                    label: &item.label,
                    suffix: item.suffix.as_deref(),
                    detail: item.detail.as_deref(),
                    kind: item.kind,
                    is_import: item.import.is_some(),
                })
                .collect()
        };
        Some(CompletionView {
            tab_hint: if matches!(state.request, Request::ResolvingImport(_)) {
                "Import pending…"
            } else {
                self.call_tab_action()
                    .filter(|_| !state.explicitly_selected)
                    .map_or("Tab: accept", super::call::CallTab::hint)
            },
            prefix: self.document.slice(state.start..state.cursor),
            items,
            selected: state.selected,
            documentation: state
                .docs_offset
                .zip(state.documentation())
                .map(|(offset, text)| (text, offset)),
        })
    }

    pub(crate) fn clamp_completion_docs(&mut self, offset: usize) {
        if let Some(current) = self
            .completion
            .as_mut()
            .and_then(|state| state.docs_offset.as_mut())
        {
            *current = (*current).min(offset);
        }
    }

    pub(super) fn completing_pi_action(&self) -> bool {
        self.completion.as_ref().is_some_and(|active| {
            self.completion_is_current(active)
                && (active.explicitly_selected || self.call_tab_action().is_none())
                && active.selected_pi_action().is_some()
        })
    }

    pub(super) fn handle_completion(&mut self, input: Input) -> Option<super::Effect> {
        let mut state = self
            .completion
            .take()
            .filter(|state| self.completion_is_current(state));
        let resolving_import = state
            .as_ref()
            .is_some_and(|active| matches!(active.request, Request::ResolvingImport(_)));
        if let Some(active) = &mut state
            && active.len() > 0
        {
            if input == Input::Control(' ') && active.documentation().is_some() {
                self.record_usage_key("Completion docs", &input);
                active.docs_offset = if active.docs_offset.is_some() {
                    None
                } else {
                    Some(0)
                };
                if !resolving_import && active.slash.is_none() {
                    active.request = Request::Idle;
                }
                self.completion = state;
                return None;
            }
            if let (Some(offset), Some(_), Input::Control(direction @ ('d' | 'u'))) =
                (active.docs_offset, active.documentation(), &input)
            {
                active.docs_offset = Some(if *direction == 'd' {
                    (offset + 3).min(4096)
                } else {
                    offset.saturating_sub(3)
                });
                self.completion = state;
                return None;
            }
        }
        if input == Input::Control(' ')
            && self.modal.mode() == Mode::Insert
            && self.edit_state.block_insert.is_none()
        {
            if let Some(prefix) = self.pi_slash_prefix() {
                self.record_usage_key("Completion open", &input);
                return self.start_pi_slash_completion(prefix, Opening::Manual);
            }
            if let Some(prefix) = self.path_completion_prefix() {
                self.record_usage_key("Completion open", &input);
                return Some(self.request_path_completion(prefix, Opening::Manual));
            }
            if let Some((start, query)) = prefix(&self.document, self.view.cursor) {
                self.record_usage_key("Completion open", &input);
                self.start_completion(start, &query, Opening::Manual, None, None);
                return self.request_completion(None, None);
            }
            return None;
        }
        if let Some(active) = &mut state {
            let len = active.len();
            if input == Input::Control('e') && (len > 0 || active.request != Request::Idle) {
                active.opening = Opening::Dismissed;
                active.filter_local("");
                active.server.clear();
                active.server_matches.clear();
                active.docs_offset = None;
                active.request = Request::Idle;
                self.completion = state;
                return None;
            }
            if len > 0 {
                match input {
                    Input::Up | Input::Down | Input::Control('p' | 'n') => {
                        let next = matches!(input, Input::Down | Input::Control('n'));
                        active.explicitly_selected = true;
                        active.selected = (active.selected + if next { 1 } else { len - 1 }) % len;
                        active.docs_offset = active.docs_offset.map(|_| 0);
                        if active.slash.is_none() {
                            active.request = Request::Idle;
                        }
                        self.completion = state;
                        return None;
                    }
                    Input::Tab
                        if active.explicitly_selected || self.call_tab_action().is_none() =>
                    {
                        if matches!(active.request, Request::ResolvingImport(_)) {
                            self.completion = state;
                            return None;
                        }
                        if let Some((epoch, label)) = active.selected_pi_action() {
                            self.record_usage_key("Completion accept", &input);
                            return self.complete_pi_action(epoch, label, active.start);
                        }
                        let item = active
                            .server_matches
                            .get(active.selected)
                            .map(|&id| &active.server[id]);
                        let (start, replacement, call, import) = item.map_or_else(
                            || {
                                (
                                    active.start,
                                    active.words[active.matches[active.selected]].clone(),
                                    None,
                                    None,
                                )
                            },
                            |item| {
                                (
                                    item.start,
                                    item.replacement.clone(),
                                    item.call.clone(),
                                    item.import.clone(),
                                )
                            },
                        );
                        let prefix = self.document.slice(start..active.cursor);
                        self.record_usage_key(
                            if import.is_some() {
                                "Import accept"
                            } else if active.path.is_some()
                                && item.is_some_and(|item| {
                                    matches!(item.kind, Kind::File | Kind::Folder)
                                })
                            {
                                "Path accept"
                            } else if call.is_some() {
                                "Call accept"
                            } else {
                                "Completion accept"
                            },
                            &input,
                        );
                        let command = Command::AcceptCompletion {
                            prefix,
                            replacement,
                            call,
                        };
                        return match import {
                            Some(Import::Resolve(item)) => {
                                self.completion = state;
                                self.request_completion(None, Some(item))
                            }
                            Some(Import::Edits(edits)) => self.execute_with_import(command, edits),
                            None => self.execute(command),
                        };
                    }
                    _ => {}
                }
            }
        }
        if input == Input::Tab
            && self.modal.mode() == Mode::Insert
            && self.edit_state.block_insert.is_none()
            && let Some(action) = self.call_tab_action()
        {
            let usage = match action {
                super::call::CallTab::Next => "Call next argument",
                super::call::CallTab::Exit => "Call exit",
            };
            self.record_usage_key(usage, &input);
            return self.execute(Command::NextCallArgument);
        }
        let typing = matches!(input, Input::Char(ch) if word(ch));
        let backspace = input == Input::Backspace;
        let trigger = match input {
            Input::Char(ch @ ('.' | ':')) => Some(ch),
            _ => None,
        };
        let track = self.modal.mode() == Mode::Insert
            && self.edit_state.block_insert.is_none()
            && (typing || backspace || trigger.is_some());
        let track_path = self.modal.mode() == Mode::Insert
            && self.edit_state.block_insert.is_none()
            && (matches!(input, Input::Char(ch) if !ch.is_control()) || backspace);
        let revision = self.document.revision();
        let effect = self.handle_editing_key(input);
        if resolving_import && self.message.is_empty() {
            self.message = if self.modal.mode() == Mode::Insert {
                "Import canceled; restore the prefix and select the import (Ctrl-Space to reopen)"
            } else {
                "Import canceled; resume Insert at the prefix and reopen with Ctrl-Space"
            }
            .into();
        }
        if track_path
            && self.document.revision() != revision
            && self.modal.mode() == Mode::Insert
            && let Some(prefix) = self.pi_slash_prefix()
        {
            if let Some(mut active) = state.filter(|active| {
                active.opening == Opening::Dismissed
                    && active.start == prefix.start
                    && active.slash.is_some()
            }) {
                active.cursor = self.view.cursor;
                active.revision = self.document.revision();
                self.completion = Some(active);
                return None;
            }
            return self.start_pi_slash_completion(prefix, Opening::Automatic);
        }
        if track_path
            && self.document.revision() != revision
            && self.modal.mode() == Mode::Insert
            && let Some(prefix) = self.path_completion_prefix()
        {
            if let Some(mut active) = state.filter(|active| {
                active.opening == Opening::Dismissed
                    && active.start == prefix.start
                    && active.path.as_ref().is_some_and(|path| {
                        path.directory == prefix.directory && path.context == prefix.context
                    })
            }) {
                active.cursor = self.view.cursor;
                active.revision = self.document.revision();
                self.completion = Some(active);
                return None;
            }
            return Some(self.request_path_completion(prefix, Opening::Automatic));
        }
        if track
            && self.document.revision() != revision
            && self.modal.mode() == Mode::Insert
            && let Some((start, query)) = prefix(&self.document, self.view.cursor)
        {
            let trigger = trigger.filter(|&ch| {
                ch == '.'
                    || self
                        .view
                        .cursor
                        .checked_sub(2)
                        .is_some_and(|at| self.document.snapshot().byte(at) == b':')
            });
            if let Some(mut active) = state.filter(|active| {
                active.start == start && active.path.is_none() && active.slash.is_none()
            }) {
                let cursor = self.view.cursor;
                // The protocol already validated that edits end at the old caret. Rebase
                // only prefix-wide replacements, and only across a single input edit at
                // that caret. Never guess where an edit that reaches leftwards now belongs.
                let can_rebase = (typing || backspace)
                    && prefix_changed(&self.document, &active, cursor, typing);
                if can_rebase {
                    active
                        .server
                        .retain(|item| item.start == start && item.import.is_none());
                } else {
                    active.server.clear();
                }
                active.cursor = cursor;
                active.revision = self.document.revision();
                if self.completion_is_current(&active)
                    && !(active.opening == Opening::Dismissed && query.is_empty())
                {
                    active.filter_local(&query);
                    active.filter_server(&query);
                    active.request = Request::Idle;
                    self.completion = Some(active);
                    return self.request_completion(trigger, None);
                }
            } else if (typing && !query.is_empty())
                || (trigger.is_some() && Source::from_document(&self.document).is_some())
            {
                self.start_completion(start, &query, Opening::Automatic, None, None);
                return self.request_completion(trigger, None);
            }
        }
        effect
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_paths_complete_nested_files_without_replacing_the_prefix() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source.txt");
        std::fs::write(&source, "Use ./ass").unwrap();
        let assets = root.path().join("assets");
        std::fs::create_dir(&assets).unwrap();
        std::fs::write(assets.join("report.txt"), "not inserted").unwrap();
        let mut editor = Workspace::open(&source).unwrap();
        editor.handle(Input::Char('A'));
        let request = |effect| match effect {
            Some(super::super::Effect::PathCompletion(request)) => request,
            _ => panic!("expected a directory scan"),
        };
        let stale = request(editor.handle(Input::Control(' ')));
        let folder = request(editor.handle(Input::Char('e')));
        editor.finish_completion(stale.run());
        assert!(editor.completion_view().is_none());
        editor.finish_completion(folder.run());
        let menu = editor.completion_view().unwrap();
        assert_eq!(menu.prefix, "asse");
        assert_eq!(menu.items[0].label, "assets/");
        assert!(matches!(menu.items[0].kind, Kind::Folder));
        editor.handle(Input::Tab);
        assert_eq!(editor.document.line(0), "Use ./assets/");
        let file = request(editor.handle(Input::Char('r')));
        editor.finish_completion(file.run());
        let menu = editor.completion_view().unwrap();
        assert_eq!(menu.items[0].label, "report.txt");
        assert!(matches!(menu.items[0].kind, Kind::File));
        editor.handle(Input::Tab);
        editor.handle(Input::Escape);
        assert_eq!(editor.document.line(0), "Use ./assets/report.txt");
        editor.handle(Input::Char('u'));
        assert_eq!(editor.document.line(0), "Use ./ass");
    }

    #[test]
    fn server_refilter_reuses_only_the_current_prefix_edit_and_backspace_restores_matches() {
        let mut editor = Workspace::new(Document::from_text("items."));
        editor.handle(Input::Escape);
        editor.handle(Input::Char('A'));
        editor.handle(Input::Char('p'));
        let start = editor.view.cursor - 1;
        let item = |label: &str, start| Candidate {
            kind: Kind::Method,
            label: label.into(),
            suffix: None,
            detail: None,
            filter: label.into(),
            start,
            replacement: label.into(),
            call: None,
            documentation: None,
            import: None,
        };
        editor.completion.as_mut().unwrap().request = Request::Fetching(1);
        editor.finish_completion(CompletionResponse {
            id: 1,
            startup_retry: None,
            items: vec![
                item("pop", start),
                item("push", start),
                item("put", start),
                item("push_invalidated", start - 1),
            ],
        });
        let labels = |editor: &Workspace| {
            editor
                .completion_view()
                .unwrap()
                .items
                .into_iter()
                .map(|item| item.label.to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(labels(&editor), ["pop", "push", "put", "push_invalidated"]);
        editor.handle(Input::Char('u'));
        assert_eq!(labels(&editor), ["push", "put"]);
        editor.handle(Input::Backspace);
        assert_eq!(labels(&editor), ["pop", "push", "put"]);
        editor.handle(Input::Char('u'));
        editor.handle(Input::Tab);
        assert_eq!(editor.document.line(0), "items.push");
    }

    #[test]
    fn rust_candidates_promote_exact_matches_and_refilter_ascii_case() {
        let mut editor = Workspace::new(Document::from_text(""));
        editor.handle(Input::Escape);
        editor.handle(Input::Char('i'));
        editor.handle(Input::Char('L'));
        editor.handle(Input::Char('e'));
        let candidate = |label: &str, kind| Candidate {
            kind,
            label: label.into(),
            suffix: None,
            detail: None,
            filter: label.into(),
            start: 0,
            replacement: label.into(),
            call: None,
            documentation: None,
            import: None,
        };
        editor.completion.as_mut().unwrap().request = Request::Fetching(1);
        editor.finish_completion(CompletionResponse {
            id: 1,
            startup_retry: None,
            items: vec![
                candidate("letter_count", Kind::Variable),
                candidate("letm", Kind::Keyword),
                candidate("let", Kind::Keyword),
                candidate("while let", Kind::Keyword),
            ],
        });
        let first =
            |editor: &Workspace| editor.completion_view().unwrap().items[0].label.to_owned();
        assert_eq!(first(&editor), "letter_count");
        editor.handle(Input::Char('t'));
        assert_eq!(first(&editor), "let");
        editor.handle(Input::Char(' '));
        assert!(editor.completion_view().is_none());
        assert_eq!(rank_server("Vec", "Vec"), Some((0, 0)));
        assert_eq!(rank_server("vec", "Vec"), Some((1, 0)));
    }

    #[test]
    fn typing_reranks_backspace_recovers_and_acceptance_uses_insert_undo_and_repeat() {
        let original = "push push_mut publish\n\n";
        let mut editor = Workspace::new(Document::from_text(original));
        editor.handle(Input::Escape);
        for key in ['j', 'i', 'p', 'u'] {
            editor.handle(Input::Char(key));
        }
        assert_eq!(
            editor
                .completion_view()
                .unwrap()
                .items
                .into_iter()
                .map(|item| item.label)
                .collect::<Vec<_>>(),
            ["push", "publish", "push_mut"]
        );
        editor.handle(Input::Char('z'));
        assert!(editor.completion_view().is_none());
        editor.handle(Input::Backspace);
        editor.handle(Input::Char('s'));
        assert_eq!(
            editor
                .completion_view()
                .unwrap()
                .items
                .into_iter()
                .map(|item| item.label)
                .collect::<Vec<_>>(),
            ["push", "push_mut", "publish"]
        );
        editor.handle(Input::Down);
        assert_eq!(editor.document.line(1), "pus");
        editor.handle(Input::Tab);
        assert_eq!(editor.document.line(1), "push_mut");
        assert!(editor.completion_view().is_none());
        editor.handle(Input::Escape);
        editor.handle(Input::Char('u'));
        assert_eq!(editor.document.slice(0..editor.document.len()), original);
        editor.handle(Input::Char('.'));
        assert_eq!(editor.document.line(1), "push_mut");
    }

    #[test]
    fn automatic_opening_needs_a_word_and_respects_dismissal_until_the_next_word() {
        let mut editor = Workspace::new(Document::from_text("alpha alpine\n"));
        editor.handle(Input::Escape);
        editor.handle(Input::Char('G'));
        editor.handle(Input::Char('i'));
        editor.handle(Input::Char('.'));
        assert!(editor.completion_view().is_none());
        editor.handle(Input::Char('a'));
        assert_eq!(editor.completion_view().unwrap().prefix, "a");
        editor.handle(Input::Backspace);
        assert!(editor.completion_view().is_none());
        editor.handle(Input::Char('a'));
        assert!(editor.completion_view().is_some());
        editor.handle(Input::Control('e'));
        editor.handle(Input::Char('l'));
        assert!(editor.completion_view().is_none());
        editor.handle(Input::Backspace);
        assert!(editor.completion_view().is_none());
        editor.handle(Input::Char(' '));
        editor.handle(Input::Char('a'));
        assert!(editor.completion_view().is_some());
    }

    #[test]
    fn an_import_preserves_crlf_and_absolute_edits_are_not_replayed() {
        let mut editor = Workspace::new(Document::from_text(
            "// note\r\nfn test() {\r\n    \r\n    \r\n}\r\n",
        ));
        for key in [
            Input::Escape,
            Input::Char('3'),
            Input::Char('G'),
            Input::Char('A'),
            Input::Char('H'),
            Input::Char('a'),
        ] {
            editor.handle(key);
        }
        editor.execute_with_import(
            Command::AcceptCompletion {
                prefix: "Ha".into(),
                replacement: "HashMap".into(),
                call: None,
            },
            vec![Edit {
                range: 0..0,
                text: "use std::collections::HashMap;\n\n".into(),
            }],
        );
        editor.handle(Input::Char(':'));
        editor.handle(Input::Escape);
        assert_eq!(editor.document.line(0), "use std::collections::HashMap;");
        assert_eq!(editor.document.line(4), "    HashMap:");
        for key in [Input::Char('j'), Input::Char('.')] {
            editor.handle(key);
        }
        assert_eq!(editor.document.line(5), "    HashMap:");
        assert_eq!(
            editor
                .document
                .snapshot()
                .to_string()
                .matches("use std::collections")
                .count(),
            1
        );
        assert!(
            !editor
                .document
                .snapshot()
                .to_string()
                .replace("\r\n", "")
                .contains('\n')
        );
        editor.handle(Input::Char('u'));
        assert_eq!(editor.document.line(5), "    ");
        editor.handle(Input::Char('u'));
        assert_eq!(editor.document.line(0), "// note");
        assert_eq!(editor.document.line(2), "    ");
    }

    #[test]
    fn import_resolution_survives_docs_and_can_retry_but_not_apply_after_dismissal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("main.rs");
        std::fs::write(&path, "").unwrap();
        let mut editor = Workspace::new(Document::open(&path).unwrap());
        editor.handle(Input::Char('i'));
        let Some(super::super::Effect::Completion(fetch)) = editor.handle(Input::Char('H')) else {
            panic!("typing in a Rust file should request completion");
        };
        let item = |import| Candidate {
            kind: Kind::Struct,
            label: "HashMap".into(),
            suffix: None,
            detail: None,
            filter: "HashMap".into(),
            start: 0,
            replacement: "HashMap".into(),
            call: None,
            documentation: Some("Import HashMap".into()),
            import: Some(import),
        };
        editor.finish_completion(CompletionResponse {
            id: fetch.id(),
            startup_retry: None,
            items: vec![item(Import::Resolve(Box::new(serde_json::json!({}))))],
        });
        let Some(super::super::Effect::Completion(resolve)) = editor.handle(Input::Tab) else {
            panic!("accepting the candidate should request import resolution");
        };
        assert!(resolve.is_resolve());
        assert!(
            editor.handle(Input::Tab).is_none(),
            "don't issue a duplicate resolution"
        );
        assert_eq!(
            editor.completion_view().unwrap().tab_hint,
            "Import pending…"
        );
        editor.handle(Input::Control(' '));
        assert!(editor.completion_view().unwrap().documentation.is_some());
        assert!(editor.completion_pending(resolve.id()));
        editor.finish_completion(CompletionResponse {
            id: resolve.id(),
            items: Vec::new(),
            startup_retry: None,
        });
        assert_eq!(editor.document.line(0), "H");
        assert!(editor.message.contains("Tab retries"));
        let Some(super::super::Effect::Completion(retry)) = editor.handle(Input::Tab) else {
            panic!("the unchanged prefix should still offer the import");
        };
        editor.handle(Input::Control('e'));
        assert!(!editor.completion_pending(retry.id()));
        editor.finish_completion(CompletionResponse {
            id: retry.id(),
            startup_retry: None,
            items: vec![item(Import::Edits(Vec::new()))],
        });
        assert_eq!(editor.document.line(0), "H");
        assert!(editor.completion_view().is_none());
    }

    #[test]
    fn tab_in_a_call_requires_navigation_to_accept_even_a_late_single_match() {
        let mut editor = Workspace::new(Document::from_text(""));
        editor.handle(Input::Char('i'));
        editor.execute(Command::AcceptCompletion {
            prefix: String::new(),
            replacement: "call(first, second)".into(),
            call: Some(CallTemplate {
                arguments: vec![5..10, 12..18],
                exit: 19,
                signature: None,
            }),
        });
        let suggest = |editor: &mut Workspace, id| {
            editor.handle(Input::Char('x'));
            editor.completion.as_mut().unwrap().request = Request::Fetching(id);
            editor.finish_completion(CompletionResponse {
                id,
                startup_retry: None,
                items: vec![Candidate {
                    kind: Kind::Variable,
                    label: "xyz".into(),
                    suffix: None,
                    detail: None,
                    filter: "xyz".into(),
                    start: editor.view.cursor - 1,
                    replacement: "xyz".into(),
                    call: None,
                    documentation: None,
                    import: None,
                }],
            });
        };
        suggest(&mut editor, 1);
        assert_eq!(editor.completion_view().unwrap().tab_hint, "Tab: next arg");
        editor.handle(Input::Tab);
        assert_eq!(editor.document.line(0), "call(x, second)");
        suggest(&mut editor, 2);
        assert_eq!(editor.completion_view().unwrap().tab_hint, "Tab: exit call");
        editor.handle(Input::Down);
        assert_eq!(editor.completion_view().unwrap().tab_hint, "Tab: accept");
        editor.handle(Input::Tab);
        assert_eq!(editor.document.line(0), "call(x, xyz)");
        editor.handle(Input::Tab);
        assert_eq!(editor.view.cursor, "call(x, xyz)".len());
    }

    #[test]
    fn usage_distinguishes_call_tabs_from_plain_tab_and_does_not_count_replay() {
        let mut editor = Workspace::new(Document::from_text(""));
        editor.handle(Input::Escape);
        for input in [
            Input::Char('i'),
            Input::Char('c'),
            Input::Char('a'),
            Input::Control(' '),
        ] {
            editor.handle(input);
        }
        editor.completion.as_mut().unwrap().request = Request::Fetching(1);
        editor.finish_completion(CompletionResponse {
            id: 1,
            startup_retry: None,
            items: vec![Candidate {
                kind: Kind::Function,
                label: "call(…)".into(),
                suffix: None,
                detail: None,
                filter: "call".into(),
                start: 0,
                replacement: "call(first, second)".into(),
                call: Some(CallTemplate {
                    arguments: vec![5..10, 12..18],
                    exit: 19,
                    signature: None,
                }),
                documentation: Some("Example help".into()),
                import: None,
            }],
        });
        for input in [
            Input::Control(' '),
            Input::Tab,
            Input::Char('x'),
            Input::Tab,
            Input::Char('3'),
            Input::Tab,
            Input::Escape,
        ] {
            editor.handle(input);
        }
        assert_eq!(editor.document.line(0), "call(x, 3)");
        editor.handle(Input::Char('u'));
        editor.handle(Input::Char('.'));
        assert_eq!(editor.document.line(0), "call(x, 3)");
        editor.handle(Input::Char('A'));
        editor.handle(Input::Char('('));
        editor.handle(Input::Tab); // ordinary indentation
        editor.handle(Input::Escape);
        assert_eq!(editor.document.line(0), "call(x, 3)(  ");
        editor.execute(Command::ShowUsage);
        let audited = [
            "Completion open <C-Space>",
            "Completion docs <C-Space>",
            "Call accept <Tab>",
            "Call next argument <Tab>",
            "Call exit <Tab>",
            "Insert <Tab>",
        ];
        for key in audited {
            assert!(
                editor
                    .usage_report()
                    .unwrap()
                    .0
                    .iter()
                    .any(|row| row.trim() == format!("1  {key}")),
                "{key}"
            );
        }
        let counts = editor.take_usage_delta();
        assert!(counts.keys().all(|id| !id.contains("first")
            && !id.contains("second")
            && !id.contains("Example help")));
        assert!(!counts.contains_key("Insert x") && !counts.contains_key("Insert 3"));
        assert!(!counts.contains_key("Completion accept <Tab>"));
    }

    #[test]
    fn dismissal_and_cursor_movement_leave_the_prefix_alone() {
        let mut editor = Workspace::new(Document::from_text("alpha alpine\n"));
        editor.handle(Input::Escape);
        editor.handle(Input::Char('G'));
        editor.handle(Input::Char('i'));
        editor.handle(Input::Char('a'));
        editor.handle(Input::Control(' '));
        editor.handle(Input::Down);
        editor.handle(Input::Control('e'));
        assert_eq!(editor.document.line(1), "a");
        assert!(editor.completion_view().is_none());
        editor.handle(Input::Control(' '));
        assert!(editor.completion_view().is_some());
        editor.handle(Input::Left);
        assert!(editor.completion_view().is_none());
    }
}
