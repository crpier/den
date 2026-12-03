//! File-local search requests and navigation. Matching never runs on the editing thread.
mod matching;
pub(super) mod pcre;
use matching::{Hits, Query};
pub(crate) use matching::{SearchMode, exact_pattern};

use super::{Document, DocumentView, Effect, Mode, Workspace};
use crate::editing::{MAX_COUNT, MAX_PATTERN_BYTES, motions::word_on_line};
use crop::Rope;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::{
    fmt::Write as _,
    ops::Range,
    time::{Duration, Instant},
};

const MAX_DOCUMENT_BYTES: usize = 16 * 1024 * 1024;

pub struct SearchRequest {
    snapshot: Arc<Rope>,
    pattern: Query,
    canceled: Arc<AtomicBool>,
}

pub struct SearchResponse {
    token: Arc<AtomicBool>,
    result: Result<Hits, String>,
}

#[derive(Default)]
pub struct SearchWorker {
    snapshot: Option<(Arc<Rope>, String)>,
}

impl SearchWorker {
    pub fn run(&mut self, request: SearchRequest) -> SearchResponse {
        let result = self.scan(&request);
        SearchResponse {
            token: request.canceled,
            result,
        }
    }

    fn scan(&mut self, request: &SearchRequest) -> Result<Hits, String> {
        if request.canceled.load(Ordering::Relaxed) {
            return Err("Search canceled".into());
        }
        let (snapshot, text) = self
            .snapshot
            .get_or_insert_with(|| (Arc::clone(&request.snapshot), request.snapshot.to_string()));
        if !Arc::ptr_eq(snapshot, &request.snapshot) {
            *snapshot = Arc::clone(&request.snapshot);
            *text = request.snapshot.to_string();
        }
        request.pattern.scan(text, &request.canceled)
    }
}

#[derive(Clone, Copy)]
enum SearchAnchor {
    Caret,
    Word(usize),
    Selection(usize),
}

impl SearchAnchor {
    fn offset(self) -> Option<usize> {
        match self {
            Self::Caret => None,
            Self::Word(offset) | Self::Selection(offset) => Some(offset),
        }
    }
}

struct Pending {
    canceled: Arc<AtomicBool>,
    revision: u64,
    origin: usize,
    anchor: SearchAnchor,
    pattern: Query,
    backward: bool,
    reverse: bool,
    count: usize,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.canceled.store(true, Ordering::Relaxed);
    }
}

struct Preview {
    revision: u64,
    cursor: usize,
    top_line: usize,
    wrap_top: Option<super::wrap::Start>,
    left_column: usize,
    desired_column: Option<usize>,
    backward: bool,
    count: usize,
    ready: Option<(Query, Matches)>,
    submitted: bool,
    reuse: bool,
    rescan: Option<Query>,
    feedback: Option<String>,
}

struct Matches {
    revision: u64,
    hits: Hits,
    // A match may land inside a grapheme or on a line break. Remember its index
    // so repeat advances even when several hits map to the same legal cursor.
    last_hit: Option<(usize, usize)>,
}

// The workspace remembers the last submitted prompt, not any view's hits.
#[derive(Default)]
pub(super) struct AcceptedSearch {
    query: Option<(Query, bool)>,
    generation: u64,
}

#[derive(Default)]
pub(super) struct Search {
    pending: Option<Pending>,
    direct_interrupted_by_reload: bool,
    query: Option<(Query, bool)>,
    // Local `*`, `#`, and `//` lead repeats until a newer prompt is accepted.
    query_generation: u64,
    snapshot: Option<(u64, Arc<Rope>)>,
    matches: Option<Matches>,
    highlight: bool,
    preview: Option<Preview>,
    refresh: Option<Refresh>,
    refresh_failed: Option<u64>,
}

struct Refresh {
    revision: u64,
    work: RefreshWork,
}

enum RefreshWork {
    Waiting(Instant),
    Running(Arc<AtomicBool>),
}

impl Drop for Refresh {
    fn drop(&mut self) {
        if let RefreshWork::Running(token) = &self.work {
            token.store(true, Ordering::Relaxed);
        }
    }
}

