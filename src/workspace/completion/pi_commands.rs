//! Slash resources share the editor menu with explicit paths, never with URLs.
use super::{Candidate, Completion, Document, Kind, Opening, Request, Workspace, paths};
use crate::workspace::{Effect, PiCommandKind};

#[derive(Clone, Copy)]
pub(super) struct Session {
    pub(super) epoch: u64,
    inline: bool,
}

pub(super) struct Prefix {
    pub(super) start: usize,
    session: Session,
    query: String,
}

fn prefix(document: &Document, cursor: usize, epoch: u64) -> Option<Prefix> {
    let line = document.line_of(cursor);
    let start = document.line_start(line);
    if cursor - start > 4096 {
        return None;
    }
    let before = document.slice(start..cursor);
    if paths::open_double_quote(&before).is_some() {
        return None;
    }
    let field = before.split_whitespace().next_back()?;
    if field.contains("://") || field.starts_with("//") {
        return None;
    }
    let split = before
        .char_indices()
        .rfind(|&(_, ch)| paths::token_boundary(ch));
    let token = split.map_or(0, |(at, ch)| at + ch.len_utf8());
    if split.is_some_and(|(at, ch)| {
        matches!(ch, '"' | '\'') || (ch == '(' && before[..at].ends_with(']'))
    }) {
        return None; // Explicit quoted paths and Markdown link destinations.
    }
    let query = &before[token..];
    let tail = query.strip_prefix('/')?;
    if !tail
        .chars()
        .all(|ch| ch.is_alphanumeric() || matches!(ch, '-' | '_' | '.' | ':'))
    {
        return None;
    }
    if document
        .snapshot()
        .byte_slice(cursor..)
        .chars()
        .next()
        .is_some_and(|ch| {
            !ch.is_whitespace()
                && !matches!(ch, ')' | ']' | '}' | '>' | '`' | ',' | ';' | '!' | '?')
        })
    {
        return None; // Never replace a token with an existing suffix at the caret.
    }
    let start = start + token;
    let inline = start != 0;
    if inline && !("/skill:".starts_with(query) || query.starts_with("/skill:")) {
        return None;
    }
    Some(Prefix {
        start,
        session: Session { epoch, inline },
        query: query.to_owned(),
    })
}

impl Workspace {
    pub(super) fn pi_slash_prefix(&self) -> Option<Prefix> {
        if !self.document.is_pi_draft() {
            return None;
        }
        prefix(&self.document, self.view.cursor, self.pi_command_epoch()?)
    }

    pub(super) fn start_pi_slash_completion(
        &mut self,
        prefix: Prefix,
        opening: Opening,
    ) -> Option<Effect> {
        let path = (!prefix.query.starts_with("/skill:"))
            .then(|| self.path_completion_prefix())
            .flatten()
            .filter(|path| path.start == prefix.start + 1)
            .map(|path| self.path_completion_request(path));
        let (path, request) = path.unzip();
        let candidates = self.pi_slash_candidates(prefix.start, prefix.session);
        let state = self.start_completion(
            prefix.start,
            &prefix.query,
            opening,
            path,
            Some(prefix.session),
        );
        state.server = candidates;
        state.filter_server(&prefix.query);
        if let Some(request) = request {
            state.request = Request::Fetching(request.id());
            Some(Effect::PathCompletion(request))
        } else {
            None
        }
    }

    fn pi_slash_candidates(&self, start: usize, session: Session) -> Vec<Candidate> {
        self.pi_command_rows()
            .filter(|row| !session.inline || row.kind == PiCommandKind::Skill)
            .map(|row| Candidate {
                kind: Kind::Pi(row.kind),
                label: row.label.into(),
                suffix: None,
                detail: (!row.detail.is_empty()).then(|| row.detail.into()),
                filter: row.label.into(),
                start,
                replacement: row.label.into(),
                call: None,
                documentation: match (row.detail, row.origin) {
                    ("", None) => None,
                    (detail, None) => Some(detail.into()),
                    ("", Some(origin)) => Some(origin.into()),
                    (detail, Some(origin)) => Some(format!("{detail}\n\n{origin}")),
                },
                import: None,
            })
            .collect()
    }

    pub(in crate::workspace) fn update_pi_command_completion(&mut self) {
        // Refresh only an already-open (or waiting) slash context. Never steal the
        // menu from a dismissed candidate, a path context, or another input owner.
        let Some(active) = self.completion.as_ref().filter(|state| {
            state.opening != Opening::Dismissed && self.completion_is_current(state)
        }) else {
            return;
        };
        let Some(session) = active.slash else { return };
        let query = self.document.slice(active.start..active.cursor);
        let candidates = self.pi_slash_candidates(active.start, session);
        let Some(active) = &mut self.completion else {
            return;
        };
        active.merge_slash_rows(&query, candidates, |kind| !matches!(kind, Kind::Pi(_)));
    }
}

#[cfg(test)]
mod tests;

impl Completion {
    pub(super) fn merge_slash_paths(&mut self, query: &str, paths: Vec<Candidate>) {
        // Path edits still replace only the segment after '/'. The shared menu
        // renders and filters absolute entries with their leading slash intact.
        self.merge_slash_rows(
            query,
            paths.into_iter().map(|mut path| {
                path.label.insert(0, '/');
                path.filter.insert(0, '/');
                path
            }),
            |kind| matches!(kind, Kind::Pi(_)),
        );
    }

    fn merge_slash_rows(
        &mut self,
        query: &str,
        added: impl IntoIterator<Item = Candidate>,
        keep: impl Fn(Kind) -> bool,
    ) {
        let previous = self
            .server_matches
            .get(self.selected)
            .filter(|_| self.explicitly_selected)
            .map(|&id| {
                let item = &self.server[id];
                (item.kind, item.label.clone(), self.docs_offset)
            });
        self.server.retain(|candidate| keep(candidate.kind));
        self.server.extend(added);
        // Prefer Pi rows to files when their rank is otherwise the same.
        self.server
            .sort_by_key(|candidate| !matches!(candidate.kind, Kind::Pi(_)));
        self.filter_server(query);
        if let Some((kind, label, docs)) = previous
            && let Some(row) = self
                .server_matches
                .iter()
                .position(|&id| self.server[id].kind == kind && self.server[id].label == label)
        {
            self.selected = row;
            self.explicitly_selected = true;
            self.docs_offset = docs;
        }
    }
}