impl Search {
    pub(super) fn clear_highlight(&mut self) {
        self.highlight = false;
        self.refresh = None;
        self.refresh_failed = None;
    }

    fn request(&mut self, doc: &Document, pattern: Query) -> SearchRequest {
        SearchRequest::new(&mut self.snapshot, doc, pattern)
    }

    pub(super) fn refresh_highlights(
        &mut self,
        doc: &Document,
        now: Instant,
    ) -> (Option<SearchRequest>, Option<Instant>) {
        let revision = doc.revision();
        if !self.highlight
            || self.preview.is_some()
            || self.pending.is_some()
            || doc.len() > MAX_DOCUMENT_BYTES
            || self.refresh_failed == Some(revision)
            || self
                .matches
                .as_ref()
                .is_some_and(|matches| matches.revision == revision)
        {
            self.refresh = None;
            return (None, None);
        }
        let Some((pattern, _)) = &self.query else {
            return (None, None);
        };
        let waiting = || Refresh {
            revision,
            work: RefreshWork::Waiting(now + Duration::from_millis(120)),
        };
        let refresh = self.refresh.get_or_insert_with(waiting);
        if refresh.revision != revision {
            *refresh = waiting();
        }
        match refresh.work {
            RefreshWork::Running(_) => (None, None),
            RefreshWork::Waiting(due) if due > now => (None, Some(due)),
            RefreshWork::Waiting(_) => {
                let request = SearchRequest::new(&mut self.snapshot, doc, pattern.clone());
                refresh.work = RefreshWork::Running(Arc::clone(&request.canceled));
                (Some(request), None)
            }
        }
    }

    pub(super) fn cancel_refresh(&mut self) {
        self.refresh = None;
    }

    pub(super) fn finish_refresh(
        &mut self,
        revision: u64,
        response: SearchResponse,
    ) -> Option<SearchResponse> {
        let Some(refresh) = self.refresh.take_if(|refresh| {
            matches!(&refresh.work, RefreshWork::Running(token) if Arc::ptr_eq(token, &response.token))
        }) else {
            return Some(response);
        };
        if self.highlight && refresh.revision == revision && self.preview.is_none() {
            // Remember an unsuccessful scan at this revision too, without interrupting editing.
            match response.result {
                Ok(hits) => {
                    self.matches = Some(Matches {
                        revision,
                        hits,
                        last_hit: None,
                    })
                }
                Err(_) => self.refresh_failed = Some(revision),
            }
        }
        None
    }
}

impl SearchRequest {
    fn new(snapshot: &mut Option<(u64, Arc<Rope>)>, doc: &Document, pattern: Query) -> Self {
        let revision = doc.revision();
        let snapshot = snapshot.get_or_insert_with(|| (revision, Arc::new(doc.snapshot())));
        if snapshot.0 != revision {
            *snapshot = (revision, Arc::new(doc.snapshot()));
        }
        Self {
            snapshot: Arc::clone(&snapshot.1),
            pattern,
            canceled: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl Workspace {
    fn shares_document_search(&self) -> bool {
        let id = self.active_document_id();
        !self.is_terminal_buffer(id) && !self.is_explorer(id)
    }

    fn repeat_query(&self) -> Option<(Query, bool)> {
        let local = &self.view.search;
        let accepted = &self.accepted_search;
        if self.shares_document_search()
            && let Some(query) = &accepted.query
            && (local.query.is_none() || local.query_generation != accepted.generation)
        {
            return Some(query.clone());
        }
        local.query.clone()
    }

    fn remember_view_search(&mut self, pattern: Query, backward: bool) {
        self.view.search.query = Some((pattern, backward));
        self.view.search.query_generation = self.accepted_search.generation;
    }

    pub fn cancel_search(&mut self) {
        self.view.search.pending = None;
        self.view.search.direct_interrupted_by_reload = false;
    }

    pub(super) fn begin_search_preview(&mut self, backward: bool, count: usize) {
        self.prepare_active_viewport();
        self.view.search.preview = Some(Preview {
            revision: self.document.revision(),
            cursor: self.view.cursor,
            top_line: self.view.top_line,
            wrap_top: self.view.wrap_top,
            left_column: self.view.left_column,
            desired_column: self.view.desired_column,
            backward,
            count,
            ready: None,
            submitted: false,
            reuse: false,
            rescan: None,
            feedback: None,
        });
    }

    fn restore_preview_origin(&mut self) {
        if let Some(preview) = &self.view.search.preview {
            self.view.cursor = preview.cursor;
            self.view.top_line = preview.top_line;
            self.view.wrap_top = preview.wrap_top;
            self.view.left_column = preview.left_column;
            self.view.desired_column = preview.desired_column;
            if preview.revision != self.document.revision() {
                self.view.normalize_positions(&self.document, false);
            }
        }
    }

    pub(super) fn dismiss_search_preview(&mut self) {
        if self.view.search.preview.is_some() {
            self.cancel_search();
            self.restore_preview_origin();
            self.view.search.preview = None;
        }
    }

    pub(super) fn reset_search_preview_after_reload(&mut self) {
        let pending = self.view.search.pending.take();
        if let Some(preview) = &self.view.search.preview {
            let (backward, count, reuse) = (preview.backward, preview.count, preview.reuse);
            let submitted = preview
                .submitted
                .then(|| {
                    pending
                        .as_ref()
                        .map(|pending| pending.pattern.clone())
                        .or_else(|| preview.rescan.clone())
                })
                .flatten();
            let has_submission = submitted.is_some();
            let draft = || {
                self.search_draft()
                    .filter(|(_, text)| !text.is_empty())
                    .map(|(mode, text)| Query::typed(mode, text))
            };
            let rescan = submitted.or_else(draft);
            self.dismiss_search_preview();
            self.begin_search_preview(backward, count);
            let preview = self.view.search.preview.as_mut().unwrap();
            preview.submitted = has_submission;
            preview.reuse = reuse;
            preview.rescan = rescan;
        } else if pending.is_some() {
            // The old word/selection anchor belongs to the previous text.
            // Cancel the jump but keep its input guard until acknowledged.
            self.view.search.direct_interrupted_by_reload = true;
        }
    }

    pub(crate) fn direct_search_feedback(&self) -> Option<&'static str> {
        let search = &self.view.search;
        if search.direct_interrupted_by_reload {
            Some("Esc: file reloaded")
        } else if search.pending.is_some() && search.preview.is_none() {
            Some("Esc: cancel search")
        } else {
            None
        }
    }

    pub(crate) fn search_submission_pending(&self) -> bool {
        self.view
            .search
            .preview
            .as_ref()
            .is_some_and(|preview| preview.submitted)
    }

    pub(crate) fn search_prompt_feedback(&self) -> Option<&str> {
        if self.tree_search_prompt() {
            return self.tree_search_feedback();
        }
        let preview = self.view.search.preview.as_ref()?;
        if preview.submitted {
            Some("Esc: cancel search")
        } else {
            preview.feedback.as_deref()
        }
    }

    pub(super) fn report_search_error(&mut self, error: String) {
        if let Some(preview) = self.view.search.preview.as_mut() {
            preview.feedback = Some(error.clone());
        }
        self.message = error;
    }

    pub(super) fn update_search_preview(
        &mut self,
        mode: SearchMode,
        text: String,
    ) -> Option<Effect> {
        self.view.search.preview.as_mut()?.feedback = None;
        if text.is_empty() || self.document.len() > MAX_DOCUMENT_BYTES {
            self.cancel_search();
            self.view.search.preview.as_mut()?.ready = None;
            self.restore_preview_origin();
            return None;
        }
        self.scan_preview(Query::typed(mode, text))
            .map(Effect::Search)
    }

    fn scan_preview(&mut self, pattern: Query) -> Option<SearchRequest> {
        let preview = self.view.search.preview.as_mut()?;
        preview.ready = None;
        preview.rescan = None;
        let (origin, backward, count) = (preview.cursor, preview.backward, preview.count);
        self.cancel_search();
        let request = self.scan_request(pattern.clone());
        self.view.search.pending = Some(Pending {
            canceled: Arc::clone(&request.canceled),
            revision: self.document.revision(),
            origin,
            anchor: SearchAnchor::Caret,
            pattern,
            backward,
            reverse: false,
            count,
        });
        Some(request)
    }

    pub(super) fn submit_search_preview(
        &mut self,
        mode: SearchMode,
        text: String,
    ) -> Option<Effect> {
        let reuse = text.is_empty();
        let pattern = if reuse {
            let Some((pattern, _)) = self.repeat_query() else {
                self.report_search_error("No previous search".into());
                return None;
            };
            pattern
        } else {
            Query::typed(mode, text)
        };
        if self.document.len() > MAX_DOCUMENT_BYTES {
            self.report_search_error("Search: 16 MiB limit".into());
            return None;
        }
        let preview = self.view.search.preview.as_mut()?;
        preview.reuse = reuse;
        if preview.ready.as_ref().is_some_and(|(old, matches)| {
            *old == pattern && matches.revision == self.document.revision()
        }) {
            let (_, matches) = preview.ready.take().unwrap();
            self.accept_search_preview(pattern, matches);
            return None;
        }
        if self
            .view
            .search
            .query
            .as_ref()
            .is_some_and(|(old, _)| *old == pattern)
            && let Some(matches) = self
                .view
                .search
                .matches
                .take_if(|matches| matches.revision == self.document.revision())
        {
            self.cancel_search();
            self.accept_search_preview(pattern, matches);
            return None;
        }
        preview.submitted = true;
        self.scan_preview(pattern).map(Effect::Search)
    }

    fn accept_search_preview(&mut self, pattern: Query, mut matches: Matches) {
        self.restore_preview_origin();
        let preview = self.view.search.preview.take().expect("open search prompt");
        if !preview.reuse {
            self.remember_search(pattern.mode, pattern.text.to_string());
        }
        self.close_search_prompt();
        self.message.clear();
        if self.shares_document_search() {
            self.accepted_search.query = Some((pattern.clone(), preview.backward));
            self.accepted_search.generation += 1;
        }
        self.remember_view_search(pattern, preview.backward);
        if !preview.reuse {
            matches.last_hit = None;
        }
        self.view.search.matches = Some(matches);
        self.jump_search_from(
            preview.backward,
            preview.count,
            SearchAnchor::Caret,
            preview.reuse,
        );
    }

    pub(super) fn repeat_search(&mut self, reverse: bool, count: usize) -> Option<Effect> {
        if self.view.search.pending.is_some() {
            return None;
        }
        self.search_from(None, None, reverse, count, SearchAnchor::Caret)
    }

    pub(super) fn search_selection(&mut self) -> Option<Effect> {
        let selection = self.view.selection?;
        let range = if let Some(block) = self.view.visual_block(&self.document) {
            if block.lines.start() != block.lines.end() {
                self.message = "Search needs a contiguous selection".into();
                return None;
            }
            block.row(&self.document, *block.lines.start()).0
        } else {
            selection.range(&self.document, self.view.cursor)
        };
        if range.is_empty() {
            return None;
        }
        if range.len() > MAX_PATTERN_BYTES {
            self.message = "Search limited to 4 KiB patterns".into();
            return None;
        }
        let pattern = Query::selection(self.document.slice(range.clone()));
        self.take_selection();
        self.search_from(
            Some(pattern),
            Some(false),
            false,
            1,
            SearchAnchor::Selection(range.end - 1),
        )
    }

    pub(super) fn search_word(&mut self, backward: bool, count: usize) -> Option<Effect> {
        let Some((range, keyword)) = word_on_line(&self.document, self.view.cursor) else {
            self.message = "No word on this line".into();
            return None;
        };
        if range.len() > MAX_PATTERN_BYTES {
            self.message = "Search limited to 4 KiB patterns".into();
            return None;
        }
        const WORD: &str = "[\\p{L}\\p{N}\\p{M}_]";
        let mut pattern = String::new();
        if keyword {
            let _ = write!(pattern, "(?<!{WORD})");
        }
        for ch in self.document.slice(range.clone()).chars() {
            if "\\.^$|?*+()[]{}".contains(ch) {
                pattern.push('\\');
            }
            pattern.push(ch);
        }
        if keyword {
            let _ = write!(pattern, "(?!{WORD})");
        }
        self.search_from(
            Some(Query::typed(SearchMode::Regex, pattern)),
            Some(backward),
            false,
            count,
            SearchAnchor::Word(range.start),
        )
    }

    pub(super) fn search(
        &mut self,
        pattern: Option<String>,
        direction: Option<bool>,
        reverse: bool,
        count: usize,
    ) -> Option<Effect> {
        self.search_from(
            pattern.map(|text| Query::typed(SearchMode::Exact, text)),
            direction,
            reverse,
            count,
            SearchAnchor::Caret,
        )
    }

    pub(super) fn search_prompt_input(
        &mut self,
        mode: SearchMode,
        text: String,
        backward: bool,
        count: usize,
    ) -> Option<Effect> {
        self.search_from(
            Some(Query::typed(mode, text)),
            Some(backward),
            false,
            count,
            SearchAnchor::Caret,
        )
    }

    fn search_from(
        &mut self,
        pattern: Option<Query>,
        direction: Option<bool>,
        reverse: bool,
        count: usize,
        anchor: SearchAnchor,
    ) -> Option<Effect> {
        if self.modal.mode() != Mode::Normal || self.history_selection.is_some() {
            self.message = "Search starts in normal mode".into();
            return None;
        }
        let (pattern, backward) = if let Some(pattern) = pattern.filter(|p| !p.text.is_empty()) {
            (pattern, direction.unwrap_or(false))
        } else if let Some((pattern, backward)) = self.repeat_query() {
            (pattern, direction.unwrap_or(backward))
        } else {
            self.message = "No previous search".into();
            return None;
        };
        if pattern.text.len() > MAX_PATTERN_BYTES || self.document.len() > MAX_DOCUMENT_BYTES {
            self.message = "Search limited to 4 KiB patterns and 16 MiB documents".into();
            return None;
        }
        let revision = self.document.revision();
        if self
            .view
            .search
            .query
            .as_ref()
            .is_some_and(|(old, _)| *old == pattern)
            && self
                .view
                .search
                .matches
                .as_ref()
                .is_some_and(|m| m.revision == revision)
        {
            self.remember_view_search(pattern, backward);
            self.jump_search(backward ^ reverse, count, anchor);
            return None;
        }
        let request = self.scan_request(pattern.clone());
        self.view.search.pending = Some(Pending {
            canceled: request.canceled.clone(),
            revision,
            origin: self.view.cursor,
            anchor,
            pattern,
            backward,
            reverse,
            count,
        });
        Some(Effect::Search(request))
    }

    fn scan_request(&mut self, pattern: Query) -> SearchRequest {
        self.view.search.cancel_refresh();
        self.view.search.request(&self.document, pattern)
    }

    pub fn next_search_refresh(
        &mut self,
        now: Instant,
    ) -> (Option<SearchRequest>, Option<Instant>) {
        if let Some(pattern) = self
            .view
            .search
            .preview
            .as_mut()
            .and_then(|preview| preview.rescan.take())
        {
            if self.document.len() <= MAX_DOCUMENT_BYTES {
                return (self.scan_preview(pattern), None);
            }
            self.view.search.preview.as_mut().unwrap().submitted = false;
            self.report_search_error("Search: 16 MiB limit".into());
        }
        let (request, mut earliest) = self.view.search.refresh_highlights(&self.document, now);
        if request.is_some() {
            return (request, None);
        }
        if self.pane_count() == 1 {
            return (None, earliest);
        }
        for (id, _) in self.panes.areas() {
            if id == self.active_pane() {
                continue;
            }
            if let Some((doc, view)) = self.pane_content(id) {
                let (request, due) = view.search.refresh_highlights(doc, now);
                if request.is_some() {
                    return (request, None);
                }
                earliest = earliest.into_iter().chain(due).min();
            }
        }
        (None, earliest)
    }

    pub fn cancel_search_refreshes(&mut self) {
        self.view.search.cancel_refresh();
        self.panes.cancel_search_refreshes();
    }

    pub fn finish_search(&mut self, response: SearchResponse) {
        if let Some(response) = self
            .view
            .search
            .finish_refresh(self.document.revision(), response)
            && let Some(response) = self.panes.finish_search_refresh(&self.document, response)
        {
            self.finish_search_for_target(response);
        }
    }

    fn finish_search_for_target(&mut self, response: SearchResponse) -> bool {
        let Some(pending) = self
            .view
            .search
            .pending
            .take_if(|pending| Arc::ptr_eq(&pending.canceled, &response.token))
        else {
            let quickfix_search = self.quickfix_buffer().is_some_and(|buffer| {
                (self.prompt.is_none() && self.picker.is_none())
                    || buffer
                        .view
                        .search
                        .pending
                        .as_ref()
                        .is_some_and(|pending| Arc::ptr_eq(&pending.canceled, &response.token))
            });
            if quickfix_search && let Some(buffer) = self.quickfix_buffer_mut() {
                let matched = buffer.finish_search_for_target(response);
                if matched {
                    self.message = buffer.message.clone();
                }
                return matched;
            }
            if let Some(prompt) = &mut self.prompt {
                let matched = prompt.editor.finish_search_for_target(response);
                if matched {
                    self.message.clone_from(&prompt.editor.message);
                }
                return matched;
            }
            if let Some(picker) = &mut self.picker {
                return picker
                    .query_editor_mut()
                    .editor
                    .finish_search_for_target(response);
            }
            return false;
        };
        if self.view.search.preview.is_some() {
            self.finish_search_preview(pending, response.result);
            return true;
        }
        if pending.revision != self.document.revision()
            || pending.origin != self.view.cursor
            || self.modal.mode() != Mode::Normal
            || self.history_selection.is_some()
        {
            self.message = "Search canceled (document or cursor changed)".into();
            return true;
        }
        match response.result {
            Ok(hits) => {
                self.remember_view_search(pending.pattern.clone(), pending.backward);
                self.view.search.matches = Some(Matches {
                    revision: pending.revision,
                    hits,
                    last_hit: None,
                });
                self.jump_search(
                    pending.backward ^ pending.reverse,
                    pending.count,
                    pending.anchor,
                );
            }
            Err(error) => self.message = error,
        }
        true
    }

    fn finish_search_preview(&mut self, pending: Pending, result: Result<Hits, String>) {
        if pending.revision != self.document.revision() {
            self.reset_search_preview_after_reload();
            return;
        }
        let submitted = std::mem::take(&mut self.view.search.preview.as_mut().unwrap().submitted);
        let hits = match result {
            Ok(hits) if submitted => {
                self.accept_search_preview(
                    pending.pattern.clone(),
                    Matches {
                        revision: pending.revision,
                        hits,
                        last_hit: None,
                    },
                );
                return;
            }
            Ok(hits) => hits,
            Err(error) => {
                // Incomplete regexes are normal while typing. Report errors only on Enter.
                self.restore_preview_origin();
                if submitted {
                    self.report_search_error(error);
                }
                return;
            }
        };
        // Place each preview relative to the original view, not to where a
        // shorter prefix happened to scroll the document.
        self.restore_preview_origin();
        let last_hit = if hits.ranges.is_empty() {
            None
        } else {
            let index = match_index(&hits, pending.origin, None, pending.backward, pending.count);
            self.land_on_search_hit(hits.range(index).start, SearchAnchor::Caret);
            Some((index, self.view.cursor))
        };
        self.view.search.preview.as_mut().unwrap().ready = Some((
            pending.pattern.clone(),
            Matches {
                revision: pending.revision,
                hits,
                // Only the preview position uses this hit, not the eventual jump.
                last_hit,
            },
        ));
    }

    fn jump_search(&mut self, backward: bool, count: usize, anchor: SearchAnchor) {
        self.jump_search_from(backward, count, anchor, true);
    }

    fn jump_search_from(
        &mut self,
        backward: bool,
        count: usize,
        anchor: SearchAnchor,
        use_rank_at_cursor: bool,
    ) {
        self.view.search.highlight = true;
        let Matches { hits, last_hit, .. } = self.view.search.matches.as_ref().unwrap();
        if hits.ranges.is_empty() {
            self.message = "Pattern not found".into();
            return;
        }
        let origin = self.current_location();
        let current = anchor.offset().unwrap_or(self.view.cursor);
        let from_caret = matches!(anchor, SearchAnchor::Caret);
        let remembered = last_hit
            .filter(|&(_, cursor)| from_caret && cursor == current)
            .map(|(index, _)| index)
            .or_else(|| {
                (use_rank_at_cursor && from_caret && hits.is_ranked())
                    .then(|| hits.position_at(current))
                    .flatten()
            });
        let index = match_index(hits, current, remembered, backward, count);
        self.land_on_search_hit(hits.range(index).start, anchor);
        self.view.search.matches.as_mut().unwrap().last_hit = Some((index, self.view.cursor));
        self.record_jump(origin);
    }

    fn land_on_search_hit(&mut self, offset: usize, anchor: SearchAnchor) {
        self.view.cursor = offset;
        self.view.desired_column = None;
        self.clamp_cursor();
        if matches!(anchor, SearchAnchor::Selection(_)) && self.keep_visible_search_hit() {
            return;
        }
        self.view.top_line = super::scroll::follow_search(
            self.view.top_line,
            self.cursor_line(),
            self.active_pane_height(),
            self.document.line_count() - 1,
        );
        self.prepare_active_viewport();
    }
}

fn match_index(
    hits: &Hits,
    current: usize,
    remembered: Option<usize>,
    backward: bool,
    count: usize,
) -> usize {
    let ranges = &hits.ranges;
    let len = ranges.len();
    let count = count.clamp(1, MAX_COUNT);
    if hits.is_ranked() {
        // A fresh ranked search starts at the best hit in either direction.
        let steps = if remembered.is_some() {
            count
        } else {
            count - 1
        } % len;
        let rank = remembered.unwrap_or(0);
        return if backward {
            (rank + len - steps) % len
        } else {
            (rank + steps) % len
        };
    }
    if backward {
        let boundary =
            remembered.unwrap_or_else(|| ranges.partition_point(|range| range.start < current));
        (boundary + len - count % len) % len
    } else {
        let boundary = remembered.map_or_else(
            || ranges.partition_point(|range| range.start <= current),
            |index| index + 1,
        );
        (boundary + count - 1) % len
    }
}

impl DocumentView {
    fn visible_search_matches(&self, revision: u64) -> Option<&Matches> {
        let matches = if let Some(preview) = &self.search.preview {
            &preview.ready.as_ref()?.1
        } else if self.search.highlight {
            self.search.matches.as_ref()?
        } else {
            return None;
        };
        (matches.revision == revision).then_some(matches)
    }

    /// The replacement has different byte offsets even if its document
    /// revision happens to match. Keep the pattern, never its cached hits.
    pub(super) fn keep_search_query_from(&mut self, old: &mut Self) {
        self.search.query = old.search.query.take();
        self.search.query_generation = old.search.query_generation;
        self.search.highlight = old.search.highlight;
    }

    pub(crate) fn search_preview_hit(&self, revision: u64) -> Option<&Range<usize>> {
        let (_, matches) = self.search.preview.as_ref()?.ready.as_ref()?;
        if matches.revision != revision {
            return None;
        }
        let (hit, _) = matches.last_hit?;
        Some(matches.hits.range(hit))
    }

    pub fn search_highlights(&self, revision: u64) -> &[Range<usize>] {
        self.visible_search_matches(revision)
            .map_or(&[], |matches| matches.hits.ranges.as_slice())
    }

    /// One-based hit under the cursor (if any) and total visible search hits.
    pub fn search_position(&self, revision: u64) -> Option<(Option<usize>, usize)> {
        if self.search.pending.is_some() {
            return None;
        }
        let matches = self.visible_search_matches(revision)?;
        let total = matches.hits.ranges.len();
        if total == 0 {
            return None;
        }
        let hit = matches
            .last_hit
            .filter(|&(_, cursor)| cursor == self.cursor)
            .map(|(index, _)| index)
            .or_else(|| {
                let index = matches
                    .hits
                    .ranges
                    .partition_point(|range| range.start <= self.cursor);
                let index = index.checked_sub(1)?;
                let range = &matches.hits.ranges[index];
                (range.start == self.cursor || range.contains(&self.cursor))
                    .then(|| matches.hits.position(index))
            });
        Some((hit.map(|index| index + 1), total))
    }

    pub(super) fn forget_search_hit(&mut self) {
        if let Some(matches) = &mut self.search.matches {
            matches.last_hit = None;
        }
    }
}
